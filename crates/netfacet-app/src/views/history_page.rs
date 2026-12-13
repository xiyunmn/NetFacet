//! History sections share filters and drill-down state. Each section keeps its own query snapshot.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap},
    rc::Rc,
};

use gpui_kit::{
    Anchor, AnchoredPositionMode, Animation, AnimationExt as _, AnyElement, Axis, Bounds, Context, Entity, FontWeight, Hsla,
    MouseButton, MouseDownEvent, MouseMoveEvent, PathBuilder, Pixels, ScrollEvent, ScrollHandle,
    TestSupportExt as _, Window, anchored,
    assets::IconName,
    canvas,
    component::{
        Disableable as _, ElementExt as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputState},
        popover::Popover,
        scroll::{ScrollableElement as _, ScrollableMask},
        tooltip::Tooltip,
        v_flex,
    },
    deferred, div, point, prelude::*, px, relative,
};
use jiff::civil;
use netfacet_protocol::{
    DataSource, Direction, GroupBy, Id, NetworkSelection, Scope, SortField, quality_flags,
};
use netfacet_view_logic::{
    date_range::format_yyyymmdd,
    format::{fmt_size, fmt_size_compact, fmt_size_parts},
    history_nav::{
        CalendarStats, Granularity, HistoryBucketKey, HistoryDataset, HistoryDatasetQuery, HistoryDayPoint, HistoryView, WeekStart,
        add_days, build_treemap_for_canvas, day_of_week_sun0, days_in_month, enumerate_months,
        project_breakdown_items, project_table_items,
        weekday_offset, ymd_to_ordinal, ymd_to_yyyymmdd, yyyymmdd_to_ymd,
    },
    pages_logic::has_srum_coarse,
    trend_axis::{
        TrendXTickAnchor, compute_nice_y_axis, compute_x_axis_tick_placements,
        compute_x_axis_ticks, hit_test_trend_bucket,
    },
};

use crate::{
    brand::ui_icon,
    state::{BackendMode, NetFacetViewModel, build_history_section_query},
    theme::{Palette, TypeToken, mono_font, text_rem, ui_font},
    timezone::HistoryTimeZone,
    views::ui_kit::{
        SharedCalendarRange, panel_card, help_tip, notice_strip, page_title,
        popover_check_item, popover_section_header, render_shared_date_range_bar, section_title,
        segmented_bar,
    },
};

fn clean_history_bucket_label(label: &str) -> String {
    let trimmed = label.trim();
    if let Some((head, tail)) = trimmed.rsplit_once(' ') {
        let tb = tail.as_bytes();
        let is_utc_offset = tail == "Z"
            || (tb.len() == 6
                && (tb[0] == b'+' || tb[0] == b'-')
                && tb[3] == b':'
                && tb[1..3].iter().all(u8::is_ascii_digit)
                && tb[4..6].iter().all(u8::is_ascii_digit));
        if is_utc_offset && !head.trim().is_empty() {
            return head.trim().to_string();
        }
    }
    trimmed.to_string()
}

fn short_bar_x_label(label: &str, compact: bool) -> String {
    let clean = clean_history_bucket_label(label);
    if !compact {
        return clean;
    }
    if clean.len() == 10 && clean.as_bytes().get(4) == Some(&b'-') {
        return clean[5..].to_string();
    }
    if let Some((_, time)) = clean.rsplit_once(' ') {
        if time.len() >= 5 && time.as_bytes().get(2) == Some(&b':') {
            return time[..5].to_string();
        }
    }
    clean
}

pub fn scope_label(scope: Scope) -> &'static str {
    match scope {
        Scope::App => "应用流量",
        Scope::Physical => "物理接口流量",
        Scope::Proxy => "代理核心流量",
        Scope::Lan => "局域网流量",
        Scope::Virtual => "虚拟接口流量",
        Scope::Unattributed => "未归属流量",
    }
}

pub fn data_source_label(src: DataSource) -> &'static str {
    match src {
        DataSource::Captured => "精准采集",
        DataSource::Srum => "仅 Windows 历史",
        DataSource::CapturedWithSrumBeforeInstall => "精准 + 安装前历史",
    }
}

pub fn all_networks_label_for_scope(scope: Scope) -> &'static str {
    match scope {
        Scope::Physical => "全部物理网络",
        Scope::Virtual => "全部虚拟接口",
        _ => "全部可用网络",
    }
}

pub fn week_start_to_jiff(ws: WeekStart) -> civil::Weekday {
    match ws {
        WeekStart::Monday => civil::Weekday::Monday,
        WeekStart::Sunday => civil::Weekday::Sunday,
        WeekStart::Saturday => civil::Weekday::Saturday,
    }
}

pub const HISTORY_SECTION_ORDER: [HistoryView; 5] = [
    HistoryView::Trend,
    HistoryView::Breakdown,
    HistoryView::Calendar,
    HistoryView::Treemap,
    HistoryView::Table,
];

pub fn history_view_label(view: HistoryView, scope: Scope) -> &'static str {
    match view {
        HistoryView::Trend => "趋势",
        HistoryView::Breakdown => {
            if matches!(scope, Scope::Physical | Scope::Virtual) {
                "接口构成"
            } else {
                "应用构成"
            }
        }
        HistoryView::Calendar => "日历",
        HistoryView::Treemap => "矩形树图",
        HistoryView::Table => "明细表",
    }
}

fn history_view_anchor_id(view: HistoryView) -> &'static str {
    match view {
        HistoryView::Trend => "hv-trend",
        HistoryView::Breakdown => "hv-comp",
        HistoryView::Calendar => "hv-cal",
        HistoryView::Treemap => "hv-tree",
        HistoryView::Table => "hv-table",
    }
}

fn history_view_section_id(view: HistoryView) -> &'static str {
    match view {
        HistoryView::Trend => "hist-sec-trend",
        HistoryView::Breakdown => "hist-sec-breakdown",
        HistoryView::Calendar => "hist-sec-calendar",
        HistoryView::Treemap => "hist-sec-treemap",
        HistoryView::Table => "hist-sec-table",
    }
}

fn history_view_icon(view: HistoryView) -> IconName {
    match view {
        HistoryView::Trend => IconName::ChartLine,
        HistoryView::Breakdown => IconName::ChartPie,
        HistoryView::Calendar => IconName::Calendar,
        HistoryView::Treemap => IconName::LayoutDashboard,
        HistoryView::Table => IconName::Layers,
    }
}

/// Tracks vertical section Y-offsets inside the continuous-scroll History content pane
/// to power click-to-anchor navigation and bottom-aware scroll-spy highlighting.
#[derive(Default)]
pub struct HistoryScrollTracker {
    treemap_width: f32,
    pub treemap_levels: Vec<usize>,
    pub restore_levels: Option<Vec<usize>>,
    treemap_scope: Option<(i32, i32, Scope, Direction, DataSource, NetworkSelection,
        Option<Id>, Option<(u8, u8)>, Option<(u8, u8)>, Option<netfacet_protocol::TimeRange>)>,
    pub restoring_section: Option<HistoryView>,
    pub content_origin_y: f32,
    pub section_offsets: HashMap<HistoryView, f32>,
    pub last_synced_offset_y: Option<f32>,
    pub last_synced_max_y: Option<f32>,
    pub suppress_spy_once: bool,
}

impl HistoryScrollTracker {
    pub fn compute_active_section(&self, scroll_y: f32, max_scroll_y: f32) -> HistoryView {
        let scrolled = (-scroll_y).max(0.0);
        if max_scroll_y > 2.0 && scrolled >= max_scroll_y - 4.0 {
            return HistoryView::Table;
        }
        let mut active = HistoryView::Trend;
        for view in HISTORY_SECTION_ORDER {
            if let Some(&sec_y) = self.section_offsets.get(&view) {
                if sec_y <= scrolled + 32.0 {
                    active = view;
                }
            }
        }
        active
    }

    pub fn sync_if_changed(&mut self, scroll_y: f32, max_scroll_y: f32) -> Option<HistoryView> {
        if self.section_offsets.is_empty() {
            return None;
        }
        let prev_y = self.last_synced_offset_y;
        let previous_max = self.last_synced_max_y;
        self.last_synced_offset_y = Some(scroll_y);
        self.last_synced_max_y = Some(max_scroll_y);
        // Always consume a programmatic anchor-jump suppression on the very next sync/paint,
        // even when `scroll_y` equals `prev_y`, so the user's first genuine scroll is never ignored.
        if self.suppress_spy_once {
            self.suppress_spy_once = false;
            return None;
        }
        // Only run scroll-spy when the user genuinely scrolled vertically; never overwrite
        // `history_view` on initial layout (`prev_y == None`) or when async data changes `max_scroll_y`.
        let Some(prev_y) = prev_y else {
            return None;
        };
        if (prev_y - scroll_y).abs() <= 1.0 {
            return None;
        }
        if previous_max.is_some_and(|previous| previous > max_scroll_y)
            && -prev_y > max_scroll_y
            && (scroll_y + max_scroll_y).abs() <= 1.0
        {
            return None;
        }
        Some(self.compute_active_section(scroll_y, max_scroll_y))
    }
}

fn history_section_resolved_range(vm: &NetFacetViewModel) -> Option<netfacet_protocol::TimeRange> {
    vm.data.history_timezone.as_ref().and_then(|tz| {
        tz.date_range_to_utc(
            vm.query.history_from_day,
            vm.query.history_to_day,
            vm.query.history_exact_hours,
            vm.query.history_exact_interval,
        )
        .ok()
    })
}

fn live_matching_section_result(
    vm: &NetFacetViewModel,
    section: HistoryView,
) -> Option<&netfacet_protocol::HistoryResult> {
    let range = history_section_resolved_range(vm)?;
    let expected = build_history_section_query(&vm.query, vm.prefs.week_start, range, section);
    if let Some(snap) = vm.data.history_sections.matching(section, &expected) {
        return Some(&snap.result);
    }
    // Calendar may display a matching `Grain::Day` Trend snapshot while its dedicated Calendar
    // snapshot loads, but MUST NEVER use non-Day Trend data or fabricate 0 B cells.
    if section == HistoryView::Calendar {
        let trend_fp =
            build_history_section_query(&vm.query, vm.prefs.week_start, range, HistoryView::Trend);
        if let Some(trend_snap) = vm.data.history_sections.matching(HistoryView::Trend, &trend_fp) {
            if trend_snap.result.resolved_grain == netfacet_protocol::Grain::Day {
                return Some(&trend_snap.result);
            }
        }
    }
    None
}

pub(crate) fn compatible_preview(
    section: HistoryView,
    current: &netfacet_protocol::HistoryQuery,
    previous: &netfacet_protocol::HistoryQuery,
) -> bool {
    let mut candidate = current.clone();
    match section {
        HistoryView::Trend => candidate.grain = previous.grain,
        HistoryView::Table | HistoryView::Breakdown => {
            candidate.sort.clone_from(&previous.sort);
            candidate.top_n = previous.top_n;
            candidate.group_by = previous.group_by;
        }
        _ => return false,
    }
    candidate == *previous
}

fn pending_section_preview(
    vm: &NetFacetViewModel,
    section: HistoryView,
) -> Option<&netfacet_protocol::HistoryResult> {
    if !vm.data.history_section_loading.contains(&section) {
        return None;
    }
    let snapshot = vm.data.history_sections.get(section)?;
    let range = history_section_resolved_range(vm)?;
    let expected = build_history_section_query(&vm.query, vm.prefs.week_start, range, section);
    (snapshot.result.rule_revision >= vm.data.rule_revision
        && compatible_preview(section, &expected, &snapshot.fingerprint)).then_some(&snapshot.result)
}

fn parse_single_live_section_dataset(
    vm: &NetFacetViewModel,
    section: HistoryView,
    res: &netfacet_protocol::HistoryResult,
) -> Result<HistoryDataset, String> {
    let resolved_tz = vm
        .data
        .history_timezone
        .clone()
        .or_else(|| HistoryTimeZone::named(&res.time_zone).ok());
    let resolver = |utc_ms: i64| -> Option<i32> {
        resolved_tz
            .as_ref()
            .and_then(|tz| tz.utc_ms_to_local_day(utc_ms).ok())
    };
    let resolver_ref: Option<&dyn Fn(i64) -> Option<i32>> =
        resolved_tz.is_some().then_some(&resolver);
    let (trend, comp, cal) = match section {
        HistoryView::Trend => (Some(res), None, None),
        HistoryView::Calendar => (None, None, Some(res)),
        HistoryView::Breakdown | HistoryView::Treemap | HistoryView::Table => {
            (None, Some(res), None)
        }
    };
    HistoryDataset::from_protocol(
        vm.query.history_from_day,
        vm.query.history_to_day,
        vm.query.history_scope,
        vm.query.history_direction,
        trend,
        comp,
        cal,
        resolver_ref,
    )
}

pub fn build_history_dataset_result(vm: &NetFacetViewModel) -> Result<HistoryDataset, String> {
    if vm.data.mode == BackendMode::LiveService {
        let trend_res = live_matching_section_result(vm, HistoryView::Trend)
            .or(vm.data.history_trend.as_ref());
        let comp_section = match vm.query.history_view {
            HistoryView::Table => HistoryView::Table,
            HistoryView::Treemap => HistoryView::Treemap,
            _ => HistoryView::Breakdown,
        };
        let comp_res = live_matching_section_result(vm, comp_section)
            .or(vm.data.history_composition.as_ref());
        let cal_res = live_matching_section_result(vm, HistoryView::Calendar)
            .or(vm.data.history_calendar.as_ref());
        let resolved_tz = vm.data.history_timezone.clone().or_else(|| {
            trend_res
                .or(comp_res)
                .or(cal_res)
                .and_then(|r| HistoryTimeZone::named(&r.time_zone).ok())
        });
        let resolver = |utc_ms: i64| -> Option<i32> {
            resolved_tz
                .as_ref()
                .and_then(|tz| tz.utc_ms_to_local_day(utc_ms).ok())
        };
        let resolver_ref: Option<&dyn Fn(i64) -> Option<i32>> =
            resolved_tz.is_some().then_some(&resolver);
        return HistoryDataset::from_protocol(
            vm.query.history_from_day,
            vm.query.history_to_day,
            vm.query.history_scope,
            vm.query.history_direction,
            trend_res,
            comp_res,
            cal_res,
            resolver_ref,
        );
    }
    let q = HistoryDatasetQuery {
        from_day: vm.query.history_from_day,
        to_day: vm.query.history_to_day,
        exact_hours: vm.query.history_exact_hours,
        daily_window: vm.query.history_daily_hours,
        scope: vm.query.history_scope,
        direction: vm.query.history_direction,
        networks: vm.query.history_network_selection(),
        granularity: vm.query.history_granularity,
        week_start: vm.prefs.week_start,
        drill_app_id: vm.query.history_drill_app_id,
    };
    Ok(HistoryDataset::build(&q, &vm.data.apps, &vm.data.networks))
}

pub fn build_history_dataset(vm: &NetFacetViewModel) -> HistoryDataset {
    build_history_dataset_result(vm).unwrap_or_else(|_| HistoryDataset {
        from_day: vm.query.history_from_day,
        to_day: vm.query.history_to_day,
        scope: vm.query.history_scope,
        direction: vm.query.history_direction,
        resolved_granularity: Granularity::Day,
        total_rx: 0,
        total_tx: 0,
        hours: Vec::new(),
        days: Vec::new(),
        trend_buckets: Vec::new(),
        items: Vec::new(),
    })
}

pub struct HistoryTimeInputs<'a> {
    pub exact_from: &'a Entity<InputState>,
    pub exact_to: &'a Entity<InputState>,
    pub daily_from: &'a Entity<InputState>,
    pub daily_to: &'a Entity<InputState>,
}

