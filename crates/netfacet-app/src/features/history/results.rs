use std::time::Instant;

use crate::{
    NetFacetApp,
    pipe_client::{HistoryPartKind, JobPurpose},
    state::HistorySectionSnapshot,
};
use netfacet_protocol::HistoryResult;
use netfacet_view_logic::history_nav::{HistoryDataset, HistoryView};

impl NetFacetApp {
    pub(crate) fn apply_history_part(
        &mut self,
        query_seq: u64,
        part: HistoryPartKind,
        result: Result<HistoryResult, String>,
    ) {
        let bit = match part {
            HistoryPartKind::Trend => Self::PART_TREND,
            HistoryPartKind::Composition => Self::PART_COMPOSITION,
            HistoryPartKind::Calendar => Self::PART_CALENDAR,
        };

        if self
            .history
            .primary_wave
            .as_ref()
            .is_some_and(|w| w.query_seq == query_seq)
        {
            self.apply_primary_history_part(query_seq, part, bit, result);
        } else if self
            .history
            .background_wave
            .as_ref()
            .is_some_and(|w| w.query_seq == query_seq)
        {
            self.apply_background_history_part(part, bit, result);
        }
    }

    fn apply_primary_history_part(
        &mut self,
        query_seq: u64,
        part: HistoryPartKind,
        bit: u8,
        result: Result<HistoryResult, String>,
    ) {
        let Some(wave) = self.history.primary_wave.as_mut() else {
            return;
        };
        if wave.pending_mask & bit == 0 {
            return;
        }

        let h = match result {
            Ok(h) => h,
            Err(message) => {
                self.fail_primary_history_wave(query_seq, message, "刷新历史数据失败");
                return;
            }
        };
        // A matching sequence can still carry a result from before the rule mutation.
        if h.rule_revision < self.vm.data.rule_revision {
            self.reject_stale_history_wave(query_seq);
            return;
        }
        let Some(slot) = wave.slot_mut(part) else {
            return;
        };
        slot.staged = Some(h);
        wave.pending_mask &= !bit;
        if wave.pending_mask == 0 {
            self.finish_primary_history_wave(query_seq);
        }
    }

    fn finish_primary_history_wave(&mut self, query_seq: u64) {
        // Keep partial replies in the wave. Only validated results become public snapshots.
        let Some(wave) = self.history.primary_wave.as_ref() else {
            return;
        };
        let trend = wave.staged(HistoryPartKind::Trend);
        let composition = wave.staged(HistoryPartKind::Composition);
        let calendar = wave.staged(HistoryPartKind::Calendar);
        let consistent = {
            let mut revisions = [trend, composition, calendar]
                .into_iter()
                .flatten()
                .map(|r| r.rule_revision);
            revisions.next().is_some_and(|first| {
                first >= self.vm.data.rule_revision && revisions.all(|rev| rev == first)
            })
        };
        if !consistent {
            self.reject_stale_history_wave(query_seq);
            return;
        }
        if let Err(err) = self.validate_history_parts(trend, composition, calendar) {
            self.fail_primary_history_wave(query_seq, err, "刷新历史数据解析失败");
            return;
        }
        self.vm.data.history_trend = trend.cloned();
        self.vm.data.history_composition = composition.cloned();
        if let Some(calendar) = calendar {
            self.vm.data.history_calendar = Some(calendar.clone());
        }
        let now = Instant::now();
        let Some(w) = self.history.primary_wave.take() else {
            return;
        };
        for slot in [w.trend, w.composition, w.calendar].into_iter().flatten() {
            self.vm.data.history_section_loading.remove(&slot.primary);
            self.vm.data.history_section_errors.remove(&slot.primary);
            for m in &slot.mirrors {
                self.vm.data.history_section_loading.remove(m);
                self.vm.data.history_section_errors.remove(m);
            }
            if let Some(res) = slot.staged {
                for m in slot.mirrors {
                    self.vm.data.history_sections.set(
                        m,
                        HistorySectionSnapshot {
                            fingerprint: slot.fingerprint.clone(),
                            result: res.clone(),
                            fetched_at: now,
                        },
                    );
                }
                self.vm.data.history_sections.set(
                    slot.primary,
                    HistorySectionSnapshot {
                        fingerprint: slot.fingerprint,
                        result: res,
                        fetched_at: now,
                    },
                );
            }
        }
        self.vm.data.history_fetched_at = Some(now);
        self.vm.data.history_error = None;
        self.vm.data.history_loading = false;

        if self.history.export_waits_for(query_seq) {
            self.dispatch_pending_history_export_after_refresh();
        }
        self.dispatch_history_background_fill_wave();
    }

    /// Stale revisions discard staging only. Keep previously published snapshots intact.
    fn reject_stale_history_wave(&mut self, query_seq: u64) {
        if let Some(w) = self.history.primary_wave.take() {
            for v in w.all_views() {
                self.vm.data.history_section_loading.remove(&v);
            }
        }
        self.vm.data.history_loading = false;

        if self.history.export_waits_for(query_seq) {
            self.history.pending_export = None;
            self.vm
                .view
                .pending_export_dests
                .remove(&JobPurpose::HistoryExport);
        }
    }

