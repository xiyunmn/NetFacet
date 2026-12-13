//! Overview page (with shared free-form date range picker,
//! 4 KPI cards, live GPU waveform, period trend bars, and synchronized App Ranking + interactive
//! App Breakdown Donut/Pie Chart), Branded About page, and right-side Details panel.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};

use gpui_kit::{
    AnyElement, Axis, Bounds, Context, Entity, FontWeight,
    Hsla, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, ScrollHandle,
    SharedString, TestSupportExt as _, Window,
    assets::IconName,
    base::ElementExt as _,
    canvas,
    component::{
        Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        scroll::ScrollableMask,
        v_flex,
    },
    deferred, div, fill, img, point, prelude::*, px, relative, size,
};
use netfacet_protocol::{
    AppIdentity, Availability, DevicePresence, DeviceRow, Direction, Id, NameEvidence, Scope,
};
use netfacet_view_logic::{
    detail_state::DetailTarget,
    format::{clean_display_path, fmt_rate, fmt_size, fmt_size_parts},
    history_nav::{Granularity, HistoryDataset, HistoryDatasetQuery},
    overview_pie::{
        OVERVIEW_MAX_NAMED_APPS, OverviewAppBreakdown, OverviewAppSlice, OverviewPieState,
        OverviewSliceKey, scope_supports_app_breakdown,
    },
    pages_logic::{fmt_local_datetime, name_evidence_label},
};

use crate::{
    brand::{brand_icon_large, ui_icon},
    icons::{ExeIconCache, IconLookup},
    pipe_client::ServiceConnectionState,
    state::{
        BackendMode, NavTab, NetFacetViewModel, OverviewEditDrag, OverviewLayout,
        OverviewResizeEdge, OverviewWidgetId, OverviewWidgetLayout, PeriodPreset,
        current_service_today_day,
    },
    theme::{Palette, TypeToken, mono_font, ui_font},
    views::{
        history_page::scope_label,
        live_waveform_panel::LiveWaveformPanel,
        overview_pie_panel::OverviewPiePanel,
        overview_trend_chart::{
            OverviewTrendBucket, OverviewTrendHandlers, build_overview_trend_model,
            render_overview_trend_chart,
        },
        ui_kit::{
            SharedCalendarRange, active_preset_for_selection, panel_card, card_title,
            copy_icon_btn, help_tip, notice_strip, page_title, render_shared_date_range_bar,
            section_title, segmented_bar, traffic_network_popover, traffic_scope_popover,
        },
    },
};

/// Shared painted bounds used by Overview Edit Mode for live pointer-driven reorder & resize.
#[derive(Clone, Default)]
pub struct OverviewEditBounds {
    pub root: Rc<Cell<Bounds<Pixels>>>,
    pub grid: Rc<Cell<Bounds<Pixels>>>,
    pub widgets: Rc<RefCell<HashMap<OverviewWidgetId, Bounds<Pixels>>>>,
}

pub struct OverviewHandlers<V: 'static> {
    pub on_period: Rc<dyn Fn(&mut V, PeriodPreset, &mut Window, &mut Context<V>)>,
    pub on_calendar_open_change: Rc<dyn Fn(&mut V, bool, &mut Window, &mut Context<V>)>,
    pub on_apply_calendar_range: Rc<dyn Fn(&mut V, i32, i32, &mut Window, &mut Context<V>)>,
    pub on_scope: Rc<dyn Fn(&mut V, Scope, &mut Window, &mut Context<V>)>,
    pub on_breakdown_scope: Rc<dyn Fn(&mut V, Scope, &mut Window, &mut Context<V>)>,
    pub on_toggle_network: Rc<dyn Fn(&mut V, Id, &mut Window, &mut Context<V>)>,
    pub on_select_all_networks: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_clear_networks: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_select_app: Rc<dyn Fn(&mut V, i64, bool, &mut Window, &mut Context<V>)>,
    pub on_select_pie_slice: Rc<dyn Fn(&mut V, OverviewSliceKey, &mut Window, &mut Context<V>)>,
    pub on_hover_pie_slice: Rc<
        dyn Fn(&mut V, Option<OverviewSliceKey>, Option<(f32, f32)>, &mut Window, &mut Context<V>),
    >,
    pub on_trend_hover: Rc<dyn Fn(&mut V, Option<usize>, &mut Context<V>)>,
    pub on_trend_select: Rc<dyn Fn(&mut V, Option<usize>, &mut Context<V>)>,
    pub on_trend_drill: Rc<dyn Fn(&mut V, OverviewTrendBucket, &mut Window, &mut Context<V>)>,
    pub on_open_trend_focus: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_jump_history: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_open_quota_settings: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_toggle_edit_mode: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_reset_layout: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_start_reorder:
        Rc<dyn Fn(&mut V, OverviewWidgetId, f32, f32, &mut Window, &mut Context<V>)>,
    pub on_start_resize: Rc<
        dyn Fn(&mut V, OverviewWidgetId, OverviewResizeEdge, f32, f32, &mut Window, &mut Context<V>),
    >,
    pub on_move_edit_drag: Rc<dyn Fn(&mut V, f32, f32, &mut Window, &mut Context<V>)>,
    pub on_end_edit_drag: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
}

/// Builds the synchronized Overview App Ranking & Donut Pie breakdown from the exact same
/// scope, date range, and complete composition rows (or Demo `HistoryDataset`).
pub fn build_overview_app_breakdown(vm: &NetFacetViewModel) -> OverviewAppBreakdown {
    let scope = vm.query.overview_breakdown_scope();
    if !scope_supports_app_breakdown(scope) {
        return OverviewAppBreakdown::unsupported_scope(scope);
    }

    let exe_lookup = |id: Id| -> Option<String> {
        vm.data
            .known_app_identities
            .get(&id)
            .and_then(|a| a.exe_path.clone())
            .or_else(|| {
                vm.data
                    .apps
                    .iter()
                    .find(|a| a.app.id == id)
                    .and_then(|a| a.app.exe_path.clone())
            })
    };

    if vm.data.mode == BackendMode::LiveService {
        if !vm.data.connection.is_connected() {
            return OverviewAppBreakdown::unavailable(scope, "未连接后台服务，暂无应用分布数据");
        }
        if let Some(err) = vm.data.overview_error.as_ref() {
            return OverviewAppBreakdown::unavailable(scope, format!("应用分布加载失败：{err}"));
        }
        if let Some(comp) = vm.data.matching_overview_composition(&vm.query) {
            return OverviewAppBreakdown::from_protocol_composition(
                scope,
                comp,
                exe_lookup,
                OVERVIEW_MAX_NAMED_APPS,
            );
        }
        if scope == vm.query.overview_scope
            && let Some(trend) = vm.data.matching_overview_trend(&vm.query)
        {
            return match trend.summary.net.availability {
                Availability::Disabled => OverviewAppBreakdown::disabled(scope),
                Availability::NoData => OverviewAppBreakdown::no_data(scope),
                _ => OverviewAppBreakdown::unavailable(scope, "正在加载应用分布数据…"),
            };
        }
        return OverviewAppBreakdown::unavailable(scope, "正在加载应用分布数据…");
    }

    let today = current_service_today_day(vm).unwrap_or(20261210);
    let (from_day, to_day) = vm.query.overview_period.resolve_days(today);
    let q = HistoryDatasetQuery {
        from_day,
        to_day,
        exact_hours: None,
        daily_window: None,
        scope,
        direction: Direction::Total,
        networks: vm.query.overview_network_selection(),
        granularity: Granularity::Auto,
        week_start: vm.prefs.week_start,
        drill_app_id: None,
    };
    let ds = HistoryDataset::build(&q, &vm.data.apps, &vm.data.networks);
    OverviewAppBreakdown::from_history_dataset(scope, &ds, exe_lookup, OVERVIEW_MAX_NAMED_APPS)
}

/// Dedicated scroll handles for Overview's outer page and nested inner ranking lists so
/// inner `ScrollableMask` consumes vertical wheel events only when moving and hands off at edges.
pub struct OverviewScrollHandles<'a> {
    pub root: &'a ScrollHandle,
    pub ranking: &'a ScrollHandle,
    pub physical: &'a ScrollHandle,
    pub virtual_iface: &'a ScrollHandle,
}