pub struct HistoryHandlers<V: 'static> {
    pub on_view: Rc<dyn Fn(&mut V, HistoryView, &mut Window, &mut Context<V>)>,
    pub on_scroll_sync: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_direction: Rc<dyn Fn(&mut V, Direction, &mut Window, &mut Context<V>)>,
    pub on_scope: Rc<dyn Fn(&mut V, Scope, &mut Window, &mut Context<V>)>,
    pub on_source: Rc<dyn Fn(&mut V, DataSource, &mut Window, &mut Context<V>)>,
    pub on_calendar_open_change: Rc<dyn Fn(&mut V, bool, &mut Window, &mut Context<V>)>,
    pub on_apply_calendar_range: Rc<dyn Fn(&mut V, i32, i32, &mut Window, &mut Context<V>)>,
    pub on_apply_custom_exact_hours: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_clear_exact_hours: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_daily_hours: Rc<dyn Fn(&mut V, Option<(u8, u8)>, &mut Window, &mut Context<V>)>,
    pub on_apply_custom_daily_hours: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_granularity: Rc<dyn Fn(&mut V, Granularity, &mut Window, &mut Context<V>)>,
    pub on_toggle_trend_line: Rc<dyn Fn(&mut V, bool, &mut Window, &mut Context<V>)>,
    pub on_hover_trend_bucket: Rc<dyn Fn(&mut V, Option<usize>, &mut Window, &mut Context<V>)>,
    pub on_hover_calendar_day: Rc<dyn Fn(&mut V, Option<i32>, &mut Window, &mut Context<V>)>,
    pub on_select_calendar_day: Rc<dyn Fn(&mut V, i32, &mut Window, &mut Context<V>)>,
    pub on_breakdown_limit: Rc<dyn Fn(&mut V, Option<usize>, &mut Window, &mut Context<V>)>,
    pub on_breakdown_sort: Rc<dyn Fn(&mut V, Direction, &mut Window, &mut Context<V>)>,
    pub on_table_group_by: Rc<dyn Fn(&mut V, GroupBy, &mut Window, &mut Context<V>)>,
    pub on_table_sort: Rc<dyn Fn(&mut V, SortField, &mut Window, &mut Context<V>)>,
    pub on_toggle_network: Rc<dyn Fn(&mut V, Id, &mut Window, &mut Context<V>)>,
    pub on_select_all_networks: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_clear_networks: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_drill_bucket: Rc<dyn Fn(&mut V, HistoryBucketKey, &mut Window, &mut Context<V>)>,
    pub on_drill_day: Rc<dyn Fn(&mut V, i32, &mut Window, &mut Context<V>)>,
    pub on_drill_app: Rc<dyn Fn(&mut V, i64, HistoryView, &mut Window, &mut Context<V>)>,
    pub on_pop_drill: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_clear_filters: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_export_csv: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
}

fn format_daily_hours_label(from: u8, to: u8) -> String {
    if from > to {
        format!("{from:02}:00~次日 {to:02}:00")
    } else {
        format!("{from:02}:00~{to:02}:00")
    }
}

fn format_exact_hours_label(from_day: i32, to_day: i32, ef: u8, et: u8) -> String {
    if from_day == to_day {
        format!("{ef:02}:00~{et:02}:00")
    } else {
        format!(
            "{} {ef:02}:00~{} {et:02}:00",
            format_yyyymmdd(from_day),
            format_yyyymmdd(to_day),
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render_history_page<V: 'static>(
    vm: &NetFacetViewModel,
    pal: Palette,
    calendar_state: SharedCalendarRange<'_>,
    time_inputs: HistoryTimeInputs<'_>,
    scroll_handle: &ScrollHandle,
    trend_scroll_handle: &ScrollHandle,
    scroll_tracker: &Rc<RefCell<HistoryScrollTracker>>,
    trend_canvas_bounds: Rc<Cell<Bounds<Pixels>>>,
    cx: &mut Context<V>,
    handlers: HistoryHandlers<V>,
) -> impl IntoElement {
    let (dataset, dataset_parse_error) = match build_history_dataset_result(vm) {
        Ok(ds) => (ds, None),
        Err(err) => (
            HistoryDataset {
                from_day: vm.query.history_from_day,
                to_day: vm.query.history_to_day,
                scope: vm.query.history_scope,
                direction: vm.query.history_direction,
                resolved_granularity: Granularity::Day,
                total_rx: 0,
                total_tx: 0,
                hours: Vec::new(),
                days: Vec::new(),
                trend_buckets: Vec::new(),
                items: Vec::new(),
            },
            Some(err),
        ),
    };
    let effective_history_error = vm.data.history_error.clone().or(dataset_parse_error);
    let summary_proto = HISTORY_SECTION_ORDER
        .into_iter()
        .find_map(|section| live_matching_section_result(vm, section));
    let live_unavailable = vm.data.mode == BackendMode::LiveService
        && (!vm.data.connection.is_connected()
            || effective_history_error.is_some()
            || summary_proto.is_none());
    let live_summary_nodata = vm.data.mode == BackendMode::LiveService
        && summary_proto.is_some_and(|r| {
            matches!(
                r.summary.net.availability,
                netfacet_protocol::Availability::NoData
                    | netfacet_protocol::Availability::Disabled
                    | netfacet_protocol::Availability::NotApplicable
            )
        });

    let quality_flags: u32 = summary_proto
        .map(|r| r.summary.net.quality_flags)
        .unwrap_or(0);
    let srum_coarse = has_srum_coarse(quality_flags) || vm.query.history_source != DataSource::Captured;
    let has_capture_anomaly = (quality_flags
        & (quality_flags::ETW_LOSS | quality_flags::DECODE_LOSS | quality_flags::COUNTER_RESET))
        != 0;

    let shown_total = summary_proto.map_or_else(|| dataset.shown_total(), |result| {
        let bytes = result.summary.net.bytes;
        netfacet_view_logic::history_nav::directional_bytes(bytes.rx, bytes.tx, dataset.direction)
    });
    let shown_total_str = if live_unavailable || live_summary_nodata {
        "—".to_string()
    } else {
        fmt_size(shown_total, vm.prefs.size_base)
    };

    let presets_today = if vm.data.mode == BackendMode::LiveService {
        vm.data
            .history_timezone
            .as_ref()
            .and_then(|tz| tz.utc_ms_to_local_day(vm.data.now_ms).ok())
            .unwrap_or(20261210)
    } else {
        20261210
    };

    let dir_btn = |id: &'static str, label: &'static str, dir: Direction, cx: &mut Context<V>| {
        let active = vm.query.history_direction == dir;
        let cb = handlers.on_direction.clone();
        Button::new(id)
            .small()
            .ghost()
            .label(label)
            .when(active, |b| b.primary())
            .when(!active, |button| {
                button.on_click(cx.listener(move |this, _, window, cx| cb(this, dir, window, cx)))
            })
    };

    let current_net_sel = vm.query.history_network_selection().clone();
    let has_custom_nets = matches!(current_net_sel, NetworkSelection::Selected { .. });
    let has_filters = vm.query.history_drill_app_id.is_some()
        || vm.query.history_daily_hours.is_some()
        || vm.query.history_exact_hours.is_some()
        || vm.query.history_direction != Direction::Total
        || vm.query.history_source != DataSource::Captured
        || has_custom_nets;

    let current_scope = vm.query.history_scope;
    let scope_popover = super::ui_kit::traffic_scope_popover(
        "hist", "scope", current_scope, pal, cx, handlers.on_scope.clone(),
    );
    let source_popover = build_hist_source_popover(vm.query.history_source, pal, cx, handlers.on_source.clone());
    let exact_popover = build_hist_exact_popover(vm, &time_inputs, pal, cx, &handlers);
    let daily_popover = build_hist_daily_popover(vm, &time_inputs, pal, cx, &handlers);
    let (_, net_popover) = super::ui_kit::traffic_network_popover(
        "hist-net", &vm.data.networks, current_scope, &current_net_sel, pal, cx,
        handlers.on_toggle_network.clone(), handlers.on_select_all_networks.clone(),
        handlers.on_clear_networks.clone(),
    );

    let on_pop = handlers.on_pop_drill.clone();
    let on_clear = handlers.on_clear_filters.clone();
    let on_export = handlers.on_export_csv.clone();
    let active_view_name = history_view_label(vm.query.history_view, current_scope);

    let summary_card = build_hist_summary_card(
        vm,
        pal,
        &dataset,
        shown_total_str,
        srum_coarse,
        has_capture_anomaly,
        cx,
    );

    let vertical_workspace = build_hist_vertical_workspace(
        vm,
        pal,
        &dataset,
        scroll_handle,
        trend_scroll_handle,
        scroll_tracker,
        trend_canvas_bounds,
        cx,
        &handlers,
    );

    let metrics = vm.prefs.metrics();
    v_flex()
        .size_full()
        .bg(pal.bg_canvas)
        .px(px(metrics.page_pad_x))
        .py(px(metrics.page_pad_y))
        .gap(px(metrics.section_gap))
        .overflow_hidden()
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
                        .flex_wrap()
                        .child(page_title("历史统计", pal))
                        .when(vm.view.history_drill_stack.depth() > 0, |this| {
                            this.child(
                                Button::new("hist-back")
                                    .small()
                                    .ghost()
                                    .border_1()
                                    .border_color(pal.border)
                                    .bg(pal.bg_card)
                                    .icon(IconName::ArrowLeft)
                                    .label("返回上一级")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        on_pop(this, window, cx);
                                    })),
                            )
                        })
                        .child(render_shared_date_range_bar(
                            "hist-date",
                            calendar_state,
                            presets_today,
                            None,
                            false,
                            pal,
                            cx,
                            None,
                            handlers.on_calendar_open_change.clone(),
                            handlers.on_apply_calendar_range.clone(),
                        )),
                )
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .flex_wrap()
                        .when(has_filters, |this| {
                            this.child(
                                Button::new("hist-clear")
                                    .small()
                                    .ghost()
                                    .border_1()
                                    .border_color(pal.border)
                                    .bg(pal.bg_card)
                                    .icon(IconName::X)
                                    .label("清除筛选")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        on_clear(this, window, cx);
                                    })),
                            )
                        })
                        .child(
                            Button::new("hist-export-csv")
                                .small()
                                .ghost()
                                .border_1()
                                .border_color(pal.border)
                                .bg(pal.bg_card)
                                .icon(IconName::Download)
                                .label("导出 CSV")
                                .tooltip(format!("导出「{active_view_name}」为 CSV"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_export(this, window, cx);
                                })),
                        ),
                ),
        )
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .flex_wrap()
                        .child(scope_popover)
                        .child(net_popover)
                        .child(source_popover)
                        .child(exact_popover)
                        .child(daily_popover),
                )
                .child(
                    segmented_bar(pal)
                        .child(dir_btn("dir-total", "总流量", Direction::Total, cx))
                        .child(dir_btn("dir-up", "仅上传", Direction::Upload, cx))
                        .child(dir_btn("dir-down", "仅下载", Direction::Download, cx)),
                ),
        )
        .child(summary_card)
        .when(
            vm.data.mode == BackendMode::LiveService && !vm.data.connection.is_connected(),
            |el| {
                el.child(
                    notice_strip("未连接到后台服务，历史统计数据不可用", pal.text_2, pal)
                        .id("hist-disconnected-notice")
                        .test_support(),
                )
            },
        )
        .when_some(
            (vm.data.mode == BackendMode::LiveService)
                .then(|| effective_history_error.clone())
                .flatten(),
            |el, err| el.child(notice_strip(format!("历史查询失败：{err}"), pal.err, pal)),
        )
        .child(vertical_workspace)
}

#[inline(never)]
fn build_hist_source_popover<V: 'static>(
    cur_source: DataSource,
    pal: Palette,
    cx: &Context<V>,
    on_src_cb: Rc<dyn Fn(&mut V, DataSource, &mut Window, &mut Context<V>)>,
) -> AnyElement {
    let weak_src = cx.entity().downgrade();
    Popover::new("hist-source-popover")
        .trigger(
            super::ui_kit::select_trigger("hist-source-btn", match cur_source {
                DataSource::Captured => "来源：精准采集",
                DataSource::Srum => "来源：Windows 历史",
                DataSource::CapturedWithSrumBeforeInstall => "来源：精准 + 安装前历史",
            }, cur_source != DataSource::Captured, pal),
        )
        .content(move |_, _, cx| {
            let pop_weak = cx.entity().downgrade();
            let mk_src = |id: &'static str, src: DataSource| {
                let active = cur_source == src;
                let w = weak_src.clone();
                let pw = pop_weak.clone();
                let cb = on_src_cb.clone();
                popover_check_item(id, data_source_label(src), active, false, None, pal)
                    .on_click(move |_, window, cx| {
                        if !active {
                            let _ = w.update(cx, |this, cx| cb(this, src, window, cx));
                        }
                        let _ = pw.update(cx, |p, cx| p.dismiss(window, cx));
                    })
            };
            v_flex()
                .w(super::ui_kit::menu_width::extended())
                .gap_1()
                .child(popover_section_header("历史数据来源", pal))
                .child(mk_src("hsrc-cap", DataSource::Captured))
                .child(mk_src("hsrc-srum", DataSource::Srum))
                .child(mk_src("hsrc-mix", DataSource::CapturedWithSrumBeforeInstall))
        })
        .into_any_element()
}

#[inline(never)]
fn build_hist_exact_popover<V: 'static>(
    vm: &NetFacetViewModel,
    time_inputs: &HistoryTimeInputs<'_>,
    pal: Palette,
    cx: &Context<V>,
    handlers: &HistoryHandlers<V>,
) -> AnyElement {
    let cur_exact = vm.query.history_exact_hours;
    let exact_from_inp = time_inputs.exact_from.clone();
    let exact_to_inp = time_inputs.exact_to.clone();
    let exact_err = vm.view.history_exact_hours_error.clone();
    let weak_exact = cx.entity().downgrade();
    let on_apply_exact = handlers.on_apply_custom_exact_hours.clone();
    let on_clear_exact = handlers.on_clear_exact_hours.clone();
    let exact_from_day = vm.query.history_from_day;
    let exact_to_day = vm.query.history_to_day;
    Popover::new("hist-exact-popover")
        .trigger(
            super::ui_kit::select_trigger("hist-exact-hours-btn", match cur_exact {
                    Some((ef, et)) => format!(
                        "起止 {}",
                        format_exact_hours_label(exact_from_day, exact_to_day, ef, et)
                    ),
                    None => "起止小时".to_string(),
                }, cur_exact.is_some(), pal),
        )
        .content(move |_, _, cx| {
            let pop_weak = cx.entity().downgrade();
            let w_apply = weak_exact.clone();
            let w_clear = weak_exact.clone();
            let cb_apply = on_apply_exact.clone();
            let cb_clear = on_clear_exact.clone();
            let p_clear = pop_weak.clone();
            let hint = if exact_from_day == exact_to_day {
                format!(
                    "单日 {}：起始小时 < 结束小时（0~24）",
                    format_yyyymmdd(exact_from_day)
                )
            } else {
                format!(
                    "跨日连续：{} 起始时 ~ {} 结束时（0~24）",
                    format_yyyymmdd(exact_from_day),
                    format_yyyymmdd(exact_to_day),
                )
            };
            v_flex()
                .w(super::ui_kit::menu_width::form())
                .gap_2()
                .child(div().text_size(text_rem(13.)).text_color(pal.text_3).child(hint))
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(Input::new(&exact_from_inp).id("hist-exact-from-input").small().flex_1().min_w_0())
                        .child(div().text_size(text_rem(13.)).text_color(pal.text_3).child("~"))
                        .child(Input::new(&exact_to_inp).id("hist-exact-to-input").small().flex_1().min_w_0()),
                )
                .when_some(exact_err.clone(), |el, err| {
                    el.child(
                        div()
                            .id("hist-exact-error")
                            .test_support()
                            .text_size(text_rem(13.))
                            .text_color(pal.err)
                            .child(err),
                    )
                })
                .child(
                    h_flex()
                        .gap_1p5()
                        .justify_end()
                        .child(
                            Button::new("hist-exact-clear")
                                .small()
                                .ghost()
                                .label("清除")
                                .on_click(move |_, window, cx| {
                                    let cb_i = cb_clear.clone();
                                    let _ = w_clear.update(cx, |this, cx| cb_i(this, window, cx));
                                    let _ = p_clear.update(cx, |p, cx| p.dismiss(window, cx));
                                }),
                        )
                        .child(
                            Button::new("hist-exact-apply")
                                .small()
                                .primary()
                                .label("应用起止小时")
                                .on_click(move |_, window, cx| {
                                    let cb_i = cb_apply.clone();
                                    let _ = w_apply.update(cx, |this, cx| cb_i(this, window, cx));
                                }),
                        ),
                )
        })
        .into_any_element()
}

