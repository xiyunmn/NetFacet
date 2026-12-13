//! Shared trend interactions and transfer of the selected range to History.
use crate::{
    NetFacetApp,
    state::{BackendMode, NavTab, build_overview_trend_query, current_service_today_day},
    views::overview_trend_chart::{
        OverviewTrendBucket, OverviewTrendModel, build_overview_trend_model,
    },
};
use gpui_kit::{Context, Window};
use netfacet_protocol::{Direction, HistoryQuery, TimeRange};
use netfacet_view_logic::history_nav::{
    Granularity, HistoryDataset, HistoryDatasetQuery, HistoryView,
};

impl NetFacetApp {
    pub(super) fn hover_overview_trend(&mut self, hovered: Option<usize>, cx: &mut Context<Self>) {
        if self.vm.view.overview_trend_view.hovered_idx != hovered {
            self.vm.view.overview_trend_view.hovered_idx = hovered;
            cx.notify();
        }
    }

    pub(super) fn select_overview_trend(
        &mut self,
        selected: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        if self.vm.view.overview_trend_view.selected_idx != selected {
            self.vm.view.overview_trend_view.selected_idx = selected;
            cx.notify();
        }
    }

    pub(super) fn build_overview_trend_model_for_app(&self) -> OverviewTrendModel {
        let is_live = self.vm.data.mode == BackendMode::LiveService;
        let is_connected = self.vm.data.connection.is_connected();
        let today_opt = current_service_today_day(&self.vm);
        let presets_today = today_opt.unwrap_or(20261210);
        let range_label = self.vm.query.overview_period.label(today_opt);
        let demo_dataset = (!is_live).then(|| {
            let (from_day, to_day) = self.vm.query.overview_period.resolve_days(presets_today);
            let q = HistoryDatasetQuery {
                from_day,
                to_day,
                exact_hours: None,
                daily_window: None,
                scope: self.vm.query.overview_scope,
                direction: Direction::Total,
                networks: self.vm.query.overview_network_selection(),
                granularity: Granularity::Auto,
                week_start: self.vm.prefs.week_start,
                drill_app_id: None,
            };
            HistoryDataset::build(&q, &self.vm.data.apps, &self.vm.data.networks)
        });
        build_overview_trend_model(
            demo_dataset.as_ref(),
            self.vm.data.matching_overview_trend(&self.vm.query),
            is_connected,
            self.vm.data.overview_error.as_deref(),
            &range_label,
            self.vm.data.now_ms,
        )
    }