#[allow(clippy::too_many_arguments)]
pub fn render_overview_page<V: OverviewPieHoverCheck + 'static>(
    vm: &NetFacetViewModel,
    breakdown: Option<&OverviewAppBreakdown>,
    pal: Palette,
    icon_cache: &Rc<RefCell<ExeIconCache>>,
    live_wave_panel: &Entity<LiveWaveformPanel>,
    pie_panel: &Entity<OverviewPiePanel>,
    edit_bounds: OverviewEditBounds,
    scrolls: OverviewScrollHandles<'_>,
    calendar_state: SharedCalendarRange<'_>,
    cx: &mut Context<V>,
    handlers: OverviewHandlers<V>,
) -> impl IntoElement {
    let metrics = vm.prefs.metrics();
    let is_live = vm.data.mode == BackendMode::LiveService;
    let is_connected = vm.data.connection.is_connected();
    let current_scope = vm.query.overview_scope;

    let today_opt = current_service_today_day(vm);
    let presets_today = today_opt.unwrap_or(20261210);
    let active_preset = active_preset_for_selection(vm.query.overview_period, today_opt);
    let range_label = vm.query.overview_period.label(today_opt);
    let edit_mode = vm.view.overview_edit_mode;

    // Demo dataset aligned to Overview's exact date range, scope & networks so KPIs, Trend, Ranking, and Pie stay 100% consistent.
    let demo_dataset = (!is_live).then(|| {
        let (from_day, to_day) = vm.query.overview_period.resolve_days(presets_today);
        let q = HistoryDatasetQuery {
            from_day,
            to_day,
            exact_hours: None,
            daily_window: None,
            scope: current_scope,
            direction: Direction::Total,
            networks: vm.query.overview_network_selection(),
            granularity: Granularity::Auto,
            week_start: vm.prefs.week_start,
            drill_app_id: None,
        };
        HistoryDataset::build(&q, &vm.data.apps, &vm.data.networks)
    });

    let (kpi_available, down_bytes, up_bytes) = if let Some(ds) = demo_dataset.as_ref() {
        (true, ds.total_rx, ds.total_tx)
    } else if !is_connected || vm.data.overview_error.is_some() {
        (false, 0, 0)
    } else if let Some(res) = vm.data.matching_overview_trend(&vm.query) {
        let ok = matches!(
            res.summary.net.availability,
            Availability::Complete | Availability::Partial
        );
        (ok, res.summary.net.bytes.rx, res.summary.net.bytes.tx)
    } else {
        (false, 0, 0)
    };

    let (tot_val, tot_unit) = if kpi_available {
        let p = fmt_size_parts(down_bytes.saturating_add(up_bytes), vm.prefs.size_base);
        (p.value, p.unit)
    } else {
        ("—".to_string(), "")
    };
    let (down_val, down_unit) = if kpi_available {
        let p = fmt_size_parts(down_bytes, vm.prefs.size_base);
        (p.value, p.unit)
    } else {
        ("—".to_string(), "")
    };
    let (up_val, up_unit) = if kpi_available {
        let p = fmt_size_parts(up_bytes, vm.prefs.size_base);
        (p.value, p.unit)
    } else {
        ("—".to_string(), "")
    };

    let latest = vm.data.live_ring.iter().rev().find(|s| s.available).copied();
    let live_rate_available = if !is_live {
        latest.is_some()
    } else {
        is_connected
            && latest.is_some()
            && matches!(
                vm.data.live_latest_availability,
                Some(Availability::Complete | Availability::Partial)
            )
    };
    let cur_down_text = if live_rate_available {
        format!(
            "↓ {}",
            fmt_rate(
                latest.map(|s| s.down_bps).unwrap_or(0.0),
                vm.prefs.rate_unit,
            )
        )
    } else if is_live && vm.data.live_latest_availability == Some(Availability::Disabled) {
        "↓ 已停采".to_string()
    } else {
        "↓ —".to_string()
    };
    let cur_up_text = if live_rate_available {
        format!(
            "↑ {}",
            fmt_rate(
                latest.map(|s| s.up_bps).unwrap_or(0.0),
                vm.prefs.rate_unit,
            )
        )
    } else if is_live && vm.data.live_latest_availability == Some(Availability::Disabled) {
        "↑ 已停采".to_string()
    } else {
        "↑ —".to_string()
    };

    let live_gap_notice = match &vm.data.connection {
        ServiceConnectionState::Connected(info) => info.live_gap_notice.clone(),
        _ => None,
    };

    // Scope & per-scope Network Popovers
    let scope_popover = traffic_scope_popover(
        "ov",
        "ov-sc",
        current_scope,
        pal,
        cx,
        handlers.on_scope.clone(),
    );
    let (net_short_label, net_popover) = traffic_network_popover(
        "ov-net",
        &vm.data.networks,
        current_scope,
        vm.query.overview_network_selection(),
        pal,
        cx,
        handlers.on_toggle_network.clone(),
        handlers.on_select_all_networks.clone(),
        handlers.on_clear_networks.clone(),
    );

    let kpi_widget = build_overview_kpi_strip(
        vm,
        pal,
        metrics,
        is_live,
        is_connected,
        today_opt,
        kpi_available,
        down_bytes,
        up_bytes,
        &range_label,
        current_scope,
        &net_short_label,
        tot_val,
        tot_unit,
        down_val,
        down_unit,
        up_val,
        up_unit,
        &cur_down_text,
        &cur_up_text,
        cx,
        handlers.on_open_quota_settings.clone(),
    );

    let live_widget = if let Some(notice) = live_gap_notice {
        v_flex()
            .size_full()
            .gap_1()
            .child(
                div()
                    .px_2()
                    .py(px(2.))
                    .rounded(px(5.))
                    .bg(pal.up_fill)
                    .text_size(TypeToken::Micro.rem())
                    .text_color(pal.up)
                    .child(notice),
            )
            .child(div().flex_1().min_h_0().w_full().child(live_wave_panel.clone()))
            .into_any_element()
    } else {
        live_wave_panel.clone().into_any_element()
    };

    let trend_model = build_overview_trend_model(
        demo_dataset.as_ref(),
        vm.data.matching_overview_trend(&vm.query),
        is_connected,
        vm.data.overview_error.as_deref(),
        &range_label,
        vm.data.now_ms,
    );
    let trend_widget = render_overview_trend_chart(
        "ov-trend",
        trend_model,
        &vm.view.overview_trend_view,
        vm.prefs.size_base,
        pal,
        metrics,
        true,
        cx,
        OverviewTrendHandlers {
            on_hover: handlers.on_trend_hover.clone(),
            on_select: handlers.on_trend_select.clone(),
            on_drill_bucket: handlers.on_trend_drill.clone(),
            on_jump_history: handlers.on_jump_history.clone(),
            on_open_focus: Some(handlers.on_open_trend_focus.clone()),
        },
    )
    .into_any_element();

    let include_pie = breakdown.is_some();
    let (ranking_widget, pie_widget): (AnyElement, Option<AnyElement>) = if !include_pie {
        let iface_scroll = match current_scope {
            Scope::Virtual => scrolls.virtual_iface,
            _ => scrolls.physical,
        };
        (
            render_non_app_scope_card(
                vm,
                demo_dataset.as_ref(),
                current_scope,
                pal,
                mono_font(cx),
                is_live,
                is_connected,
                iface_scroll,
            )
            .into_any_element(),
            None,
        )
    } else {
        let (rank_el, pie_el) = build_overview_ranking_and_pie_cards(
            vm,
            breakdown.expect("app scope has a breakdown"),
            &range_label,
            pal,
            icon_cache,
            pie_panel,
            scrolls.ranking,
            cx,
            &handlers,
        );
        (rank_el, Some(pie_el))
    };

    let mut widget_slots: std::collections::HashMap<OverviewWidgetId, AnyElement> =
        std::collections::HashMap::new();
    widget_slots.insert(OverviewWidgetId::KpiStrip, kpi_widget);
    widget_slots.insert(OverviewWidgetId::LiveChart, live_widget);
    widget_slots.insert(OverviewWidgetId::PeriodTrend, trend_widget);
    widget_slots.insert(OverviewWidgetId::AppRanking, ranking_widget);
    if let Some(pie_el) = pie_widget {
        widget_slots.insert(OverviewWidgetId::AppPie, pie_el);
    }

    let active_drag = vm.view.overview_edit_drag.as_ref();
    let effective_layout = active_drag
        .map(OverviewEditDrag::preview_layout)
        .unwrap_or(&vm.prefs.overview_widgets);
    let packed_rows = effective_layout.pack_rows(include_pie);
    let packed_row_ids: Vec<Vec<OverviewWidgetId>> = packed_rows
        .iter()
        .map(|row| row.iter().map(|w| w.id).collect())
        .collect();
    let frame_bounds: Rc<RefCell<HashMap<OverviewWidgetId, Bounds<Pixels>>>> =
        Rc::new(RefCell::new(HashMap::new()));
    let mut rendered_rows: Vec<AnyElement> = Vec::with_capacity(packed_rows.len());
    for (row_ix, row) in packed_rows.into_iter().enumerate() {
        let row_len = row.len();
        let available = 12 - row.iter().map(|item| item.inset_cols + item.col_span).sum::<u8>();
        let mut cells: Vec<AnyElement> = Vec::with_capacity(row_len);
        for (cell_ix, w_layout) in row.into_iter().enumerate() {
            let Some(inner) = widget_slots.remove(&w_layout.id) else {
                continue;
            };
            let mut width_frac = w_layout.col_span as f32 / 12.;
            let mut inset_frac = w_layout.inset_cols as f32 / 12.;
            if let Some(OverviewEditDrag::Resize {
                widget_id, edge, live_width_delta, width_peer, ..
            }) = active_drag {
                if *widget_id == w_layout.id {
                    if edge.has_left() {
                        width_frac += live_width_delta;
                        if width_peer.is_none() {
                            inset_frac -= live_width_delta;
                        }
                    } else {
                        width_frac += live_width_delta.min(available as f32 / 12.);
                    }
                } else if *width_peer == Some(w_layout.id) {
                    width_frac -= live_width_delta;
                }
            }
            let is_last_in_row = cell_ix + 1 == row_len;
            cells.push(wrap_overview_widget_slot(
                w_layout,
                width_frac,
                inset_frac,
                include_pie,
                is_last_in_row,
                edit_mode,
                active_drag,
                edit_bounds.widgets.clone(),
                frame_bounds.clone(),
                pal,
                inner,
                cx,
                &handlers,
            ));
        }
        rendered_rows.push(
            h_flex()
                .id(("ov-grid-row", row_ix))
                .w_full()
                .flex_shrink_0()
                .items_stretch()
                .flex_wrap()
                .children(cells)
                .into_any_element(),
        );
    }

    let edit_guides_overlay: Option<AnyElement> = if edit_mode {
        match active_drag {
            Some(OverviewEditDrag::Resize {
                widget_id,
                edge,
                snap_x,
                snap_y,
                ..
            }) => Some(render_overview_edit_guides_canvas(
                *widget_id,
                *edge,
                *snap_x,
                *snap_y,
                packed_row_ids,
                frame_bounds,
                pal,
            )),
            _ => None,
        }
    } else {
        None
    };

    let on_toggle_edit = handlers.on_toggle_edit_mode.clone();
    let on_reset = handlers.on_reset_layout.clone();
    let on_drag_move = handlers.on_move_edit_drag.clone();
    let on_drag_end = handlers.on_end_edit_drag.clone();
    let on_drag_end_out = handlers.on_end_edit_drag.clone();
    let dragging_edit = active_drag.is_some();
    let root_bounds_paint = edit_bounds.root.clone();
    let grid_bounds_paint = edit_bounds.grid.clone();

    let drag_ghost: Option<AnyElement> = match active_drag {
        Some(OverviewEditDrag::Reorder {
            widget_id,
            cursor_x,
            cursor_y,
            has_moved: true,
            ..
        }) => {
            let root_origin = edit_bounds.root.get().origin;
            let rel_x = (*cursor_x - f32::from(root_origin.x) + 14.0).max(8.0);
            let rel_y = (*cursor_y - f32::from(root_origin.y) + 14.0).max(8.0);
            Some(
                deferred(
                    h_flex()
                        .id("ov-drag-ghost")
                        .test_support()
                        .font(ui_font(cx))
                        .absolute()
                        .left(px(rel_x))
                        .top(px(rel_y))
                        .px_3()
                        .py_1p5()
                        .rounded(px(8.))
                        .bg(pal.bg_popover)
                        .border_1()
                        .border_color(pal.accent)
                        .shadow_md()
                        .gap_1p5()
                        .items_center()
                        .child(ui_icon(IconName::LayoutDashboard, 14.0, pal.accent_text))
                        .child(
                            div()
                                .text_size(TypeToken::BodyCompact.rem())
                                .line_height(TypeToken::BodyCompact.line_height_rem())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.text_1)
                                .child(widget_id.title()),
                        ),
                )
                .with_priority(6)
                .into_any_element(),
            )
        }
        _ => None,
    };

    let edit_bar = edit_mode.then(|| {
        let done = on_toggle_edit.clone();
        h_flex()
            .id("ov-edit-banner")
            .test_support()
            .w_full()
            .flex_shrink_0()
            .items_center()
            .px(px(metrics.page_pad_x))
            .py_2()
            .gap_2()
            .border_b_1()
            .border_color(pal.border_strong)
            .bg(pal.bg_card)
            .child(ui_icon(
                IconName::LayoutDashboard,
                metrics.icon_sm,
                pal.accent_text,
            ))
            .child(page_title("编辑布局", pal))
            .child(help_tip(
                "ov-edit-help",
                "拖动标题排序，拖动四边或四角调整大小。左边和上边会联动相邻卡片，遇到尺寸限制或网格外沿时停止。靠近分栏或同排边缘时自动吸附。松手保存，Esc 取消本次拖动。",
                pal,
            ))
            .child(div().flex_1())
            .child(
                Button::new("ov-reset-layout")
                    .small()
                    .ghost()
                    .icon(IconName::RefreshCw)
                    .border_1()
                    .border_color(pal.border)
                    .bg(pal.bg_subtle)
                    .label("恢复默认")
                    .on_click(cx.listener(move |this, _, window, cx| on_reset(this, window, cx))),
            )
            .child(
                Button::new("ov-edit-layout")
                    .small()
                    .primary()
                    .icon(IconName::Check)
                    .label("完成布局")
                    .on_click(cx.listener(move |this, _, window, cx| done(this, window, cx))),
            )
    });
    let scroll = div()
        .id("overview-scroll-root")
        .relative()
        .w_full()
        .flex_1()
        .min_h_0()
        .bg(pal.bg_canvas)
        .flex()
        .flex_col()
        .overflow_y_scroll()
        .restrict_scroll_to_axis()
        .track_scroll(scrolls.root)
        .on_prepaint(move |bounds, _, _| {
            root_bounds_paint.set(bounds);
        })
        .when(dragging_edit, |el| {
            let follow = cx.listener(move |this, ev: &MouseMoveEvent, window, cx| {
                on_drag_move(
                    this,
                    f32::from(ev.position.x),
                    f32::from(ev.position.y),
                    window,
                    cx,
                );
            });
            // While dragging, keep tracking the pointer across the toolbar and sidebar.
            el.child(canvas(|_, _, _| (), move |_, _, window, _| {
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                    if phase.capture() && ev.pressed_button == Some(MouseButton::Left) {
                        follow(ev, window, cx);
                    }
                });
            }).absolute().inset_0())
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseUpEvent, window, cx| {
                    on_drag_end(this, window, cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseUpEvent, window, cx| {
                    on_drag_end_out(this, window, cx);
                }),
            )
        })
        .children(drag_ghost)
        .child(
            v_flex()
                .w_full()
                .flex_shrink_0()
                .px(px(metrics.page_pad_x))
                .py(px(metrics.page_pad_y))
                .gap(px(metrics.section_gap))
                .when(!edit_mode, |el| el.child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .flex_wrap()
                        .gap_2()
                        .child(page_title("概览", pal))
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .flex_wrap()
                                .child(render_shared_date_range_bar(
                                    "ov-period",
                                    calendar_state,
                                    presets_today,
                                    active_preset,
                                    true,
                                    pal,
                                    cx,
                                    Some(handlers.on_period.clone()),
                                    handlers.on_calendar_open_change.clone(),
                                    handlers.on_apply_calendar_range.clone(),
                                ))
                                .child(scope_popover)
                                .child(net_popover)
                                .child(
                                    Button::new("ov-edit-layout")
                                        .small()
                                        .ghost()
                                        .border_1()
                                        .border_color(pal.border)
                                        .bg(pal.bg_card)
                                        .icon(IconName::Pencil)
                                        .label("编辑布局")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            on_toggle_edit(this, window, cx);
                                        })),
                                ),
                        ),
                ))
                .when_some(vm.data.overview_error.clone(), |el, err| {
                    el.child(notice_strip(format!("概览查询提示：{err}"), pal.err, pal))
                })
                .child(
                    v_flex()
                        .id("ov-charts-layout")
                        .test_support()
                        .aria_label(if vm.prefs.overview_layout == OverviewLayout::Stacked {
                            "stacked"
                        } else {
                            "side-by-side"
                        })
                        .relative()
                        .w_full()
                        .flex_shrink_0()
                        .gap_3()
                        .on_prepaint(move |bounds, _, _| {
                            grid_bounds_paint.set(bounds);
                        })
                        .children(rendered_rows)
                        .when_some(edit_guides_overlay, |el, overlay| el.child(overlay)),
                ),
        );
    v_flex().size_full().children(edit_bar).child(scroll)
}

