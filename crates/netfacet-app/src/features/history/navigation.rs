use crate::{
    NetFacetApp,
    state::{BackendMode, NavTab},
};
use gpui_kit::{Context, Window, point, px};
use netfacet_protocol::{Id, NetworkSelection};
use netfacet_view_logic::history_nav::{
    HistoryQuerySnapshot, HistoryView, is_network_eligible_for_scope,
};

impl NetFacetApp {
    pub fn capture_history_snapshot(&self) -> HistoryQuerySnapshot {
        HistoryQuerySnapshot {
            from_day: self.vm.query.history_from_day,
            to_day: self.vm.query.history_to_day,
            exact_hours: self.vm.query.history_exact_hours,
            exact_interval: self.vm.query.history_exact_interval,
            daily_window: self.vm.query.history_daily_hours,
            direction: self.vm.query.history_direction,
            scope: self.vm.query.history_scope,
            source: self.vm.query.history_source,
            networks: self.vm.query.history_network_selection().clone(),
            granularity: self.vm.query.history_granularity,
            view: self.vm.query.history_view,
            trend_line: self.vm.query.history_trend_line,
            breakdown_limit: self.vm.query.history_breakdown_limit,
            breakdown_sort: self.vm.query.history_breakdown_sort,
            table_group_by: self.vm.query.history_table_group_by,
            table_sort_field: self.vm.query.history_table_sort_field,
            table_sort_desc: self.vm.query.history_table_sort_desc,
            drill_app_id: self.vm.query.history_drill_app_id,
            treemap_levels: self.history_tracker.borrow().treemap_levels.clone(),
        }
    }

    pub fn restore_history_snapshot(
        &mut self,
        prev: HistoryQuerySnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.vm.query.history_from_day = prev.from_day;
        self.vm.query.history_to_day = prev.to_day;
        self.vm.query.history_exact_hours = prev.exact_hours;
        self.vm.query.history_exact_interval = prev.exact_interval;
        self.vm.query.history_daily_hours = prev.daily_window;
        self.vm.query.history_direction = prev.direction;
        self.vm.query.history_scope = prev.scope;
        self.vm.query.history_source = prev.source;
        self.vm
            .query
            .history_nets_by_scope
            .insert(prev.scope, prev.networks);
        self.vm.query.history_granularity = prev.granularity;
        self.vm.query.history_view = prev.view;
        self.vm.query.history_trend_line = prev.trend_line;
        self.vm.query.history_breakdown_limit = prev.breakdown_limit;
        self.vm.query.history_breakdown_sort = prev.breakdown_sort;
        self.vm.query.history_table_group_by = prev.table_group_by;
        self.vm.query.history_table_sort_field = prev.table_sort_field;
        self.vm.query.history_table_sort_desc = prev.table_sort_desc;
        self.vm.query.history_drill_app_id = prev.drill_app_id;
        self.vm.view.history_exact_hours_error = None;
        self.vm.view.history_daily_hours_error = None;

        Self::sync_calendar_entity(
            &self.history_calendar,
            prev.from_day,
            prev.to_day,
            window,
            cx,
        );
        self.scroll_history_to_section(prev.view, cx);
        {
            let mut tracker = self.history_tracker.borrow_mut();
            tracker.restore_levels = Some(prev.treemap_levels);
            tracker.restoring_section = (prev.view != HistoryView::Trend
                && self.vm.data.mode == BackendMode::LiveService)
                .then_some(prev.view);
        }
        let (ef_s, et_s) = match prev.exact_hours {
            Some((ef, et)) => (format!("{ef:02}"), format!("{et:02}")),
            None => (String::new(), String::new()),
        };
        self.hist_exact_from_input
            .update(cx, |inp, cx| inp.set_value(ef_s, window, cx));
        self.hist_exact_to_input
            .update(cx, |inp, cx| inp.set_value(et_s, window, cx));
        let (df_s, dt_s) = match prev.daily_window {
            Some((df, dt)) => (format!("{df:02}"), format!("{dt:02}")),
            None => (String::new(), String::new()),
        };
        self.hist_daily_from_input
            .update(cx, |inp, cx| inp.set_value(df_s, window, cx));
        self.hist_daily_to_input
            .update(cx, |inp, cx| inp.set_value(dt_s, window, cx));
    }