#[inline(never)]
fn build_hist_daily_popover<V: 'static>(
    vm: &NetFacetViewModel,
    time_inputs: &HistoryTimeInputs<'_>,
    pal: Palette,
    cx: &Context<V>,
    handlers: &HistoryHandlers<V>,
) -> AnyElement {
    let cur_daily = vm.query.history_daily_hours;
    let daily_from_inp = time_inputs.daily_from.clone();
    let daily_to_inp = time_inputs.daily_to.clone();
    let daily_err = vm.view.history_daily_hours_error.clone();
    let weak_daily = cx.entity().downgrade();
    let on_daily_cb = handlers.on_daily_hours.clone();
    let on_apply_daily = handlers.on_apply_custom_daily_hours.clone();
    Popover::new("hist-daily-popover")
        .trigger(
            super::ui_kit::select_trigger("hist-daily-hours-btn", match cur_daily {
                Some((f, t)) => format!("每日 {}", format_daily_hours_label(f, t)),
                None => "每日时段".to_string(),
            }, cur_daily.is_some(), pal),
        )
        .content(move |_, _, cx| {
            let pop_weak = cx.entity().downgrade();
            let presets: [(&'static str, &'static str, Option<(u8, u8)>); 6] = [
                ("hdaily-all", "全天（不限）", None),
                ("hdaily-night", "夜间 00:00~08:00", Some((0, 8))),
                ("hdaily-work", "白天 08:00~18:00", Some((8, 18))),
                ("hdaily-eve", "晚间 18:00~24:00", Some((18, 24))),
                ("hdaily-day", "日间 09:00~21:00", Some((9, 21))),
                ("hdaily-overnight", "跨夜 22:00~次日 06:00", Some((22, 6))),
            ];
            let w_custom = weak_daily.clone();
            let cb_custom = on_apply_daily.clone();
            v_flex()
                .w(super::ui_kit::menu_width::form())
                .gap_1()
                .child(popover_section_header("每日时段", pal))
                .children(presets.into_iter().map(|(id, lbl, val)| {
                    let active = cur_daily == val;
                    let w = weak_daily.clone();
                    let pw = pop_weak.clone();
                    let cb = on_daily_cb.clone();
                    popover_check_item(id, lbl, active, false, None, pal)
                        .on_click(move |_, window, cx| {
                            if !active {
                                let _ = w.update(cx, |this, cx| cb(this, val, window, cx));
                            }
                            let _ = pw.update(cx, |p, cx| p.dismiss(window, cx));
                        })
                }))
                .child(
                    v_flex()
                        .pt_1p5()
                        .mt_1()
                        .border_t_1()
                        .border_color(pal.border)
                        .gap_1p5()
                        .child(div().text_size(text_rem(13.)).text_color(pal.text_3).child("自定义每日起止小时（0~23 / 0~24）"))
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(Input::new(&daily_from_inp).id("hist-daily-from-input").small().flex_1().min_w_0())
                                .child(div().text_size(text_rem(13.)).text_color(pal.text_3).child("~"))
                                .child(Input::new(&daily_to_inp).id("hist-daily-to-input").small().flex_1().min_w_0())
                                .child(
                                    Button::new("hist-daily-apply")
                                        .flex_shrink_0()
                                        .small()
                                        .primary()
                                        .label("应用")
                                        .on_click(move |_, window, cx| {
                                            let cb_i = cb_custom.clone();
                                            let _ = w_custom.update(cx, |this, cx| cb_i(this, window, cx));
                                        }),
                                ),
                        )
                        .when_some(daily_err.clone(), |el, err| {
                            el.child(
                                div()
                                    .id("hist-daily-error")
                                    .test_support()
                                    .text_size(text_rem(13.))
                                    .text_color(pal.err)
                                    .child(err),
                            )
                        }),
                )
        })
        .into_any_element()
}