/// Pure GPUI paint-only alignment guides overlay for Overview Edit Mode.
/// Renders non-interactive (zero hitbox, never swallows input) continuous reference lines
/// spanning across same-row bottom edges (`snap_y`) and cross-row column splits (`snap_x`).
#[inline(never)]
fn render_overview_edit_guides_canvas(
    active_widget: OverviewWidgetId,
    edge: OverviewResizeEdge,
    snap_x: bool,
    snap_y: bool,
    row_ids: Vec<Vec<OverviewWidgetId>>,
    frame_bounds: Rc<RefCell<HashMap<OverviewWidgetId, Bounds<Pixels>>>>,
    pal: Palette,
) -> AnyElement {
    let paint_rect = |window: &mut Window, x: f32, y: f32, w: f32, h: f32, color: Hsla| {
        if w > 0.0 && h > 0.0 {
            window.paint_quad(fill(
                Bounds::new(point(px(x), px(y)), size(px(w), px(h))),
                color,
            ));
        }
    };

    let paint_dashed_v = |window: &mut Window,
                          x: f32,
                          y0: f32,
                          y1: f32,
                          w: f32,
                          dash: f32,
                          gap: f32,
                          color: Hsla| {
        let mut y = y0;
        let step = (dash + gap).max(1.0);
        while y < y1 {
            let seg_h = dash.min(y1 - y);
            if seg_h > 0.0 {
                window.paint_quad(fill(
                    Bounds::new(point(px(x), px(y)), size(px(w), px(seg_h))),
                    color,
                ));
            }
            y += step;
        }
    };

    let paint_dashed_h = |window: &mut Window,
                          x0: f32,
                          x1: f32,
                          y: f32,
                          h: f32,
                          dash: f32,
                          gap: f32,
                          color: Hsla| {
        let mut x = x0;
        let step = (dash + gap).max(1.0);
        while x < x1 {
            let seg_w = dash.min(x1 - x);
            if seg_w > 0.0 {
                window.paint_quad(fill(
                    Bounds::new(point(px(x), px(y)), size(px(seg_w), px(h))),
                    color,
                ));
            }
            x += step;
        }
    };

    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let gx = f32::from(bounds.origin.x);
            let gy = f32::from(bounds.origin.y);
            let gw = f32::from(bounds.size.width);
            let gh = f32::from(bounds.size.height);
            if gw < 20.0 || gh < 20.0 {
                return;
            }

            let frames = frame_bounds.borrow();
            let Some(active_b) = frames.get(&active_widget).copied() else {
                return;
            };
            let ax0 = f32::from(active_b.origin.x);
            let ay0 = f32::from(active_b.origin.y);
            let ax1 = ax0 + f32::from(active_b.size.width);
            let ay1 = ay0 + f32::from(active_b.size.height);

            let active_row_ix = row_ids
                .iter()
                .position(|r| r.contains(&active_widget));

            let halo_col = Hsla {
                a: if pal.is_dark { 0.20 } else { 0.14 },
                ..pal.accent
            };
            let line_col = Hsla {
                a: 0.90,
                ..pal.accent
            };
            let continue_col = Hsla {
                a: if pal.is_dark { 0.50 } else { 0.44 },
                ..pal.accent
            };
            let hint_col = Hsla {
                a: if pal.is_dark { 0.24 } else { 0.20 },
                ..pal.accent
            };

            let active_x = if edge.has_left() { ax0 } else { ax1 };
            let active_y = if edge.has_top() { ay0 } else { ay1 };
            if edge.horizontal() {
                let mut other_split_xs: Vec<f32> = Vec::new();
                let mut aligned_v_spans: Vec<(f32, f32)> = Vec::new();
                for (r_ix, row) in row_ids.iter().enumerate() {
                    if Some(r_ix) == active_row_ix {
                        continue;
                    }
                    let row_len = row.len();
                    for (c_ix, id) in row.iter().enumerate() {
                        let Some(b) = frames.get(id).copied() else {
                            continue;
                        };
                        let bx0 = f32::from(b.origin.x);
                        let by0 = f32::from(b.origin.y);
                        let bx1 = bx0 + f32::from(b.size.width);
                        let by1 = by0 + f32::from(b.size.height);

                        let split = if edge.has_left() { bx0 } else { bx1 };
                        if (edge.has_left() || c_ix + 1 < row_len)
                            && split > gx + 24.0
                            && split < gx + gw - 24.0
                            && !other_split_xs.iter().any(|value| (*value - split).abs() < 2.5)
                        {
                            other_split_xs.push(split);
                        }
                        if snap_x && (split - active_x).abs() <= 4.0
                        {
                            aligned_v_spans.push((by0, by1));
                        }
                    }
                }

                // Passive subtle column hints at existing splits in other rows
                for sx in other_split_xs {
                    if snap_x && (sx - active_x).abs() <= 4.0 {
                        continue;
                    }
                    paint_dashed_v(window, sx - 0.5, gy, gy + gh, 1.0, 4.0, 5.0, hint_col);
                }

                if snap_x {
                    let guide_x = active_x.clamp(gx + 1.0, gx + gw - 1.0);
                    // Full-height soft glow halo
                    paint_rect(window, guide_x - 2.0, gy, 4.0, gh, halo_col);

                    if !aligned_v_spans.is_empty() {
                        let mut span_y0 = ay0;
                        let mut span_y1 = ay1;
                        for &(by0, by1) in &aligned_v_spans {
                            span_y0 = span_y0.min(by0);
                            span_y1 = span_y1.max(by1);
                        }
                        // Continuous solid line bridging all aligned rows and inter-row gaps
                        paint_rect(
                            window,
                            guide_x - 0.75,
                            span_y0,
                            1.5,
                            span_y1 - span_y0,
                            line_col,
                        );
                        if span_y0 > gy + 2.0 {
                            paint_dashed_v(
                                window,
                                guide_x - 0.75,
                                gy,
                                span_y0,
                                1.5,
                                5.0,
                                4.0,
                                continue_col,
                            );
                        }
                        if span_y1 < gy + gh - 2.0 {
                            paint_dashed_v(
                                window,
                                guide_x - 0.75,
                                span_y1,
                                gy + gh,
                                1.5,
                                5.0,
                                4.0,
                                continue_col,
                            );
                        }
                    } else {
                        // Snapped to 12-col stop with no matching sibling edge yet: solid on active + dashed across grid
                        paint_rect(window, guide_x - 1.0, ay0, 2.0, ay1 - ay0, pal.accent);
                        if ay0 > gy + 2.0 {
                            paint_dashed_v(
                                window,
                                guide_x - 0.75,
                                gy,
                                ay0,
                                1.5,
                                6.0,
                                4.0,
                                continue_col,
                            );
                        }
                        if ay1 < gy + gh - 2.0 {
                            paint_dashed_v(
                                window,
                                guide_x - 0.75,
                                ay1,
                                gy + gh,
                                1.5,
                                6.0,
                                4.0,
                                continue_col,
                            );
                        }
                    }

                    // Bold edge highlight & crisp horizontal T-caps on active & aligned cards
                    paint_rect(window, guide_x - 1.0, ay0, 2.0, ay1 - ay0, pal.accent);
                    paint_rect(window, guide_x - 3.5, ay0, 7.0, 1.5, pal.accent);
                    paint_rect(window, guide_x - 3.5, ay1 - 1.5, 7.0, 1.5, pal.accent);
                    for (by0, by1) in aligned_v_spans {
                        paint_rect(window, guide_x - 1.0, by0, 2.0, by1 - by0, pal.accent);
                        paint_rect(window, guide_x - 3.5, by0, 7.0, 1.5, pal.accent);
                        paint_rect(window, guide_x - 3.5, by1 - 1.5, 7.0, 1.5, pal.accent);
                    }
                }
            }

            if edge.vertical() {
                if let Some(r_ix) = active_row_ix {
                    let row = &row_ids[r_ix];
                    let mut row_x0 = ax0;
                    let mut row_x1 = ax1;
                    let mut siblings: Vec<(f32, f32, f32)> = Vec::new(); // (x0, x1, bottom)
                    for id in row {
                        if let Some(b) = frames.get(id).copied() {
                            let sx0 = f32::from(b.origin.x);
                            let sx1 = sx0 + f32::from(b.size.width);
                            let sy1 = f32::from(b.origin.y) + if edge.has_top() { 0. } else { f32::from(b.size.height) };
                            row_x0 = row_x0.min(sx0);
                            row_x1 = row_x1.max(sx1);
                            if *id != active_widget && *id != OverviewWidgetId::KpiStrip {
                                siblings.push((sx0, sx1, sy1));
                            }
                        }
                    }

                    if !snap_y {
                        // Near-snap subtle horizon preview when approaching a same-row sibling's bottom
                        let mut drawn_ys: Vec<f32> = Vec::new();
                        for &(_, _, sy1) in &siblings {
                            if (sy1 - active_y).abs() <= 36.0 && (sy1 - active_y).abs() > 0.5
                                && !drawn_ys.iter().any(|y| (*y - sy1).abs() < 2.5)
                            {
                                drawn_ys.push(sy1);
                                let hy = sy1.clamp(gy + 1.0, gy + gh - 1.0);
                                paint_dashed_h(
                                    window,
                                    row_x0,
                                    row_x1,
                                    hy - 0.5,
                                    1.0,
                                    5.0,
                                    4.0,
                                    hint_col,
                                );
                            }
                        }
                    } else {
                        let guide_y = active_y.clamp(gy + 1.0, gy + gh - 1.0);
                        // Full-row soft glow halo + continuous solid alignment line across gutter
                        paint_rect(window, row_x0, guide_y - 2.0, row_x1 - row_x0, 4.0, halo_col);
                        paint_rect(
                            window,
                            row_x0,
                            guide_y - 0.75,
                            row_x1 - row_x0,
                            1.5,
                            line_col,
                        );
                        // Bold bottom edge highlight + crisp vertical end-caps on active & matched siblings
                        paint_rect(window, ax0, guide_y - 1.0, ax1 - ax0, 2.0, pal.accent);
                        paint_rect(window, ax0, guide_y - 3.5, 1.5, 7.0, pal.accent);
                        paint_rect(window, ax1 - 1.5, guide_y - 3.5, 1.5, 7.0, pal.accent);
                        for (sx0, sx1, sy1) in siblings {
                            if (sy1 - active_y).abs() <= 4.0 {
                                paint_rect(window, sx0, guide_y - 1.0, sx1 - sx0, 2.0, pal.accent);
                                paint_rect(window, sx0, guide_y - 3.5, 1.5, 7.0, pal.accent);
                                paint_rect(window, sx1 - 1.5, guide_y - 3.5, 1.5, 7.0, pal.accent);
                            }
                        }
                    }
                }
            }

            // 3. Corner dual-snap intersection node
            if snap_x && snap_y {
                let ix = active_x.clamp(gx + 3.0, gx + gw - 3.0);
                let iy = active_y.clamp(gy + 3.0, gy + gh - 3.0);
                paint_rect(window, ix - 3.5, iy - 3.5, 7.0, 7.0, pal.accent);
                paint_rect(window, ix - 1.5, iy - 1.5, 3.0, 3.0, pal.bg_card);
            }
        },
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

