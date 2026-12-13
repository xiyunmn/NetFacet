use super::{ActiveHistoryWave, HistoryWaveSlot};
use crate::{
    NetFacetApp,
    pipe_client::PipeCommand,
    state::{BackendMode, build_history_section_query},
};
use netfacet_protocol::{HistoryQuery, TimeRange};
use netfacet_view_logic::history_nav::HistoryView;

impl NetFacetApp {
    pub(crate) fn alloc_history_wire_seq(&mut self) -> u64 {
        let floor = self
            .history
            .next_wire_seq
            .max(self.vm.data.history_query_seq);
        self.history.next_wire_seq = floor.wrapping_add(1).max(1);
        self.history.next_wire_seq
    }

    pub(super) fn current_history_section_fingerprint(
        &self,
        section: HistoryView,
    ) -> Result<HistoryQuery, String> {
        let range = self
            .history_day_range_utc(self.vm.query.history_from_day, self.vm.query.history_to_day)?;
        Ok(build_history_section_query(
            &self.vm.query,
            self.vm.prefs.week_start,
            range,
            section,
        ))
    }

    pub(super) fn section_has_matching_snapshot(&self, section: HistoryView) -> bool {
        self.current_history_section_fingerprint(section)
            .ok()
            .is_some_and(|fp| {
                self.vm
                    .data
                    .history_sections
                    .matching(section, &fp)
                    .is_some()
            })
    }

    fn prune_stale_history_section_snapshots(&mut self, range: TimeRange) {
        for sec in crate::views::history_page::HISTORY_SECTION_ORDER {
            let expected =
                build_history_section_query(&self.vm.query, self.vm.prefs.week_start, range, sec);
            if self
                .vm
                .data
                .history_sections
                .matching(sec, &expected)
                .is_none()
            {
                let preview = self
                    .vm
                    .data
                    .history_sections
                    .get(sec)
                    .is_some_and(|snapshot| {
                        snapshot.result.rule_revision >= self.vm.data.rule_revision
                            && crate::views::history_page::compatible_preview(
                                sec,
                                &expected,
                                &snapshot.fingerprint,
                            )
                    });
                if !preview {
                    self.vm.data.history_sections.clear_view(sec);
                }
                self.vm.data.history_section_errors.remove(&sec);
            }
        }
    }

    pub(super) fn refresh_history_section(&mut self, section: HistoryView) {
        if self.vm.data.mode != BackendMode::LiveService || !self.vm.data.connection.is_connected()
        {
            return;
        }
        let Ok(fp) = self.current_history_section_fingerprint(section) else {
            return self.request_history_for_section(section, true);
        };

        self.history.cancel_unsubmitted_export();
        if self.history.primary_wave.is_some() {
            return self.request_history_for_section(section, true);
        }
        if let Some(previous) = self.history.background_wave.take() {
            for view in previous.all_views() {
                self.vm.data.history_section_loading.remove(&view);
            }
        }
        self.vm.data.history_section_errors.remove(&section);
        if self.section_has_matching_snapshot(section) {
            self.dispatch_history_background_fill_wave();
            return;
        }
        let seq = self.alloc_history_wire_seq();
        self.vm.data.history_section_loading.insert(section);
        self.history.background_wave = Some(ActiveHistoryWave {
            query_seq: seq,
            pending_mask: Self::PART_TREND,
            trend: Some(HistoryWaveSlot {
                primary: section,
                mirrors: Vec::new(),
                fingerprint: fp.clone(),
                staged: None,
            }),
            composition: None,
            calendar: None,
        });
        if let Some(pipe) = self.session.pipe() {
            pipe.send(PipeCommand::FetchHistoryBundle {
                query_seq: seq,
                for_overview: false,
                trend: fp,
                composition: None,
                calendar: None,
            });
        }
    }

    pub(crate) fn request_history_if_live(&mut self) {
        self.request_history_for_section(self.vm.query.history_view, true);
    }

