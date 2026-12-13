//! Application traffic page and its GPUI subscriptions.
mod menu;
mod query;
mod table;

use crate::{
    NetFacetApp,
    state::{
        BackendMode, DateSelection, NavTab, current_service_today_day, make_detail_source_ctx,
    },
    theme::Palette,
    views::{
        apps_page::{AppsPageHandlers, AppsTableDelegate, render_apps_page},
        ui_kit::SharedCalendarRange,
    },
};
use gpui_kit::{
    AnyElement, Context, Entity, EntityId, IntoElement, Subscription, Window,
    component::{
        calendar::CalendarState,
        input::{InputEvent, InputState},
        table::TableState,
    },
};
use netfacet_protocol::{AppGrouping, AppKind, Id};
use netfacet_view_logic::detail_state::{DetailSourceContext, DetailTarget};
use query::AppsFetchPhase;
use std::{cell::Cell, collections::VecDeque, rc::Rc};

pub(crate) struct Apps {
    phase: AppsFetchPhase,
    app_scope_seq: Option<u64>,
    proxy_scope_seq: Option<u64>,
    last_cursor_row: Option<usize>,
    pending_sync_rows: VecDeque<usize>,
    pending_clears: u32,
    awaiting_root_menu: Rc<Cell<bool>>,
    context_menu_id: Option<EntityId>,
    context_menu_subs: Vec<Subscription>,
    _subscriptions: [Subscription; 4],
}

impl Apps {
    pub(crate) fn bind(
        apps_search_input: &Entity<InputState>,
        apps_calendar: &Entity<CalendarState>,
        apps_table: &Entity<TableState<AppsTableDelegate>>,
        awaiting_root_menu: Rc<Cell<bool>>,
        window: &mut Window,
        cx: &mut Context<NetFacetApp>,
    ) -> Self {
        let menu = Self::observe_root_menu(awaiting_root_menu.clone(), cx);
        let search = cx.subscribe(apps_search_input, |this, input, ev, cx| {
            if matches!(ev, InputEvent::Change) {
                this.vm.query.apps_search = input.read(cx).value().to_string();
                this.refresh_apps_filters(cx);
            }
        });
        let calendar = cx.observe(apps_calendar, |_, _, cx| cx.notify());
        let table = Self::subscribe_table(apps_table, window, cx);

        Self {
            phase: AppsFetchPhase::Idle,
            app_scope_seq: None,
            proxy_scope_seq: None,
            last_cursor_row: None,
            pending_sync_rows: VecDeque::new(),
            pending_clears: 0,
            awaiting_root_menu,
            context_menu_id: None,
            context_menu_subs: Vec::new(),
            _subscriptions: [menu, search, calendar, table],
        }
    }
}

impl NetFacetApp {
    fn apps_detail_context(&self) -> DetailSourceContext {
        make_detail_source_ctx(
            self.vm.query.apps_period,
            self.vm.data.history_timezone.as_ref(),
            self.vm.data.now_ms,
            self.vm.data.mode == BackendMode::LiveService,
            "全部可用网络",
        )
    }

    fn open_apps_detail(&mut self, app_id: Id, target: DetailTarget) {
        let ctx = self.apps_detail_context();
        self.vm.view.detail.open_explicit(target, ctx);
        self.request_detail_hosts(app_id);
    }

    fn open_apps_connections(&mut self, app_id: Id, cx: &mut Context<Self>) {
        self.push_quick_return("应用");
        self.vm.query.connections_app_filter = Some(app_id);
        self.switch_tab_internal(NavTab::Connections, true, cx);
    }

    fn refresh_apps_filters(&mut self, cx: &mut Context<Self>) {
        self.request_apps_if_live();
        self.sync_apps_table(cx);
        cx.notify();
    }

    fn refresh_apps_dataset(&mut self, cx: &mut Context<Self>) {
        if self.vm.data.mode == BackendMode::LiveService {
            self.request_apps_if_live();
        } else {
            self.vm.data.refresh_all(&self.vm.query);
        }
        self.sync_apps_table(cx);
    }