/// Tactile 6-dot reorder grip icon built from pure GPUI primitives (unmistakable drag affordance).
fn render_drag_grip_dots(color: Hsla) -> impl IntoElement {
    let dot = || div().w(px(2.5)).h(px(2.5)).rounded_full().bg(color);
    let col = || v_flex().gap(px(2.5)).child(dot()).child(dot()).child(dot());
    h_flex().gap(px(2.5)).items_center().child(col()).child(col())
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn wrap_overview_widget_slot<V: 'static>(
    layout: OverviewWidgetLayout,
    width_frac: f32,
    inset_frac: f32,
    include_pie: bool,
    is_last_in_row: bool,
    edit_mode: bool,
    active_drag: Option<&OverviewEditDrag>,
    widget_bounds_map: Rc<RefCell<HashMap<OverviewWidgetId, Bounds<Pixels>>>>,
    frame_bounds_map: Rc<RefCell<HashMap<OverviewWidgetId, Bounds<Pixels>>>>,
    pal: Palette,
    inner: AnyElement,
    cx: &mut Context<V>,
    handlers: &OverviewHandlers<V>,
) -> AnyElement {
    let key = layout.id.key();
    let widget_id = layout.id;
    let is_kpi = widget_id == OverviewWidgetId::KpiStrip;

    let mut slot = v_flex()
        .id(SharedString::from(format!("ov-widget-{key}")))
        .test_support()
        .aria_label(format!(
            "span={} h={}",
            layout.col_span,
            layout.height_px.round() as i32
        ))
        .w(relative(width_frac))
        .ml(relative(inset_frac))
        .mt(px(layout.inset_top_px))
        .min_w(px(if is_kpi { 280. } else { 200. }))
        .when(!is_last_in_row, |el| el.pr_3())
        .when(is_kpi && !edit_mode, |el| el.min_h(px(layout.height_px)))
        .when(!is_kpi || edit_mode, |el| el.h(px(layout.edit_height())));

    if !edit_mode {
        return slot.child(inner).into_any_element();
    }

    let bounds_map = widget_bounds_map.clone();
    slot = slot.on_prepaint(move |bounds, _, _| {
        bounds_map.borrow_mut().insert(widget_id, bounds);
    });

    let is_active_reorder = matches!(
        active_drag,
        Some(OverviewEditDrag::Reorder { widget_id: id, .. }) if *id == widget_id
    );
    let (active_resize_edge, snap_x, snap_y) = match active_drag {
        Some(OverviewEditDrag::Resize {
            widget_id: id,
            edge,
            snap_x,
            snap_y,
            ..
        }) if *id == widget_id => (Some(*edge), *snap_x, *snap_y),
        _ => (None, false, false),
    };
    let is_active_this = is_active_reorder || active_resize_edge.is_some();
    let is_snapped_this = snap_x || snap_y;

    let on_start_reorder = handlers.on_start_reorder.clone();

    let status_chip: Option<(&'static str, bool)> = if is_active_reorder {
        Some(("松手放置", true))
    } else if is_snapped_this {
        Some(("已对齐", true))
    } else if active_resize_edge.is_some() {
        Some(("调整大小", false))
    } else {
        None
    };

    let idle_grip_col = Hsla {
        a: if pal.is_dark { 0.55 } else { 0.50 },
        ..pal.text_3
    };
    let fb_map = frame_bounds_map;

    use OverviewResizeEdge::*;
    let resize_grip = |edge: OverviewResizeEdge, suffix: &str| {
        let active = active_resize_edge.is_some_and(|current| match edge {
            Left => current.has_left(),
            Right => current.has_right(),
            Top => current.has_top(),
            Bottom => current.has_bottom(),
            _ => current == edge,
        });
        let start = handlers.on_start_resize.clone();
        let grip = div()
            .id(SharedString::from(format!("ov-resize-{suffix}-{key}")))
            .test_support()
            .flex()
            .absolute()
            .items_center()
            .justify_center()
            .border_color(Hsla::transparent_black())
            .when(active, |el| el.bg(pal.accent_soft).border_color(pal.accent))
            .hover(|style| style.bg(pal.accent_soft).border_color(pal.accent))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    start(
                        this,
                        widget_id,
                        edge,
                        f32::from(ev.position.x),
                        f32::from(ev.position.y),
                        window,
                        cx,
                    );
                }),
            );
        let bar = div().rounded_full().bg(if active { pal.accent } else { idle_grip_col });
        match edge {
            Left | Right => grip.w(px(7.)).top(px(12.)).bottom(px(12.)).cursor_col_resize()
                .when(edge == Left, |el| el.left_0().border_l_2())
                .when(edge == Right, |el| el.right_0().border_r_2())
                .child(bar.w(px(2.5)).h(px(32.))),
            Top | Bottom => grip.left(px(12.)).right(px(12.)).cursor_row_resize()
                .when(edge == Top, |el| el.top_0().h(px(6.)).border_t_2())
                .when(edge == Bottom, |el| el.bottom_0().h(px(7.)).border_b_2())
                .child(bar.w(px(32.)).h(px(2.5))),
            _ => grip.size(px(12.))
                .when(edge.has_left(), |el| el.left_0().border_l_2())
                .when(edge.has_right(), |el| el.right_0().border_r_2())
                .when(edge.has_top(), |el| el.top_0().border_t_2())
                .when(edge.has_bottom(), |el| el.bottom_0().border_b_2())
                .when(matches!(edge, TopLeft | BottomRight), |el| el.cursor_nwse_resize())
                .when(matches!(edge, TopRight | BottomLeft), |el| el.cursor_nesw_resize())
                .when(edge == BottomRight, |el| el.child(
                    div().size(px(7.)).border_r_2().border_b_2().rounded_br(px(2.))
                        .border_color(if active { pal.accent } else { idle_grip_col }),
                )),
        }
    };

    let frame = v_flex()
        .relative()
        .size_full()
        .rounded(px(10.))
        .when(is_active_this, |el| {
            el.border_2().border_color(pal.accent).bg(pal.bg_subtle)
        })
        .when(!is_active_this, |el| {
            el.border_1().border_color(pal.border_strong).bg(pal.bg_subtle)
        })
        .overflow_hidden()
        .on_prepaint(move |bounds, _, _| {
            fb_map.borrow_mut().insert(widget_id, bounds);
        })
        // Compact top drag grip bar: tactile 6-dot grip + card title + active-only status pill
        .child(
            h_flex()
                .id(SharedString::from(format!("ov-drag-handle-{key}")))
                .test_support()
                .h(px(26.))
                .px_2p5()
                .bg(if is_active_this {
                    pal.accent_soft
                } else {
                    pal.bg_subtle
                })
                .border_b_1()
                .border_color(if is_active_this { pal.accent } else { pal.border })
                .justify_between()
                .items_center()
                .cursor_grab()
                .hover(|s| s.bg(pal.bg_hover))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        on_start_reorder(
                            this,
                            widget_id,
                            f32::from(ev.position.x),
                            f32::from(ev.position.y),
                            window,
                            cx,
                        );
                    }),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(render_drag_grip_dots(if is_active_this {
                            pal.accent_text
                        } else {
                            pal.text_3
                        }))
                        .child(
                            div()
                                .text_size(TypeToken::BodyCompact.rem())
                                .line_height(TypeToken::BodyCompact.line_height_rem())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.text_1)
                                .child(widget_id.title()),
                        ),
                )
                .when_some(status_chip, |el, (lbl, solid)| {
                    el.child(
                        div()
                            .px_2()
                            .py(px(1.))
                            .rounded_full()
                            .bg(if solid { pal.accent } else { pal.accent_soft })
                            .text_size(TypeToken::Micro.rem())
                            .line_height(TypeToken::Micro.line_height_rem())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if solid {
                                gpui_kit::rgb(0xffffff).into()
                            } else {
                                pal.accent_text
                            })
                            .child(lbl),
                    )
                }),
        )
        .child(v_flex().flex_1().min_h_0().w_full().child(inner))
        .child(resize_grip(Top, "t"))
        .child(resize_grip(Bottom, "h"))
        .when(!OverviewWidgetLayout::fixed_width(widget_id, include_pie), |el| {
            el.child(resize_grip(Left, "l"))
                .child(resize_grip(Right, "w"))
                .child(resize_grip(TopLeft, "tl"))
                .child(resize_grip(TopRight, "tr"))
                .child(resize_grip(BottomLeft, "bl"))
                .child(resize_grip(BottomRight, "corner"))
        });

    slot.child(frame).into_any_element()
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn build_overview_kpi_strip<V: 'static>(
    vm: &NetFacetViewModel,
    pal: Palette,
    metrics: crate::theme::UiMetrics,
    is_live: bool,
    is_connected: bool,
    today_opt: Option<i32>,
    kpi_available: bool,
    down_bytes: u64,
    up_bytes: u64,
    range_label: &str,
    current_scope: Scope,
    net_short_label: &str,
    tot_val: String,
    tot_unit: &'static str,
    down_val: String,
    down_unit: &'static str,
    up_val: String,
    up_unit: &'static str,
    cur_down_text: &str,
    cur_up_text: &str,
    cx: &mut Context<V>,
    on_open_quota_settings: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
) -> AnyElement {
    let (q_title, q_val, q_unit, q_sub, q_btn_label, q_pct): (
        &'static str,
        String,
        &'static str,
        String,
        &'static str,
        Option<f64>,
    ) = if !is_live {
        if let Some(limit_bytes) = vm
            .data
            .service_settings
            .as_ref()
            .and_then(|s| s.limits.monthly_bytes)
        {
            let used_bytes = down_bytes.saturating_add(up_bytes);
            let pct = (used_bytes as f64 / limit_bytes.max(1) as f64) * 100.0;
            (
                "月度配额",
                format!("{pct:.1}"),
                "%",
                format!(
                    "{} / {}",
                    fmt_size(used_bytes, vm.prefs.size_base),
                    fmt_size(limit_bytes, vm.prefs.size_base)
                ),
                "限额设置 ›",
                Some(pct),
            )
        } else {
            ("月度配额", "未启用".into(), "", "未设置上限".into(), "配置限额 ›", None)
        }
    } else if !is_connected {
        ("月度配额", "—".into(), "", "未连接服务".into(), "前往设置 ›", None)
    } else if let Some(limit) = vm
        .data
        .service_settings
        .as_ref()
        .and_then(|s| s.limits.monthly_bytes)
    {
        if vm.query.overview_period.is_this_month(today_opt) && kpi_available && limit > 0 {
            let used = down_bytes.saturating_add(up_bytes);
            let pct = (used as f64 / limit as f64) * 100.0;
            (
                "本月配额",
                format!("{pct:.1}"),
                "%",
                format!(
                    "{} / {}",
                    fmt_size(used, vm.prefs.size_base),
                    fmt_size(limit, vm.prefs.size_base)
                ),
                "限额设置 ›",
                Some(pct),
            )
        } else {
            let p = fmt_size_parts(limit, vm.prefs.size_base);
            (
                "月度上限",
                p.value,
                p.unit,
                "按月自动重置".into(),
                "调整限额 ›",
                None,
            )
        }
    } else {
        ("月度配额", "未启用".into(), "", "未设置上限".into(), "配置限额 ›", None)
    };

    // Strict Requirement #1: ONLY the explicit button/link inside the quota card navigates to Settings;
    // clicking anywhere else on `ov-quota-card` is a no-op (prevents accidental jumps).
    let quota_card = panel_card(pal)
        .id("ov-quota-card")
        .test_support()
        .relative()
        .flex_1()
        .min_w(px(156.))
        .px(px(metrics.card_pad_x))
        .py(px(metrics.card_pad_y))
        .gap(px(3.))
        .justify_between()
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .text_size(TypeToken::Meta.rem())
                        .line_height(TypeToken::Meta.line_height_rem())
                        .text_color(pal.text_2)
                        .whitespace_nowrap()
                        .child(q_title),
                )
                .child(
                    Button::new("ov-quota-action-btn")
                        .xsmall()
                        .ghost()
                        .px_1p5()
                        .flex_shrink_0()
                        .text_color(pal.accent_text)
                        .child(
                            div()
                                .text_size(TypeToken::Meta.rem())
                                .line_height(TypeToken::Meta.line_height_rem())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(pal.accent_text)
                                .whitespace_nowrap()
                                .child(q_btn_label),
                        )
                        .tooltip("前往设置配置月度流量配额")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            on_open_quota_settings(this, window, cx);
                        })),
                ),
        )
        .child(
            h_flex()
                .gap_1()
                .items_baseline()
                .child(
                    div()
                        .font(mono_font(cx))
                        .text_size(TypeToken::KpiValue.rem())
                        .line_height(TypeToken::KpiValue.line_height_rem())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(pal.text_1)
                        .child(q_val),
                )
                .when(!q_unit.is_empty(), |el| {
                    el.child(
                        div()
                            .font(mono_font(cx))
                            .text_size(TypeToken::BodyCompact.rem())
                            .line_height(TypeToken::BodyCompact.line_height_rem())
                            .text_color(pal.text_2)
                            .child(q_unit),
                    )
                }),
        )
        .when_some(q_pct, |el, pct| {
            el.child(
                div()
                    .absolute()
                    .left(px(metrics.card_pad_x))
                    .right(px(metrics.card_pad_x))
                    .bottom(px(2.))
                    .h(px(3.))
                    .rounded_full()
                    .bg(pal.bar_track)
                    .child(
                        div()
                            .h_full()
                            .w(relative((pct.min(100.0) / 100.0) as f32))
                            .rounded_full()
                            .bg(if pct >= 100.0 { pal.err } else { pal.accent }),
                    ),
            )
        })
        .child(
            div()
                .font(mono_font(cx))
                .text_size(TypeToken::Micro.rem())
                .line_height(TypeToken::Micro.line_height_rem())
                .text_color(pal.text_3)
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(q_sub),
        );

    h_flex()
        .w_full()
        .flex_grow(1.)
        .whitespace_nowrap()
        .items_stretch()
        .gap(px(metrics.section_gap))
        .flex_wrap()
        .child(
            panel_card(pal)
                .flex_1()
                .min_w(px(156.))
                .px(px(metrics.card_pad_x))
                .py(px(metrics.card_pad_y))
                .gap(px(3.))
                .justify_between()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_size(TypeToken::Meta.rem())
                                .line_height(TypeToken::Meta.line_height_rem())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(pal.up)
                                .child("↑ 上传流量"),
                        )
                        .child(ui_icon(IconName::Upload, 13.5, pal.up)),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .items_baseline()
                        .child(
                            div()
                                .font(mono_font(cx))
                                .text_size(TypeToken::KpiValue.rem())
                                .line_height(TypeToken::KpiValue.line_height_rem())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.text_1)
                                .child(up_val),
                        )
                        .child(
                            div()
                                .font(mono_font(cx))
                                .text_size(TypeToken::BodyCompact.rem())
                                .line_height(TypeToken::BodyCompact.line_height_rem())
                                .text_color(pal.text_2)
                                .child(up_unit),
                        ),
                )
                .child(
                    div()
                        .font(mono_font(cx))
                        .text_size(TypeToken::Micro.rem())
                        .line_height(TypeToken::Micro.line_height_rem())
                        .text_color(pal.text_3)
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(format!("实时 {cur_up_text}")),
                ),
        )
        .child(
            panel_card(pal)
                .flex_1()
                .min_w(px(156.))
                .px(px(metrics.card_pad_x))
                .py(px(metrics.card_pad_y))
                .gap(px(3.))
                .justify_between()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_size(TypeToken::Meta.rem())
                                .line_height(TypeToken::Meta.line_height_rem())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(pal.down)
                                .child("↓ 下载流量"),
                        )
                        .child(ui_icon(IconName::Download, 13.5, pal.down)),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .items_baseline()
                        .child(
                            div()
                                .font(mono_font(cx))
                                .text_size(TypeToken::KpiValue.rem())
                                .line_height(TypeToken::KpiValue.line_height_rem())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.text_1)
                                .child(down_val),
                        )
                        .child(
                            div()
                                .font(mono_font(cx))
                                .text_size(TypeToken::BodyCompact.rem())
                                .line_height(TypeToken::BodyCompact.line_height_rem())
                                .text_color(pal.text_2)
                                .child(down_unit),
                        ),
                )
                .child(
                    div()
                        .font(mono_font(cx))
                        .text_size(TypeToken::Micro.rem())
                        .line_height(TypeToken::Micro.line_height_rem())
                        .text_color(pal.text_3)
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(format!("实时 {cur_down_text}")),
                ),
        )
        .child(
            panel_card(pal)
                .flex_1()
                .min_w(px(156.))
                .px(px(metrics.card_pad_x))
                .py(px(metrics.card_pad_y))
                .gap(px(3.))
                .justify_between()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(TypeToken::Meta.rem())
                                .line_height(TypeToken::Meta.line_height_rem())
                                .text_color(pal.text_2)
                                .child(format!("{range_label}总流量")),
                        )
                        .child(ui_icon(IconName::Activity, 13.5, pal.accent)),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .items_baseline()
                        .child(
                            div()
                                .font(mono_font(cx))
                                .text_size(TypeToken::KpiValue.rem())
                                .line_height(TypeToken::KpiValue.line_height_rem())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.text_1)
                                .child(tot_val),
                        )
                        .child(
                            div()
                                .font(mono_font(cx))
                                .text_size(TypeToken::BodyCompact.rem())
                                .line_height(TypeToken::BodyCompact.line_height_rem())
                                .text_color(pal.text_2)
                                .child(tot_unit),
                        ),
                )
                .child(
                    div()
                        .text_size(TypeToken::Micro.rem())
                        .line_height(TypeToken::Micro.line_height_rem())
                        .text_color(pal.text_3)
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(format!("{} · {}", scope_label(current_scope), net_short_label)),
                ),
        )
        .child(quota_card)
        .into_any_element()
}

