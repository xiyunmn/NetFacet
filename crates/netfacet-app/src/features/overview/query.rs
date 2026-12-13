//! Periodic refresh, today's status and overview history requests.
use crate::{
    NetFacetApp,
    pipe_client::PipeCommand,
    state::{
        BackendMode, DateSelection, NavTab, OverviewQueryKey, PeriodPreset,
        build_overview_trend_query,
    },
};
use netfacet_protocol::{
    DataSource, Grain, GroupBy, HistoryQuery, HistoryView as ProtoHistoryView, Id,
    NetworkSelection, PageRequest, Scope, Sort, SortField,
};
use netfacet_view_logic::overview_pie::scope_supports_app_breakdown;

impl NetFacetApp {
    /// 4 × 2s periodic ticks = 8s bounded Overview refresh when range includes current today.
    const OVERVIEW_PERIODIC_REFRESH_TICKS: u8 = 4;

    /// Returns `true` if a midnight rollover dispatched a fresh Overview history bundle.
    pub(crate) fn maybe_refresh_overview_on_resolved_range_change(&mut self) -> bool {
        if self.vm.data.mode != BackendMode::LiveService
            || self.is_window_hidden()
            || !self.vm.data.connection.is_connected()
        {
            return false;
        }
        let mut overview_dispatched = false;
        if matches!(self.vm.query.overview_period, DateSelection::Preset(_)) {
            if let Some(current_key) = self.vm.data.current_overview_query_key(&self.vm.query) {
                if self.vm.data.overview_pending_key.as_ref() != Some(&current_key) {
                    self.needs_service_today_widget_sync = true;
                    if self.vm.view.active_tab == NavTab::Overview {
                        self.request_overview_history_if_live();
                        overview_dispatched = true;
                    }
                }
            }
        }
        // Midnight rollover on preset Apps range triggers a clean bound refresh when idle.
        if matches!(self.vm.query.apps_period, DateSelection::Preset(_))
            && self.apps.fetch_is_idle()
            && !self.vm.data.apps_matches_current_query(&self.vm.query)
        {
            self.needs_service_today_widget_sync = true;
            if self.vm.view.active_tab == NavTab::Apps {
                self.request_apps_if_live();
            }
        }
        overview_dispatched
    }

    /// Periodically refreshes Overview trend & composition every ~8s (4 × 2s timer ticks) ONLY when
    /// the selected Overview range overlaps the service's current civil day AND no Overview history
    /// bundle is already in flight. Purely historical dates (e.g., Yesterday or past custom ranges)
    /// NEVER refresh periodically; never fires per-frame or on `LiveFrame`.
    pub(crate) fn tick_overview_periodic_refresh(&mut self) {
        if self.vm.data.mode != BackendMode::LiveService
            || self.is_window_hidden()
            || !self.vm.data.connection.is_connected()
            || self.vm.view.active_tab != NavTab::Overview
        {
            self.overview.periodic_ticks = 0;
            return;
        }
        if !self
            .vm
            .data
            .overview_range_includes_today(self.vm.query.overview_period)
        {
            self.overview.periodic_ticks = 0;
            return;
        }
        if self.vm.data.overview_pending_parts != 0 {
            return;
        }
        self.overview.periodic_ticks = self.overview.periodic_ticks.saturating_add(1);
        if self.overview.periodic_ticks >= Self::OVERVIEW_PERIODIC_REFRESH_TICKS {
            self.overview.periodic_ticks = 0;
            self.request_overview_history_if_live();
        }
    }

    pub(crate) fn tick_today_status(&mut self) {
        if self.vm.data.overview_pending_parts != 0 || self.overview.today_request.is_some() {
            return;
        }
        let Ok(range) = self
            .vm
            .data
            .resolve_overview_range(DateSelection::Preset(PeriodPreset::Today))
        else {
            return;
        };
        let scope = Scope::App;
        let fresh = self
            .overview
            .today_status
            .is_some_and(|(r, s, _)| r == range && s == scope);
        self.overview.today_ticks = self.overview.today_ticks.saturating_add(1);
        if fresh && self.overview.today_ticks < 4 {
            return;
        }
        if self.vm.view.active_tab == NavTab::Overview
            && self.vm.query.overview_scope == Scope::App
            && self
                .vm
                .data
                .current_overview_query_key(&self.vm.query)
                .is_some_and(|k| k.resolved_range == range)
            && matches!(
                self.vm.query.overview_network_selection(),
                NetworkSelection::AllEligible {}
            )
            && self
                .vm
                .data
                .matching_overview_trend(&self.vm.query)
                .is_some()
        {
            return;
        }
        let Some(pipe) = self.session.pipe() else {
            return;
        };
        let mut trend = build_overview_trend_query(&self.vm.query, self.vm.prefs.week_start, range);
        trend.traffic.scope = Scope::App;
        trend.group_by = GroupBy::App;
        trend.traffic.networks = NetworkSelection::AllEligible {};
        trend.grain = Grain::Day;
        let seq = self.vm.data.overview_query_seq.wrapping_add(1).max(1);
        self.vm.data.overview_query_seq = seq;
        self.overview.today_request = Some((seq, range, scope));
        self.overview.today_ticks = 0;
        pipe.send(PipeCommand::FetchHistoryBundle {
            query_seq: seq,
            for_overview: true,
            trend,
            composition: None,
            calendar: None,
        });
    }

