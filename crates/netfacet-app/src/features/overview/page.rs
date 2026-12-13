//! Dashboard filters, selection and pie panel synchronization.
use crate::{
    NetFacetApp,
    state::{
        BackendMode, DateSelection, FocusChartKind, OverviewWidgetId, current_service_today_day,
        make_detail_source_ctx,
    },
    theme::Palette,
    views::{
        other_pages::{
            OverviewHandlers, OverviewScrollHandles, build_overview_app_breakdown,
            render_overview_page,
        },
        ui_kit::SharedCalendarRange,
    },
};
use gpui_kit::{AnyElement, Context, IntoElement};
use netfacet_protocol::{NetworkSelection, Scope};
use netfacet_view_logic::{
    detail_state::DetailTarget,
    overview_pie::{OverviewSliceKey, scope_supports_app_breakdown},
};
use std::rc::Rc;

use crate::views::overview_pie_panel::{OverviewPieEvent, OverviewPiePanel};
use gpui_kit::{AppContext as _, Bounds, Entity, Pixels};
use std::cell::Cell;
impl NetFacetApp {
    pub(crate) fn build_pie_panel(
        pie_canvas_bounds: Rc<Cell<Bounds<Pixels>>>,
        init_pal: Palette,
        cx: &mut Context<Self>,
    ) -> Entity<OverviewPiePanel> {
        let weak_for_pie = cx.entity().downgrade();

        cx.new(|_| {
            OverviewPiePanel::new(
                pie_canvas_bounds,
                init_pal,
                Rc::new(move |ev: OverviewPieEvent, _window, cx| {
                    let _ = weak_for_pie.update(cx, |this, cx| match ev {
                        OverviewPieEvent::HoverChanged {
                            slice_key,
                            hover_pos,
                        } => {
                            if this.vm.view.overview_pie_hovered != slice_key
                                || this.vm.view.overview_pie_hover_pos != hover_pos
                            {
                                this.vm.view.overview_pie_hovered = slice_key;
                                this.vm.view.overview_pie_hover_pos = hover_pos;
                                cx.notify();
                            }
                        }
                        OverviewPieEvent::SliceActivated { slice_key, .. } => {
                            // Requirement 2: Pie chart supports single-click selection ONLY;
                            // double-click and single-click on pie slices NEVER open Detail panel.
                            if this.vm.view.overview_pie_selected == Some(slice_key) {
                                this.vm.view.overview_pie_selected = None;
                            } else {
                                this.vm.view.overview_pie_selected = Some(slice_key);
                            }
                            cx.notify();
                        }
                        OverviewPieEvent::ClearSelection => {
                            if this.vm.view.overview_pie_selected.take().is_some() {
                                cx.notify();
                            }
                        }
                    });
                }),
            )
        })
    }
}