    pub fn toggle_history_network(&mut self, net_id: Id) {
        let scope = self.vm.query.history_scope;
        let eligible_ids: Vec<Id> = self
            .vm
            .data
            .networks
            .iter()
            .filter(|n| is_network_eligible_for_scope(scope, n))
            .map(|n| n.id)
            .collect();
        if !eligible_ids.contains(&net_id) {
            return;
        }
        let next = match self.vm.query.history_network_selection().clone() {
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
        self.vm.query.history_nets_by_scope.insert(scope, next);
        self.request_history_if_live();
    }

    pub fn clear_history_networks(&mut self) {
        let scope = self.vm.query.history_scope;
        self.vm.query.history_nets_by_scope.insert(
            scope,
            NetworkSelection::Selected {
                ids: Vec::new(),
                include_unknown: false,
            },
        );
        self.request_history_if_live();
    }

    pub fn select_all_history_networks(&mut self) {
        let scope = self.vm.query.history_scope;
        self.vm
            .query
            .history_nets_by_scope
            .insert(scope, NetworkSelection::AllEligible {});
        self.request_history_if_live();
    }

    pub fn scroll_history_to_section(&mut self, view: HistoryView, cx: &mut Context<Self>) {
        self.history_tracker.borrow_mut().restoring_section = None;
        self.vm.query.history_view = view;
        let target_y = self
            .history_tracker
            .borrow()
            .section_offsets
            .get(&view)
            .copied();
        if let Some(target_y) = target_y {
            let max_y = f32::from(self.history_scroll.max_offset().y);
            let clamped = target_y.clamp(0.0, max_y.max(0.0));
            self.history_scroll.set_offset(point(px(0.), px(-clamped)));
            let mut tr = self.history_tracker.borrow_mut();
            tr.last_synced_offset_y = Some(-clamped);
            tr.last_synced_max_y = Some(max_y);
            tr.suppress_spy_once = true;
        }
        cx.notify();
    }

    pub(super) fn sync_history_scroll_anchor(&mut self, cx: &mut Context<Self>) {
        let offset_y = f32::from(self.history_scroll.offset().y);
        let max_y = f32::from(self.history_scroll.max_offset().y);
        // Genuine user wheel/trackpad scroll must never be swallowed by a pending anchor-jump suppression flag.
        let active = {
            let mut tr = self.history_tracker.borrow_mut();
            tr.restoring_section = None;
            tr.suppress_spy_once = false;
            tr.sync_if_changed(offset_y, max_y)
        };
        if let Some(active) = active {
            if self.vm.query.history_view != active {
                self.vm.query.history_view = active;
                if self.vm.data.mode == BackendMode::LiveService
                    && !self.section_has_matching_snapshot(active)
                {
                    self.dispatch_history_background_fill_wave();
                }
                cx.notify();
            }
        }
    }

    pub(crate) fn sync_history_scroll_for_render(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let offset_y = f32::from(self.history_scroll.offset().y);
        let max_y = f32::from(self.history_scroll.max_offset().y);
        let restoring = self.history_tracker.borrow().restoring_section;
        if let Some(section) = restoring {
            // Re-read the section position after the original range has been laid out.
            if !self.vm.data.history_loading && self.vm.data.history_section_loading.is_empty() {
                let weak = cx.entity().downgrade();
                window.on_next_frame(move |_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        if this.history_tracker.borrow().restoring_section == Some(section)
                            && this.vm.view.active_tab == NavTab::History
                        {
                            this.scroll_history_to_section(section, cx);
                        }
                    });
                });
            }
        } else if let Some(active) = self
            .history_tracker
            .borrow_mut()
            .sync_if_changed(offset_y, max_y)
        {
            self.vm.query.history_view = active;
        }
    }
}