#[inline(never)]
fn build_hist_summary_card<V: 'static>(
    vm: &NetFacetViewModel,
    pal: Palette,
    dataset: &HistoryDataset,
    shown_total_str: String,
    srum_coarse: bool,
    has_capture_anomaly: bool,
    cx: &Context<V>,
) -> AnyElement {
    let active_label = history_view_label(vm.query.history_view, dataset.scope);
    panel_card(pal)
        .px_3()
        .py_1p5()
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(
                    h_flex()
                        .min_w_0()
                        .gap_3()
                        .items_baseline()
                        .flex_wrap()
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .gap_1p5()
                                .items_baseline()
                                .whitespace_nowrap()
                                .child(
                                    div()
                                        .text_size(text_rem(12.))
                                        .text_color(pal.text_3)
                                        .child("所选范围累计"),
                                )
                                .child(
                                    div()
                                        .id("hist-summary-total")
                                        .test_support()
                                        .aria_label(shown_total_str.clone())
                                        .font(mono_font(cx))
                                        .text_size(text_rem(16.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(pal.text_1)
                                        .child(shown_total_str),
                                ),
                        )
                        .child(
                            div()
                                .id("hist-granularity-meta")
                                .test_support()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_size(text_rem(12.))
                                .text_color(pal.text_2)
                                .child(format!(
                                    "{} · {}{}",
                                    match dataset.resolved_granularity {
                                        Granularity::Auto => "自动",
                                        Granularity::Hour => "按小时",
                                        Granularity::Day => "按日",
                                        Granularity::Week => "按周",
                                        Granularity::Month => "按月",
                                    },
                                    scope_label(dataset.scope),
                                    match (
                                        vm.query.history_exact_hours,
                                        vm.query.history_daily_hours
                                    ) {
                                        (Some((ef, et)), Some((df, dt))) => format!(
                                            " · 起止 {} · 每日 {}",
                                            format_exact_hours_label(
                                                vm.query.history_from_day,
                                                vm.query.history_to_day,
                                                ef,
                                                et
                                            ),
                                            format_daily_hours_label(df, dt)
                                        ),
                                        (Some((ef, et)), None) => format!(
                                            " · 起止 {}",
                                            format_exact_hours_label(
                                                vm.query.history_from_day,
                                                vm.query.history_to_day,
                                                ef,
                                                et
                                            )
                                        ),
                                        (None, Some((df, dt))) => format!(
                                            " · 每日 {}",
                                            format_daily_hours_label(df, dt)
                                        ),
                                        _ => String::new(),
                                    },
                                )),
                        )
                        .when(srum_coarse, |el| {
                            el.child(
                                div()
                                    .id("hist-srum-coarse-badge")
                                    .test_support()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .px_2()
                                    .py(px(1.5))
                                    .rounded(px(5.))
                                    .bg(pal.up_fill)
                                    .border_1()
                                    .border_color(pal.up)
                                    .text_size(TypeToken::Meta.rem())
                                    .text_color(pal.up)
                                    .child("Windows 历史"),
                            )
                        })
                        .when(has_capture_anomaly && !srum_coarse, |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_size(TypeToken::Meta.rem())
                                    .text_color(pal.up)
                                    .child("存在采集丢包或计数重置"),
                            )
                        }),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .px_2()
                        .py(px(2.))
                        .rounded(px(6.))
                        .bg(pal.bg_subtle)
                        .border_1()
                        .border_color(pal.border)
                        .text_size(TypeToken::Meta.rem())
                        .text_color(pal.text_2)
                        .child(format!("当前分区：{active_label}")),
                ),
        )
        .into_any_element()
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn build_hist_vertical_workspace<V: 'static>(
    vm: &NetFacetViewModel,
    pal: Palette,
    dataset: &HistoryDataset,
    scroll_handle: &ScrollHandle,
    trend_scroll_handle: &ScrollHandle,
    scroll_tracker: &Rc<RefCell<HistoryScrollTracker>>,
    trend_canvas_bounds: Rc<Cell<Bounds<Pixels>>>,
    cx: &mut Context<V>,
    handlers: &HistoryHandlers<V>,
) -> AnyElement {
    let dir = dataset.direction;
    let active_view = vm.query.history_view;
    let scope = dataset.scope;

    let nav_items: Vec<AnyElement> = HISTORY_SECTION_ORDER
        .into_iter()
        .map(|view| {
            let active = active_view == view;
            let cb = handlers.on_view.clone();
            let title = history_view_label(view, scope);
            h_flex()
                .id(history_view_anchor_id(view))
                .test_support()
                .aria_label(title)
                .w_full()
                .h(px(36.))
                .px_2p5()
                .gap_2()
                .rounded(px(8.))
                .items_center()
                .cursor_pointer()
                .border_1()
                .border_color(if active { pal.border } else { gpui_kit::Hsla::transparent_black() })
                .when(active, |el| el.bg(pal.bg_card))
                .hover(|s| s.bg(pal.bg_hover))
                .on_click(cx.listener(move |this, _, window, cx| {
                    cb(this, view, window, cx);
                }))
                .child(
                    div()
                        .w(px(3.))
                        .h(px(16.))
                        .rounded_full()
                        .bg(if active { pal.accent } else { gpui_kit::Hsla::transparent_black() }),
                )
                .child(ui_icon(
                    history_view_icon(view),
                    15.0,
                    if active { pal.accent_text } else { pal.text_3 },
                ))
                .child(
                    div()
                        .text_size(text_rem(13.5))
                        .whitespace_nowrap()
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if active { pal.text_1 } else { pal.text_2 })
                        .child(title),
                )
                .into_any_element()
        })
        .collect();

    let wrap_section = |view: HistoryView, body: AnyElement| -> AnyElement {
        let active = active_view == view;
        let tracker_s = scroll_tracker.clone();
        let title = if view == HistoryView::Calendar {
            "日历 · 日用量分析"
        } else {
            history_view_label(view, scope)
        };
        let updating = vm.data.history_section_loading.contains(&view)
            && pending_section_preview(vm, view).is_some()
            && live_matching_section_result(vm, view).is_none();
        panel_card(pal)
            .id(history_view_section_id(view))
            .test_support()
            .w_full()
            .when(view == HistoryView::Table, |card| {
                card.min_h(scroll_handle.bounds().size.height)
            })
            .p_3()
            .gap_2p5()
            .border_color(if active { pal.border_strong } else { pal.border })
            .on_prepaint(move |bounds, _, _| {
                let mut tr = tracker_s.borrow_mut();
                let rel_y = (f32::from(bounds.origin.y) - tr.content_origin_y).max(0.0);
                tr.section_offsets.insert(view, rel_y);
            })
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(ui_icon(
                                history_view_icon(view),
                                16.0,
                                if active { pal.accent_text } else { pal.text_3 },
                            ))
                            .child(section_title(title, pal))
                            .when(updating, |header| {
                                header.child(div().text_size(TypeToken::Meta.rem()).text_color(pal.text_3).child("更新中"))
                            }),
                    ),
            )
            .child(body)
            .into_any_element()
    };

    let empty_ds = || HistoryDataset {
        from_day: vm.query.history_from_day,
        to_day: vm.query.history_to_day,
        scope: vm.query.history_scope,
        direction: vm.query.history_direction,
        resolved_granularity: Granularity::Day,
        total_rx: 0,
        total_tx: 0,
        hours: Vec::new(),
        days: Vec::new(),
        trend_buckets: Vec::new(),
        items: Vec::new(),
    };
    let resolve_section_state = |sec: HistoryView| -> (Option<HistoryDataset>, Option<String>, bool) {
        if vm.data.mode != BackendMode::LiveService {
            return (Some(dataset.clone()), None, false);
        }
        let sec_loading =
            vm.data.history_loading || vm.data.history_section_loading.contains(&sec);
        let sec_err = vm
            .data
            .history_section_errors
            .get(&sec)
            .cloned()
            .or_else(|| vm.data.history_error.clone());
        match live_matching_section_result(vm, sec).or_else(|| pending_section_preview(vm, sec)) {
            Some(res) => match parse_single_live_section_dataset(vm, sec, res) {
                Ok(ds) => (Some(ds), None, sec_loading),
                Err(err) => (None, Some(err), false),
            },
            None => (None, sec_err, sec_loading),
        }
    };

    let (trend_ds, trend_err, trend_loading) = resolve_section_state(HistoryView::Trend);
    let (breakdown_ds, breakdown_err, breakdown_loading) =
        resolve_section_state(HistoryView::Breakdown);
    let (calendar_ds, calendar_err, calendar_loading) =
        resolve_section_state(HistoryView::Calendar);
    let (treemap_ds, treemap_err, treemap_loading) = resolve_section_state(HistoryView::Treemap);
    let (table_ds, table_err, table_loading) = resolve_section_state(HistoryView::Table);

    let sec_status_banner = |id: &'static str, msg: String, color: gpui_kit::Hsla| -> AnyElement {
        h_flex()
            .id(id)
            .test_support()
            .w_full()
            .min_h(px(72.))
            .px_3()
            .py_4()
            .rounded(px(8.))
            .bg(pal.bg_subtle)
            .border_1()
            .border_color(pal.border)
            .items_center()
            .justify_center()
            .text_size(text_rem(13.5))
            .text_color(color)
            .child(msg)
            .into_any_element()
    };

    let sec_trend = wrap_section(
        HistoryView::Trend,
        if let Some(ds) = trend_ds.as_ref() {
            render_history_trend_view(
                vm,
                pal,
                ds,
                dir,
                trend_scroll_handle,
                trend_canvas_bounds,
                cx,
                handlers,
            )
        } else if let Some(err) = trend_err {
            sec_status_banner("hist-trend-error", format!("趋势加载失败：{err}"), pal.err)
        } else if trend_loading {
            sec_status_banner("hist-trend-loading", "正在加载趋势数据…".into(), pal.text_2)
        } else {
            let empty = empty_ds();
            render_history_trend_view(
                vm,
                pal,
                &empty,
                dir,
                trend_scroll_handle,
                trend_canvas_bounds,
                cx,
                handlers,
            )
        },
    );
    let sec_breakdown = wrap_section(
        HistoryView::Breakdown,
        render_history_breakdown_view(
            vm,
            pal,
            breakdown_ds.as_ref(),
            breakdown_loading,
            breakdown_err.as_deref(),
            dir,
            cx,
            handlers,
        ),
    );
    let sec_calendar = wrap_section(
        HistoryView::Calendar,
        render_history_calendar_view(
            vm,
            pal,
            calendar_ds.as_ref(),
            calendar_loading,
            calendar_err.as_deref(),
            dir,
            f32::from(scroll_handle.bounds().size.width),
            cx,
            handlers,
        ),
    );
    let sec_treemap = wrap_section(
        HistoryView::Treemap,
        if let Some(ds) = treemap_ds.as_ref() {
            render_history_treemap_view(vm, pal, ds, dir, scroll_tracker, cx, handlers)
        } else if let Some(err) = treemap_err {
            sec_status_banner("hist-treemap-error", format!("矩形树图加载失败：{err}"), pal.err)
        } else if treemap_loading {
            sec_status_banner("hist-treemap-loading", "正在加载矩形树图数据…".into(), pal.text_2)
        } else {
            sec_status_banner("hist-treemap-unavailable", "矩形树图数据尚未就绪".into(), pal.text_3)
        },
    );
    let sec_table = wrap_section(
        HistoryView::Table,
        render_history_table_view(
            vm,
            pal,
            table_ds.as_ref(),
            table_loading,
            table_err.as_deref(),
            dir,
            cx,
            handlers,
        ),
    );

    let tracker_root = scroll_tracker.clone();
    let on_scroll_sync = handlers.on_scroll_sync.clone();

    h_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .gap_4()
        .items_stretch()
        // Fixed left vertical section anchor navigation
        .child(
            v_flex()
                .id("hist-vertical-nav")
                .test_support()
                .w(px(132.))
                .flex_shrink_0()
                .gap_1()
                .pt_0p5()
                .children(nav_items),
        )
        // Right continuously scrollable vertical sections pane with single vertical scrollbar
        .child(
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .child(
                    div()
                        .id("hist-sections-scroll")
                        .test_support()
                        .size_full()
                        .overflow_y_scroll()
                        .restrict_scroll_to_axis()
                        .track_scroll(scroll_handle)
                        .on_scroll(cx.listener(move |this, _: &ScrollEvent, window, cx| {
                            on_scroll_sync(this, window, cx);
                        }))
                        .child(
                            v_flex()
                                .w_full()
                                .pr_3()
                                .pb_6()
                                .gap_3p5()
                                .on_prepaint(move |bounds, _, _| {
                                    tracker_root.borrow_mut().content_origin_y =
                                        f32::from(bounds.origin.y);
                                })
                                .child(sec_trend)
                                .child(sec_breakdown)
                                .child(sec_calendar)
                                .child(sec_treemap)
                                .child(sec_table),
                        ),
                )
                .vertical_scrollbar(scroll_handle),
        )
        .into_any_element()
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn render_history_trend_view<V: 'static>(
    vm: &NetFacetViewModel,
    pal: Palette,
    dataset: &HistoryDataset,
    dir: Direction,
    trend_scroll_handle: &ScrollHandle,
    canvas_bounds: Rc<Cell<Bounds<Pixels>>>,
    cx: &mut Context<V>,
    handlers: &HistoryHandlers<V>,
) -> AnyElement {
    let buckets = &dataset.trend_buckets;
    let count = buckets.len();
    let raw_max = buckets.iter().map(|b| b.value(dir)).max().unwrap_or(0);
    let y_axis = compute_nice_y_axis(raw_max, vm.prefs.size_base);
    let y_ceiling = y_axis.ceiling_bytes.max(1);
    let is_line = vm.query.history_trend_line;
    let hovered_ix = vm.view.history_trend_hovered.filter(|&i| i < count);

    let gran_btn = |id: &'static str, lbl: &'static str, g: Granularity| {
        let active = vm.query.history_granularity == g;
        let cb = handlers.on_granularity.clone();
        Button::new(id)
            .small()
            .ghost()
            .label(lbl)
            .when(active, |b| b.primary())
            .when(!active, |button| {
                button.on_click(cx.listener(move |this, _, window, cx| cb(this, g, window, cx)))
            })
    };
    let on_line1 = handlers.on_toggle_trend_line.clone();
    let on_line2 = handlers.on_toggle_trend_line.clone();

    let plot_h = 224.0_f32;
    let pad_top = 12.0_f32;
    let pad_bottom = 8.0_f32;
    let inner_h = (plot_h - pad_top - pad_bottom).max(1.0);
    let x_axis_h = 24.0_f32;
    let bar_track_h = pad_top + inner_h + x_axis_h;
    let peak = buckets.iter().filter(|bucket| bucket.has_data)
        .max_by_key(|bucket| bucket.value(dir));
    let updating = vm.data.history_section_loading.contains(&HistoryView::Trend)
        && live_matching_section_result(vm, HistoryView::Trend).is_none();
    let metrics = vm.prefs.metrics();
    let y_axis_w = (72.0 * metrics.factor).round();

    // Left Y-axis gutter with 5 nice ticks & units aligned to the 5 horizontal grid lines
    let y_axis_col = div()
        .id("hist-trend-y-axis")
        .test_support()
        .aria_label(
            y_axis
                .ticks
                .first()
                .map(|t| t.label.clone())
                .unwrap_or_default(),
        )
        .relative()
        .w(px(y_axis_w))
        .h(px(plot_h))
        .flex_shrink_0()
        .pr_2()
        .children(y_axis.ticks.iter().map(|tick| {
            let y_px = pad_top + inner_h * (1.0 - tick.frac);
            div()
                .absolute()
                .right_2()
                .top(px((y_px - 8.0).max(0.0)))
                .font(mono_font(cx))
                .text_size(TypeToken::Micro.rem())
                .text_color(pal.text_3)
                .whitespace_nowrap()
                .child(tick.label.clone())
        }));

    // Floating follow-and-avoid hover bubble (zero layout space, zero event swallowing,
    // honest "无采集记录" for missing buckets instead of fabricating 0 B).
    let hover_card = hovered_ix
        .and_then(|ix| buckets.get(ix).map(|b| (ix, b)))
        .map(|(ix, b)| {
            let pos_frac = if count <= 1 {
                0.5_f32
            } else if is_line {
                ix as f32 / (count - 1) as f32
            } else {
                (ix as f32 + 0.5) / count as f32
            };
            let val_frac = if b.has_data {
                (b.value(dir) as f64 / y_ceiling as f64).clamp(0.0, 1.0) as f32
            } else {
                0.0
            };
            let anchor_y = if b.has_data && b.value(dir) > 0 {
                (pad_top + inner_h * (1.0 - val_frac) - 10.0).clamp(4.0, (plot_h - 108.0).max(4.0))
            } else {
                (pad_top + inner_h * 0.24).clamp(4.0, (plot_h - 108.0).max(4.0))
            };

            let bw = f32::from(canvas_bounds.get().size.width).max(320.0);
            let prefer_right = if !is_line && count > 24 {
                let scroll_x = f32::from(trend_scroll_handle.offset().x);
                let visible_x = pos_frac * bw + scroll_x;
                let max_scroll = f32::from(trend_scroll_handle.max_offset().x).max(0.0);
                let approx_vp = (bw - max_scroll).max(260.0);
                visible_x < approx_vp * 0.56
            } else {
                pos_frac < 0.58
            };
            let (anchor, offset) = if prefer_right {
                (Anchor::TopLeft, point(px(14.), px(-4.)))
            } else {
                (Anchor::TopRight, point(px(-14.), px(-4.)))
            };
            let min_w = (176.0 * metrics.factor).round();
            let aria_val = if b.has_data {
                fmt_size(b.value(dir), vm.prefs.size_base)
            } else {
                "无采集记录".to_string()
            };

            let mut card = v_flex()
                .id("hist-trend-hover-card")
                .test_support()
                .aria_label(format!("{} {aria_val}", b.csv_key))
                .font(ui_font(cx))
                .min_w(px(min_w))
                .px_2p5()
                .py_2()
                .rounded(px(8.))
                .bg(pal.bg_popover)
                .border_1()
                .border_color(pal.border_strong)
                .shadow_lg()
                .gap_1()
                .text_color(pal.text_1)
                .child(
                    div()
                        .pb_1()
                        .border_b_1()
                        .border_color(pal.border)
                        .font(mono_font(cx))
                        .text_size(TypeToken::Meta.rem())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(pal.text_1)
                        .whitespace_nowrap()
                        .child(clean_history_bucket_label(&b.csv_key)),
                );

            if b.has_data {
                let down_dim = dir == Direction::Upload;
                let up_dim = dir == Direction::Download;
                card = card
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_4()
                            .whitespace_nowrap()
                            .when(up_dim, |el| el.opacity(0.62))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .text_size(TypeToken::Meta.rem())
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(pal.up)
                                            .child("↑"),
                                    )
                                    .child(div().text_color(pal.text_2).child("上传")),
                            )
                            .child(
                                div()
                                    .font(mono_font(cx))
                                    .text_size(TypeToken::BodyCompact.rem())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text_1)
                                    .child(fmt_size(b.tx, vm.prefs.size_base)),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_4()
                            .whitespace_nowrap()
                            .when(down_dim, |el| el.opacity(0.62))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .text_size(TypeToken::Meta.rem())
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(pal.down)
                                            .child("↓"),
                                    )
                                    .child(div().text_color(pal.text_2).child("下载")),
                            )
                            .child(
                                div()
                                    .font(mono_font(cx))
                                    .text_size(TypeToken::BodyCompact.rem())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text_1)
                                    .child(fmt_size(b.rx, vm.prefs.size_base)),
                            ),
                    )
                    .child(
                        h_flex()
                            .pt_1()
                            .mt_0p5()
                            .border_t_1()
                            .border_color(pal.border)
                            .items_center()
                            .justify_between()
                            .gap_4()
                            .whitespace_nowrap()
                            .child(
                                div()
                                    .text_size(TypeToken::Meta.rem())
                                    .text_color(pal.text_2)
                                    .child("合计"),
                            )
                            .child(
                                div()
                                    .font(mono_font(cx))
                                    .text_size(TypeToken::BodyCompact.rem())
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(pal.text_1)
                                    .child(fmt_size(
                                        b.rx.saturating_add(b.tx),
                                        vm.prefs.size_base,
                                    )),
                            ),
                    );
            } else {
                card = card.child(
                    div()
                        .text_size(TypeToken::Meta.rem())
                        .text_color(pal.text_3)
                        .whitespace_nowrap()
                        .child("无采集记录"),
                );
            }

            div()
                .absolute()
                .left(relative(pos_frac))
                .top(px(anchor_y))
                .child(
                    deferred(
                        anchored()
                            .position_mode(AnchoredPositionMode::Local)
                            .anchor(anchor)
                            .offset(offset)
                            .child(card),
                    )
                    .with_priority(5),
                )
        });

    let bucket_labels: Vec<String> = buckets
        .iter()
        .map(|b| clean_history_bucket_label(&b.label))
        .collect();
    let x_ticks = compute_x_axis_ticks(&bucket_labels, 7, is_line);

    let plot_body: AnyElement = if buckets.is_empty() {
        h_flex()
            .flex_1()
            .h(px(plot_h))
            .items_center()
            .justify_center()
            .text_size(text_rem(14.))
            .text_color(pal.text_3)
            .child("当前范围无趋势记录")
            .into_any_element()
    } else if is_line {
        let pts_norm: Vec<(f32, f32, bool)> = buckets
            .iter()
            .enumerate()
            .map(|(i, b)| {
                let x = if count > 1 {
                    i as f32 / (count - 1) as f32
                } else {
                    0.5
                };
                let y = if b.has_data {
                    (b.value(dir) as f64 / y_ceiling as f64).clamp(0.0, 1.0) as f32
                } else {
                    0.0
                };
                (x, y, b.has_data)
            })
            .collect();
        let line_col = match dir {
            Direction::Upload => pal.up,
            _ => pal.down,
        };
        let fill_col = match dir {
            Direction::Upload => pal.up_fill,
            _ => pal.down_fill,
        };
        let miss_col = Hsla { a: 0.05, ..pal.text_3 };
        let grid_col = pal.grid_line;
        let base_col = pal.border_strong;
        let cross_col = pal.border_strong;
        let tick_fracs: Vec<f32> = y_axis.ticks.iter().map(|t| t.frac).collect();
        let bounds_paint = canvas_bounds.clone();
        let bounds_move = canvas_bounds.clone();
        let bounds_click = canvas_bounds.clone();
        let on_hover_mv = handlers.on_hover_trend_bucket.clone();
        let on_hover_lv = handlers.on_hover_trend_bucket.clone();
        let on_drill = handlers.on_drill_bucket.clone();
        let keys_for_click: Vec<HistoryBucketKey> = buckets.iter().map(|b| b.key).collect();
        let line_ref_w = f32::from(canvas_bounds.get().size.width).max(460.0);
        let line_x_placements =
            compute_x_axis_tick_placements(&x_ticks, line_ref_w, 6.6 * metrics.factor);

        v_flex()
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .id("hist-trend-line-canvas")
                    .test_support()
                    .relative()
                    .w_full()
                    .h(px(plot_h))
                    .cursor_pointer()
                    .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, window, cx| {
                        let b = bounds_move.get();
                        let rel_x = f32::from(ev.position.x) - f32::from(b.origin.x);
                        let hit = hit_test_trend_bucket(rel_x, f32::from(b.size.width), count, true);
                        on_hover_mv(this, hit, window, cx);
                    }))
                    .on_hover(cx.listener(move |this, entered: &bool, window, cx| {
                        if !*entered {
                            on_hover_lv(this, None, window, cx);
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                            let b = bounds_click.get();
                            let rel_x = f32::from(ev.position.x) - f32::from(b.origin.x);
                            if let Some(ix) =
                                hit_test_trend_bucket(rel_x, f32::from(b.size.width), count, true)
                            {
                                if let Some(&key) = keys_for_click.get(ix) {
                                    on_drill(this, key, window, cx);
                                }
                            }
                        }),
                    )
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                bounds_paint.set(bounds);
                            },
                            move |bounds, (), window, _| {
                                let w = f32::from(bounds.size.width).max(1.0);
                                let base_y = bounds.origin.y + px(pad_top + inner_h);

                                // Subtle vertical bands for missing (`!has_data`) intervals so gaps
                                // stay visually honest instead of collapsing to a fake 0 B baseline.
                                let step_w = if count > 1 {
                                    w / (count - 1) as f32
                                } else {
                                    w
                                };
                                for &(nx, _, has_data) in &pts_norm {
                                    if !has_data {
                                        let x0 = (nx * w - step_w * 0.45).max(0.0);
                                        let x1 = (nx * w + step_w * 0.45).min(w);
                                        if x1 > x0 + 0.5 {
                                            window.paint_quad(gpui_kit::fill(
                                                Bounds::new(
                                                    point(bounds.origin.x + px(x0), bounds.origin.y + px(pad_top)),
                                                    gpui_kit::size(px(x1 - x0), px(inner_h)),
                                                ),
                                                miss_col,
                                            ));
                                        }
                                    }
                                }

                                // Horizontal grid lines & baseline
                                for &tf in &tick_fracs {
                                    let gy = bounds.origin.y + px(pad_top + inner_h * (1.0 - tf));
                                    let mut gb = PathBuilder::stroke(px(1.0));
                                    gb.move_to(point(bounds.origin.x, gy));
                                    gb.line_to(point(bounds.origin.x + px(w), gy));
                                    if let Ok(gp) = gb.build() {
                                        window.paint_path(
                                            gp,
                                            if tf <= 0.001 { base_col } else { grid_col },
                                        );
                                    }
                                }

                                // Split into contiguous `has_data` segments (never bridging missing gaps as 0)
                                let mut seg_start: Option<usize> = None;
                                for idx in 0..=pts_norm.len() {
                                    let valid = pts_norm.get(idx).is_some_and(|p| p.2);
                                    if valid {
                                        if seg_start.is_none() {
                                            seg_start = Some(idx);
                                        }
                                    } else if let Some(s) = seg_start.take() {
                                        let seg = &pts_norm[s..idx];
                                        if seg.len() >= 2 {
                                            let mut ab = PathBuilder::fill();
                                            let p0 = seg[0];
                                            ab.move_to(point(bounds.origin.x + px(p0.0 * w), base_y));
                                            for &(nx, ny, _) in seg {
                                                ab.line_to(point(
                                                    bounds.origin.x + px(nx * w),
                                                    bounds.origin.y + px(pad_top + inner_h * (1.0 - ny)),
                                                ));
                                            }
                                            let last = seg[seg.len() - 1];
                                            ab.line_to(point(bounds.origin.x + px(last.0 * w), base_y));
                                            ab.close();
                                            if let Ok(ap) = ab.build() {
                                                window.paint_path(ap, fill_col);
                                            }

                                            let mut pb = PathBuilder::stroke(px(2.0));
                                            pb.move_to(point(
                                                bounds.origin.x + px(p0.0 * w),
                                                bounds.origin.y + px(pad_top + inner_h * (1.0 - p0.1)),
                                            ));
                                            for &(nx, ny, _) in &seg[1..] {
                                                pb.line_to(point(
                                                    bounds.origin.x + px(nx * w),
                                                    bounds.origin.y + px(pad_top + inner_h * (1.0 - ny)),
                                                ));
                                            }
                                            if let Ok(path) = pb.build() {
                                                window.paint_path(path, line_col);
                                            }
                                        } else if let Some(&(nx, ny, _)) = seg.first() {
                                            // Single isolated valid data point: draw crisp marker
                                            let hx = bounds.origin.x + px(nx * w);
                                            let hy = bounds.origin.y + px(pad_top + inner_h * (1.0 - ny));
                                            let r = 3.5_f32;
                                            let mut mb = PathBuilder::fill();
                                            mb.move_to(point(hx - px(r), hy));
                                            mb.line_to(point(hx, hy - px(r)));
                                            mb.line_to(point(hx + px(r), hy));
                                            mb.line_to(point(hx, hy + px(r)));
                                            mb.close();
                                            if let Ok(mp) = mb.build() {
                                                window.paint_path(mp, line_col);
                                            }
                                        }
                                    }
                                }

                                // Hover vertical crosshair + marker (only show point marker when has_data)
                                if let Some(h_ix) = hovered_ix {
                                    if let Some(&(nx, ny, has_data)) = pts_norm.get(h_ix) {
                                        let hx = bounds.origin.x + px(nx * w);
                                        let mut cb = PathBuilder::stroke(px(1.0));
                                        cb.move_to(point(hx, bounds.origin.y + px(pad_top)));
                                        cb.line_to(point(hx, base_y));
                                        if let Ok(cp) = cb.build() {
                                            window.paint_path(cp, cross_col);
                                        }
                                        if has_data {
                                            let hy = bounds.origin.y + px(pad_top + inner_h * (1.0 - ny));
                                            let r = 4.2_f32;
                                            let mut mb = PathBuilder::fill();
                                            mb.move_to(point(hx - px(r), hy));
                                            mb.line_to(point(hx, hy - px(r)));
                                            mb.line_to(point(hx + px(r), hy));
                                            mb.line_to(point(hx, hy + px(r)));
                                            mb.close();
                                            if let Ok(mp) = mb.build() {
                                                window.paint_path(mp, line_col);
                                            }
                                        }
                                    }
                                }
                            },
                        )
                        .size_full(),
                    )
                    .children(hover_card),
            )
            // X-axis time labels (accurately anchored via compute_x_axis_tick_placements)
            .child(
                div()
                    .id("hist-trend-x-axis")
                    .test_support()
                    .aria_label(format!("{}", line_x_placements.len()))
                    .relative()
                    .w_full()
                    .h(px(x_axis_h))
                    .children(line_x_placements.into_iter().map(|p| {
                        let base = div()
                            .absolute()
                            .top_1()
                            .w(px(p.box_width_px))
                            .flex()
                            .items_center()
                            .font(mono_font(cx))
                            .text_size(TypeToken::Micro.rem())
                            .text_color(pal.text_3)
                            .whitespace_nowrap()
                            .child(p.label);
                        match p.anchor {
                            TrendXTickAnchor::LeftEdge => base.left_0().justify_start(),
                            TrendXTickAnchor::CenterAtFrac => base
                                .left(relative(p.frac))
                                .ml(px(-p.box_width_px * 0.5))
                                .justify_center(),
                            TrendXTickAnchor::RightEdge => base.right_0().justify_end(),
                        }
                    })),
            )
            .into_any_element()
    } else {
        let bounds_bar_paint = canvas_bounds.clone();
        let on_hover_bar_leave = handlers.on_hover_trend_bucket.clone();

        let dense_hours = dataset.resolved_granularity == Granularity::Hour && (25..=169).contains(&count);
        let min_bar = if count <= 31 { 14.0_f32 } else { 9.0_f32 };
        let gap_px = if dense_hours { 0. } else if count > 40 { 3.0_f32 } else { 6.0_f32 };
        let min_content_w = if count > 24 && !dense_hours {
            count as f32 * (min_bar + 4.0) + count.saturating_sub(1) as f32 * gap_px
        } else {
            0.0_f32
        };
        let measured_w = f32::from(canvas_bounds.get().size.width);
        let eff_bar_area_w = if min_content_w > 0.0 {
            min_content_w.max(measured_w)
        } else if measured_w > 120.0 {
            measured_w
        } else {
            560.0
        };
        let approx_slot_w = (eff_bar_area_w / count.max(1) as f32).max(1.0);
        let bar_w_base = ((approx_slot_w - gap_px) * 0.62)
            .clamp(5., 56. * metrics.factor);
        let use_compact_x_lbl = (dataset.from_day / 10000 == dataset.to_day / 10000
            && dataset.resolved_granularity == Granularity::Day)
            || (count <= 24 && approx_slot_w < 78.0 * metrics.factor);
        let sample_lbl_chars = buckets
            .first()
            .map(|b| short_bar_x_label(&b.label, use_compact_x_lbl).chars().count())
            .unwrap_or(5)
            .max(4);
        let min_lbl_w = (sample_lbl_chars as f32 * 6.8 + 12.0) * metrics.factor;
        let pin_ends = !dense_hours && approx_slot_w < min_lbl_w;
        let label_step = if dense_hours {
            24 * ((54. * metrics.factor / (24. * approx_slot_w)).ceil() as usize).max(1)
        } else if count <= 1 {
            1
        } else {
            ((min_lbl_w / approx_slot_w).ceil() as usize).max(1)
        };

        v_flex()
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .relative()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("hist-trend-scroll")
                            .test_support()
                            .relative()
                            .flex()
                            .w_full()
                            .overflow_hidden()
                            .track_scroll(trend_scroll_handle)
                            .on_hover(cx.listener(move |this, entered: &bool, window, cx| {
                                if !*entered {
                                    on_hover_bar_leave(this, None, window, cx);
                                }
                            }))
                            .child(
                                div()
                                    .relative()
                                    .flex_shrink_0()
                                    .min_w_full()
                                    .when(min_content_w > 0.0, |el| el.w(px(min_content_w)))
                                    .h(px(bar_track_h))
                                    .on_prepaint(move |bounds, _, _| {
                                        bounds_bar_paint.set(bounds);
                                    })
                                    // Horizontal grid lines behind bars (aligned pixel-for-pixel to Y-axis ticks)
                                    .children(y_axis.ticks.iter().map(|tick| {
                                        let y_px = pad_top + inner_h * (1.0 - tick.frac);
                                        div()
                                            .absolute()
                                            .left_0()
                                            .right_0()
                                            .top(px(y_px))
                                            .h(px(1.))
                                            .bg(if tick.frac <= 0.001 {
                                                pal.border_strong
                                            } else {
                                                pal.grid_line
                                            })
                                    }))
                                    .child(
                                        h_flex()
                                            .id("hist-trend-bars")
                                            .test_support()
                                            .aria_label(format!("{count}"))
                                            .h(px(bar_track_h))
                                            .min_w_full()
                                            .pt(px(pad_top))
                                            .items_start()
                                            .gap(px(gap_px))
                                            .children(buckets.iter().enumerate().map(|(ix, b)| {
                                                let val = b.value(dir);
                                                let total_h = if !b.has_data || val == 0 {
                                                    0.0_f32
                                                } else {
                                                    ((val as f64 / y_ceiling as f64) as f32 * inner_h)
                                                        .clamp(4.0, inner_h)
                                                };
                                                let (down_h, up_h) = match dir {
                                                    Direction::Download => (total_h, 0.0),
                                                    Direction::Upload => (0.0, total_h),
                                                    Direction::Total => {
                                                        let up_frac = if val > 0 {
                                                            b.tx as f32 / val as f32
                                                        } else {
                                                            0.0
                                                        };
                                                        (total_h * (1.0 - up_frac), total_h * up_frac)
                                                    }
                                                };
                                                let key = b.key;
                                                let is_hov = hovered_ix == Some(ix);
                                                let on_drill = handlers.on_drill_bucket.clone();
                                                let on_hov = handlers.on_hover_trend_bucket.clone();
                                                let show_lbl =
                                                    ix % label_step == 0
                                                        || (ix + 1 == count
                                                            && (count <= 2
                                                                || (count - 1) % label_step
                                                                    >= (label_step + 1) / 2));
                                                let show_lbl = if dense_hours {
                                                    ix % label_step == (label_step / 2).min(count / 2)
                                                        && (count - ix) as f32 * approx_slot_w > 18.
                                                } else { show_lbl };
                                                let x_lbl = if show_lbl && dense_hours {
                                                    short_bar_x_label(b.label.split_whitespace().next().unwrap_or(""), true)
                                                } else if show_lbl {
                                                    short_bar_x_label(&b.label, use_compact_x_lbl)
                                                } else {
                                                    String::new()
                                                };
                                                v_flex()
                                                    .id(("hist-day-bar", ix))
                                                    .test_support()
                                                    .aria_label(b.csv_key.clone())
                                                    .when(count <= 24 || dense_hours, |el| el.flex_1().min_w_0())
                                                    .when(count > 24 && !dense_hours, |el| el.flex_1().min_w(px(min_bar + 4.)))
                                                    .h(px(inner_h + x_axis_h))
                                                    .justify_start()
                                                    .items_center()
                                                    .cursor_pointer()
                                                    .rounded(px(4.))
                                                    .when(is_hov, |el| el.bg(pal.bg_hover))
                                                    .on_hover(cx.listener(
                                                        move |this, entered: &bool, window, cx| {
                                                            if *entered {
                                                                on_hov(this, Some(ix), window, cx);
                                                            }
                                                        },
                                                    ))
                                                    .on_click(cx.listener(move |this, _, window, cx| {
                                                        on_drill(this, key, window, cx);
                                                    }))
                                                    .child(
                                                        // Exact bar track ending flush on the 0 baseline
                                                        v_flex()
                                                            .h(px(inner_h))
                                                            .when(dense_hours, |track| track.w(relative(0.78)))
                                                            .when(!dense_hours, |track| track.w(px(bar_w_base)))
                                                            .justify_end()
                                                            .items_center()
                                                            .when(!b.has_data, |el| {
                                                                el.pb(px(3.))
                                                                    .child(
                                                                        div()
                                                                            .when(dense_hours, |mark| mark.w(relative(0.55)))
                                                                            .when(!dense_hours, |mark| mark.w(px((bar_w_base * 0.42).clamp(4.0, 12.0))))
                                                                            .h(px(2.))
                                                                            .rounded_full()
                                                                            .bg(pal.border_strong),
                                                                    )
                                                            })
                                                            .when(b.has_data && val == 0, |el| {
                                                                el.child(
                                                                    div()
                                                                        .w_full()
                                                                        .h(px(2.))
                                                                        .bg(Hsla {
                                                                            a: 0.55,
                                                                            ..pal.text_3
                                                                        }),
                                                                )
                                                            })
                                                            .when(b.has_data && val > 0, |el| {
                                                                el.when(up_h > 0.5, |e| {
                                                                    e.child(
                                                                        div()
                                                                            .w_full()
                                                                            .h(px(up_h))
                                                                            .rounded_t(px(2.))
                                                                            .bg(pal.up),
                                                                    )
                                                                })
                                                                .when(down_h > 0.5, |e| {
                                                                    e.child(
                                                                        div()
                                                                            .w_full()
                                                                            .h(px(down_h))
                                                                            .when(up_h <= 0.5, |d| d.rounded_t(px(2.)))
                                                                            .bg(pal.down),
                                                                    )
                                                                })
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .h(px(x_axis_h))
                                                            .pt_1()
                                                            .flex()
                                                            .items_center()
                                                            .when(pin_ends && ix == 0, |label| label.w_full().justify_start())
                                                            .when(pin_ends && ix + 1 == count && ix > 0, |label| label.w_full().justify_end())
                                                            .when(!pin_ends || (ix > 0 && ix + 1 != count), |label| label.justify_center())
                                                            .font(mono_font(cx))
                                                            .text_size(TypeToken::Micro.rem())
                                                            .text_color(pal.text_3)
                                                            .whitespace_nowrap()
                                                            .child(x_lbl),
                                                    )
                                            })),
                                    )
                                    .children(hover_card),
                            ),
                    )
                    .child(ScrollableMask::new(Axis::Horizontal, trend_scroll_handle)),
            )
            .into_any_element()
    };

    v_flex()
        .w_full()
        .gap_2p5()
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .items_center()
                        .child(
                            segmented_bar(pal)
                                .flex_shrink_0()
                                .child(gran_btn("gran-auto", "自动", Granularity::Auto))
                                .child(gran_btn("gran-hour", "按小时", Granularity::Hour))
                                .child(gran_btn("gran-day", "按日", Granularity::Day))
                                .child(gran_btn("gran-week", "按周", Granularity::Week))
                                .child(gran_btn("gran-month", "按月", Granularity::Month)),
                        )
                        .child(
                            segmented_bar(pal)
                                .flex_shrink_0()
                                .child(
                                    Button::new("hist-trend-mode-bar")
                                        .small()
                                        .ghost()
                                        .icon(IconName::ChartColumn)
                                        .label("柱状")
                                        .when(!is_line, |b| b.primary())
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            on_line1(this, false, window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("hist-trend-mode-line")
                                        .small()
                                        .ghost()
                                        .icon(IconName::ChartLine)
                                        .label("折线")
                                        .when(is_line, |b| b.primary())
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            on_line2(this, true, window, cx);
                                        })),
                                ),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_2p5()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .text_size(TypeToken::Meta.rem())
                        .text_color(pal.text_3)
                        .when_some(peak, |row, bucket| row.child(
                            div().font(mono_font(cx)).child(format!("峰值 {}", fmt_size(bucket.value(dir), vm.prefs.size_base)))
                        ))
                        .when(dir != Direction::Download, |el| {
                            el.child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(pal.up))
                                    .child("上传"),
                            )
                        })
                        .when(dir != Direction::Upload, |el| {
                            el.child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(pal.down))
                                    .child("下载"),
                            )
                        }),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .items_start()
                .relative()
                .child(y_axis_col)
                .child(plot_body)
                .when(updating, |plot| plot.child(div().absolute().inset_0().occlude())),
        )
        .into_any_element()
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn render_history_breakdown_view<V: 'static>(
    vm: &NetFacetViewModel,
    pal: Palette,
    dataset: Option<&HistoryDataset>,
    section_loading: bool,
    section_error: Option<&str>,
    dir: Direction,
    cx: &mut Context<V>,
    handlers: &HistoryHandlers<V>,
) -> AnyElement {
    let bsort = vm.query.history_breakdown_sort;
            let already_server_projected = vm.data.mode == BackendMode::LiveService;
            let items = dataset
                .map(|ds| {
                    project_breakdown_items(
                        &ds.items,
                        vm.query.history_breakdown_limit,
                        bsort,
                        already_server_projected,
                    )
                })
                .unwrap_or_default();
            let max_projected_val = items
                .iter()
                .map(|i| i.value(dir))
                .max()
                .unwrap_or(1)
                .max(1);
            let total_for_share: u64 = items
                .iter()
                .map(|i| i.value(dir))
                .fold(0_u64, u64::saturating_add);
            let row_h = vm.prefs.metrics().table_row_dense_h;
            let limit_button = |id: &'static str, label: &'static str, limit| {
                let callback = handlers.on_breakdown_limit.clone();
                Button::new(id).small().ghost().label(label).map(|button| {
                    if vm.query.history_breakdown_limit == limit {
                        button.primary()
                    } else {
                        button.on_click(cx.listener(move |this, _, window, cx| callback(this, limit, window, cx)))
                    }
                })
            };
            let sort_button = |id: &'static str, label: &'static str, direction| {
                let callback = handlers.on_breakdown_sort.clone();
                Button::new(id).small().ghost().label(label).map(|button| {
                    if bsort == direction {
                        button.primary()
                    } else {
                        button.on_click(cx.listener(move |this, _, window, cx| callback(this, direction, window, cx)))
                    }
                })
            };
            let missing_live_msg: Option<(String, gpui_kit::Hsla)> = if dataset.is_none() {
                if let Some(err) = section_error {
                    Some((format!("构成数据加载失败：{err}"), pal.err))
                } else if section_loading {
                    Some(("正在加载当前筛选条件下的构成数据…".to_string(), pal.text_2))
                } else {
                    Some(("构成数据尚未就绪".to_string(), pal.text_3))
                }
            } else if items.is_empty() {
                Some(("当前范围无构成记录".to_string(), pal.text_3))
            } else {
                None
            };

            v_flex()
                .id("hist-breakdown-list")
                .test_support()
                .w_full()
                .gap_2p5()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            segmented_bar(pal)
                                .child(limit_button("hb-top10", "Top 10", Some(10)))
                                .child(limit_button("hb-top20", "Top 20", Some(20)))
                                .child(limit_button("hb-all", "全部", None)),
                        )
                        .child(
                            segmented_bar(pal)
                                .child(sort_button("hb-sort-tot", "按总计", Direction::Total))
                                .child(sort_button("hb-sort-up", "按上传", Direction::Upload))
                                .child(sort_button("hb-sort-down", "按下载", Direction::Download)),
                        ),
                )
                .when_some(missing_live_msg, |el, (msg, col)| {
                    el.child(
                        h_flex()
                            .id("hist-breakdown-status")
                            .test_support()
                            .w_full()
                            .py_5()
                            .justify_center()
                            .text_size(text_rem(13.5))
                            .text_color(col)
                            .child(msg),
                    )
                })
                .children(items.into_iter().enumerate().map(|(ix, item)| {
                    let val = item.value(dir);
                    let frac = (val as f32 / max_projected_val as f32).clamp(0.0, 1.0);
                    let bar_color = if item.is_other {
                        pal.border_strong
                    } else {
                        match dir {
                            Direction::Upload => pal.up,
                            _ => pal.down,
                        }
                    };
                    let entity_id = item.entity_id;
                    let can_drill = !item.is_other && !item.is_interface && entity_id > 0
                        && vm.query.history_drill_app_id != Some(entity_id);
                    let on_drill = handlers.on_drill_app.clone();
                    let display_label = if item.is_other {
                        "其他".to_string()
                    } else {
                        item.label.clone()
                    };
                    let share_pct = if total_for_share > 0 {
                        Some((val as f64 / total_for_share as f64) * 100.0)
                    } else {
                        None
                    };
                    h_flex()
                        .id(("hist-comp-row", ix))
                        .test_support()
                        .aria_label(format!("{}:{}", display_label, val))
                        .h(px(row_h))
                        .px_2p5()
                        .gap_3()
                        .border_b_1()
                        .border_color(pal.border)
                        .hover(|s| s.bg(pal.bg_hover))
                        .justify_between()
                        .items_center()
                        .text_size(TypeToken::Body.rem())
                        .when(can_drill, |el| {
                            el.cursor_pointer().on_click(cx.listener(move |this, _, window, cx| {
                                on_drill(this, entity_id, HistoryView::Breakdown, window, cx);
                            }))
                        })
                        .child(
                            h_flex()
                                .w(relative(0.32))
                                .min_w(px(108.))
                                .max_w(px(208.))
                                .flex_shrink_0()
                                .items_center()
                                .gap_1()
                                .overflow_hidden()
                                .child(
                                    div()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .text_color(if item.is_other { pal.text_2 } else { pal.text_1 })
                                        .child(display_label),
                                )
                                .when(item.is_other, |el| {
                                    el.child(
                                        div().id("hist-other-note").test_support().flex_shrink_0().child(
                                            help_tip(
                                                "hist-other-help",
                                                "包含未单独列出和已隐藏的应用。",
                                                pal,
                                            ),
                                        ),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(28.))
                                .h(px(6.))
                                .rounded_full()
                                .bg(pal.bar_track)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative(frac))
                                        .when(val > 0, |e| e.min_w(px(2.)))
                                        .rounded_full()
                                        .bg(bar_color),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .justify_end()
                                .gap_2()
                                .whitespace_nowrap()
                                .font(mono_font(cx))
                                .child(
                                    div()
                                        .w(px(86.))
                                        .text_right()
                                        .text_size(TypeToken::BodyCompact.rem())
                                        .text_color(pal.text_1)
                                        .child(fmt_size(val, vm.prefs.size_base)),
                                )
                                .when_some(share_pct, |el, pct| {
                                    el.child(
                                        div()
                                            .w(px(46.))
                                            .text_right()
                                            .text_size(TypeToken::Meta.rem())
                                            .text_color(pal.text_3)
                                            .child(format!("{pct:.1}%")),
                                    )
                                }),
                        )
                }))
                .into_any_element()
}