impl NetFacetApp {
    pub(crate) fn render_overview(
        &mut self,
        pal: Palette,
        est_table_w: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ov_handlers = OverviewHandlers {
            on_period: Rc::new(|this: &mut Self, period, window, cx| {
                this.vm.query.overview_period = DateSelection::Preset(period);
                this.vm.view.overview_calendar_open = false;
                this.vm.view.overview_pie_hovered = None;
                this.vm.view.overview_pie_hover_pos = None;
                this.vm.view.overview_trend_view.hovered_idx = None;
                this.vm.view.overview_trend_view.selected_idx = None;
                if let Some(today) = current_service_today_day(&this.vm) {
                    let (lo, hi) = this.vm.query.overview_period.resolve_days(today);
                    Self::sync_calendar_entity(&this.overview_calendar, lo, hi, window, cx);
                }
                this.request_overview_history_if_live();
                this.sync_open_detail_hosts();
                cx.notify();
            }),
            on_calendar_open_change: Rc::new(|this: &mut Self, open, window, cx| {
                this.vm.view.overview_calendar_open = open;
                let today =
                    current_service_today_day(&this.vm).unwrap_or(this.vm.query.history_to_day);
                let (lo, hi) = this.vm.query.overview_period.resolve_days(today);
                Self::sync_calendar_entity(&this.overview_calendar, lo, hi, window, cx);
                cx.notify();
            }),
            on_apply_calendar_range: Rc::new(|this: &mut Self, lo, hi, window, cx| {
                this.vm.query.overview_period = DateSelection::custom(lo, hi);
                this.vm.view.overview_calendar_open = false;
                this.vm.view.overview_pie_hovered = None;
                this.vm.view.overview_pie_hover_pos = None;
                this.vm.view.overview_trend_view.hovered_idx = None;
                this.vm.view.overview_trend_view.selected_idx = None;
                Self::sync_calendar_entity(&this.overview_calendar, lo, hi, window, cx);
                this.request_overview_history_if_live();
                this.sync_open_detail_hosts();
                cx.notify();
            }),
            on_breakdown_scope: Rc::new(|this: &mut Self, scope, _, cx| {
                if this.vm.query.overview_scope != Scope::App
                    || this.overview.pending_breakdown_scope == Some(scope)
                    || (this.overview.pending_breakdown_scope.is_none()
                        && this.vm.query.overview_breakdown_scope() == scope)
                {
                    return;
                }
                if this.vm.data.mode == BackendMode::DemoMock {
                    this.vm.query.breakdown_scope = Some(scope);
                    this.vm.view.overview_pie_hovered = None;
                    this.vm.view.overview_pie_selected = None;
                } else {
                    this.overview.pending_breakdown_scope = Some(scope);
                    let local_only = this
                        .vm
                        .data
                        .matching_overview_trend(&this.vm.query)
                        .is_some();
                    this.request_overview_parts(local_only);
                }
                cx.notify();
            }),
            on_scope: Rc::new(|this: &mut Self, scope, _, cx| {
                this.overview.pending_breakdown_scope = None;
                this.vm.query.breakdown_scope = None;
                this.vm.query.overview_scope = scope;
                this.vm.view.overview_pie_hovered = None;
                this.vm.view.overview_pie_hover_pos = None;
                this.vm.view.overview_pie_selected = None;
                this.vm.view.overview_trend_view.hovered_idx = None;
                this.vm.view.overview_trend_view.selected_idx = None;
                this.request_live_subscribe_if_live();
                this.request_overview_history_if_live();
                this.sync_live_waveform_panels(cx);
                cx.notify();
            }),
            on_toggle_network: Rc::new(|this: &mut Self, nid, _, cx| {
                this.vm.view.overview_pie_hovered = None;
                this.vm.view.overview_pie_hover_pos = None;
                this.toggle_overview_network(nid);
                this.sync_live_waveform_panels(cx);
                cx.notify();
            }),
            on_select_all_networks: Rc::new(|this: &mut Self, _, cx| {
                let s = this.vm.query.overview_scope;
                this.vm
                    .query
                    .overview_nets_by_scope
                    .insert(s, NetworkSelection::AllEligible {});
                this.vm.view.overview_pie_hovered = None;
                this.vm.view.overview_pie_hover_pos = None;
                this.request_live_subscribe_if_live();
                this.request_overview_history_if_live();
                this.sync_live_waveform_panels(cx);
                cx.notify();
            }),
            on_clear_networks: Rc::new(|this: &mut Self, _, cx| {
                let s = this.vm.query.overview_scope;
                this.vm.query.overview_nets_by_scope.insert(
                    s,
                    NetworkSelection::Selected {
                        ids: Vec::new(),
                        include_unknown: false,
                    },
                );
                this.vm.view.overview_pie_hovered = None;
                this.vm.view.overview_pie_hover_pos = None;
                this.request_live_subscribe_if_live();
                this.request_overview_history_if_live();
                this.sync_live_waveform_panels(cx);
                cx.notify();
            }),
            on_select_app: Rc::new(|this: &mut Self, app_id, explicit, _, cx| {
                let key = OverviewSliceKey::App(app_id);
                if explicit {
                    this.vm.view.overview_pie_selected = Some(key);
                } else if this.vm.view.overview_pie_selected == Some(key) {
                    this.vm.view.overview_pie_selected = None;
                } else {
                    this.vm.view.overview_pie_selected = Some(key);
                }
                let ctx = make_detail_source_ctx(
                    this.vm.query.overview_period,
                    this.vm.data.history_timezone.as_ref(),
                    this.vm.data.now_ms,
                    this.vm.data.mode == BackendMode::LiveService,
                    "概览当前口径",
                );
                if explicit {
                    this.vm
                        .view
                        .detail
                        .open_explicit(DetailTarget::App { app_id }, ctx);
                    this.request_detail_hosts(app_id);
                } else {
                    this.vm.view.detail.on_list_select(
                        DetailTarget::App { app_id },
                        ctx,
                        this.vm.prefs.open_detail_on_single_click,
                    );
                    if this.vm.view.detail.open && !this.vm.view.detail.locked {
                        this.request_detail_hosts(app_id);
                    }
                }
                cx.notify();
            }),
            on_select_pie_slice: Rc::new(|this: &mut Self, slice_key, _, cx| {
                if this.vm.view.overview_pie_selected == Some(slice_key) {
                    this.vm.view.overview_pie_selected = None;
                } else {
                    this.vm.view.overview_pie_selected = Some(slice_key);
                }
                cx.notify();
            }),
            on_hover_pie_slice: Rc::new(|this: &mut Self, hovered, pos, _, cx| {
                if this.vm.view.overview_pie_hovered != hovered
                    || this.vm.view.overview_pie_hover_pos != pos
                {
                    this.vm.view.overview_pie_hovered = hovered;
                    this.vm.view.overview_pie_hover_pos = pos;
                    cx.notify();
                }
            }),

            on_trend_hover: Rc::new(Self::hover_overview_trend),
            on_trend_select: Rc::new(Self::select_overview_trend),
            on_trend_drill: Rc::new(Self::drill_overview_trend_bucket),
            on_open_trend_focus: Rc::new(|this: &mut Self, window, cx| {
                this.vm.view.focus_chart = Some(FocusChartKind::OverviewTrend);
                this.focus.focus(window, cx);
                this.sync_live_waveform_panels(cx);
                cx.notify();
            }),
            on_jump_history: Rc::new(Self::jump_overview_trend_to_history),
            on_open_quota_settings: Rc::new(|this: &mut Self, window, cx| {
                this.push_quick_return("概览");
                this.open_settings_section_quick("notifications", window, cx);
            }),
            on_toggle_edit_mode: Rc::new(Self::toggle_overview_edit_mode),
            on_reset_layout: Rc::new(Self::reset_overview_layout),
            on_start_reorder: Rc::new(Self::start_overview_reorder),
            on_start_resize: Rc::new(Self::start_overview_resize),
            on_move_edit_drag: Rc::new(Self::move_overview_edit_drag),
            on_end_edit_drag: Rc::new(Self::end_overview_edit_drag),
        };
        let ov_today = current_service_today_day(&self.vm).unwrap_or(self.vm.query.history_to_day);
        let (ov_from, ov_to) = self.vm.query.overview_period.resolve_days(ov_today);
        let breakdown = scope_supports_app_breakdown(self.vm.query.overview_scope)
            .then(|| build_overview_app_breakdown(&self.vm));
        if let Some(pie_breakdown) = &breakdown {
            let pie_layout = self
                .vm
                .prefs
                .overview_widgets
                .widgets
                .iter()
                .find(|w| w.id == OverviewWidgetId::AppPie)
                .copied()
                .unwrap_or_else(|| OverviewWidgetId::AppPie.default_layout());
            let est_pie_w = (est_table_w * (pie_layout.col_span as f32 / 12.0) - 36.0).max(200.0);
            let est_pie_h = (pie_layout.height_px - 56.0).max(140.0);
            let hovered = self.vm.view.overview_pie_hovered;
            let hover_pos = self.vm.view.overview_pie_hover_pos;
            let selected_key = self.vm.view.overview_pie_selected;
            let size_base = self.vm.prefs.size_base;
            let font_scale = self.vm.prefs.ui_scale.factor();
            let reconciled = self.overview_pie_panel.update(cx, |panel, cx| {
                panel.sync_from_overview(
                    pie_breakdown,
                    hovered,
                    hover_pos,
                    selected_key,
                    size_base,
                    font_scale,
                    pal,
                    (est_pie_w, est_pie_h),
                    cx,
                )
            });
            if let Some((next_hovered, next_hover_pos)) = reconciled {
                self.vm.view.overview_pie_hovered = next_hovered;
                self.vm.view.overview_pie_hover_pos = next_hover_pos;
            }
        }
        render_overview_page(
            &self.vm,
            breakdown.as_ref(),
            pal,
            &self.icon_cache,
            &self.live_waveform_panel,
            &self.overview_pie_panel,
            self.overview_edit_bounds.clone(),
            OverviewScrollHandles {
                root: &self.overview_scroll,
                ranking: &self.overview_ranking_scroll,
                physical: &self.overview_physical_scroll,
                virtual_iface: &self.overview_virtual_scroll,
            },
            SharedCalendarRange {
                calendar: &self.overview_calendar,
                committed_from_day: ov_from,
                committed_to_day: ov_to,
                open: self.vm.view.overview_calendar_open,
                week_start: self.vm.prefs.week_start,
            },
            cx,
            ov_handlers,
        )
        .into_any_element()
    }
}
