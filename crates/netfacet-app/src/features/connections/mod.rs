//! Network connections page. The root owns navigation and the shared pipe.
mod refresh;
mod tables;
mod trace;

use crate::{
    NetFacetApp,
    state::{ConnectionsSubTab, DateSelection, current_service_today_day},
    theme::Palette,
    views::{
        connections_page::{ConnectionsHandlers, render_connections_page},
        ui_kit::SharedCalendarRange,
    },
};
use gpui_kit::{AnyElement, Context, Subscription, prelude::*};
use netfacet_protocol::Transport;
use std::{collections::VecDeque, rc::Rc};

pub(crate) use refresh::{RealtimePart, RealtimeRefresh};
pub use trace::ProxyConfigOpContext;

pub(crate) struct Connections {
    trace: trace::TraceTasks,
    pending_sync_rows: VecDeque<usize>,
    pending_clears: u32,
    _subscriptions: [Subscription; 3],
}

impl NetFacetApp {
    pub(crate) fn reset_connection_session(&mut self, cx: &mut Context<Self>) {
        self.clear_realtime_connection_selection_and_trace(cx);
        self.vm.data.realtime.reset();
        self.vm.data.connections_snapshot_epoch = None;
    }

    fn refresh_connections(&mut self, cx: &mut Context<Self>) {
        self.request_connections_current_subtab();
        self.sync_connections_tables(cx);
        cx.notify();
    }

    pub(crate) fn render_connections(&self, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let handlers = ConnectionsHandlers {
            on_subtab: Rc::new(|this: &mut Self, sub, _, cx| {
                this.vm.query.connections_subtab = sub;
                if sub != ConnectionsSubTab::Active {
                    this.clear_connection_route_trace(true);
                }
                this.request_connections_current_subtab();
                this.sync_connections_tables_with_columns(cx);
                cx.notify();
            }),
            on_toggle_pause: Rc::new(|this: &mut Self, _, cx| {
                this.vm.query.connections_paused = !this.vm.query.connections_paused;
                if !this.vm.query.connections_paused {
                    this.request_connections_current_subtab();
                }
                cx.notify();
            }),
            on_transport: Rc::new(|this: &mut Self, t: Option<Transport>, _, cx| {
                this.vm.query.connections_transport = t;
                this.refresh_connections(cx);
            }),
            on_state_filter: Rc::new(|this: &mut Self, st, _, cx| {
                this.vm.query.connections_state_filter = st;
                this.sync_connections_tables(cx);
                cx.notify();
            }),
            on_hosts_period: Rc::new(|this: &mut Self, p, window, cx| {
                this.vm.query.hosts_period = DateSelection::Preset(p);
                this.vm.view.hosts_calendar_open = false;
                if let Some(today) = current_service_today_day(&this.vm) {
                    let (lo, hi) = this.vm.query.hosts_period.resolve_days(today);
                    Self::sync_calendar_entity(&this.hosts_calendar, lo, hi, window, cx);
                }
                this.refresh_connections(cx);
            }),
            on_hosts_calendar_open_change: Rc::new(|this: &mut Self, open, window, cx| {
                this.vm.view.hosts_calendar_open = open;
                let today =
                    current_service_today_day(&this.vm).unwrap_or(this.vm.query.history_to_day);
                let (lo, hi) = this.vm.query.hosts_period.resolve_days(today);
                Self::sync_calendar_entity(&this.hosts_calendar, lo, hi, window, cx);
                cx.notify();
            }),
            on_hosts_apply_calendar_range: Rc::new(|this: &mut Self, lo, hi, window, cx| {
                this.vm.query.hosts_period = DateSelection::custom(lo, hi);
                this.vm.view.hosts_calendar_open = false;
                Self::sync_calendar_entity(&this.hosts_calendar, lo, hi, window, cx);
                this.refresh_connections(cx);
            }),
            on_hosts_grouping: Rc::new(|this: &mut Self, g, _, cx| {
                this.vm.query.hosts_grouping = g;
                this.refresh_connections(cx);
            }),
            on_clear_app_filter: Rc::new(|this: &mut Self, _, cx| {
                this.vm.query.connections_app_filter = None;
                this.refresh_connections(cx);
            }),
            on_toggle_column: Rc::new(|this: &mut Self, sub, key, _, cx| {
                let (layout, pinned) = match sub {
                    ConnectionsSubTab::Active => (&mut this.vm.prefs.conn_active_layout, "app"),
                    ConnectionsSubTab::Hosts => (&mut this.vm.prefs.conn_hosts_layout, "host"),
                };
                let visible = !layout.is_visible_with_pinned(key, pinned);
                layout.set_visible_with_pinned(key, visible, pinned);
                this.save_preferences();
                this.sync_connections_tables_with_columns(cx);
                cx.notify();
            }),
            on_refresh_now: Rc::new(|this: &mut Self, _, cx| {
                this.refresh_connections(cx);
            }),
            on_open_row_detail: Rc::new(|this: &mut Self, aid, process, _, cx| {
                this.open_connection_detail(aid, process, cx);
            }),
            on_table_width_changed: Rc::new(|this: &mut Self, w, cx| {
                this.conn_table_width.set(w);
                this.sync_connections_tables_with_columns(cx);
            }),
            on_trace_selected: Rc::new(|this: &mut Self, _, cx| {
                this.trigger_selected_connection_route_trace(cx);
            }),
            on_retry_trace: Rc::new(|this: &mut Self, _, cx| {
                this.trigger_selected_connection_route_trace(cx);
            }),
            on_close_trace: Rc::new(|this: &mut Self, _, cx| {
                this.clear_connection_route_trace(true);
                cx.notify();
            }),
            on_toggle_core_config: Rc::new(|this: &mut Self, _, cx| {
                this.cancel_pending_proxy_controller_config_op();
                this.vm.view.conn_route_trace.core_config_open =
                    !this.vm.view.conn_route_trace.core_config_open;
                this.vm.view.conn_route_trace.core_config_error = None;
                cx.notify();
            }),
            on_detect_core_config: Rc::new(|this: &mut Self, _, cx| this.detect_controller(cx)),
            on_pick_core_config_file: Rc::new(Self::pick_controller_config),
            on_apply_core_config: Rc::new(|this: &mut Self, _, cx| {
                this.apply_controller_config(cx)
            }),
            on_clear_core_config: Rc::new(Self::clear_controller_config),
        };
        let hosts_today =
            current_service_today_day(&self.vm).unwrap_or(self.vm.query.history_to_day);
        let (hosts_from, hosts_to) = self.vm.query.hosts_period.resolve_days(hosts_today);
        render_connections_page(
            &self.vm,
            pal,
            &self.conn_search_input,
            &self.proxy_trace_addr_input,
            &self.proxy_trace_secret_input,
            SharedCalendarRange {
                calendar: &self.hosts_calendar,
                committed_from_day: hosts_from,
                committed_to_day: hosts_to,
                open: self.vm.view.hosts_calendar_open,
                week_start: self.vm.prefs.week_start,
            },
            &self.conn_active_table,
            &self.conn_hosts_table,
            self.conn_table_width.clone(),
            cx,
            handlers,
        )
        .into_any_element()
    }
}
