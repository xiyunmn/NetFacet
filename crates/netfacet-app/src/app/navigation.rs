//! Tab changes, quick return and calendar synchronization.
use crate::pipe_client::PipeCommand;
use crate::state::{
    BackendMode, DateSelection, NavTab, QuickReturnContext, current_service_today_day,
};
use crate::{NetFacetApp, yyyymmdd_to_civil};
use gpui_kit::component::calendar::{CalendarState, Date as KitDate};
use gpui_kit::{Context, Entity, Window, point, px};

impl NetFacetApp {
    fn current_tab_scroll_y(&self) -> f32 {
        match self.vm.view.active_tab {
            NavTab::Overview => f32::from(self.overview_scroll.offset().y),
            NavTab::History => f32::from(self.history_scroll.offset().y),
            NavTab::Settings => f32::from(self.settings_scroll.offset().y),
            _ => 0.0,
        }
    }

    fn set_tab_scroll_y(&self, tab: NavTab, y: f32) {
        match tab {
            NavTab::Overview => self.overview_scroll.set_offset(point(px(0.), px(y))),
            NavTab::History => self.history_scroll.set_offset(point(px(0.), px(y))),
            NavTab::Settings => self.settings_scroll.set_offset(point(px(0.), px(y))),
            _ => {}
        }
    }

    pub fn push_quick_return(&mut self, source_label: impl Into<String>) {
        self.vm.view.quick_return = Some(QuickReturnContext {
            source_tab: self.vm.view.active_tab,
            source_label: source_label.into(),
            query_snapshot: self.vm.query.clone(),
            detail_snapshot: self.vm.view.detail.clone(),
            live_chart_snapshot: self.vm.view.live_chart.clone(),
            overview_pie_selected: self.vm.view.overview_pie_selected,
            overview_trend_selected: self.vm.view.overview_trend_view.selected_idx,
            history_drill_stack: self.vm.view.history_drill_stack.clone(),
            settings_section: self.vm.view.settings_active_section,
            scroll_y: self.current_tab_scroll_y(),
        });
    }