    pub(crate) fn render_apps(&self, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let handlers = AppsPageHandlers {
            on_segment: Rc::new(|this: &mut Self, seg, _, cx| {
                this.vm.query.apps_segment = seg;
                this.vm.view.apps_frozen_order.clear();
                this.refresh_apps_filters(cx);
            }),
            on_period: Rc::new(|this: &mut Self, p, window, cx| {
                this.vm.query.apps_period = DateSelection::Preset(p);
                this.vm.view.apps_calendar_open = false;
                this.vm.view.apps_frozen_order.clear();
                if let Some(today) = current_service_today_day(&this.vm) {
                    let (lo, hi) = this.vm.query.apps_period.resolve_days(today);
                    Self::sync_calendar_entity(&this.apps_calendar, lo, hi, window, cx);
                }
                this.refresh_apps_dataset(cx);
                this.sync_open_detail_hosts();
                cx.notify();
            }),
            on_calendar_open_change: Rc::new(|this: &mut Self, open, window, cx| {
                this.vm.view.apps_calendar_open = open;
                let today =
                    current_service_today_day(&this.vm).unwrap_or(this.vm.query.history_to_day);
                let (lo, hi) = this.vm.query.apps_period.resolve_days(today);
                Self::sync_calendar_entity(&this.apps_calendar, lo, hi, window, cx);
                cx.notify();
            }),
            on_apply_calendar_range: Rc::new(|this: &mut Self, lo, hi, window, cx| {
                this.vm.query.apps_period = DateSelection::custom(lo, hi);
                this.vm.view.apps_calendar_open = false;
                this.vm.view.apps_frozen_order.clear();
                Self::sync_calendar_entity(&this.apps_calendar, lo, hi, window, cx);
                this.refresh_apps_dataset(cx);
                this.sync_open_detail_hosts();
                cx.notify();
            }),
            on_toggle_column: Rc::new(|this: &mut Self, key: &'static str, _, cx| {
                this.toggle_apps_column(key, cx);
            }),
            on_toggle_grouping: Rc::new(|this: &mut Self, _, cx| {
                this.vm.query.apps_grouping = match this.vm.query.apps_grouping {
                    AppGrouping::App => AppGrouping::Process,
                    AppGrouping::Process => AppGrouping::App,
                };
                this.vm.view.apps_selection.clear();
                this.vm.view.apps_frozen_order.clear();
                this.refresh_apps_dataset(cx);
                cx.notify();
            }),
            on_table_hover: Rc::new(|this: &mut Self, hovered, _, cx| {
                this.vm.view.apps_table_hovered = hovered;
                if hovered {
                    this.capture_frozen_order_if_needed(cx);
                } else if !this.vm.view.is_apps_reorder_deferred() {
                    this.vm.view.apps_frozen_order.clear();
                    this.sync_apps_table(cx);
                }
                cx.notify();
            }),
            on_toggle_rule_filter: Rc::new(|this: &mut Self, tag: &'static str, _, cx| {
                if !this.vm.query.apps_rule_filters.remove(tag) {
                    this.vm.query.apps_rule_filters.insert(tag);
                }
                this.refresh_apps_filters(cx);
            }),
            on_toggle_kind_filter: Rc::new(|this: &mut Self, kind: AppKind, _, cx| {
                if let Some(pos) = this
                    .vm
                    .query
                    .apps_kind_filters
                    .iter()
                    .position(|k| *k == kind)
                {
                    this.vm.query.apps_kind_filters.remove(pos);
                } else {
                    this.vm.query.apps_kind_filters.push(kind);
                }
                this.refresh_apps_filters(cx);
            }),
            on_clear_kind_filters: Rc::new(|this: &mut Self, _, cx| {
                if !this.vm.query.apps_kind_filters.is_empty() {
                    this.vm.query.apps_kind_filters.clear();
                    this.refresh_apps_filters(cx);
                }
            }),
            on_toggle_running_only: Rc::new(|this: &mut Self, _, cx| {
                this.vm.query.apps_running_only = !this.vm.query.apps_running_only;
                this.refresh_apps_filters(cx);
            }),
            on_toggle_has_conns_only: Rc::new(|this: &mut Self, _, cx| {
                this.vm.query.apps_has_conns_only = !this.vm.query.apps_has_conns_only;
                this.refresh_apps_filters(cx);
            }),
            on_clear_filters: Rc::new(|this: &mut Self, _, cx| {
                this.vm.query.apps_rule_filters.clear();
                this.vm.query.apps_kind_filters.clear();
                this.vm.query.apps_running_only = false;
                this.vm.query.apps_has_conns_only = false;
                this.refresh_apps_filters(cx);
            }),
            on_open_selected_detail: Rc::new(|this: &mut Self, app_id, _, cx| {
                this.open_apps_detail(app_id, DetailTarget::App { app_id });
                cx.notify();
            }),
            on_open_selected_connections: Rc::new(|this: &mut Self, app_id, _, cx| {
                this.open_apps_connections(app_id, cx);
            }),
            on_table_width_changed: Rc::new(|this: &mut Self, _width, cx| {
                if this.vm.view.apps_columns_user_resized || this.vm.view.apps_context_menu_open {
                    return;
                }
                // Preserve any synchronous sort click recorded on the delegate before
                // `on_sort_changed`'s deferred callback updates `vm.query`.
                let (del_sort_field, del_sort_desc) = {
                    let d = this.apps_table.read(cx).delegate();
                    (d.sort_field, d.sort_desc)
                };
                if del_sort_field != this.vm.query.apps_sort_field
                    || del_sort_desc != this.vm.query.apps_sort_desc
                {
                    this.vm.query.apps_sort_field = del_sort_field;
                    this.vm.query.apps_sort_desc = del_sort_desc;
                }
                this.sync_apps_table_with_columns(cx);
            }),
            on_copied: Rc::new(|this: &mut Self, msg, cx| {
                this.vm.view.status_toast = Some(msg);
                cx.notify();
            }),
        };
        let apps_today =
            current_service_today_day(&self.vm).unwrap_or(self.vm.query.history_to_day);
        let (apps_from, apps_to) = self.vm.query.apps_period.resolve_days(apps_today);
        render_apps_page(
            &self.vm,
            pal,
            &self.apps_search_input,
            SharedCalendarRange {
                calendar: &self.apps_calendar,
                committed_from_day: apps_from,
                committed_to_day: apps_to,
                open: self.vm.view.apps_calendar_open,
                week_start: self.vm.prefs.week_start,
            },
            &self.apps_table,
            self.apps_table_width.clone(),
            cx,
            handlers,
        )
        .into_any_element()
    }
}