    pub(crate) fn request_overview_history_if_live(&mut self) {
        self.overview.pending_breakdown_scope = None;
        self.request_overview_parts(false);
    }

    pub(super) fn request_overview_parts(&mut self, local_only: bool) {
        self.overview.today_request = None;
        if self.vm.data.mode != BackendMode::LiveService || !self.vm.data.connection.is_connected()
        {
            return;
        }
        let range = match self
            .vm
            .data
            .resolve_overview_range(self.vm.query.overview_period)
        {
            Ok(r) => r,
            Err(err) => {
                self.vm.data.overview_pending_parts = 0;
                self.overview.periodic_ticks = 0;
                self.vm.data.overview_error = Some(err);
                return;
            }
        };
        let trend = build_overview_trend_query(&self.vm.query, self.vm.prefs.week_start, range);
        let scope = self
            .overview
            .pending_breakdown_scope
            .unwrap_or_else(|| self.vm.query.overview_breakdown_scope());
        let mut traffic = trend.traffic.clone();
        traffic.scope = scope;
        // Request complete unpaginated Composition for both App-attributed scopes (App/Proxy/Lan ->
        // powers synchronized Ranking + Pie Chart) and Interface scopes (Physical/Virtual -> interface ranking).
        // Unattributed has no per-app breakdown, so never requests a fake app composition.
        let composition = if scope_supports_app_breakdown(scope) {
            Some(HistoryQuery {
                traffic,
                range,
                daily_hours: None,
                source: DataSource::Captured,
                view: ProtoHistoryView::Composition,
                grain: Grain::Auto,
                group_by: GroupBy::App,
                week_start: self.proto_week_start(),
                top_n: None,
                sort: vec![Sort {
                    field: SortField::TotalBytes,
                    descending: true,
                }],
                page: PageRequest {
                    limit: 500,
                    cursor: None,
                },
            })
        } else if matches!(scope, Scope::Physical | Scope::Virtual) {
            Some(HistoryQuery {
                traffic,
                range,
                daily_hours: None,
                source: DataSource::Captured,
                view: ProtoHistoryView::Composition,
                grain: Grain::Auto,
                group_by: GroupBy::Interface,
                week_start: self.proto_week_start(),
                top_n: None,
                sort: vec![Sort {
                    field: SortField::TotalBytes,
                    descending: true,
                }],
                page: PageRequest {
                    limit: 500,
                    cursor: None,
                },
            })
        } else {
            None
        };
        let mut pending_mask = if local_only { 0 } else { Self::PART_TREND };
        if composition.is_some() {
            pending_mask |= Self::PART_COMPOSITION;
        }
        self.vm.data.overview_error = None;
        self.vm.data.overview_pending_parts = pending_mask;
        if !local_only {
            self.overview.periodic_ticks = 0;
        }
        self.vm.data.overview_pending_key = Some(OverviewQueryKey::from_query_and_range(
            &self.vm.query,
            range,
        ));
        self.vm.data.overview_query_seq = self.vm.data.overview_query_seq.wrapping_add(1).max(1);
        let seq = self.vm.data.overview_query_seq;
        if let Some(pipe) = self.session.pipe() {
            pipe.send(PipeCommand::FetchHistoryBundle {
                query_seq: seq,
                for_overview: true,
                trend: if local_only {
                    composition.clone().expect("local app composition")
                } else {
                    trend
                },
                composition: if local_only { None } else { composition },
                calendar: None,
            });
        }
    }

    pub(super) fn toggle_overview_network(&mut self, net_id: Id) {
        let scope = self.vm.query.overview_scope;
        let current = self
            .vm
            .query
            .overview_nets_by_scope
            .get(&scope)
            .cloned()
            .unwrap_or(NetworkSelection::AllEligible {});
        let next = match current {
            NetworkSelection::AllEligible {} => NetworkSelection::Selected {
                ids: vec![net_id],
                include_unknown: false,
            },
            NetworkSelection::Selected {
                mut ids,
                include_unknown,
            } => {
                if let Some(pos) = ids.iter().position(|&id| id == net_id) {
                    ids.remove(pos);
                } else {
                    ids.push(net_id);
                }
                NetworkSelection::Selected {
                    ids,
                    include_unknown,
                }
            }
        };
        self.vm.query.overview_nets_by_scope.insert(scope, next);
        self.request_live_subscribe_if_live();
        self.request_overview_history_if_live();
    }
}