    fn fail_primary_history_wave(&mut self, query_seq: u64, message: String, reason: &str) {
        if let Some(w) = self.history.primary_wave.take() {
            for v in w.all_views() {
                self.vm.data.history_section_loading.remove(&v);
                self.vm.data.history_sections.clear_view(v);
            }
        }
        self.vm.data.history_trend = None;
        self.vm.data.history_composition = None;
        self.vm.data.history_calendar = None;
        self.vm.data.history_fetched_at = None;
        self.vm.data.history_loading = false;

        if self.history.export_waits_for(query_seq) {
            self.history.cancel_pending_export();
            self.vm.view.status_toast = Some(format!("{reason}，已取消 CSV 导出：{message}"));
        }
        self.vm.data.history_error = Some(message);
    }

    fn apply_background_history_part(
        &mut self,
        part: HistoryPartKind,
        bit: u8,
        result: Result<HistoryResult, String>,
    ) {
        let slot_info = self.history.background_wave.as_mut().and_then(|w| {
            if (w.pending_mask & bit) == 0 {
                return None;
            }
            w.pending_mask &= !bit;
            let done = w.pending_mask == 0;
            w.slot(part)
                .map(|s| (s.primary, s.mirrors.clone(), s.fingerprint.clone(), done))
        });
        if let Some((primary, mirrors, fp, wave_done)) = slot_info {
            self.vm.data.history_section_loading.remove(&primary);
            for m in &mirrors {
                self.vm.data.history_section_loading.remove(m);
            }
            match result {
                Ok(h) => {
                    // Never backfill caches with pre-mutation rule revisions.
                    let rev_ok = h.rule_revision >= self.vm.data.rule_revision;
                    let still_matches = rev_ok
                        && self
                            .current_history_section_fingerprint(primary)
                            .is_ok_and(|cur| cur == fp);
                    if still_matches {
                        match self.validate_history_section_result(primary, &h) {
                            Ok(()) => {
                                let now = Instant::now();
                                self.vm.data.history_section_errors.remove(&primary);
                                for m in &mirrors {
                                    self.vm.data.history_section_errors.remove(m);
                                    self.vm.data.history_sections.set(
                                        *m,
                                        HistorySectionSnapshot {
                                            fingerprint: fp.clone(),
                                            result: h.clone(),
                                            fetched_at: now,
                                        },
                                    );
                                }
                                if primary == HistoryView::Calendar {
                                    self.vm.data.history_calendar = Some(h.clone());
                                } else if primary == HistoryView::Trend {
                                    self.vm.data.history_trend = Some(h.clone());
                                }
                                self.vm.data.history_sections.set(
                                    primary,
                                    HistorySectionSnapshot {
                                        fingerprint: fp,
                                        result: h,
                                        fetched_at: now,
                                    },
                                );
                            }
                            Err(parse_err) => {
                                self.vm
                                    .data
                                    .history_section_errors
                                    .insert(primary, parse_err.clone());
                                for m in &mirrors {
                                    self.vm
                                        .data
                                        .history_section_errors
                                        .insert(*m, parse_err.clone());
                                }
                            }
                        }
                    }
                }
                Err(message) => {
                    self.vm
                        .data
                        .history_section_errors
                        .insert(primary, message.clone());
                    for m in &mirrors {
                        self.vm
                            .data
                            .history_section_errors
                            .insert(*m, message.clone());
                    }
                }
            }
            if wave_done {
                self.history.background_wave = None;
                self.dispatch_history_background_fill_wave();
            }
        }
    }

    fn validate_history_section_result(
        &self,
        view: HistoryView,
        res: &HistoryResult,
    ) -> Result<(), String> {
        let (trend, comp, cal) = match view {
            HistoryView::Trend => (Some(res), None, None),
            HistoryView::Calendar => (None, None, Some(res)),
            HistoryView::Breakdown | HistoryView::Treemap | HistoryView::Table => {
                (None, Some(res), None)
            }
        };

        self.validate_history_parts(trend, comp, cal)
    }

    fn validate_history_parts(
        &self,
        trend: Option<&HistoryResult>,
        comp: Option<&HistoryResult>,
        cal: Option<&HistoryResult>,
    ) -> Result<(), String> {
        let resolver = |utc_ms: i64| -> Option<i32> {
            self.vm
                .data
                .history_timezone
                .as_ref()
                .and_then(|tz| tz.utc_ms_to_local_day(utc_ms).ok())
        };
        let resolver_ref: Option<&dyn Fn(i64) -> Option<i32>> =
            self.vm.data.history_timezone.is_some().then_some(&resolver);
        HistoryDataset::from_protocol(
            self.vm.query.history_from_day,
            self.vm.query.history_to_day,
            self.vm.query.history_scope,
            self.vm.query.history_direction,
            trend,
            comp,
            cal,
            resolver_ref,
        )
        .map(|_| ())
    }
}