    /// Constructs the exact source `HistoryQuery` representing the Overview Period Trend chart,
    /// shared identically between data fetching and drill-down / jump into History.
    fn current_overview_trend_source_query(&self) -> HistoryQuery {
        let range = self
            .vm
            .data
            .resolve_overview_range(self.vm.query.overview_period)
            .unwrap_or_else(|_| {
                self.vm
                    .query
                    .overview_period
                    .demo_range_ms(self.vm.data.now_ms)
            });
        build_overview_trend_query(&self.vm.query, self.vm.prefs.week_start, range)
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_overview_trend_source_to_history(
        &mut self,
        src: &HistoryQuery,
        from_day: i32,
        to_day: i32,
        granularity: Granularity,
        exact_hours: Option<(u8, u8)>,
        exact_interval: Option<TimeRange>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.vm.query.history_scope = src.traffic.scope;
        self.vm
            .query
            .history_nets_by_scope
            .insert(src.traffic.scope, src.traffic.networks.clone());
        self.vm.query.history_direction = src.traffic.direction;
        self.vm.query.history_source = src.source;
        self.vm.query.history_drill_app_id = src.traffic.app_ids.first().copied();
        self.vm.query.history_daily_hours = src.daily_hours.map(|d| (d.from_hour, d.to_hour));
        self.vm.query.history_exact_hours = exact_hours;
        self.vm.query.history_exact_interval = exact_interval;
        self.vm.query.history_range_user_edited = true;
        self.vm.query.history_from_day = from_day;
        self.vm.query.history_to_day = to_day;
        self.vm.query.history_granularity = granularity;
        self.vm.query.history_view = HistoryView::Trend;
        self.vm.view.history_drill_stack.clear();
        self.vm.view.history_exact_hours_error = None;
        self.vm.view.history_daily_hours_error = None;

        let (ef_s, et_s) = match exact_hours {
            Some((ef, et)) => (format!("{ef:02}"), format!("{et:02}")),
            None => (String::new(), String::new()),
        };
        self.hist_exact_from_input
            .update(cx, |inp, cx| inp.set_value(ef_s, window, cx));
        self.hist_exact_to_input
            .update(cx, |inp, cx| inp.set_value(et_s, window, cx));
        let (df_s, dt_s) = match self.vm.query.history_daily_hours {
            Some((df, dt)) => (format!("{df:02}"), format!("{dt:02}")),
            None => (String::new(), String::new()),
        };
        self.hist_daily_from_input
            .update(cx, |inp, cx| inp.set_value(df_s, window, cx));
        self.hist_daily_to_input
            .update(cx, |inp, cx| inp.set_value(dt_s, window, cx));
        Self::sync_calendar_entity(&self.history_calendar, from_day, to_day, window, cx);
    }

    pub(super) fn jump_overview_trend_to_history(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.push_quick_return("概览");
        self.vm.view.focus_chart = None;
        let src = self.current_overview_trend_source_query();
        let today = current_service_today_day(&self.vm).unwrap_or(self.vm.query.history_to_day);
        let (lo, hi) = self.vm.query.overview_period.resolve_days(today);
        self.apply_overview_trend_source_to_history(
            &src,
            lo,
            hi,
            Granularity::Auto,
            None,
            None,
            window,
            cx,
        );
        self.switch_tab_internal(NavTab::History, true, cx);
    }

    pub(super) fn drill_overview_trend_bucket(
        &mut self,
        bucket: OverviewTrendBucket,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.push_quick_return("概览");
        self.vm.view.focus_chart = None;
        let src = self.current_overview_trend_source_query();

        let today = current_service_today_day(&self.vm).unwrap_or(self.vm.query.history_to_day);
        let (ov_lo, ov_hi) = self.vm.query.overview_period.resolve_days(today);
        let (mut lo, mut hi) = (ov_lo, ov_hi);
        let mut gran = if ov_lo == ov_hi {
            Granularity::Hour
        } else {
            Granularity::Day
        };
        let mut exact_hours = None;
        let mut exact_interval = None;

        if let (Some(tr), Some(tz)) = (bucket.interval, self.vm.data.history_timezone.as_ref()) {
            if let (Ok(d0), Ok(d1)) = (
                tz.utc_ms_to_local_day(tr.start_ms),
                tz.utc_ms_to_local_day((tr.end_ms - 1).max(tr.start_ms)),
            ) {
                lo = d0;
                hi = d1;
                let span_ms = tr.end_ms.saturating_sub(tr.start_ms);
                let full_day_span = tz.date_range_to_utc(d0, d1, None, None).ok();
                if span_ms <= 3_600_000 {
                    gran = Granularity::Hour;
                    exact_interval = Some(tr);
                } else if full_day_span != Some(tr) {
                    gran = if d0 == d1 {
                        Granularity::Hour
                    } else {
                        Granularity::Day
                    };
                    exact_interval = Some(tr);
                } else if d0 == d1 {
                    gran = Granularity::Hour;
                } else {
                    gran = Granularity::Day;
                }
            }
        } else {
            let trimmed = bucket.label.trim();
            // Parse "YYYY-MM-DD" or "HH:00"
            if trimmed.len() == 10
                && trimmed.as_bytes().get(4) == Some(&b'-')
                && trimmed.as_bytes().get(7) == Some(&b'-')
            {
                if let (Ok(y), Ok(m), Ok(d)) = (
                    trimmed[0..4].parse::<i32>(),
                    trimmed[5..7].parse::<i32>(),
                    trimmed[8..10].parse::<i32>(),
                ) {
                    let day = y * 10000 + m * 100 + d;
                    lo = day;
                    hi = day;
                    gran = Granularity::Hour;
                }
            } else if ov_lo == ov_hi {
                let hour_str = trimmed
                    .rsplit_once(' ')
                    .map(|(_, rhs)| rhs)
                    .unwrap_or(trimmed);
                if let Some(h_part) = hour_str.strip_suffix(":00") {
                    if let Ok(h) = h_part.parse::<u8>() {
                        if h < 24 {
                            exact_hours = Some((h, (h + 1).min(24)));
                            gran = Granularity::Hour;
                        }
                    }
                }
            }
        }

        self.apply_overview_trend_source_to_history(
            &src,
            lo,
            hi,
            gran,
            exact_hours,
            exact_interval,
            window,
            cx,
        );
        self.switch_tab_internal(NavTab::History, true, cx);
    }
}