    pub(super) fn request_history_for_section(
        &mut self,
        primary_section: HistoryView,
        clear_pending_export: bool,
    ) {
        if clear_pending_export {
            self.history.cancel_unsubmitted_export();
        }
        if self.vm.data.mode != BackendMode::LiveService || !self.vm.data.connection.is_connected()
        {
            return;
        }
        let range = match self
            .history_day_range_utc(self.vm.query.history_from_day, self.vm.query.history_to_day)
        {
            Ok(r) => r,
            Err(err) => {
                self.history.cancel_waves();
                self.vm.data.history_loading = false;
                self.vm.data.history_section_loading.clear();
                self.vm.data.history_error = Some(err);
                return;
            }
        };

        // Any new primary History bundle supersedes in-flight background fill in QueryScheduler.
        self.history.background_wave = None;
        self.vm.data.history_section_loading.clear();
        self.prune_stale_history_section_snapshots(range);

        let trend_q = build_history_section_query(
            &self.vm.query,
            self.vm.prefs.week_start,
            range,
            HistoryView::Trend,
        );
        let breakdown_q = build_history_section_query(
            &self.vm.query,
            self.vm.prefs.week_start,
            range,
            HistoryView::Breakdown,
        );
        let treemap_q = build_history_section_query(
            &self.vm.query,
            self.vm.prefs.week_start,
            range,
            HistoryView::Treemap,
        );
        let table_q = build_history_section_query(
            &self.vm.query,
            self.vm.prefs.week_start,
            range,
            HistoryView::Table,
        );

        let (comp_primary, comp_mirrors, comp_q) = match primary_section {
            HistoryView::Table => (HistoryView::Table, Vec::new(), table_q),
            HistoryView::Treemap => {
                let mirrors = if breakdown_q == treemap_q {
                    vec![HistoryView::Breakdown]
                } else {
                    Vec::new()
                };
                (HistoryView::Treemap, mirrors, treemap_q)
            }
            HistoryView::Breakdown | HistoryView::Trend | HistoryView::Calendar => {
                let mirrors = if treemap_q == breakdown_q {
                    vec![HistoryView::Treemap]
                } else {
                    Vec::new()
                };
                (HistoryView::Breakdown, mirrors, breakdown_q)
            }
        };

        let calendar_q = (primary_section == HistoryView::Calendar).then(|| {
            build_history_section_query(
                &self.vm.query,
                self.vm.prefs.week_start,
                range,
                HistoryView::Calendar,
            )
        });

        let seq = self.alloc_history_wire_seq();
        self.vm.data.history_query_seq = seq;
        let pending_mask = Self::PART_TREND
            | Self::PART_COMPOSITION
            | if calendar_q.is_some() {
                Self::PART_CALENDAR
            } else {
                0
            };
        let wave = ActiveHistoryWave {
            query_seq: seq,
            pending_mask,
            trend: Some(HistoryWaveSlot {
                primary: HistoryView::Trend,
                mirrors: Vec::new(),
                fingerprint: trend_q.clone(),
                staged: None,
            }),
            composition: Some(HistoryWaveSlot {
                primary: comp_primary,
                mirrors: comp_mirrors,
                fingerprint: comp_q.clone(),
                staged: None,
            }),
            calendar: calendar_q.as_ref().map(|q| HistoryWaveSlot {
                primary: HistoryView::Calendar,
                mirrors: Vec::new(),
                fingerprint: q.clone(),
                staged: None,
            }),
        };
        for view in wave.all_views() {
            self.vm.data.history_section_loading.insert(view);
            self.vm.data.history_section_errors.remove(&view);
        }
        self.history.primary_wave = Some(wave);
        self.vm.data.history_loading = true;
        self.vm.data.history_error = None;
        if let Some(pipe) = self.session.pipe() {
            pipe.send(PipeCommand::FetchHistoryBundle {
                query_seq: seq,
                for_overview: false,
                trend: trend_q,
                composition: Some(comp_q),
                calendar: calendar_q,
            });
        }
    }

    /// Packs any remaining visible History sections that lack a matching snapshot into a single
    /// bounded background `FetchHistoryBundle` executed serially by `QueryScheduler` (peak 1 active
    /// backend reader/snapshot slot; zero backend protocol changes).
    pub(super) fn dispatch_history_background_fill_wave(&mut self) {
        if self.vm.data.mode != BackendMode::LiveService
            || !self.vm.data.connection.is_connected()
            || self.vm.data.history_loading
            || self.history.primary_wave.is_some()
            || self.history.background_wave.is_some()
            || self.history.pending_export.is_some()
        {
            return;
        }
        if self.session.pipe().is_none() {
            return;
        }
        let Ok(range) = self
            .history_day_range_utc(self.vm.query.history_from_day, self.vm.query.history_to_day)
        else {
            return;
        };

        // Deduplicate identical missing section queries (e.g. Breakdown == Treemap) and pack up to 3.
        let mut slots: Vec<HistoryWaveSlot> = Vec::new();
        for sec in [
            HistoryView::Calendar,
            HistoryView::Breakdown,
            HistoryView::Table,
            HistoryView::Treemap,
            HistoryView::Trend,
        ] {
            if self.vm.data.history_section_errors.contains_key(&sec) {
                continue;
            }
            let fp =
                build_history_section_query(&self.vm.query, self.vm.prefs.week_start, range, sec);
            if self.vm.data.history_sections.matching(sec, &fp).is_some() {
                continue;
            }
            if let Some(existing) = slots.iter_mut().find(|s| s.fingerprint == fp) {
                existing.mirrors.push(sec);
            } else if slots.len() < 3 {
                slots.push(HistoryWaveSlot {
                    primary: sec,
                    mirrors: Vec::new(),
                    fingerprint: fp,
                    staged: None,
                });
            }
        }
        if slots.is_empty() {
            return;
        }

        let mut iter = slots.into_iter();
        let slot0 = iter.next().unwrap();
        let slot1 = iter.next();
        let slot2 = iter.next();

        let pending_mask = Self::PART_TREND
            | if slot1.is_some() {
                Self::PART_COMPOSITION
            } else {
                0
            }
            | if slot2.is_some() {
                Self::PART_CALENDAR
            } else {
                0
            };
        let bg_seq = self.alloc_history_wire_seq();
        let cmd = PipeCommand::FetchHistoryBundle {
            query_seq: bg_seq,
            for_overview: false,
            trend: slot0.fingerprint.clone(),
            composition: slot1.as_ref().map(|s| s.fingerprint.clone()),
            calendar: slot2.as_ref().map(|s| s.fingerprint.clone()),
        };
        let wave = ActiveHistoryWave {
            query_seq: bg_seq,
            pending_mask,
            trend: Some(slot0),
            composition: slot1,
            calendar: slot2,
        };
        for view in wave.all_views() {
            self.vm.data.history_section_loading.insert(view);
        }
        self.history.background_wave = Some(wave);
        if let Some(pipe) = self.session.pipe() {
            pipe.send(cmd);
        }
    }
}