fn render_non_app_scope_card(
    vm: &NetFacetViewModel,
    demo_dataset: Option<&HistoryDataset>,
    current_scope: Scope,
    pal: Palette,
    mono: gpui_kit::Font,
    is_live: bool,
    is_connected: bool,
    iface_scroll: &ScrollHandle,
) -> impl IntoElement {
    let metrics = vm.prefs.metrics();
    if current_scope == Scope::Unattributed {
        let (rx, tx, avail_note) = if let Some(ds) = demo_dataset {
            (ds.total_rx, ds.total_tx, "系统底层或无法识别归属进程的流量汇总。")
        } else if !is_connected {
            (0, 0, "未连接后台服务，暂无统计数据。")
        } else if let Some(res) = vm.data.matching_overview_trend(&vm.query) {
            match res.summary.net.availability {
                Availability::Disabled => (0, 0, "当前口径已停止采集。"),
                Availability::NoData => (0, 0, "当前时段暂无未归属流量。"),
                _ => (
                    res.summary.net.bytes.rx,
                    res.summary.net.bytes.tx,
                    "系统底层或无法识别归属进程的流量汇总。",
                ),
            }
        } else {
            (0, 0, "正在加载未归属流量…")
        };
        return panel_card(pal)
            .id("ov-non-app-scope-card")
            .test_support()
            .aria_label("unattributed-no-app-pie")
            .w_full()
            .px(px(metrics.card_pad_x))
            .py(px(metrics.card_pad_y))
            .gap_2()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(card_title("未归属流量汇总", pal))
                    .child(
                        div()
                            .text_size(TypeToken::Meta.rem())
                            .line_height(TypeToken::Meta.line_height_rem())
                            .text_color(pal.text_3)
                            .child("汇总统计"),
                    ),
            )
            .child(
                div()
                    .text_size(TypeToken::BodyCompact.rem())
                    .line_height(TypeToken::BodyCompact.line_height_rem())
                    .text_color(pal.text_2)
                    .child(avail_note),
            )
            .when(rx.saturating_add(tx) > 0, |el| {
                el.child(
                    h_flex()
                        .gap_6()
                        .font(mono.clone())
                        .text_size(TypeToken::Body.rem())
                        .line_height(TypeToken::Body.line_height_rem())
                        .child(
                            div()
                                .text_color(pal.up)
                                .child(format!("↑ 上传 {}", fmt_size(tx, vm.prefs.size_base))),
                        )
                        .child(
                            div()
                                .text_color(pal.down)
                                .child(format!("↓ 下载 {}", fmt_size(rx, vm.prefs.size_base))),
                        )
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.text_1)
                                .child(format!(
                                    "总计 {}",
                                    fmt_size(rx.saturating_add(tx), vm.prefs.size_base)
                                )),
                        ),
                )
            });
    }

    // Physical or Virtual interface ranking (never fabricates an app pie chart!)
    let iface_rows: Vec<(String, u64, u64)> =
        if let Some(comp) = vm.data.matching_overview_composition(&vm.query) {
        comp.page
            .rows
            .iter()
            .filter(|r| matches!(r.amount.availability, Availability::Complete | Availability::Partial))
            .filter(|r| r.amount.bytes.total() > 0)
            .take(10)
            .map(|r| {
                (
                    r.label.clone().unwrap_or_else(|| "未知接口".into()),
                    r.amount.bytes.rx,
                    r.amount.bytes.tx,
                )
            })
            .collect()
    } else if !is_live {
        demo_dataset
            .map(|ds| {
                ds.items
                    .iter()
                    .take(10)
                    .map(|i| (i.label.clone(), i.rx, i.tx))
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let max_tot = iface_rows
        .iter()
        .map(|(_, rx, tx)| rx.saturating_add(*tx))
        .max()
        .unwrap_or(1)
        .max(1);

    panel_card(pal)
        .id("ov-non-app-scope-card")
        .test_support()
        .aria_label(if current_scope == Scope::Virtual {
            "virtual-no-app-pie"
        } else {
            "physical-no-app-pie"
        })
        .size_full()
        .px(px(metrics.card_pad_x))
        .py(px(metrics.card_pad_y))
        .gap_2()
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(card_title(
                    if current_scope == Scope::Virtual {
                        "虚拟接口排行"
                    } else {
                        "物理接口排行"
                    },
                    pal,
                ))
                .child(
                    div()
                        .text_size(TypeToken::Meta.rem())
                        .line_height(TypeToken::Meta.line_height_rem())
                        .text_color(pal.text_3)
                        .child("按网卡接口统计"),
                ),
        )
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(
                    v_flex()
                        .id(("ov-non-app-scroll", current_scope as usize))
                        .test_support()
                        .size_full()
                        .overflow_y_scroll()
                        .restrict_scroll_to_axis()
                        .track_scroll(iface_scroll)
                        .when(iface_rows.is_empty(), |el| {
                            el.child(
                                div()
                                    .py_4()
                                    .text_size(TypeToken::Body.rem())
                                    .line_height(TypeToken::Body.line_height_rem())
                                    .text_color(pal.text_3)
                                    .child(if is_live && !is_connected {
                                        "未连接后台服务，暂无接口统计数据"
                                    } else if is_live
                                        && vm.data.matching_overview_composition(&vm.query).is_none()
                                    {
                                        "正在加载接口流量分布…"
                                    } else {
                                        "当前时段暂无接口流量记录"
                                    }),
                            )
                        })
                        .children(iface_rows.into_iter().map(|(name, rx, tx)| {
                            let tot = rx.saturating_add(tx);
                            let frac = (tot as f32 / max_tot as f32).clamp(0.0, 1.0);
                            h_flex()
                                .min_h(px(metrics.table_row_h))
                                .px_2()
                                .py_1p5()
                                .border_b_1()
                                .border_color(pal.border)
                                .justify_between()
                                .items_center()
                                .gap_3()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_1()
                                        .child(
                                            div()
                                                .overflow_hidden()
                                                .text_ellipsis()
                                                .whitespace_nowrap()
                                                .text_size(TypeToken::BodyCompact.rem())
                                                .line_height(TypeToken::BodyCompact.line_height_rem())
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(pal.text_1)
                                                .child(name),
                                        )
                                        .child(
                                            div()
                                                .w(px(148.))
                                                .max_w_full()
                                                .h(px(3.5))
                                                .rounded_full()
                                                .bg(pal.bar_track)
                                                .child(
                                                    div()
                                                        .h_full()
                                                        .w(relative(frac))
                                                        .rounded_full()
                                                        .bg(pal.accent),
                                                ),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .gap_3()
                                        .items_center()
                                        .font(mono.clone())
                                        .text_size(TypeToken::Meta.rem())
                                        .line_height(TypeToken::Meta.line_height_rem())
                                        .child(
                                            div()
                                                .text_color(pal.up)
                                                .child(format!(
                                                    "↑ {}",
                                                    fmt_size(tx, vm.prefs.size_base)
                                                )),
                                        )
                                        .child(
                                            div()
                                                .text_color(pal.down)
                                                .child(format!(
                                                    "↓ {}",
                                                    fmt_size(rx, vm.prefs.size_base)
                                                )),
                                        )
                                        .child(
                                            div()
                                                .w(px(78.))
                                                .text_right()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(pal.text_1)
                                                .child(fmt_size(tot, vm.prefs.size_base)),
                                        ),
                                )
                        })),
                )
                .child(ScrollableMask::new(Axis::Vertical, iface_scroll)),
        )
}