#[inline(never)]
fn render_history_treemap_view<V: 'static>(
    vm: &NetFacetViewModel,
    pal: Palette,
    dataset: &HistoryDataset,
    dir: Direction,
    tracker: &Rc<RefCell<HistoryScrollTracker>>,
    cx: &mut Context<V>,
    handlers: &HistoryHandlers<V>,
) -> AnyElement {
    let total: u64 = dataset.items.iter().map(|item| item.value(dir)).sum();
    let scope = (dataset.from_day, dataset.to_day, dataset.scope, dir, vm.query.history_source,
        vm.query.history_network_selection().clone(), vm.query.history_drill_app_id,
        vm.query.history_exact_hours, vm.query.history_daily_hours, vm.query.history_exact_interval);
    let (measured, skip) = {
        let mut state = tracker.borrow_mut();
        if state.treemap_scope.as_ref() != Some(&scope) {
            state.treemap_scope = Some(scope);
            state.treemap_levels.clear();
        }
        if let Some(levels) = state.restore_levels.take() {
            state.treemap_levels = levels;
        }
        if !state.treemap_levels.is_empty() {
            let count = dataset.items.iter().filter(|item| item.value(dir) > 0).count();
            state.treemap_levels.retain(|&offset| offset < count);
        }
        (state.treemap_width, state.treemap_levels.last().copied().unwrap_or(0))
    };
    let scale = vm.prefs.ui_scale.rem_px() / 16.;
    let width = if measured > 0. { measured / scale } else { 840. };
    let height = if dataset.items.len().saturating_sub(skip) <= 1 {
        116.
    } else {
        (width * 0.43).clamp(280., 450.)
    };
    let rects = build_treemap_for_canvas(&dataset.items, dir, width, height, skip);
    let remainder = rects.last().map_or(0, |tile| tile.remainder_count);
    let singles = rects.len() - usize::from(remainder > 0);
    let count = singles + remainder;
    let focus_total: u64 = rects.iter().map(|tile| tile.bytes).sum();
    let tail_start = skip + singles;
    let size_base = vm.prefs.size_base;
    let percentage = |share: f64| {
        if share < 0.0001 {
            "<0.01%".to_owned()
        } else if share < 0.01 {
            format!("{:.2}%", share * 100.)
        } else {
            format!("{:.1}%", share * 100.)
        }
    };
    let control = |id: &'static str, icon, label: String, target| {
        let tracker = tracker.clone();
        h_flex()
            .id(id)
            .test_support()
            .aria_label(label.clone())
            .cursor_pointer()
            .gap_1()
            .px_2()
            .py_1()
            .rounded(px(4.))
            .text_color(pal.accent_text)
            .hover(|style| style.bg(pal.accent_soft))
            .on_click(cx.listener(move |_, _, _, cx| {
                let mut state = tracker.borrow_mut();
                if target == 0 {
                    state.treemap_levels.clear();
                } else if target > skip {
                    state.treemap_levels.push(target);
                } else {
                    state.treemap_levels.pop();
                }
                cx.notify();
            }))
            .child(ui_icon(icon, 13., pal.accent_text))
            .child(label)
    };
    let previous = tracker.borrow().treemap_levels.iter().rev().nth(1).copied().unwrap_or(0);
    let toolbar = h_flex()
        .w_full()
        .flex_wrap()
        .gap_1()
        .text_size(TypeToken::Meta.rem())
        .text_color(pal.text_2)
        .whitespace_nowrap()
        .when(vm.query.history_drill_app_id.is_some() && vm.view.history_drill_stack.depth() > 0, |bar| {
            let back = handlers.on_pop_drill.clone();
            bar.child(Button::new("hist-treemap-back").small().ghost()
                .icon(IconName::ArrowLeft).label("返回上一级")
                .on_click(cx.listener(move |this, _, window, cx| back(this, window, cx))))
        })
        .when(skip > 0, |bar| {
            bar.child(control("hist-treemap-prev", IconName::ArrowLeft, "上一级".into(), previous))
                .when(previous > 0, |row| row.child(control("hist-treemap-reset", IconName::RefreshCw, "还原全部".into(), 0)))
        })
        .child(if skip == 0 {
            format!("{count} 项 · {}", fmt_size(total, size_base))
        } else {
            format!("放大 {count} 项 · {} · 占全部 {}", fmt_size(focus_total, size_base),
                percentage(focus_total as f64 / total as f64))
        })
        .child(div().flex_1())
        .when(count > 1 && singles > 1 && rects[0].share >= 0.5, |bar| {
            bar.child(control("hist-treemap-zoom-rest", IconName::Maximize,
                format!("放大其余 {} 项", count - 1), skip + 1))
        })
        .when(remainder > 0, |bar| {
            bar.child(control("hist-treemap-expand", IconName::ChevronRight,
                format!("展开其他 {remainder} 项"), tail_start))
        });
    let measure_tracker = tracker.clone();
    let view = cx.entity().downgrade();
    let chart = div()
        .id("hist-treemap")
        .test_support()
        .relative()
        .w_full()
        .h(text_rem(height))
        .flex_shrink_0()
        .overflow_hidden()
        .on_prepaint(move |bounds, _, cx| {
            let actual = f32::from(bounds.size.width);
            if actual > 0. && (actual - measured).abs() > 1. {
                measure_tracker.borrow_mut().treemap_width = actual;
                let _ = view.update(cx, |_, cx| cx.notify());
            }
        })
        .when(rects.is_empty(), |el| {
            el.flex()
                .items_center()
                .justify_center()
                .text_size(text_rem(14.))
                .text_color(pal.text_2)
                .child("当前范围无流量数据")
        })
        .children(rects.into_iter().enumerate().map(|(ix, r)| {
            let tile_w = r.w * width;
            let tile_h = r.h * height;
            let large = tile_w >= 178. && tile_h >= 108.;
            let label_fits = tile_w >= 27. && tile_h >= 20.;
            let stacked = tile_h >= 40. && tile_w >= 46.;
            let inline = !stacked && label_fits && tile_w >= 132.;
            let show_share = tile_w >= 78. && tile_h >= 61.;
            let compact = tile_w < 104. || tile_h < 58.;
            let shade = if r.is_remainder { 0.13 } else if large { 0.23 } else { 0.32 };
            let col = if r.is_remainder {
                pal.text_3
            } else {
                pal.pie_slice_color(ix + skip, false, false)
            };
            let pct = percentage(r.bytes as f64 / total as f64);
            let tip_label = r.label.clone();
            let tip_size = fmt_size(r.bytes, size_base);
            let tip_pct = pct.clone();
            let amount = if large {
                tip_size.clone()
            } else if tile_w >= 76. {
                fmt_size_compact(r.bytes, size_base)
            } else {
                pct.clone()
            };
            let label = if r.is_remainder && tile_w < 105. {
                format!("+{}", r.remainder_count)
            } else if compact {
                r.label.strip_suffix(".exe").unwrap_or(&r.label).to_owned()
            } else {
                r.label.clone()
            };
            let zoom = tracker.clone();
            let expandable = r.is_remainder;
            let can_drill =
                !r.is_remainder && !r.is_interface && r.entity_id.is_some_and(|id| id > 0)
                    && r.entity_id != vm.query.history_drill_app_id;
            let app_id = r.entity_id.unwrap_or(0);
            let on_drill = handlers.on_drill_app.clone();
            div()
                .id(("hist-treemap-tile", ix))
                .test_support()
                .aria_label(format!("{}:{}", r.label, r.bytes))
                .absolute()
                .left(relative(r.x))
                .top(relative(r.y))
                .w(relative(r.w))
                .h(relative(r.h))
                .overflow_hidden()
                .child(
                    v_flex()
                        .id(("hist-treemap-card", ix))
                        .size_full()
                        .when(label_fits, |el| el.px(text_rem(if compact { 3. } else { 8. })))
                        .tooltip(move |window, cx| {
                            let lbl = tip_label.clone();
                            let sz = tip_size.clone();
                            let pct_s = tip_pct.clone();
                            Tooltip::element(move |_, cx| {
                                v_flex()
                                    .font(ui_font(cx))
                                    .min_w(px(152.))
                                    .py_0p5()
                                    .gap_1()
                                    .child(
                                        h_flex()
                                            .pb_1()
                                            .border_b_1()
                                            .border_color(pal.border)
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .w(px(7.))
                                                    .h(px(7.))
                                                    .flex_shrink_0()
                                                    .rounded_full()
                                                    .bg(col),
                                            )
                                            .child(
                                                div()
                                                    .text_size(TypeToken::Meta.rem())
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(pal.text_1)
                                                    .whitespace_nowrap()
                                                    .child(lbl.clone()),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_4()
                                            .whitespace_nowrap()
                                            .child(
                                                div()
                                                    .text_size(TypeToken::Meta.rem())
                                                    .text_color(pal.text_2)
                                                    .child("流量"),
                                            )
                                            .child(
                                                div()
                                                    .font(mono_font(cx))
                                                    .text_size(TypeToken::BodyCompact.rem())
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(pal.text_1)
                                                    .child(sz.clone()),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_4()
                                            .whitespace_nowrap()
                                            .child(
                                                div()
                                                    .text_size(TypeToken::Meta.rem())
                                                    .text_color(pal.text_2)
                                                    .child(if skip > 0 { "占全部" } else { "占比" }),
                                            )
                                            .child(
                                                div()
                                                    .font(mono_font(cx))
                                                    .text_size(TypeToken::BodyCompact.rem())
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(pal.text_1)
                                                    .child(pct_s.clone()),
                                            ),
                                    )
                                    .when(expandable || can_drill, |tip| {
                                        tip.child(div().text_size(TypeToken::Meta.rem()).text_color(pal.accent_text)
                                            .child(if expandable { "展开其他项目" } else { "查看应用历史" }))
                                    })
                            })
                            .build(window, cx)
                        })
                        .overflow_hidden()
                        .rounded(px(if compact { 2. } else { 4. }))
                        .bg(Hsla { a: shade, ..col })
                        .border_1()
                        .border_color(pal.bg_card)
                        .hover(move |style| style.bg(Hsla { a: shade + 0.15, ..col }).border_color(col))
                        .justify_center()
                        .when(expandable, |el| {
                            el.cursor_pointer().on_click(cx.listener(move |_, _, _, cx| {
                                zoom.borrow_mut().treemap_levels.push(tail_start);
                                cx.notify();
                            }))
                        })
                        .when(can_drill, |el| {
                            el.cursor_pointer().on_click(cx.listener(
                                move |this, _, window, cx| {
                                    on_drill(this, app_id, HistoryView::Treemap, window, cx);
                                },
                            ))
                        })
                        .when(label_fits, |el| {
                            let value = || div()
                                .font(mono_font(cx))
                                .flex_shrink_0()
                                .text_size(text_rem(if large { 17. } else { 11. }))
                                .line_height(text_rem(if large { 24. } else { 16. }))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.text_1)
                                .whitespace_nowrap()
                                .child(amount.clone());
                            el.when(large, |tile| tile.gap_1().items_center())
                                .child(h_flex().min_w_0().max_w_full().gap_1()
                                    .when(inline, |row| row.w_full().justify_between())
                                    .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap()
                                        .text_size(text_rem(if large { 15. } else if compact { 11. } else { 13. }))
                                        .line_height(text_rem(if large { 21. } else { 16. }))
                                        .font_weight(FontWeight::MEDIUM).text_color(pal.text_1).child(label))
                                    .when(inline, |row| row.child(value())))
                                .when(stacked, |tile| tile.child(value()))
                                .when(show_share, |tile| tile.child(div()
                                    .font(mono_font(cx)).text_size(text_rem(if large { 13. } else { 11. }))
                                    .line_height(text_rem(16.)).text_color(pal.text_2).child(pct)))
                        }),
                )
        }));
    v_flex()
        .w_full()
        .gap_1()
        .when(count > 0 || vm.query.history_drill_app_id.is_some(), |section| section.child(toolbar))
        .child(chart.with_animation(("treemap-level", skip),
            Animation::new(std::time::Duration::from_millis(120)),
            |panel, progress| panel.opacity(1. - 0.14 * (1. - progress).powi(3))))
        .into_any_element()
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn render_history_table_view<V: 'static>(
    vm: &NetFacetViewModel,
    pal: Palette,
    dataset: Option<&HistoryDataset>,
    section_loading: bool,
    section_error: Option<&str>,
    dir: Direction,
    cx: &mut Context<V>,
    handlers: &HistoryHandlers<V>,
) -> AnyElement {
    let displayed_sort = vm.data.history_sections.get(HistoryView::Table)
        .filter(|_| section_loading && dataset.is_some())
        .and_then(|s| s.fingerprint.sort.first());
    let sort_field = displayed_sort.map_or(vm.query.history_table_sort_field, |s| s.field);
            let desc = displayed_sort.map_or(vm.query.history_table_sort_desc, |s| s.descending);
            let already_server_projected = vm.data.mode == BackendMode::LiveService;
            let items = dataset
                .map(|ds| {
                    project_table_items(&ds.items, sort_field, desc, dir, already_server_projected)
                })
                .unwrap_or_default();
            let arrow = |field: SortField| -> &'static str {
                if sort_field == field {
                    if desc { " ▾" } else { " ▴" }
                } else {
                    ""
                }
            };
            let on_s_name = handlers.on_table_sort.clone();
            let on_s_rx = handlers.on_table_sort.clone();
            let on_s_tx = handlers.on_table_sort.clone();
            let on_s_tot = handlers.on_table_sort.clone();
            let scope = dataset.map(|d| d.scope).unwrap_or(vm.query.history_scope);
            let iface_only_scope = matches!(scope, Scope::Physical | Scope::Virtual);
            let host_allowed = !iface_only_scope && vm.query.history_source == DataSource::Captured;
            let effective_gb = if iface_only_scope {
                GroupBy::Interface
            } else if vm.query.history_table_group_by == GroupBy::Host && !host_allowed {
                GroupBy::App
            } else {
                vm.query.history_table_group_by
            };
            let displayed_group = vm.data.history_sections.get(HistoryView::Table)
                .filter(|_| section_loading && dataset.is_some())
                .map_or(effective_gb, |snapshot| snapshot.fingerprint.group_by);
            let table_status_msg: Option<(String, gpui_kit::Hsla)> = if dataset.is_none() {
                if let Some(err) = section_error {
                    Some((format!("明细加载失败：{err}"), pal.err))
                } else if section_loading {
                    Some(("正在加载明细表数据…".to_string(), pal.text_2))
                } else {
                    Some(("明细表数据尚未就绪".to_string(), pal.text_3))
                }
            } else if items.is_empty() {
                Some(("当前范围无明细记录".to_string(), pal.text_3))
            } else {
                None
            };
            let mk_gb = |id: &'static str, lbl: &'static str, gb: GroupBy, disabled: bool| {
                let cb = handlers.on_table_group_by.clone();
                let active = effective_gb == gb;
                Button::new(id)
                    .small()
                    .ghost()
                    .disabled(disabled)
                    .label(lbl)
                    .when(active, |b| b.primary())
                    .when(!active, |button| {
                        button.on_click(cx.listener(move |this, _, window, cx| cb(this, gb, window, cx)))
                    })
            };

            let row_h = vm.prefs.metrics().table_row_dense_h;
            let item_count = items.len();
            v_flex()
                .id("hist-detail-table")
                .test_support()
                .w_full()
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
                                .flex_wrap()
                                .child(
                                    div()
                                        .text_size(TypeToken::BodyCompact.rem())
                                        .text_color(pal.text_3)
                                        .whitespace_nowrap()
                                        .child("分组维度"),
                                )
                                .child(
                                    segmented_bar(pal)
                                        .flex_shrink_0()
                                        .child(mk_gb(
                                            "ht-gb-app",
                                            "按应用",
                                            GroupBy::App,
                                            iface_only_scope,
                                        ))
                                        .child(mk_gb("ht-gb-if", "按接口", GroupBy::Interface, false))
                                        .child(mk_gb(
                                            "ht-gb-host",
                                            "按主机",
                                            GroupBy::Host,
                                            !host_allowed,
                                        )),
                                ),
                        )
                        .when(item_count > 0, |el| {
                            el.child(
                                div()
                                    .font(mono_font(cx))
                                    .text_size(TypeToken::Meta.rem())
                                    .text_color(pal.text_3)
                                    .whitespace_nowrap()
                                    .child(format!("共 {item_count} 项")),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .h(px(32.))
                        .px_2p5()
                        .gap_2()
                        .border_b_1()
                        .border_color(pal.border_strong)
                        .text_size(TypeToken::Meta.rem())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(pal.text_2)
                        .items_center()
                        .child(
                            div()
                                .id("ht-sort-name")
                                .test_support()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_s_name(this, SortField::Name, window, cx);
                                }))
                                .child(format!(
                                    "{}{}",
                                    match displayed_group {
                                        GroupBy::Interface => "接口",
                                        GroupBy::Host => "主机",
                                        GroupBy::App => "应用",
                                    },
                                    arrow(SortField::Name)
                                )),
                        )
                        .child(
                            div()
                                .id("ht-sort-tx")
                                .test_support()
                                .w(px(96.))
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .text_right()
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_s_tx(this, SortField::TxBytes, window, cx);
                                }))
                                .child(format!("上传{}", arrow(SortField::TxBytes))),
                        )
                        .child(
                            div()
                                .id("ht-sort-rx")
                                .test_support()
                                .w(px(96.))
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .text_right()
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_s_rx(this, SortField::RxBytes, window, cx);
                                }))
                                .child(format!("下载{}", arrow(SortField::RxBytes))),
                        )
                        .child(
                            div()
                                .id("ht-sort-total")
                                .test_support()
                                .w(px(104.))
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .text_right()
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_s_tot(this, SortField::TotalBytes, window, cx);
                                }))
                                .child(format!(
                                    "{}{}",
                                    match dir {
                                        Direction::Total => "总计",
                                        Direction::Download => "下载",
                                        Direction::Upload => "上传",
                                    },
                                    arrow(SortField::TotalBytes)
                                )),
                        ),
                )
                .when_some(table_status_msg, |el, (msg, col)| {
                    el.child(
                        h_flex()
                            .id("hist-table-status")
                            .test_support()
                            .w_full()
                            .py_5()
                            .justify_center()
                            .text_size(text_rem(13.5))
                            .text_color(col)
                            .child(msg),
                    )
                })
                .children(items.iter().map(|item| {
                    h_flex()
                        .h(px(row_h))
                        .px_2p5()
                        .gap_2()
                        .border_b_1()
                        .border_color(pal.border)
                        .hover(|s| s.bg(pal.bg_hover))
                        .items_center()
                        .text_size(TypeToken::Body.rem())
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_color(pal.text_1)
                                .child(item.label.clone()),
                        )
                        .child(
                            div()
                                .w(px(96.))
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .font(mono_font(cx))
                                .text_size(TypeToken::BodyCompact.rem())
                                .text_right()
                                .text_color(pal.up)
                                .child(fmt_size(item.tx, vm.prefs.size_base)),
                        )
                        .child(
                            div()
                                .w(px(96.))
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .font(mono_font(cx))
                                .text_size(TypeToken::BodyCompact.rem())
                                .text_right()
                                .text_color(pal.down)
                                .child(fmt_size(item.rx, vm.prefs.size_base)),
                        )
                        .child(
                            div()
                                .w(px(104.))
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .font(mono_font(cx))
                                .text_size(TypeToken::BodyCompact.rem())
                                .font_weight(FontWeight::MEDIUM)
                                .text_right()
                                .text_color(pal.text_1)
                                .child(fmt_size(item.value(dir), vm.prefs.size_base)),
                        )
                }))
                .into_any_element()
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn calendar_day_inspector<V: 'static>(
    vm: &NetFacetViewModel,
    pal: Palette,
    points: &BTreeMap<i32, &HistoryDayPoint>,
    stats: &CalendarStats,
    day: i32,
    dir: Direction,
    cx: &mut Context<V>,
    handlers: &HistoryHandlers<V>,
) -> AnyElement {
    let size_base = vm.prefs.size_base;
    let selected = points.get(&day);
    let amount = selected.map(|point| point.value(dir));
    let weekday = |code| {
        let (year, month, date) = yyyymmdd_to_ymd(code);
        ["周日", "周一", "周二", "周三", "周四", "周五", "周六"]
            [day_of_week_sun0(year, month, date) as usize]
    };
    let mut top_days: Vec<_> = points.values().filter(|point| point.value(dir) > 0).collect();
    top_days.sort_by_key(|point| std::cmp::Reverse(point.value(dir)));
    let peak = stats.peak.map_or(1, |(_, bytes)| bytes);
    let day_share = match amount {
        Some(bytes) if stats.total > 0 => format!("占区间 {:.1}%", bytes as f64 / stats.total as f64 * 100.),
        _ => String::new(),
    };
    let comparison = match (amount, points.get(&add_days(day, -1))) {
        (Some(current), Some(previous)) => {
            let previous = previous.value(dir);
            let sign = if current > previous { "+" } else if current < previous { "−" } else { "" };
            format!("{sign}{}", fmt_size(current.abs_diff(previous), size_base))
        }
        _ => "—".to_owned(),
    };
    let data_row = |label: &'static str, color: Hsla, value: String| {
        h_flex()
            .justify_between()
            .h(text_rem(20.))
            .child(div().text_color(color).child(label))
            .child(div().font(mono_font(cx)).child(value))
    };
    let channel = |bytes: Option<u64>| match (bytes, amount) {
        (Some(bytes), Some(total)) if total > 0 => {
            format!("{}  {:.1}%", fmt_size(bytes, size_base), bytes as f64 / total as f64 * 100.)
        }
        (Some(bytes), _) => fmt_size(bytes, size_base),
        _ => "—".to_owned(),
    };
    let on_drill = handlers.on_drill_day.clone();
    v_flex()
        .id("hist-day-inspector")
        .w_full()
        .gap_1()
        .text_size(text_rem(12.))
        .text_color(pal.text_2)
        .whitespace_nowrap()
        .child(
            h_flex()
                .justify_between()
                .border_b_1()
                .border_color(pal.border)
                .pb_1()
                .text_size(text_rem(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(pal.text_1)
                .child(format!("{}  {}", format_yyyymmdd(day), weekday(day)))
                .child(Button::new("hist-cal-hours").small().ghost().label("小时趋势")
                    .on_click(cx.listener(move |this, _, window, cx| on_drill(this, day, window, cx)))),
        )
        .child(
            h_flex().justify_between().items_baseline().h(text_rem(30.))
                .child(div().font(mono_font(cx)).text_size(text_rem(18.))
                    .font_weight(FontWeight::SEMIBOLD).text_color(pal.text_1)
                    .child(amount.map_or_else(|| "无记录".to_owned(), |bytes| fmt_size(bytes, size_base))))
                .child(day_share),
        )
        .when(dir == Direction::Total, |panel| {
            panel.child(data_row("↑ 上传", pal.up, channel(selected.map(|point| point.tx))))
                .child(data_row("↓ 下载", pal.down, channel(selected.map(|point| point.rx))))
        })
        .child(data_row("较前一日", pal.text_3, comparison))
        .when(!top_days.is_empty(), |panel| {
            panel.child(div().mt_1().pt_2().border_t_1().border_color(pal.border)
                .font_weight(FontWeight::MEDIUM).text_color(pal.text_1).child("高用量日"))
        })
        .children(top_days.into_iter().take(5).map(|point| {
            let code = point.day;
            let bytes = point.value(dir);
            let on_select = handlers.on_select_calendar_day.clone();
            let on_hover = handlers.on_hover_calendar_day.clone();
            h_flex()
                .id(("hist-cal-rank", code as usize))
                .h(text_rem(23.))
                .gap_2()
                .cursor_pointer()
                .when(code == day, |row| row.text_color(pal.accent_text))
                .on_hover(cx.listener(move |this, entered: &bool, window, cx| {
                    on_hover(this, entered.then_some(code), window, cx);
                }))
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_select(this, code, window, cx);
                }))
                .child(format!("{}  {}", point.label, weekday(code)))
                .child(div().flex_1().h(px(4.)).bg(pal.bar_track).rounded_full().overflow_hidden()
                    .child(div().h_full().w(relative(bytes as f32 / peak as f32))
                        .bg(if dir == Direction::Upload { pal.up } else { pal.down })))
                .child(div().w(text_rem(68.)).text_right().font(mono_font(cx)).child(fmt_size(bytes, size_base)))
        }))
        .into_any_element()
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn render_history_calendar_view<V: 'static>(
    vm: &NetFacetViewModel,
    pal: Palette,
    dataset: Option<&HistoryDataset>,
    section_loading: bool,
    section_error: Option<&str>,
    dir: Direction,
    pane_width: f32,
    cx: &mut Context<V>,
    handlers: &HistoryHandlers<V>,
) -> AnyElement {
    let Some(dataset) = dataset else {
        let (status_id, msg, col) = if let Some(err) = section_error {
            ("hist-cal-error", format!("日历数据加载失败：{err}"), pal.err)
        } else if section_loading {
            ("hist-cal-loading", "正在加载每日流量…".to_string(), pal.text_2)
        } else {
            ("hist-cal-unavailable", "日历数据尚未就绪".to_string(), pal.text_3)
        };
        return v_flex()
            .id("hist-calendar-grid")
            .test_support()
            .aria_label("0")
            .w_full()
            .gap_2()
            .child(
                h_flex()
                    .id(status_id)
                    .test_support()
                    .w_full()
                    .min_h(px(84.))
                    .px_3()
                    .py_4()
                    .rounded(px(8.))
                    .bg(pal.bg_subtle)
                    .border_1()
                    .border_color(pal.border)
                    .items_center()
                    .justify_center()
                    .text_size(text_rem(13.5))
                    .text_color(col)
                    .child(msg),
            )
            .into_any_element();
    };

    let months = enumerate_months(dataset.from_day, dataset.to_day);
    let day_headers: [&str; 7] = match vm.prefs.week_start {
        WeekStart::Monday => ["一", "二", "三", "四", "五", "六", "日"],
        WeekStart::Sunday => ["日", "一", "二", "三", "四", "五", "六"],
        WeekStart::Saturday => ["六", "日", "一", "二", "三", "四", "五"],
    };
    let points: BTreeMap<_, _> = dataset
        .days
        .iter()
        .filter(|point| (dataset.from_day..=dataset.to_day).contains(&point.day) && point.has_data)
        .map(|point| (point.day, point))
        .collect();
    let stats = CalendarStats::from_days(points.values().copied(), dir);
    let ordinal = |day| {
        let (year, month, date) = yyyymmdd_to_ymd(day);
        ymd_to_ordinal(year, month, date)
    };
    let span = ordinal(dataset.to_day) - ordinal(dataset.from_day) + 1;
    let size_base = vm.prefs.size_base;
    let max_day_val = stats.peak.map_or(1, |(_, bytes)| bytes);
    let base_col = match dir {
        Direction::Upload => pal.up,
        Direction::Download => pal.down,
        Direction::Total => pal.accent,
    };
    let scale = vm.prefs.ui_scale.rem_px() / 16.;
    let content_width = pane_width / scale - 38.;
    let columns = (((content_width + 14.) / 552.) as usize).clamp(1, months.len());
    let side_by_side = content_width >= 760. && months.len() == 1;
    let panel_width = (content_width * 0.31).clamp(244., 340.);
    let matrix_width = if side_by_side { content_width - panel_width - 14. } else { content_width };
    let show_weeks = matrix_width >= 410.;
    let narrow = pane_width > 0. && matrix_width < if show_weeks { 522. } else { 454. };
    let tile_height = text_rem(if narrow { 60. } else { 52. });
    let peak_label = stats.peak.map(|(day, bytes)| {
        let (_, month, date) = yyyymmdd_to_ymd(day);
        let date_label = if dataset.from_day / 10000 == dataset.to_day / 10000 {
            format!("{month:02}/{date:02}")
        } else {
            format_yyyymmdd(day)
        };
        format!("{date_label}  {}", fmt_size(bytes, size_base))
    });
    let hovered_day = vm
        .view
        .history_calendar_hovered
        .filter(|&code| code >= dataset.from_day && code <= dataset.to_day);
    let on_cal_leave = handlers.on_hover_calendar_day.clone();
    let inspect_day = vm.view.history_calendar_selected
        .filter(|&code| code >= dataset.from_day && code <= dataset.to_day)
        .or_else(|| points.keys().next_back().copied())
        .unwrap_or(dataset.to_day);
    let inspector = (months.len() == 1).then(|| {
        calendar_day_inspector(vm, pal, &points, &stats, inspect_day, dir, cx, handlers)
    });

    let metric = |label: &'static str, value: String| {
        h_flex()
            .gap_1p5()
            .items_baseline()
            .whitespace_nowrap()
            .child(div().text_color(pal.text_3).child(label))
            .child(
                div()
                    .font(mono_font(cx))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(pal.text_1)
                    .child(value),
            )
    };
    let legend = h_flex()
        .gap_3()
        .items_center()
        .flex_wrap()
        .text_size(text_rem(12.))
        .text_color(pal.text_2)
        .when(dir != Direction::Download, |row| {
            row.child(h_flex().gap_1().child(div().w(px(12.)).h(px(4.)).bg(pal.up)).child("上传"))
        })
        .when(dir != Direction::Upload, |row| {
            row.child(h_flex().gap_1().child(div().w(px(12.)).h(px(4.)).bg(pal.down)).child("下载"))
        })
        .when(stats.recorded_days as i64 != span, |row| {
            row.child(div().whitespace_nowrap().text_color(pal.text_3).child("— 无记录"))
        });

    v_flex()
        .id("hist-calendar-grid")
        .test_support()
        .aria_label(format!("{}", months.len()))
        .w_full()
        .gap_3()
        .on_hover(cx.listener(move |this, entered: &bool, window, cx| {
            if !*entered {
                on_cal_leave(this, None, window, cx);
            }
        }))
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_3()
                        .text_size(text_rem(12.))
                        .child(metric("记录天数", format!("{} / {span}", stats.recorded_days)))
                        .when_some(stats.average(), |row, avg| {
                            row.child(metric("有记录日均", fmt_size(avg, size_base)))
                        })
                        .when_some(peak_label, |row, peak| row.child(metric("单日最高", peak))),
                )
                .child(legend)
                .when(months.len() > 1, |row| {
                    let drill = handlers.on_drill_day.clone();
                    row.child(Button::new("hist-cal-hours").small().ghost()
                        .label(format!("{} 小时趋势", format_yyyymmdd(inspect_day)))
                        .on_click(cx.listener(move |this, _, window, cx| drill(this, inspect_day, window, cx))))
                }),
        )
        .child(div().flex().gap_3p5().w_full().items_start()
            .when(!side_by_side, |body| body.flex_col())
            .child(v_flex().gap_3().min_w_0().w_full()
            .when(side_by_side, |grid| grid.flex_1())
            .children(months.chunks(columns).enumerate().map(|(row_index, row_months)| {
            h_flex()
                .w_full()
                .gap_3p5()
                .items_start()
                .children(row_months.iter().copied().enumerate().map(|(column, (year, month))| {
                    let m_ix = row_index * columns + column;
                    let total_days = days_in_month(year, month);
                    let first_dow = day_of_week_sun0(year, month, 1);
                    let leading = weekday_offset(first_dow, vm.prefs.week_start) as usize;
                    let total_cells = leading + total_days as usize;
                    let week_rows = total_cells.div_ceil(7);
                    let start = ymd_to_yyyymmdd(year, month, 1);
                    let end = ymd_to_yyyymmdd(year, month, total_days);
                    let month_stats = CalendarStats::from_days(points.range(start..=end).map(|(_, point)| *point), dir);
                    let weeks: Vec<_> = (0..week_rows).map(|row| {
                        let first = start + (row * 7).saturating_sub(leading) as i32;
                        let last = (start + ((row + 1) * 7 - leading - 1) as i32).min(end);
                        CalendarStats::from_days(points.range(first..=last).map(|(_, point)| *point), dir)
                    }).collect();
                    let month_total = if month_stats.recorded_days == 0 {
                        "无记录".to_owned()
                    } else {
                        fmt_size(month_stats.total, size_base)
                    };

                    v_flex()
                        .id(("hist-cal-month", m_ix))
                        .test_support()
                        .aria_label(format!("{year:04}-{month:02}"))
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            h_flex()
                                .justify_between()
                                .flex_wrap()
                                .pb_1()
                                .border_b_1()
                                .border_color(pal.border)
                                .text_size(text_rem(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.text_1)
                                .child(format!("{year} 年 {month} 月"))
                                .child(metric("区间小计", month_total)),
                        )
                        // Explicit 7-column weekday header aligned pixel-for-pixel with weekly rows below
                        .child(
                            h_flex()
                                .gap_1()
                                .children(day_headers.into_iter().map(|h| {
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .h(text_rem(20.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(text_rem(12.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(pal.text_3)
                                        .child(h)
                                }))
                                .when(show_weeks, |row| row.child(
                                    div().w(text_rem(68.)).text_right().text_color(pal.text_3)
                                        .text_size(text_rem(12.)).child("周小计")
                                )),
                        )
                        .children(weeks.iter().enumerate().map(|(w_ix, week)| {
                            h_flex()
                                .gap_1()
                                .children((0..7).map(|col_ix| {
                                    let cell_ix = w_ix * 7 + col_ix;
                                    if cell_ix < leading || cell_ix >= total_cells {
                                        return div()
                                            .flex_1()
                                            .min_w_0()
                                            .h(tile_height)
                                            .into_any_element();
                                    }
                                    let day = (cell_ix - leading + 1) as u8;
                                    let code = ymd_to_yyyymmdd(year, month, day);
                                    let in_range =
                                        code >= dataset.from_day && code <= dataset.to_day;
                                    let point = points.get(&code).copied();
                                    let is_hovered = hovered_day == Some(code);

                                    let amount = point.map(|point| point.value(dir));
                                    let parts = amount.map(|bytes| fmt_size_parts(bytes, size_base));
                                    let peak = amount == Some(max_day_val) && stats.peak.is_some();
                                    let (bg, border_col, fg, aria_detail) = if let Some(parts) = &parts {
                                        let ratio = amount.unwrap_or_default() as f32 / max_day_val as f32;
                                        (
                                            Hsla { a: 0.18 * ratio, ..base_col },
                                            pal.border,
                                            pal.text_1,
                                            parts.joined(),
                                        )
                                    } else if in_range {
                                        (pal.bg_subtle, pal.border, pal.text_3, "无采集记录".to_owned())
                                    } else {
                                        (
                                            Hsla::transparent_black(),
                                            Hsla::transparent_black(),
                                            Hsla { a: 0.42, ..pal.text_3 },
                                            "区间外".to_owned(),
                                        )
                                    };
                                    let on_select = handlers.on_select_calendar_day.clone();
                                    let on_hov = handlers.on_hover_calendar_day.clone();
                                    let date_str = format_yyyymmdd(code);
                                    let tip_data = point.map(|point| (point.rx, point.tx));
                                    let tip_date = date_str.clone();

                                    v_flex()
                                        .id(("hist-cal-day", code as usize))
                                        .tooltip(move |window, cx| {
                                            let ds = tip_date.clone();
                                            Tooltip::element(move |_, cx| {
                                                let mut box_el = v_flex()
                                                    .font(ui_font(cx))
                                                    .min_w(px(158.))
                                                    .py_0p5()
                                                    .gap_1()
                                                    .child(
                                                        div()
                                                            .pb_1()
                                                            .border_b_1()
                                                            .border_color(pal.border)
                                                            .font(mono_font(cx))
                                                            .text_size(TypeToken::Meta.rem())
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(pal.text_1)
                                                            .whitespace_nowrap()
                                                            .child(ds.clone()),
                                                    );
                                                if let Some((rx, tx)) = tip_data {
                                                    if dir != Direction::Download {
                                                        box_el = box_el.child(
                                                            h_flex()
                                                                .items_center()
                                                                .justify_between()
                                                                .gap_4()
                                                                .whitespace_nowrap()
                                                                .child(
                                                                    h_flex()
                                                                        .items_center()
                                                                        .gap_1()
                                                                        .text_size(TypeToken::Meta.rem())
                                                                        .child(
                                                                            div()
                                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                                .text_color(pal.up)
                                                                                .child("↑"),
                                                                        )
                                                                        .child(div().text_color(pal.text_2).child("上传")),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .font(mono_font(cx))
                                                                        .text_size(TypeToken::BodyCompact.rem())
                                                                        .font_weight(FontWeight::SEMIBOLD)
                                                                        .text_color(pal.text_1)
                                                                        .child(fmt_size(tx, size_base)),
                                                                ),
                                                        );
                                                    }
                                                    if dir != Direction::Upload {
                                                        box_el = box_el.child(
                                                            h_flex()
                                                                .items_center()
                                                                .justify_between()
                                                                .gap_4()
                                                                .whitespace_nowrap()
                                                                .child(
                                                                    h_flex()
                                                                        .items_center()
                                                                        .gap_1()
                                                                        .text_size(TypeToken::Meta.rem())
                                                                        .child(
                                                                            div()
                                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                                .text_color(pal.down)
                                                                                .child("↓"),
                                                                        )
                                                                        .child(div().text_color(pal.text_2).child("下载")),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .font(mono_font(cx))
                                                                        .text_size(TypeToken::BodyCompact.rem())
                                                                        .font_weight(FontWeight::SEMIBOLD)
                                                                        .text_color(pal.text_1)
                                                                        .child(fmt_size(rx, size_base)),
                                                                ),
                                                        );
                                                    }
                                                    if dir == Direction::Total {
                                                        box_el = box_el.child(
                                                            h_flex()
                                                                .pt_1()
                                                                .mt_0p5()
                                                                .border_t_1()
                                                                .border_color(pal.border)
                                                                .items_center()
                                                                .justify_between()
                                                                .gap_4()
                                                                .whitespace_nowrap()
                                                                .child(
                                                                    div()
                                                                        .text_size(TypeToken::Meta.rem())
                                                                        .text_color(pal.text_2)
                                                                        .child("合计"),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .font(mono_font(cx))
                                                                        .text_size(TypeToken::BodyCompact.rem())
                                                                        .font_weight(FontWeight::BOLD)
                                                                        .text_color(pal.text_1)
                                                                        .child(fmt_size(
                                                                            rx.saturating_add(tx),
                                                                            size_base,
                                                                        )),
                                                                ),
                                                        );
                                                    }
                                                } else {
                                                    box_el = box_el.child(
                                                        div()
                                                            .text_size(TypeToken::Meta.rem())
                                                            .text_color(pal.text_3)
                                                            .whitespace_nowrap()
                                                            .child(if in_range {
                                                                "无采集记录"
                                                            } else {
                                                                "所选范围外"
                                                            }),
                                                    );
                                                }
                                                box_el
                                            })
                                            .build(window, cx)
                                        })
                                        .test_support()
                                        .aria_label(format!("{date_str}:{aria_detail}"))
                                        .flex_1()
                                        .min_w_0()
                                        .h(tile_height)
                                        .relative()
                                        .overflow_hidden()
                                        .rounded(px(5.))
                                        .bg(if is_hovered && code != inspect_day { pal.bg_hover } else { bg })
                                        .border_1()
                                        .border_color(if code == inspect_day { pal.accent } else { border_col })
                                        .when(code == inspect_day, |tile| tile.bg(pal.bg_selected))
                                        .items_center()
                                        .justify_center()
                                        .pb_1()
                                        .font(mono_font(cx))
                                        .text_color(fg)
                                        .text_size(text_rem(11.5))
                                        .line_height(text_rem(15.))
                                        .whitespace_nowrap()
                                        .when(in_range, |el| {
                                            el.cursor_pointer()
                                                .on_hover(cx.listener(
                                                    move |this, entered: &bool, window, cx| {
                                                        on_hov(this, entered.then_some(code), window, cx);
                                                    },
                                                ))
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        on_select(this, code, window, cx);
                                                    },
                                                ))
                                        })
                                        .child(
                                            div()
                                                .text_size(text_rem(12.))
                                                .font_weight(if peak { FontWeight::BOLD } else { FontWeight::MEDIUM })
                                                .when(point.is_some() && !peak, |date| date.text_color(pal.text_2))
                                                .child(format!("{day}")),
                                        )
                                        .when(in_range && point.is_none(), |el| el.child("—"))
                                        .when_some(parts, |el, parts| {
                                            if narrow {
                                                el.child(div().font_weight(FontWeight::SEMIBOLD).child(parts.value))
                                                    .child(div().text_color(pal.text_2).child(parts.unit))
                                            } else {
                                                el.child(div().font_weight(FontWeight::SEMIBOLD).child(parts.joined()))
                                            }
                                        })
                                        .when_some(point.filter(|point| point.value(dir) > 0), |el, point| {
                                            let fraction = |bytes| relative(bytes as f32 / max_day_val as f32);
                                            el.child(h_flex()
                                                .absolute()
                                                .bottom_0()
                                                .left_0()
                                                .w_full()
                                                .h(text_rem(3.))
                                                .when(dir != Direction::Download, |bar| {
                                                    bar.child(div().h_full().w(fraction(point.tx)).bg(pal.up))
                                                })
                                                .when(dir != Direction::Upload, |bar| {
                                                    bar.child(div().h_full().w(fraction(point.rx)).bg(pal.down))
                                                }))
                                        })
                                        .into_any_element()
                                }))
                                .when(show_weeks, |row| row.child(
                                    div().w(text_rem(68.)).font(mono_font(cx)).text_size(text_rem(11.5))
                                        .font_weight(FontWeight::SEMIBOLD).text_color(pal.text_2)
                                        .text_right().whitespace_nowrap()
                                        .child(if week.recorded_days > 0 {
                                            fmt_size(week.total, size_base)
                                        } else {
                                            "—".to_owned()
                                        })
                                ))
                        }))
                }))
                .children((row_months.len()..columns).map(|_| div().flex_1().min_w_0()))
        })))
        .when_some(inspector, |body, inspector| {
            body.child(div().w_full().when(side_by_side, |panel| {
                panel.w(text_rem(panel_width)).flex_shrink_0()
            }).child(inspector))
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_scroll_tracker_ignores_layout_clamp_but_tracks_next_scroll() {
        let mut tracker = HistoryScrollTracker::default();
        tracker.section_offsets.insert(HistoryView::Trend, 0.0);
        tracker.section_offsets.insert(HistoryView::Calendar, 520.0);
        assert_eq!(tracker.sync_if_changed(-1200.0, 4800.0), None);
        assert_eq!(tracker.sync_if_changed(-980.0, 980.0), None);
        assert_eq!(tracker.sync_if_changed(-890.0, 980.0), Some(HistoryView::Calendar));
    }

    #[test]
    fn history_scroll_tracker_consumes_suppress_spy_once_even_when_offset_unchanged() {
        let mut tracker = HistoryScrollTracker::default();
        tracker.section_offsets.insert(HistoryView::Trend, 0.0);
        tracker.section_offsets.insert(HistoryView::Breakdown, 220.0);
        tracker.section_offsets.insert(HistoryView::Calendar, 520.0);
        // Initial layout records offset 0.0
        assert_eq!(tracker.sync_if_changed(0.0, 900.0), None);
        // Programmatic anchor jump to Trend keeps scroll_y == 0.0
        tracker.suppress_spy_once = true;
        // Same-offset paint MUST still consume suppress_spy_once!
        assert_eq!(tracker.sync_if_changed(0.0, 900.0), None);
        assert!(
            !tracker.suppress_spy_once,
            "same-offset paint must consume suppress_spy_once"
        );
        // First real user scroll immediately updates scroll-spy instead of being dropped!
        assert_eq!(
            tracker.sync_if_changed(-260.0, 900.0),
            Some(HistoryView::Breakdown)
        );
        // Unchanged offset without suppression remains a no-op
        assert_eq!(tracker.sync_if_changed(-260.0, 900.0), None);
    }
}