    pub fn return_from_quick_jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ret) = self.vm.view.quick_return.take() else {
            return;
        };
        self.vm.query = ret.query_snapshot;
        self.vm.view.detail = ret.detail_snapshot;
        self.vm.view.live_chart = ret.live_chart_snapshot;
        self.vm
            .view
            .live_chart
            .on_background_tick_at(self.vm.data.latest_live_ts_ms());
        self.vm.view.overview_pie_selected = ret.overview_pie_selected;
        self.vm.view.overview_trend_view.selected_idx = ret.overview_trend_selected;
        self.vm.view.overview_trend_view.hovered_idx = None;
        self.vm.view.history_drill_stack = ret.history_drill_stack;
        self.vm.view.settings_active_section = ret.settings_section;
        self.vm.view.focus_chart = None;
        self.vm.view.proxy_catalog_modal_open = false;

        self.apps_search_input.update(cx, |inp, cx| {
            inp.set_value(self.vm.query.apps_search.clone(), window, cx)
        });
        self.conn_search_input.update(cx, |inp, cx| {
            inp.set_value(self.vm.query.connections_search.clone(), window, cx)
        });
        let (ef_s, et_s) = match self.vm.query.history_exact_hours {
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

        let today = current_service_today_day(&self.vm).unwrap_or(self.vm.query.history_to_day);
        let (ov_lo, ov_hi) = self.vm.query.overview_period.resolve_days(today);
        Self::sync_calendar_entity(&self.overview_calendar, ov_lo, ov_hi, window, cx);
        let (ap_lo, ap_hi) = self.vm.query.apps_period.resolve_days(today);
        Self::sync_calendar_entity(&self.apps_calendar, ap_lo, ap_hi, window, cx);
        let (h_lo, h_hi) = self.vm.query.hosts_period.resolve_days(today);
        Self::sync_calendar_entity(&self.hosts_calendar, h_lo, h_hi, window, cx);
        Self::sync_calendar_entity(
            &self.history_calendar,
            self.vm.query.history_from_day,
            self.vm.query.history_to_day,
            window,
            cx,
        );

        // Preserve restored waveform pause anchor, brush selection, viewport, and view mode
        // instead of calling `restore_follow()`.
        self.switch_tab_with_options(ret.source_tab, true, false, cx);
        if ret.source_tab == NavTab::Overview
            && self.vm.data.mode == BackendMode::LiveService
            && self.vm.data.connection.is_connected()
        {
            let target = self.build_live_subscribe();
            let needs_resub = self
                .vm
                .data
                .live_active_subscription
                .as_ref()
                .is_none_or(|a| !a.key.matches_target(&target))
                || u32::from(target.window_seconds) > self.vm.data.live_subscribed_window_secs;
            if needs_resub {
                self.request_live_subscribe_if_live();
            }
        }
        // Re-bind Detail hosts strictly to the restored target & period (and invalidate any
        // cached or in-flight hosts from another app viewed while away).
        self.sync_open_detail_hosts();
        self.set_tab_scroll_y(ret.source_tab, ret.scroll_y);
        self.sync_all_tables(cx);
        cx.notify();
    }

    pub fn switch_tab(&mut self, tab: NavTab, cx: &mut Context<Self>) {
        self.switch_tab_internal(tab, false, cx);
    }

    pub(crate) fn switch_tab_internal(
        &mut self,
        tab: NavTab,
        preserve_quick_return: bool,
        cx: &mut Context<Self>,
    ) {
        self.switch_tab_with_options(tab, preserve_quick_return, true, cx);
    }

    pub(crate) fn switch_tab_with_options(
        &mut self,
        tab: NavTab,
        preserve_quick_return: bool,
        reset_overview_live: bool,
        cx: &mut Context<Self>,
    ) {
        self.vm.view.active_tab = tab;
        self.history_tracker.borrow_mut().restoring_section = None;
        self.vm.view.settings_search_open = false;
        self.vm.view.focus_chart = None;
        self.vm.view.proxy_catalog_modal_open = false;
        if !preserve_quick_return {
            self.vm.view.quick_return = None;
        }
        if tab != NavTab::Apps {
            self.clear_apps_context_menu();
        }
        if tab != NavTab::Connections {
            self.clear_connection_route_trace(true);
        }
        match tab {
            NavTab::Overview => {
                if reset_overview_live {
                    self.vm.view.live_chart.restore_follow();
                }
                self.vm.view.live_hover_ratio = None;
                self.vm.view.live_hover_ts_ms = None;
                self.request_overview_history_if_live();
                self.request_apps_if_live();
            }
            NavTab::Apps => {
                self.request_apps_if_live();
            }
            NavTab::History => {
                self.request_history_if_live();
            }
            NavTab::Connections => {
                self.request_connections_current_subtab();
                self.sync_connections_tables(cx);
            }
            NavTab::Firewall => {
                self.request_firewall_if_live();
            }
            NavTab::Devices => {
                self.request_devices_if_live();
            }
            NavTab::Notifications => {
                self.request_notifications_if_live();
            }
            NavTab::Settings => {
                if let Some(pipe) = self.session.pipe() {
                    if self.vm.data.connection.is_connected() {
                        pipe.send(PipeCommand::FetchRules);
                        pipe.send(PipeCommand::FetchSettings);
                        pipe.send(PipeCommand::FetchDiagnostics);
                        pipe.send(PipeCommand::FetchSrumStatus);
                    }
                }
            }
            NavTab::About => {}
        }
        self.sync_live_waveform_panels(cx);
        cx.notify();
    }

    pub(crate) fn sync_calendar_entity(
        calendar: &Entity<CalendarState>,
        from_day: i32,
        to_day: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let f = yyyymmdd_to_civil(from_day);
        let t = yyyymmdd_to_civil(to_day);
        calendar.update(cx, |cal, cx| {
            cal.set_date(KitDate::Range(Some(f), Some(t)), window, cx);
        });
    }

    pub(crate) fn sync_preset_date_widgets_for_service_today(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(today) = current_service_today_day(&self.vm) else {
            return;
        };
        if matches!(self.vm.query.overview_period, DateSelection::Preset(_))
            && !self.vm.view.overview_calendar_open
        {
            let (lo, hi) = self.vm.query.overview_period.resolve_days(today);
            Self::sync_calendar_entity(&self.overview_calendar, lo, hi, window, cx);
        }
        if matches!(self.vm.query.apps_period, DateSelection::Preset(_))
            && !self.vm.view.apps_calendar_open
        {
            let (lo, hi) = self.vm.query.apps_period.resolve_days(today);
            Self::sync_calendar_entity(&self.apps_calendar, lo, hi, window, cx);
        }
        if matches!(self.vm.query.hosts_period, DateSelection::Preset(_))
            && !self.vm.view.hosts_calendar_open
        {
            let (lo, hi) = self.vm.query.hosts_period.resolve_days(today);
            Self::sync_calendar_entity(&self.hosts_calendar, lo, hi, window, cx);
        }
        if !self.vm.query.history_range_user_edited && !self.vm.view.history_calendar_open {
            Self::sync_calendar_entity(
                &self.history_calendar,
                self.vm.query.history_from_day,
                self.vm.query.history_to_day,
                window,
                cx,
            );
        }
    }
}