fn slice_display_name(slice: &OverviewAppSlice, other_tail_count: usize) -> String {
    if slice.is_other && other_tail_count > 0 {
        format!("其他应用（其余 {other_tail_count} 项）")
    } else {
        slice.name.clone()
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn build_overview_ranking_and_pie_cards<V: OverviewPieHoverCheck + 'static>(
    vm: &NetFacetViewModel,
    breakdown: &OverviewAppBreakdown,
    range_label: &str,
    pal: Palette,
    icon_cache: &Rc<RefCell<ExeIconCache>>,
    pie_panel: &Entity<OverviewPiePanel>,
    ranking_scroll: &ScrollHandle,
    cx: &mut Context<V>,
    handlers: &OverviewHandlers<V>,
) -> (AnyElement, AnyElement) {
    let hovered_key = vm
        .view
        .overview_pie_hovered
        .filter(|k| breakdown.slices.iter().any(|s| s.slice_key() == *k));
    let selected_key = vm.view.overview_pie_selected;
    let metrics = vm.prefs.metrics();

    // Left Card: App Ranking (max 20 named apps + optional Other tail + separate Unknown, inner scroll)
    let local_choice = |id: &'static str, label: &'static str, scope: Scope| {
        let select = handlers.on_breakdown_scope.clone();
        Button::new(id)
            .xsmall()
            .ghost()
            .label(label)
            .when(breakdown.scope == scope, |button| button.primary())
            .on_click(cx.listener(move |this, _, window, cx| {
                select(this, scope, window, cx);
            }))
    };
    let ranking_card = panel_card(pal)
        .size_full()
        .px(px(metrics.card_pad_x))
        .py(px(metrics.card_pad_y))
        .gap_2()
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(card_title(
                            if vm.query.overview_scope == Scope::Proxy {
                                "代理核心排行"
                            } else {
                                "应用排行"
                            },
                            pal,
                        ))
                        .when(vm.query.overview_scope == Scope::App, |el| {
                            el.child(
                                segmented_bar(pal)
                                    .child(local_choice("ov-view-app-scope", "常规应用", Scope::App))
                                    .child(local_choice("ov-view-proxy-scope", "代理核心", Scope::Proxy)),
                            )
                        }),
                )
                .when(breakdown.state == OverviewPieState::Ready, |el| {
                    let count_text = if breakdown.unknown_total_bytes() > 0 {
                        format!(
                            "共 {} 个应用（含未知归属）· {}",
                            breakdown.total_app_count,
                            fmt_size(breakdown.total_bytes, vm.prefs.size_base)
                        )
                    } else {
                        format!(
                            "共 {} 个应用 · {}",
                            breakdown.total_app_count,
                            fmt_size(breakdown.total_bytes, vm.prefs.size_base)
                        )
                    };
                    el.child(
                        div()
                            .font(mono_font(cx))
                            .text_size(TypeToken::Meta.rem())
                            .line_height(TypeToken::Meta.line_height_rem())
                            .text_color(pal.text_3)
                            .child(count_text),
                    )
                }),
        )
        .child(match &breakdown.state {
            OverviewPieState::Unavailable(msg) => div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_size(TypeToken::Body.rem())
                .line_height(TypeToken::Body.line_height_rem())
                .text_color(pal.text_3)
                .child(msg.clone())
                .into_any_element(),
            OverviewPieState::Disabled => div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_size(TypeToken::Body.rem())
                .line_height(TypeToken::Body.line_height_rem())
                .text_color(pal.text_3)
                .child("当前口径已停止采集")
                .into_any_element(),
            OverviewPieState::NoData | OverviewPieState::UnsupportedScope => {
                let unknown_tot = breakdown.unknown_total_bytes();
                let msg = if unknown_tot > 0 {
                    format!(
                        "无已归属应用流量（未知归属 {}）",
                        fmt_size(unknown_tot, vm.prefs.size_base)
                    )
                } else {
                    "当前时段暂无应用流量".to_string()
                };
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(TypeToken::Body.rem())
                    .line_height(TypeToken::Body.line_height_rem())
                    .text_color(pal.text_3)
                    .child(msg)
                    .into_any_element()
            }
            OverviewPieState::Ready => {
                let max_bytes = breakdown
                    .slices
                    .iter()
                    .map(|s| s.total_bytes)
                    .max()
                    .unwrap_or(1)
                    .max(1);
                let tail_count = breakdown.other_tail_count;
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("ov-ranking-scroll")
                            .test_support()
                            .size_full()
                            .overflow_y_scroll()
                            .restrict_scroll_to_axis()
                            .track_scroll(ranking_scroll)
                            .child(
                                v_flex()
                                    .w_full()
                                    .children(breakdown.slices.iter().enumerate().map(|(ix, slice)| {
                                let color = pal.pie_slice_color(
                                    slice.color_index,
                                    slice.is_other,
                                    slice.is_unknown,
                                );
                                let slice_key = slice.slice_key();
                                let is_hovered = hovered_key == Some(slice_key);
                                let is_selected = selected_key == Some(slice_key);
                                let frac =
                                    (slice.total_bytes as f32 / max_bytes as f32).clamp(0.0, 1.0);
                                let cb_hover = handlers.on_hover_pie_slice.clone();
                                let display_name = slice_display_name(slice, tail_count);
                                let icon_el = if slice.is_unknown {
                                    div()
                                        .w(px(20.))
                                        .h(px(20.))
                                        .rounded(px(4.))
                                        .bg(pal.bg_subtle)
                                        .border_1()
                                        .border_color(pal.border)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(ui_icon(IconName::Info, 13.0, pal.text_3))
                                        .into_any_element()
                                } else if slice.is_other {
                                    div()
                                        .w(px(20.))
                                        .h(px(20.))
                                        .rounded(px(4.))
                                        .bg(pal.bg_subtle)
                                        .border_1()
                                        .border_color(pal.border)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(ui_icon(IconName::Ellipsis, 13.0, pal.text_3))
                                        .into_any_element()
                                } else if let Some(icon) = slice.exe_path.as_deref().and_then(
                                    |path| match icon_cache.borrow_mut().lookup_for_render(path) {
                                        IconLookup::Hit(img_opt) => img_opt,
                                        _ => None,
                                    },
                                ) {
                                    img(icon)
                                        .w(px(20.))
                                        .h(px(20.))
                                        .rounded(px(4.))
                                        .into_any_element()
                                } else {
                                    div()
                                        .w(px(20.))
                                        .h(px(20.))
                                        .rounded(px(4.))
                                        .bg(pal.bg_subtle)
                                        .border_1()
                                        .border_color(pal.border)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(ui_icon(IconName::Layers, 13.0, pal.text_3))
                                        .into_any_element()
                                };

                                let row_id: gpui_kit::ElementId = match slice.app_id {
                                    Some(app_id) => ("ov-rank", app_id as u64).into(),
                                    None => ("ov-rank-other", ix as u64).into(),
                                };

                                let mut row = h_flex()
                                    .id(row_id)
                                    .test_support()
                                    .min_h(px(vm.prefs.metrics().table_row_h))
                                    .px_2()
                                    .py(px(3.))
                                    .rounded(px(6.))
                                    .border_b_1()
                                    .border_color(pal.border)
                                    .when(is_selected, |el| {
                                        el.bg(pal.bg_selected).border_l_2().border_color(color)
                                    })
                                    .when(!is_selected && is_hovered, |el| el.bg(pal.bg_hover))
                                    .justify_between()
                                    .items_center()
                                    .gap_2()
                                    .on_hover(cx.listener(
                                        move |this, entered: &bool, window, cx| {
                                            if *entered {
                                                cb_hover(this, Some(slice_key), None, window, cx);
                                            } else if this.vm_pie_hovered_matches(slice_key) {
                                                cb_hover(this, None, None, window, cx);
                                            }
                                        },
                                    ))
                                    .child(
                                        h_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap_2()
                                            .items_center()
                                            .child(
                                                div().w(px(8.)).h(px(8.)).rounded_full().bg(color),
                                            )
                                            .child(icon_el)
                                            .child(
                                                v_flex()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .gap_0p5()
                                                    .child(
                                                        div()
                                                            .overflow_hidden()
                                                            .text_ellipsis()
                                                            .whitespace_nowrap()
                                                            .text_size(TypeToken::BodyCompact.rem())
                                                            .line_height(TypeToken::BodyCompact.line_height_rem())
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(pal.text_1)
                                                            .child(display_name),
                                                    )
                                                    .child(
                                                        div()
                                                            .w(px(124.))
                                                            .h(px(3.))
                                                            .rounded_full()
                                                            .bg(pal.bar_track)
                                                            .child(
                                                                div()
                                                                    .h_full()
                                                                    .w(relative(frac))
                                                                    .rounded_full()
                                                                    .bg(color),
                                                            ),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        v_flex()
                                            .flex_shrink_0()
                                            .items_end()
                                            .child(
                                                div()
                                                    .font(mono_font(cx))
                                                    .text_size(TypeToken::BodyCompact.rem())
                                                    .line_height(TypeToken::BodyCompact.line_height_rem())
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(pal.text_1)
                                                    .child(fmt_size(
                                                        slice.total_bytes,
                                                        vm.prefs.size_base,
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .font(mono_font(cx))
                                                    .text_size(TypeToken::Micro.rem())
                                                    .line_height(TypeToken::Micro.line_height_rem())
                                                    .text_color(pal.text_3)
                                                    .child(format!("{:.1}%", slice.share * 100.0)),
                                            ),
                                    );

                                if let Some(app_id) = slice.app_id {
                                    let cb_sel = handlers.on_select_app.clone();
                                    let cb_open = handlers.on_select_app.clone();
                                    row = row.cursor_pointer().on_click(cx.listener(
                                        move |this, ev: &gpui_kit::ClickEvent, window, cx| {
                                            if ev.click_count() >= 2 {
                                                cb_open(this, app_id, true, window, cx);
                                            } else {
                                                cb_sel(this, app_id, false, window, cx);
                                            }
                                        },
                                    ));
                                } else {
                                    let cb_slice = handlers.on_select_pie_slice.clone();
                                    row = row.cursor_pointer().on_click(cx.listener(
                                        move |this, _ev: &gpui_kit::ClickEvent, window, cx| {
                                            cb_slice(this, slice_key, window, cx);
                                        },
                                    ));
                                }
                                row
                            })),
                    ),
                )
                .child(ScrollableMask::new(Axis::Vertical, ranking_scroll))
                .into_any_element()
            }
        })
        .into_any_element();

    // Right Card: Interactive Donut/Pie Chart with permanent leader labels (zero hover popups)
    let pie_card = panel_card(pal)
        .size_full()
        .px(px(metrics.card_pad_x))
        .py(px(metrics.card_pad_y))
        .gap_1()
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .gap_2()
                .child(card_title("应用占比", pal))
                .child(
                    div()
                        .text_size(TypeToken::Meta.rem())
                        .line_height(TypeToken::Meta.line_height_rem())
                        .text_color(pal.text_3)
                        .child(format!(
                            "{} · {}",
                            scope_label(breakdown.scope),
                            range_label
                        )),
                ),
        )
        .child(match &breakdown.state {
            OverviewPieState::Unavailable(msg) => v_flex()
                .id("ov-app-pie-empty")
                .test_support()
                .aria_label("unavailable")
                .flex_1()
                .min_h(px(120.))
                .items_center()
                .justify_center()
                .gap_2()
                .child(ui_icon(IconName::ChartPie, 28.0, pal.text_3))
                .child(
                    div()
                        .text_size(TypeToken::Body.rem())
                        .line_height(TypeToken::Body.line_height_rem())
                        .text_color(pal.text_3)
                        .child(msg.clone()),
                )
                .into_any_element(),
            OverviewPieState::Disabled => v_flex()
                .id("ov-app-pie-empty")
                .test_support()
                .aria_label("disabled")
                .flex_1()
                .min_h(px(120.))
                .items_center()
                .justify_center()
                .gap_2()
                .child(ui_icon(IconName::Ban, 28.0, pal.text_3))
                .child(
                    div()
                        .text_size(TypeToken::Body.rem())
                        .line_height(TypeToken::Body.line_height_rem())
                        .text_color(pal.text_3)
                        .child("当前口径已停止采集"),
                )
                .into_any_element(),
            OverviewPieState::NoData | OverviewPieState::UnsupportedScope => {
                let unknown_tot = breakdown.unknown_total_bytes();
                let msg = if unknown_tot > 0 {
                    format!(
                        "无已归属应用流量（未知归属 {}）",
                        fmt_size(unknown_tot, vm.prefs.size_base)
                    )
                } else {
                    "当前时段无应用流量".to_string()
                };
                v_flex()
                    .id("ov-app-pie-empty")
                    .test_support()
                    .aria_label("no-data")
                    .flex_1()
                    .min_h(px(120.))
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(ui_icon(IconName::ChartPie, 28.0, pal.text_3))
                    .child(
                        div()
                            .text_size(TypeToken::Body.rem())
                            .line_height(TypeToken::Body.line_height_rem())
                            .text_color(pal.text_3)
                            .child(msg),
                    )
                    .into_any_element()
            }
            OverviewPieState::Ready => div()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(pie_panel.clone().cached(gpui_kit::StyleRefinement::default().size_full().min_h(px(104.))))
                .into_any_element(),
        })
        .into_any_element();

    (ranking_card, pie_card)
}

/// Trait implemented by `NetFacetApp` so hover-out only clears the pie hover if it still points
/// to the same slice (avoiding flicker when moving directly between adjacent ranking rows).
pub trait OverviewPieHoverCheck {
    fn vm_pie_hovered_matches(&self, key: OverviewSliceKey) -> bool;
}

/// Branded, factual About page with centered balanced width, honest version/service/
/// update/license status, and direct folder-open shortcuts (zero implementation jargon).
pub fn render_about_page<V: 'static>(
    vm: &NetFacetViewModel,
    pal: Palette,
    cx: &mut Context<V>,
    on_open_dir: Rc<dyn Fn(&mut V, String, &mut Window, &mut Context<V>)>,
) -> impl IntoElement {
    let app_version = env!("CARGO_PKG_VERSION");
    let svc_version = match &vm.data.connection {
        ServiceConnectionState::Connected(info) => format!("v{} · 运行中", info.service_version),
        ServiceConnectionState::Connecting => "正在连接…".to_string(),
        ServiceConnectionState::Disconnected { .. } => "未连接".to_string(),
        ServiceConnectionState::DemoMode => "演示模式".to_string(),
    };
    let brand_img = brand_icon_large().map(|icon| {
        img(icon)
            .w(px(56.))
            .h(px(56.))
            .rounded(px(12.))
            .into_any_element()
    });

    let local_app_dir = std::env::var("LOCALAPPDATA")
        .map(|base| format!(r"{base}\NetFacet"))
        .unwrap_or_else(|_| r"%LocalAppData%\NetFacet".to_string());
    let service_data_dir = r"C:\ProgramData\NetFacet".to_string();

    let mono = mono_font(cx);
    let info_row = |id: Option<&'static str>,
                    aria: Option<&'static str>,
                    label: &'static str,
                    val: String,
                    is_last: bool| {
        let row = h_flex()
            .px_4()
            .py_3()
            .when(!is_last, |el| el.border_b_1().border_color(pal.border))
            .justify_between()
            .items_center()
            .gap_4()
            .child(
                div()
                    .text_size(TypeToken::Body.rem())
                    .line_height(TypeToken::Body.line_height_rem())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(pal.text_1)
                    .child(label),
            )
            .child(
                div()
                    .text_size(TypeToken::BodyCompact.rem())
                    .line_height(TypeToken::BodyCompact.line_height_rem())
                    .text_color(pal.text_2)
                    .child(val),
            );
        if let Some(id_str) = id {
            let mut stateful = row.id(id_str).test_support();
            if let Some(a) = aria {
                stateful = stateful.aria_label(a);
            }
            stateful.into_any_element()
        } else {
            row.into_any_element()
        }
    };

    let dir_row = |btn_id: &'static str,
                   label: &'static str,
                   display_path: &'static str,
                   target_path: String,
                   is_last: bool,
                   cx: &mut Context<V>| {
        let cb = on_open_dir.clone();
        h_flex()
            .px_4()
            .py_3()
            .when(!is_last, |el| el.border_b_1().border_color(pal.border))
            .justify_between()
            .items_center()
            .gap_4()
            .flex_wrap()
            .child(
                div()
                    .text_size(TypeToken::Body.rem())
                    .line_height(TypeToken::Body.line_height_rem())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(pal.text_1)
                    .child(label),
            )
            .child(
                h_flex()
                    .gap_2p5()
                    .items_center()
                    .child(
                        div()
                            .font(mono.clone())
                            .text_size(TypeToken::Meta.rem())
                            .line_height(TypeToken::Meta.line_height_rem())
                            .text_color(pal.text_2)
                            .child(display_path),
                    )
                    .child(
                        Button::new(btn_id)
                            .small()
                            .ghost()
                            .border_1()
                            .border_color(pal.border)
                            .bg(pal.bg_subtle)
                            .label("打开目录")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cb(this, target_path.clone(), window, cx);
                            })),
                    ),
            )
    };

    div()
        .id("about-scroll-root")
        .size_full()
        .bg(pal.bg_canvas)
        .flex()
        .flex_col()
        .overflow_y_scroll()
        .restrict_scroll_to_axis()
        .child(
            div()
                .w_full()
                .flex()
                .justify_center()
                .px_6()
                .py_5()
                .child(
                    v_flex()
                        .id("about-content-wrap")
                        .test_support()
                        .w_full()
                        .max_w(px(840.))
                        .gap_4()
                        .child(page_title("关于", pal))
                        .child(
                            panel_card(pal).p_4().child(
                                h_flex()
                                    .gap_4()
                                    .items_center()
                                    .children(brand_img)
                                    .child(
                                        v_flex()
                                            .gap_1()
                                            .child(
                                                h_flex()
                                                    .gap_2p5()
                                                    .items_baseline()
                                                    .child(
                                                        div()
                                                            .text_size(TypeToken::KpiValue.rem())
                                                            .line_height(TypeToken::KpiValue.line_height_rem())
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(pal.text_1)
                                                            .child("NetFacet"),
                                                    )
                                                    .child(
                                                        div()
                                                            .px_2()
                                                            .py(px(1.))
                                                            .rounded_full()
                                                            .bg(pal.accent_soft)
                                                            .font(mono.clone())
                                                            .text_size(TypeToken::Meta.rem())
                                                            .line_height(TypeToken::Meta.line_height_rem())
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(pal.accent_text)
                                                            .child(format!("v{app_version}")),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_size(TypeToken::Body.rem())
                                                    .line_height(TypeToken::Body.line_height_rem())
                                                    .text_color(pal.text_2)
                                                    .child("Windows 原生桌面网络监控工具"),
                                            ),
                                    ),
                            ),
                        )
                        .child(
                            v_flex()
                                .gap_1p5()
                                .child(
                                    div()
                                        .px_1()
                                        .text_size(TypeToken::Meta.rem())
                                        .line_height(TypeToken::Meta.line_height_rem())
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(pal.text_3)
                                        .child("版本与运行状态"),
                                )
                                .child(
                                    panel_card(pal)
                                        .overflow_hidden()
                                        .child(info_row(
                                            None,
                                            None,
                                            "后台服务（NetFacetService）",
                                            svc_version,
                                            false,
                                        ))
                                        .child(info_row(
                                            Some("about-update-source"),
                                            Some("更新源未配置"),
                                            "软件更新",
                                            "暂未配置".into(),
                                            false,
                                        ))
                                        .child(info_row(
                                            None,
                                            None,
                                            "开源许可",
                                            env!("CARGO_PKG_LICENSE").into(),
                                            true,
                                        )),
                                ),
                        )
                        .child(
                            v_flex()
                                .gap_1p5()
                                .child(
                                    div()
                                        .px_1()
                                        .text_size(TypeToken::Meta.rem())
                                        .line_height(TypeToken::Meta.line_height_rem())
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(pal.text_3)
                                        .child("数据与日志目录"),
                                )
                                .child(
                                    panel_card(pal)
                                        .overflow_hidden()
                                        .child(dir_row(
                                            "about-open-service-dir",
                                            "后台服务数据与日志",
                                            r"C:\ProgramData\NetFacet\",
                                            service_data_dir,
                                            false,
                                            cx,
                                        ))
                                        .child(dir_row(
                                            "about-open-app-dir",
                                            "应用配置与日志",
                                            r"%LocalAppData%\NetFacet\",
                                            local_app_dir,
                                            true,
                                            cx,
                                        )),
                                ),
                        ),
                ),
        )
}

