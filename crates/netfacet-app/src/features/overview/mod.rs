//! Overview queries, dashboard interactions and focused charts.
mod focus;
mod layout;
mod page;
mod query;
mod trend;
mod waveform;

use crate::{
    NetFacetApp,
    pipe_client::HistoryPartKind,
    state::{DateSelection, PeriodPreset},
};
use netfacet_protocol::{
    ApiError, Availability, HistoryResult, NetworkSelection, Scope, TimeRange,
};

#[derive(Default)]
pub(crate) struct Overview {
    pending_breakdown_scope: Option<Scope>,
    today_status: Option<(TimeRange, Scope, u64)>,
    today_request: Option<(u64, TimeRange, Scope)>,
    today_ticks: u8,
    periodic_ticks: u8,
}

impl Overview {
    pub(crate) fn invalidate_queries(&mut self) {
        self.reset_periodic_refresh();
        self.today_status = None;
        self.today_request = None;
        self.pending_breakdown_scope = None;
    }

    pub(crate) fn reset_periodic_refresh(&mut self) {
        self.periodic_ticks = 0;
    }

    pub(crate) fn today_status(&self) -> Option<(TimeRange, Scope, u64)> {
        self.today_status
    }
}

impl NetFacetApp {
    pub(crate) fn apply_overview_history_part(
        &mut self,
        query_seq: u64,
        part: HistoryPartKind,
        result: Result<HistoryResult, ApiError>,
    ) {
        if query_seq != self.vm.data.overview_query_seq {
            return;
        }
        if let Some((seq, range, scope)) = self.overview.today_request
            && seq == query_seq
        {
            self.overview.today_request = None;
            if let Ok(h) = result
                && h.rule_revision >= self.vm.data.rule_revision
            {
                self.overview.today_status = matches!(
                    h.summary.net.availability,
                    Availability::Complete | Availability::Partial
                )
                .then_some((range, scope, h.summary.net.bytes.total()));
            }
            return;
        }
        // Require active `overview_pending_key` (never fabricate a fallback key
        // after invalidation) and verify `HistoryResult.rule_revision`.
        let Some(key) = self.vm.data.overview_pending_key.clone() else {
            self.vm.data.overview_pending_parts = 0;
            return;
        };
        let part = if self.overview.pending_breakdown_scope.is_some()
            && self.vm.data.overview_pending_parts == Self::PART_COMPOSITION
            && part == HistoryPartKind::Trend
        {
            HistoryPartKind::Composition
        } else {
            part
        };
        let bit = match part {
            HistoryPartKind::Trend => Self::PART_TREND,
            HistoryPartKind::Composition => Self::PART_COMPOSITION,
            HistoryPartKind::Calendar => Self::PART_CALENDAR,
        };
        match (part, result) {
            (HistoryPartKind::Trend, Ok(h)) => {
                self.vm.data.overview_pending_parts &= !bit;
                if h.rule_revision < self.vm.data.rule_revision {
                    return;
                }
                if self.vm.data.overview_composition_key.as_ref() == Some(&key)
                    && self
                        .vm
                        .data
                        .overview_composition
                        .as_ref()
                        .is_some_and(|c| c.rule_revision < h.rule_revision)
                {
                    self.vm.data.overview_composition = None;
                    self.vm.data.overview_composition_key = None;
                }
                if key.scope == Scope::App
                    && matches!(key.networks, NetworkSelection::AllEligible {})
                    && self
                        .vm
                        .data
                        .resolve_overview_range(DateSelection::Preset(PeriodPreset::Today))
                        .ok()
                        == Some(key.resolved_range)
                {
                    self.overview.today_status = matches!(
                        h.summary.net.availability,
                        Availability::Complete | Availability::Partial
                    )
                    .then_some((
                        key.resolved_range,
                        key.scope,
                        h.summary.net.bytes.total(),
                    ));
                    self.overview.today_ticks = 0;
                }
                self.vm.data.overview_trend = Some(h);
                self.vm.data.overview_trend_key = Some(key);
                self.vm.data.overview_error = None;
            }
            (HistoryPartKind::Composition, Ok(h)) => {
                self.vm.data.overview_pending_parts &= !bit;
                if h.rule_revision < self.vm.data.rule_revision {
                    return;
                }
                if self.vm.data.overview_trend_key.as_ref() == Some(&key)
                    && self
                        .vm
                        .data
                        .overview_trend
                        .as_ref()
                        .is_some_and(|t| t.rule_revision < h.rule_revision)
                {
                    self.vm.data.overview_trend = None;
                    self.vm.data.overview_trend_key = None;
                }
                let mut key = key;
                if let Some(target) = self.overview.pending_breakdown_scope.take() {
                    self.vm.query.breakdown_scope = Some(target);
                    self.vm.view.overview_pie_hovered = None;
                    self.vm.view.overview_pie_selected = None;
                    self.vm.view.overview_pie_hover_pos = None;
                }
                key.scope = self.vm.query.overview_breakdown_scope();
                self.vm.data.overview_composition = Some(h);
                self.vm.data.overview_composition_key = Some(key);
            }
            (_, Err(e)) => {
                // `PipeClient` aborts remaining bundle parts on error, so clear all pending bits.
                self.vm.data.overview_pending_parts = 0;
                if self.overview.pending_breakdown_scope.take().is_some() {
                    self.vm.view.status_toast = Some("排行更新失败，请重试".into());
                    return;
                }
                self.vm.data.overview_trend = None;
                self.vm.data.overview_trend_key = None;
                self.vm.data.overview_composition = None;
                self.vm.data.overview_composition_key = None;
                self.vm.data.overview_error = Some(e.message);
            }
            _ => {
                self.vm.data.overview_pending_parts &= !bit;
            }
        }
    }
}