pub struct DetailPanelHandlers<V: 'static> {
    pub on_toggle_lock: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_close: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_view_connections: Rc<dyn Fn(&mut V, Id, &mut Window, &mut Context<V>)>,
    pub on_edit_app_rule: Rc<dyn Fn(&mut V, AppIdentity, &mut Window, &mut Context<V>)>,
    pub on_create_firewall: Rc<dyn Fn(&mut V, AppIdentity, &mut Window, &mut Context<V>)>,
    pub on_open_location: Rc<dyn Fn(&mut V, String, &mut Window, &mut Context<V>)>,
    pub on_rename_device: Rc<dyn Fn(&mut V, DeviceRow, &mut Window, &mut Context<V>)>,
    pub on_merge_device: Rc<dyn Fn(&mut V, DeviceRow, &mut Window, &mut Context<V>)>,
    pub on_remove_device: Rc<dyn Fn(&mut V, DeviceRow, &mut Window, &mut Context<V>)>,
    pub on_copied: Rc<dyn Fn(&mut V, String, &mut Context<V>)>,
}

/// Strictly isolated Right Details panel (never displayed on Settings/About; respects `detail.locked`).
/// Automatically renders as a shadow slide-over drawer when `is_overlay_drawer` is true on narrow viewports.
pub fn render_detail_panel<V: 'static>(
    vm: &NetFacetViewModel,
    pal: Palette,
    icon_cache: &Rc<RefCell<ExeIconCache>>,
    is_overlay_drawer: bool,
    cx: &mut Context<V>,
    handlers: DetailPanelHandlers<V>,
) -> Option<gpui_kit::AnyElement> {
    if !vm.view.detail.open || matches!(vm.view.active_tab, NavTab::Settings | NavTab::About) {
        return None;
    }
    let target = vm.view.detail.target.as_ref()?;
    let locked = vm.view.detail.locked;
    let metrics = vm.prefs.metrics();
    let ctx_label = vm
        .view
        .detail
        .source_ctx
        .as_ref()
        .map(|c| format!("{} · {}", c.period_label, c.network_label))
        .unwrap_or_else(|| "当前累计".into());
    let tz_offset_min = vm
        .data
        .history_timezone
        .as_ref()
        .and_then(|tz| tz.offset_minutes(vm.data.now_ms).ok())
        .unwrap_or(480);

    let body = match target {
        DetailTarget::App { app_id } | DetailTarget::Process { app_id, .. } => {
            render_detail_app_body(
                vm,
                target,
                *app_id,
                ctx_label,
                tz_offset_min,
                pal,
                icon_cache,
                cx,
                &handlers,
            )?
        }
        DetailTarget::Device { device_id, mac } => {
            render_detail_device_body(vm, *device_id, mac, tz_offset_min, pal, cx, &handlers)
        }
    };

    let on_lock = handlers.on_toggle_lock.clone();
    let on_close = handlers.on_close.clone();

    let panel_w = if is_overlay_drawer {
        vm.view.detail_width.clamp(276.0, 360.0)
    } else {
        vm.view.detail_width
    };

    Some(
        v_flex()
            .id("detail-panel")
            .test_support()
            .aria_label(if is_overlay_drawer { "overlay" } else { "docked" })
            .w(px(panel_w))
            .h_full()
            .bg(pal.bg_sidebar)
            .border_l_1()
            .border_color(if is_overlay_drawer {
                pal.border_strong
            } else {
                pal.border
            })
            .when(is_overlay_drawer, |el| el.shadow_lg())
            .child(
                h_flex()
                    .h(px(metrics.titlebar_h + 2.0))
                    .px_3()
                    .border_b_1()
                    .border_color(pal.border)
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(section_title("详情", pal))
                            .when(locked, |el| {
                                el.child(
                                    div()
                                        .px_1p5()
                                        .py(px(1.))
                                        .rounded_full()
                                        .bg(pal.accent_soft)
                                        .text_size(TypeToken::Micro.rem())
                                        .text_color(pal.accent_text)
                                        .child("已锁定"),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("detail-lock")
                                    .xsmall()
                                    .ghost()
                                    .label(if locked { "解锁" } else { "锁定" })
                                    .when(locked, |b| b.primary())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        on_lock(this, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("detail-close")
                                    .xsmall()
                                    .ghost()
                                    .label("×")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        on_close(this, window, cx);
                                    })),
                            ),
                    ),
            )
            .child(body)
            .into_any_element(),
    )
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn render_detail_app_body<V: 'static>(
    vm: &NetFacetViewModel,
    target: &DetailTarget,
    app_id: Id,
    ctx_label: String,
    tz_offset_min: i32,
    pal: Palette,
    icon_cache: &Rc<RefCell<ExeIconCache>>,
    cx: &mut Context<V>,
    handlers: &DetailPanelHandlers<V>,
) -> Option<AnyElement> {
    let row = vm
        .data
        .apps
        .iter()
        .find(|a| a.app.id == app_id)
        .or_else(|| {
            vm.data
                .apps_proxy_rows
                .as_deref()
                .and_then(|rows| rows.iter().find(|a| a.app.id == app_id))
        })?;
    let ctx_label = if row.rule.flags.is_proxy_core {
        format!("{ctx_label} · 代理口径")
    } else {
        ctx_label
    };
    let aid = row.app.id;
    let app_ident = row.app.clone();
    let app_ident_fw = row.app.clone();
    let exe_opt = row.app.exe_path.clone();
    let clean_path_opt: Option<String> = row
        .app
        .exe_path
        .as_deref()
        .map(clean_display_path)
        .or_else(|| row.app.msix_key.clone());

    let pid_info = match target {
        DetailTarget::Process {
            pid,
            start_time_utc,
            ..
        } => Some((
            *pid,
            format!(
                "PID {pid} · 启动 {}",
                netfacet_view_logic::pages_logic::fmt_process_start_time(
                    *start_time_utc,
                    tz_offset_min
                )
            ),
        )),
        _ => None,
    };

    let icon_el = row
        .app
        .exe_path
        .as_deref()
        .and_then(|path| match icon_cache.borrow_mut().lookup_for_render(path) {
            IconLookup::Hit(img_opt) => img_opt,
            _ => None,
        })
        .map(|icon| {
            img(icon)
                .w(px(26.))
                .h(px(26.))
                .rounded(px(5.))
                .flex_shrink_0()
                .into_any_element()
        })
        .unwrap_or_else(|| {
            div()
                .w(px(26.))
                .h(px(26.))
                .rounded(px(5.))
                .flex_shrink_0()
                .bg(pal.bg_subtle)
                .border_1()
                .border_color(pal.border)
                .flex()
                .items_center()
                .justify_center()
                .child(ui_icon(IconName::Layers, 15.0, pal.text_3))
                .into_any_element()
        });

    let mut rule_tags: Vec<(&'static str, bool)> = Vec::new();
    if row.rule.flags.is_proxy_core {
        rule_tags.push(("代理核心", true));
    }
    if row.rule.flags.exclude_from_app_total {
        rule_tags.push(("已排除汇总", false));
    }
    if row.rule.flags.hide_from_ranking {
        rule_tags.push(("已隐藏排行", false));
    }
    if row.rule.flags.disable_app_capture {
        rule_tags.push(("停止采集", false));
    }

    let rate_summary = row
        .rate
        .map(|r| {
            format!(
                "↑ {} · ↓ {}",
                fmt_rate(r.tx_bytes_per_sec, vm.prefs.rate_unit),
                fmt_rate(r.rx_bytes_per_sec, vm.prefs.rate_unit)
            )
        })
        .unwrap_or_else(|| "—".into());
    let stats_copy_payload = format!(
        "{} | 累计上传 {} · 累计下载 {} · 实时 {}",
        row.app.display_name,
        fmt_size(row.total.bytes.tx, vm.prefs.size_base),
        fmt_size(row.total.bytes.rx, vm.prefs.size_base),
        rate_summary
    );

    let actions_bar = render_detail_app_actions(aid, app_ident, app_ident_fw, exe_opt, pal, cx, handlers);
    let hosts_sec = render_detail_app_hosts(aid, vm, pal, cx, handlers.on_copied.clone());

    Some(
        v_flex()
            .id("detail-app-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .restrict_scroll_to_axis()
            .p_3()
            .gap_2p5()
            // Compact Header: icon + single-line name + copy + single-line clean path + copy
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(icon_el)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_size(TypeToken::SectionTitle.rem())
                                    .line_height(TypeToken::SectionTitle.line_height_rem())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text_1)
                                    .child(row.app.display_name.clone()),
                            )
                            .child(copy_icon_btn(
                                "detail-copy-name",
                                "复制应用名称",
                                row.app.display_name.clone(),
                                format!("已复制 {}", row.app.display_name),
                                pal,
                                cx,
                                handlers.on_copied.clone(),
                            )),
                    )
                    .when_some(clean_path_opt, |el, clean_path| {
                        el.child(
                            h_flex()
                                .items_center()
                                .gap_1()
                                .px_2()
                                .py(px(4.))
                                .rounded(px(5.))
                                .bg(pal.bg_subtle)
                                .border_1()
                                .border_color(pal.border)
                                .child(
                                    div()
                                        .id("detail-clean-path")
                                        .test_support()
                                        .aria_label(clean_path.clone())
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .font(mono_font(cx))
                                        .text_size(TypeToken::Micro.rem())
                                        .line_height(TypeToken::Micro.line_height_rem())
                                        .text_color(pal.text_2)
                                        .child(clean_path.clone()),
                                )
                                .child(copy_icon_btn(
                                    "detail-copy-path",
                                    format!("复制完整路径：{clean_path}"),
                                    clean_path,
                                    "已复制应用路径".into(),
                                    pal,
                                    cx,
                                    handlers.on_copied.clone(),
                                )),
                        )
                    })
                    .when_some(pid_info, |el, (pid, pl)| {
                        el.child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .gap_1()
                                .child(
                                    div()
                                        .font(mono_font(cx))
                                        .text_size(TypeToken::Micro.rem())
                                        .line_height(TypeToken::Micro.line_height_rem())
                                        .text_color(pal.accent_text)
                                        .child(pl),
                                )
                                .child(copy_icon_btn(
                                    "detail-copy-pid",
                                    "复制 PID",
                                    pid.to_string(),
                                    format!("已复制 PID {pid}"),
                                    pal,
                                    cx,
                                    handlers.on_copied.clone(),
                                )),
                        )
                    }),
            )
            .when(!rule_tags.is_empty(), |el| {
                el.child(
                    h_flex()
                        .gap_1()
                        .flex_wrap()
                        .children(rule_tags.into_iter().map(|(t, is_proxy)| {
                            div()
                                .px_1p5()
                                .py(px(1.5))
                                .rounded(px(4.))
                                .bg(if is_proxy { pal.proxy_soft } else { pal.bg_subtle })
                                .border_1()
                                .border_color(if is_proxy {
                                    Hsla { a: 0.35, ..pal.proxy }
                                } else {
                                    pal.border
                                })
                                .text_size(TypeToken::Micro.rem())
                                .line_height(TypeToken::Micro.line_height_rem())
                                .font_weight(if is_proxy {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if is_proxy { pal.proxy } else { pal.text_2 })
                                .child(t)
                        })),
                )
            })
            // Compact 2-column Telemetry Card
            .child(
                panel_card(pal)
                    .p_2p5()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(
                                h_flex()
                                    .flex_1()
                                    .gap_3()
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .gap_0p5()
                                            .child(
                                                div()
                                                    .text_size(TypeToken::Micro.rem())
                                                    .line_height(TypeToken::Micro.line_height_rem())
                                                    .text_color(pal.text_3)
                                                    .child("累计上传"),
                                            )
                                            .child(
                                                div()
                                                    .font(mono_font(cx))
                                                    .text_size(TypeToken::Body.rem())
                                                    .line_height(TypeToken::Body.line_height_rem())
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(pal.up)
                                                    .child(fmt_size(row.total.bytes.tx, vm.prefs.size_base)),
                                            ),
                                    )
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .gap_0p5()
                                            .child(
                                                div()
                                                    .text_size(TypeToken::Micro.rem())
                                                    .line_height(TypeToken::Micro.line_height_rem())
                                                    .text_color(pal.text_3)
                                                    .child("累计下载"),
                                            )
                                            .child(
                                                div()
                                                    .font(mono_font(cx))
                                                    .text_size(TypeToken::Body.rem())
                                                    .line_height(TypeToken::Body.line_height_rem())
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(pal.down)
                                                    .child(fmt_size(row.total.bytes.rx, vm.prefs.size_base)),
                                            ),
                                    ),
                            )
                            .child(copy_icon_btn(
                                "detail-copy-stats",
                                "复制统计摘要",
                                stats_copy_payload,
                                "已复制流量统计摘要".into(),
                                pal,
                                cx,
                                handlers.on_copied.clone(),
                            )),
                    )
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .pt_1p5()
                            .border_t_1()
                            .border_color(pal.border)
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_size(TypeToken::Micro.rem())
                                    .line_height(TypeToken::Micro.line_height_rem())
                                    .text_color(pal.text_3)
                                    .child("实时速率"),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .font(mono_font(cx))
                                    .text_size(TypeToken::Meta.rem())
                                    .line_height(TypeToken::Meta.line_height_rem())
                                    .text_color(pal.text_1)
                                    .child(rate_summary),
                            ),
                    )
                    .child(
                        div()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(TypeToken::Micro.rem())
                            .line_height(TypeToken::Micro.line_height_rem())
                            .text_color(pal.text_3)
                            .child(ctx_label),
                    ),
            )
            .child(actions_bar)
            .child(hosts_sec)
            .into_any_element(),
    )
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn render_detail_app_actions<V: 'static>(
    aid: Id,
    app_ident: AppIdentity,
    app_ident_fw: AppIdentity,
    exe_opt: Option<String>,
    pal: Palette,
    cx: &mut Context<V>,
    handlers: &DetailPanelHandlers<V>,
) -> AnyElement {
    let on_conn = handlers.on_view_connections.clone();
    let on_rule = handlers.on_edit_app_rule.clone();
    let on_fw = handlers.on_create_firewall.clone();
    let on_loc = handlers.on_open_location.clone();
    v_flex()
        .w_full()
        .gap_1p5()
        .child(
            h_flex()
                .w_full()
                .gap_1p5()
                .child(
                    Button::new("detail-view-conns")
                        .small()
                        .ghost()
                        .flex_1()
                        .border_1()
                        .border_color(pal.border)
                        .bg(pal.bg_card)
                        .label("查看网络连接")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_conn(this, aid, window, cx);
                        })),
                )
                .child(
                    Button::new("detail-edit-rule")
                        .small()
                        .ghost()
                        .flex_1()
                        .border_1()
                        .border_color(pal.border)
                        .bg(pal.bg_card)
                        .label("编辑规则…")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_rule(this, app_ident.clone(), window, cx);
                        })),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .gap_1p5()
                .child(
                    Button::new("detail-create-fw")
                        .small()
                        .ghost()
                        .flex_1()
                        .border_1()
                        .border_color(pal.border)
                        .bg(pal.bg_card)
                        .label("防火墙规则…")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_fw(this, app_ident_fw.clone(), window, cx);
                        })),
                )
                .when_some(exe_opt, |el, path| {
                    el.child(
                        Button::new("detail-open-loc")
                            .small()
                            .ghost()
                            .flex_1()
                            .border_1()
                            .border_color(pal.border)
                            .bg(pal.bg_card)
                            .label("打开文件位置")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_loc(this, path.clone(), window, cx);
                            })),
                    )
                }),
        )
        .into_any_element()
}

#[inline(never)]
fn render_detail_app_hosts<V: 'static>(
    target_app_id: Id,
    vm: &NetFacetViewModel,
    pal: Palette,
    cx: &mut Context<V>,
    on_copied: Rc<dyn Fn(&mut V, String, &mut Context<V>)>,
) -> AnyElement {
    let hosts_match =
        vm.data
            .detail_hosts_matches_app(target_app_id, &vm.query, vm.view.active_tab);
    let hosts_loading = vm.data.detail_hosts_loading_for_app(target_app_id);
    let visible_hosts: &[netfacet_protocol::HostRow] = if hosts_match {
        &vm.data.detail_hosts
    } else {
        &[]
    };
    let truncated_rows = hosts_match
        .then_some(vm.data.detail_hosts_truncated_rows)
        .flatten();
    let hosts_error = (!hosts_loading && !hosts_match)
        .then(|| vm.data.detail_hosts_error.clone())
        .flatten();

    v_flex()
        .id("detail-hosts-list")
        .test_support()
        .aria_label(format!(
            "app_id={} bound={:?} count={} hosts={}",
            target_app_id,
            hosts_match.then_some(target_app_id),
            visible_hosts.len(),
            visible_hosts
                .iter()
                .take(4)
                .map(|h| h.host.as_str())
                .collect::<Vec<_>>()
                .join(",")
        ))
        .gap_1p5()
        .pt_2()
        .border_t_1()
        .border_color(pal.border)
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_size(TypeToken::CardTitle.rem())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(pal.text_1)
                        .child("通信主机"),
                )
                .child(help_tip(
                    "detail-hosts-help",
                    "按流量展示该应用通信过的域名或 IP，并标注解析来源（DNS / 反向解析 / 原始 IP）。",
                    pal,
                )),
        )
        .when_some(truncated_rows, |el, n| {
            el.child(
                div()
                    .id("detail-hosts-truncation-notice")
                    .test_support()
                    .px_2()
                    .py_1()
                    .rounded(px(5.))
                    .bg(pal.bg_subtle)
                    .border_1()
                    .border_color(pal.border)
                    .text_size(TypeToken::Micro.rem())
                    .text_color(pal.up)
                    .child(format!("仅显示前 {n} 条，请缩小筛选")),
            )
        })
        .when(hosts_loading, |el| {
            el.child(
                div()
                    .text_size(TypeToken::Meta.rem())
                    .text_color(pal.text_3)
                    .child("正在加载通信主机…"),
            )
        })
        .when_some(hosts_error, |el, err| {
            el.child(
                div()
                    .text_size(TypeToken::Meta.rem())
                    .text_color(pal.err)
                    .child(format!("通信主机加载失败：{err}")),
            )
        })
        .when(
            !hosts_loading && vm.data.detail_hosts_error.is_none() && visible_hosts.is_empty(),
            |el| {
                el.child(
                    div()
                        .text_size(TypeToken::Meta.rem())
                        .text_color(pal.text_3)
                        .child("当前时段暂无已记录的通信主机"),
                )
            },
        )
        .children(visible_hosts.iter().take(16).enumerate().map(|(ix, h)| {
            let ev_col = match h.evidence {
                NameEvidence::Dns => pal.ok,
                NameEvidence::Ptr => pal.accent_text,
                NameEvidence::Ip => pal.text_3,
            };
            h_flex()
                .py_1p5()
                .border_b_1()
                .border_color(pal.border)
                .justify_between()
                .items_center()
                .gap_1p5()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .font(mono_font(cx))
                                .text_size(TypeToken::Meta.rem())
                                .line_height(TypeToken::Meta.line_height_rem())
                                .text_color(pal.text_1)
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(h.host.clone()),
                        )
                        .child(
                            div()
                                .text_size(TypeToken::Micro.rem())
                                .line_height(TypeToken::Micro.line_height_rem())
                                .text_color(ev_col)
                                .child(name_evidence_label(h.evidence)),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .flex_shrink_0()
                        .child(
                            div()
                                .font(mono_font(cx))
                                .text_size(TypeToken::Meta.rem())
                                .line_height(TypeToken::Meta.line_height_rem())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(pal.text_2)
                                .child(fmt_size(h.total.bytes.total(), vm.prefs.size_base)),
                        )
                        .child(copy_icon_btn(
                            ("detail-copy-host", ix),
                            format!("复制主机 {}", h.host),
                            h.host.clone(),
                            format!("已复制主机 {}", h.host),
                            pal,
                            cx,
                            on_copied.clone(),
                        )),
                )
        }))
        .into_any_element()
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn render_detail_device_body<V: 'static>(
    vm: &NetFacetViewModel,
    device_id: Id,
    mac: &str,
    tz_offset_min: i32,
    pal: Palette,
    cx: &mut Context<V>,
    handlers: &DetailPanelHandlers<V>,
) -> AnyElement {
    let dev_opt = vm.data.devices.iter().find(|d| d.id == device_id).cloned();
    if let Some(dev) = dev_opt {
        let (st_lbl, st_col) = match dev.presence {
            DevicePresence::Seen => ("在线", pal.ok),
            DevicePresence::Missing => ("未发现", pal.text_3),
            DevicePresence::NetworkDisconnected => ("网络已断开", pal.text_3),
        };
        let d_ren = dev.clone();
        let d_mrg = dev.clone();
        let d_rm = dev.clone();
        let on_ren = handlers.on_rename_device.clone();
        let on_mrg = handlers.on_merge_device.clone();
        let on_rm = handlers.on_remove_device.clone();
        v_flex()
            .id("detail-dev-scroll")
            .test_support()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .restrict_scroll_to_axis()
            .p_3()
            .gap_2p5()
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(TypeToken::SectionTitle.rem())
                            .line_height(TypeToken::SectionTitle.line_height_rem())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.text_1)
                            .child(dev.label.clone()),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .text_size(TypeToken::Meta.rem())
                            .line_height(TypeToken::Meta.line_height_rem())
                            .child(div().text_color(st_col).child(st_lbl))
                            .when(dev.watched, |el| {
                                el.child(div().text_color(pal.accent_text).child("★ 已关注"))
                            }),
                    )
                    .child(
                        div()
                            .text_size(TypeToken::Micro.rem())
                            .line_height(TypeToken::Micro.line_height_rem())
                            .text_color(pal.text_2)
                            .child(format!(
                                "厂商：{} · 首次发现 {}",
                                dev.vendor.as_deref().unwrap_or("未知"),
                                fmt_local_datetime(dev.first_seen_ms, tz_offset_min)
                            )),
                    ),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .flex_wrap()
                    .child(
                        Button::new("detail-dev-rename")
                            .small()
                            .ghost()
                            .border_1()
                            .border_color(pal.border)
                            .bg(pal.bg_card)
                            .label("重命名 / 关注")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_ren(this, d_ren.clone(), window, cx);
                            })),
                    )
                    .child(
                        Button::new("detail-dev-merge")
                            .small()
                            .ghost()
                            .border_1()
                            .border_color(pal.border)
                            .bg(pal.bg_card)
                            .label("合并随机 MAC")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_mrg(this, d_mrg.clone(), window, cx);
                            })),
                    )
                    .child(
                        Button::new("detail-dev-remove")
                            .small()
                            .ghost()
                            .border_1()
                            .border_color(pal.border)
                            .bg(pal.bg_card)
                            .label("删除记录")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_rm(this, d_rm.clone(), window, cx);
                            })),
                    ),
            )
            .child(
                v_flex()
                    .pt_2()
                    .border_t_1()
                    .border_color(pal.border)
                    .gap_1p5()
                    .child(
                        div()
                            .text_size(TypeToken::CardTitle.rem())
                            .line_height(TypeToken::CardTitle.line_height_rem())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.text_1)
                            .child(format!("已记录地址（{}）", dev.addresses.len())),
                    )
                    .children(dev.addresses.iter().enumerate().map(|(ix, a)| {
                        let copy_addr = format!("{} ({})", a.ip, a.mac);
                        let net_name = vm
                            .data
                            .networks
                            .iter()
                            .find(|n| n.id == a.network_id)
                            .map(|n| n.name.as_str());
                        let seen_meta = match net_name {
                            Some(name) => format!(
                                "{name} · 最近发现 {}",
                                fmt_local_datetime(a.last_seen_ms, tz_offset_min)
                            ),
                            None => format!(
                                "最近发现 {}",
                                fmt_local_datetime(a.last_seen_ms, tz_offset_min)
                            ),
                        };
                        panel_card(pal)
                            .p_2()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_start()
                                    .gap_1()
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap_0p5()
                                            .child(
                                                div()
                                                    .font(mono_font(cx))
                                                    .text_size(TypeToken::Meta.rem())
                                                    .line_height(TypeToken::Meta.line_height_rem())
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(pal.text_1)
                                                    .overflow_hidden()
                                                    .text_ellipsis()
                                                    .whitespace_nowrap()
                                                    .child(a.ip.clone()),
                                            )
                                            .child(
                                                div()
                                                    .font(mono_font(cx))
                                                    .text_size(TypeToken::Micro.rem())
                                                    .line_height(TypeToken::Micro.line_height_rem())
                                                    .text_color(pal.text_2)
                                                    .overflow_hidden()
                                                    .text_ellipsis()
                                                    .whitespace_nowrap()
                                                    .child(a.mac.clone()),
                                            ),
                                    )
                                    .child(copy_icon_btn(
                                        ("detail-copy-dev-addr", ix),
                                        "复制 IP 与 MAC",
                                        copy_addr,
                                        format!("已复制设备地址 {}", a.ip),
                                        pal,
                                        cx,
                                        handlers.on_copied.clone(),
                                    )),
                            )
                            .child(
                                div()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_size(TypeToken::Micro.rem())
                                    .line_height(TypeToken::Micro.line_height_rem())
                                    .text_color(pal.text_3)
                                    .child(seen_meta),
                            )
                    })),
            )
            .into_any_element()
    } else {
        v_flex()
            .p_3()
            .gap_1p5()
            .child(
                div()
                    .text_size(TypeToken::SectionTitle.rem())
                    .line_height(TypeToken::SectionTitle.line_height_rem())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(pal.text_1)
                    .child(format!("设备 {mac}")),
            )
            .child(
                div()
                    .text_size(TypeToken::BodyCompact.rem())
                    .line_height(TypeToken::BodyCompact.line_height_rem())
                    .text_color(pal.text_3)
                    .child("该设备记录已被删除或合并"),
            )
            .into_any_element()
    }
}
