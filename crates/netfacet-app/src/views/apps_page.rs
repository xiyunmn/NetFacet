//! Application table and row actions. Selection follows stable keys across sorting and refreshes.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
};

use gpui_kit::{
    Anchor, AnyElement, App, Context, Entity, FontWeight, Modifiers, MouseButton,
    MouseDownEvent, SharedString, Stateful, TestSupportExt as _, Window, actions,
    assets::IconName,
    component::{
        Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::InputState,
        menu::{PopupMenu, PopupMenuItem},
        popover::Popover,
        table::{Column, ColumnSort, DataTable, TableDelegate, TableState},
        tooltip::Tooltip,
        v_flex,
    },
    base::ElementExt as _, div, img, prelude::*, px, relative,
};
use netfacet_protocol::{
    AppGrouping, AppKind, AppRow, AppSegment, Availability, RowKey, SortField,
};
use netfacet_view_logic::{
    app_badges::{AppBadgeKind, compute_app_name_cell_layout, minimum_app_name_column_width},
    format::{RateUnit, SizeBase, clean_display_path, fmt_rate, fmt_size},
    rules_eval::TriState,
    selection::RowKey as LogicRowKey,
};

use crate::{
    brand::ui_icon,
    icons::{ExeIconCache, IconLookup},
    state::{
        BackendMode, NetFacetViewModel, PeriodPreset, ProportionBasis, QueryState, TableLayoutPrefs,
        current_service_today_day, row_key_for_app_row,
    },
    theme::{Palette, TypeToken, mono_font, text_rem, ui_font},
    views::ui_kit::{
        SharedCalendarRange, active_preset_for_selection, panel_card, copy_icon_btn, help_tip,
        notice_strip, page_title, popover_action_item, popover_check_item, popover_section_header,
        render_shared_date_range_bar, segmented_bar, select_trigger,
    },
};

actions!(
    netfacet_apps,
    [
        CtxViewDetails,
        CtxViewConnections,
        CtxCopyAppName,
        CtxCopyAppPath,
        CtxEditAppRule,
        CtxCreateFirewallRule,
        CtxOpenFileLocation,
        CtxToggleHideFromRanking,
        CtxToggleExcludeFromTotal,
        CtxToggleProxyCore,
        CtxToggleDisableCapture,
    ]
);

#[derive(Clone, Copy)]
pub struct AppsColumnDef {
    pub key: &'static str,
    pub title: &'static str,
    pub field: SortField,
    pub default_width: f32,
    pub right_align: bool,
}

pub const ALL_APPS_COLUMNS: [AppsColumnDef; 6] = [
    AppsColumnDef {
        key: "app",
        title: "应用",
        field: SortField::Name,
        default_width: 380.0,
        right_align: false,
    },
    AppsColumnDef {
        key: "rate_up",
        title: "实时上传",
        field: SortField::TxRate,
        default_width: 108.0,
        right_align: true,
    },
    AppsColumnDef {
        key: "rate_down",
        title: "实时下载",
        field: SortField::RxRate,
        default_width: 108.0,
        right_align: true,
    },
    AppsColumnDef {
        key: "cum_up",
        title: "时段上传",
        field: SortField::TxBytes,
        default_width: 108.0,
        right_align: true,
    },
    AppsColumnDef {
        key: "cum_down",
        title: "时段下载",
        field: SortField::RxBytes,
        default_width: 108.0,
        right_align: true,
    },
    AppsColumnDef {
        key: "total",
        title: "时段总计",
        field: SortField::TotalBytes,
        default_width: 136.0,
        right_align: true,
    },
];

pub fn column_def_by_key(key: &str) -> Option<AppsColumnDef> {
    ALL_APPS_COLUMNS.iter().copied().find(|def| def.key == key)
}

pub fn app_kind_label(kind: AppKind) -> &'static str {
    match kind {
        AppKind::Desktop => "桌面应用",
        AppKind::Store => "商店应用",
        AppKind::Service => "系统服务",
        AppKind::Background => "后台进程",
        AppKind::Unknown => "未知类型",
    }
}

pub fn app_kind_short_label(kind: AppKind) -> &'static str {
    match kind {
        AppKind::Desktop => "桌面",
        AppKind::Store => "商店",
        AppKind::Service => "服务",
        AppKind::Background => "后台",
        AppKind::Unknown => "未知",
    }
}

fn app_kind_fallback_icon(kind: AppKind, pal: Palette) -> (IconName, gpui_kit::Hsla) {
    match kind {
        AppKind::Desktop => (IconName::Monitor, pal.text_2),
        AppKind::Store => (IconName::LayoutDashboard, pal.accent_text),
        AppKind::Service => (IconName::Cpu, pal.up),
        AppKind::Background => (IconName::Activity, pal.text_3),
        AppKind::Unknown => (IconName::Monitor, pal.text_3),
    }
}

#[derive(Clone)]
pub enum AppsVisibleRow {
    ProxyGroupHeader { count: usize, collapsed: bool },
    RegularGroupHeader { count: usize },
    Item(AppRow),
}

impl AppsVisibleRow {
    pub fn is_header(&self) -> bool {
        matches!(
            self,
            Self::ProxyGroupHeader { .. } | Self::RegularGroupHeader { .. }
        )
    }
}

pub struct AppsTableDelegate {
    pub rows: Vec<AppsVisibleRow>,
    pub visible_columns: Vec<(AppsColumnDef, f32)>,
    pub sort_field: SortField,
    pub sort_desc: bool,
    pub selected_keys: HashSet<LogicRowKey>,
    pub rate_unit: RateUnit,
    pub size_base: SizeBase,
    pub show_proportion_bars: bool,
    pub proportion_basis: ProportionBasis,
    /// Maximum single-row total bytes inside the regular-app group.
    pub max_total_bytes: u64,
    /// Net sum of total bytes inside the regular-app group (excludes proxy cores & excluded apps).
    pub sum_total_bytes: u64,
    /// Maximum single-row total bytes inside the Proxy Core group.
    pub proxy_max_total_bytes: u64,
    /// Sum of total bytes inside the Proxy Core group.
    pub proxy_sum_total_bytes: u64,
    pub row_height: f32,
    pub font_scale: f32,
    pub icon_cache: Rc<RefCell<ExeIconCache>>,
    pub palette: Palette,
    pub empty_message: String,
    pub last_click_modifiers: Rc<Cell<Modifiers>>,
    pub last_click_row: Rc<Cell<Option<usize>>>,
    pub awaiting_root_menu: Rc<Cell<bool>>,
    pub on_sort_changed: Option<Box<dyn Fn(SortField, bool, &mut Window, &mut App)>>,
    pub on_icon_enqueued: Option<Box<dyn Fn(&mut App)>>,
}

fn sort_app_rows(list: &mut [AppRow], field: SortField, desc: bool) {
    list.sort_by(|a, b| {
        let ord = match field {
            SortField::Name => a
                .app
                .display_name
                .to_ascii_lowercase()
                .cmp(&b.app.display_name.to_ascii_lowercase()),
            SortField::RxRate => {
                let av = a.rate.map(|r| r.rx_bytes_per_sec).unwrap_or(-1.0);
                let bv = b.rate.map(|r| r.rx_bytes_per_sec).unwrap_or(-1.0);
                av.total_cmp(&bv)
            }
            SortField::TxRate => {
                let av = a.rate.map(|r| r.tx_bytes_per_sec).unwrap_or(-1.0);
                let bv = b.rate.map(|r| r.tx_bytes_per_sec).unwrap_or(-1.0);
                av.total_cmp(&bv)
            }
            SortField::RxBytes => a.total.bytes.rx.cmp(&b.total.bytes.rx),
            SortField::TxBytes => a.total.bytes.tx.cmp(&b.total.bytes.tx),
            _ => a.total.bytes.total().cmp(&b.total.bytes.total()),
        };
        if desc { ord.reverse() } else { ord }.then_with(|| a.app.id.cmp(&b.app.id))
    });
}

fn apply_frozen_order(list: &mut [AppRow], frozen: &[LogicRowKey]) {
    let rank: HashMap<&LogicRowKey, usize> =
        frozen.iter().enumerate().map(|(i, k)| (k, i)).collect();
    list.sort_by_key(|row| {
        let k = row_key_for_app_row(row);
        rank.get(&k).copied().unwrap_or(usize::MAX)
    });
}

/// Filters `vm.data.apps` into `(proxies, regular)` matching the active Apps page query filters.
pub fn filter_apps_for_view(vm: &NetFacetViewModel) -> (Vec<AppRow>, Vec<AppRow>) {
    filter_apps_for_query(vm, &vm.data.apps_display_query(&vm.query))
}

fn filter_apps_for_query(vm: &NetFacetViewModel, query: &QueryState) -> (Vec<AppRow>, Vec<AppRow>) {
    if vm.data.mode == BackendMode::LiveService && !vm.data.apps_matches_current_query(query) {
        return (Vec::new(), Vec::new());
    }
    let mut normal = Vec::new();
    let mut proxies = Vec::new();
    let search = query.normalized_apps_search();

    for row in &vm.data.apps {
        let fl = row.rule.flags;
        if query.apps_segment == AppSegment::ProxyCore && !fl.is_proxy_core {
            continue;
        }
        if query.apps_segment == AppSegment::ActiveLastFiveSeconds
            && !row.active_last_five_seconds
        {
            continue;
        }
        if !query.apps_rule_filters.is_empty() {
            let mut matched_tag = false;
            for &tag in &query.apps_rule_filters {
                match tag {
                    "excluded" if fl.exclude_from_app_total => matched_tag = true,
                    "hidden" if fl.hide_from_ranking => matched_tag = true,
                    "stopped" if fl.disable_app_capture => matched_tag = true,
                    "proxy" if fl.is_proxy_core => matched_tag = true,
                    _ => {}
                }
            }
            if !matched_tag {
                continue;
            }
        } else if query.apps_segment == AppSegment::All && fl.hide_from_ranking {
            continue;
        }
        if !query.apps_kind_filters.is_empty()
            && !query.apps_kind_filters.contains(&row.app.kind)
        {
            continue;
        }
        if query.apps_running_only && row.running_processes == 0 {
            continue;
        }
        if query.apps_has_conns_only && row.connections == 0 {
            continue;
        }
        if !search.is_empty() {
            // Match backend `runtime.rs` semantics (Unicode lowercase on display_name / exe_path
            // separately, trimmed uniformly across wire query and client filter).
            let name_hit = row.app.display_name.to_lowercase().contains(&search);
            let path_hit = row
                .app
                .exe_path
                .as_deref()
                .is_some_and(|p| p.to_lowercase().contains(&search));
            if !name_hit && !path_hit {
                continue;
            }
        }
        if fl.is_proxy_core {
            proxies.push(row.clone());
        } else {
            normal.push(row.clone());
        }
    }
    (proxies, normal)
}

/// Real-data summary computed from currently visible Apps rows (strictly excluding proxy raw
/// traffic and excluded apps from net application totals).
#[derive(Debug, Clone, Default)]
pub struct AppsRealSummary {
    pub regular_count: usize,
    pub proxy_count: usize,
    pub running_regular_count: usize,
    pub active_connections: u32,
    pub net_rx_bytes: u64,
    pub net_tx_bytes: u64,
    pub has_recorded_total: bool,
    pub net_rx_bps: f64,
    pub net_tx_bps: f64,
    pub has_live_rate: bool,
    pub proxy_total_bytes: u64,
}

pub fn compute_apps_real_summary(proxies: &[AppRow], normal: &[AppRow]) -> AppsRealSummary {
    let mut out = AppsRealSummary {
        regular_count: normal.len(),
        proxy_count: proxies.len(),
        ..Default::default()
    };
    for r in normal {
        if r.running_processes > 0 {
            out.running_regular_count += 1;
        }
        out.active_connections = out.active_connections.saturating_add(r.connections);
        if !r.rule.flags.exclude_from_app_total {
            out.has_recorded_total |= matches!(
                r.total.availability,
                Availability::Complete | Availability::Partial
            ) || r.total.bytes.total() > 0;
            out.net_rx_bytes = out.net_rx_bytes.saturating_add(r.total.bytes.rx);
            out.net_tx_bytes = out.net_tx_bytes.saturating_add(r.total.bytes.tx);
            if matches!(r.rate_state, Availability::Complete | Availability::Partial) {
                if let Some(rate) = r.rate {
                    out.has_live_rate = true;
                    out.net_rx_bps += rate.rx_bytes_per_sec.max(0.0);
                    out.net_tx_bps += rate.tx_bytes_per_sec.max(0.0);
                }
            }
        }
    }
    for p in proxies {
        out.proxy_total_bytes = out.proxy_total_bytes.saturating_add(p.total.bytes.total());
    }
    out
}

impl AppsTableDelegate {
    pub fn from_vm(
        vm: &NetFacetViewModel,
        palette: Palette,
        icon_cache: Rc<RefCell<ExeIconCache>>,
    ) -> Self {
        Self::from_vm_with_width(vm, palette, icon_cache, 0.0)
    }

    pub fn from_vm_with_width(
        vm: &NetFacetViewModel,
        palette: Palette,
        icon_cache: Rc<RefCell<ExeIconCache>>,
        container_width: f32,
    ) -> Self {
        let query = vm.data.apps_display_query(&vm.query);
        let (mut proxies, mut normal) = filter_apps_for_query(vm, &query);

        if vm.view.is_apps_reorder_deferred() && !vm.view.apps_frozen_order.is_empty() {
            apply_frozen_order(&mut normal, &vm.view.apps_frozen_order);
            apply_frozen_order(&mut proxies, &vm.view.apps_frozen_order);
        } else {
            sort_app_rows(&mut normal, query.apps_sort_field, query.apps_sort_desc);
            sort_app_rows(&mut proxies, query.apps_sort_field, query.apps_sort_desc);
        }

        // Independent proportion denominators per group so Proxy Core rows are measured against
        // Proxy Core totals/max while Regular rows stay strictly against net Regular totals/max
        // (still excluding `exclude_from_app_total` rows from `sum_total_bytes`).
        let max_total_bytes = normal
            .iter()
            .map(|r| r.total.bytes.total())
            .max()
            .unwrap_or(1)
            .max(1);
        let sum_total_bytes: u64 = normal
            .iter()
            .filter(|r| !r.rule.flags.exclude_from_app_total)
            .map(|r| r.total.bytes.total())
            .sum::<u64>()
            .max(1);
        let proxy_max_total_bytes = proxies
            .iter()
            .map(|r| r.total.bytes.total())
            .max()
            .unwrap_or(1)
            .max(1);
        let proxy_sum_total_bytes: u64 = proxies
            .iter()
            .map(|r| r.total.bytes.total())
            .sum::<u64>()
            .max(1);

        // Place the Proxy Core group at the top while keeping its raw traffic strictly excluded
        // from `sum_total_bytes` (no double-counting into net app totals).
        // When both proxy and regular apps exist, emit an explicit non-selectable `RegularGroupHeader`
        // so collapsing Proxy Core never makes regular apps appear nested under it.
        let has_proxies = !proxies.is_empty();
        let has_normal = !normal.is_empty();
        let mut rows: Vec<AppsVisibleRow> =
            Vec::with_capacity(proxies.len() + normal.len() + 2);
        if has_proxies {
            rows.push(AppsVisibleRow::ProxyGroupHeader {
                count: proxies.len(),
                collapsed: vm.view.proxy_group_collapsed,
            });
            if !vm.view.proxy_group_collapsed {
                rows.extend(proxies.into_iter().map(AppsVisibleRow::Item));
            }
            if has_normal {
                rows.push(AppsVisibleRow::RegularGroupHeader {
                    count: normal.len(),
                });
            }
        }
        rows.extend(normal.into_iter().map(AppsVisibleRow::Item));

        let layout = &vm.prefs.apps_table_layout;
        let metrics = vm.prefs.metrics();
        let min_name_w = minimum_app_name_column_width(vm.prefs.ui_scale.factor());
        let app_pref_w = layout.width_for("app", ALL_APPS_COLUMNS[0].default_width);
        let mut visible_columns: Vec<(AppsColumnDef, f32)> = layout
            .normalized_order()
            .into_iter()
            .filter_map(column_def_by_key)
            .filter(|def| layout.is_visible(def.key))
            .map(|def| {
                let width = layout.width_for(def.key, def.default_width);
                let width = if def.key == "app" {
                    width.max(min_name_w)
                } else {
                    width
                };
                (def, width)
            })
            .collect();

        // Fill remaining table viewport width cleanly when using default column layout (never
        // overriding explicit user column narrowing or user-dragged column widths).
        let sum_w: f32 = visible_columns.iter().map(|(_, w)| *w).sum();
        let available = container_width - 16.0;
        if !vm.view.apps_columns_user_resized
            && available < sum_w
            && visible_columns
                .iter()
                .all(|(def, width)| *width == def.default_width)
        {
            let name_width = (app_pref_w - (sum_w - available)).max(min_name_w);
            let numeric_count = (visible_columns.len() - 1).max(1);
            let numeric_limit = ((available - name_width) / numeric_count as f32)
                .floor()
                .max(102.0 * metrics.factor);
            for (def, width) in &mut visible_columns {
                if def.key == "app" {
                    *width = name_width;
                } else if name_width == min_name_w {
                    *width = width.min(numeric_limit);
                }
            }
        } else if !vm.view.apps_columns_user_resized
            && app_pref_w >= ALL_APPS_COLUMNS[0].default_width
            && container_width > sum_w + 18.0
        {
            let extra = available - sum_w;
            let numeric_count = visible_columns
                .iter()
                .filter(|(d, _)| d.key != "app")
                .count();
            let app_share = if numeric_count > 0 {
                (extra * 0.56).min(300.0)
            } else {
                extra
            };
            let num_share = if numeric_count > 0 {
                (extra - app_share) / numeric_count as f32
            } else {
                0.0
            };
            for (def, w) in &mut visible_columns {
                if def.key == "app" {
                    *w = (*w + app_share).round();
                } else {
                    *w = (*w + num_share).round();
                }
            }
        }

        let selected_keys: HashSet<LogicRowKey> = vm.view.apps_selection.iter().cloned().collect();
        let query_mismatch = vm.data.mode == BackendMode::LiveService
            && !vm.data.apps_matches_current_query(&query);
        let has_active_filters = query.apps_segment != AppSegment::All
            || !query.apps_rule_filters.is_empty()
            || !query.apps_kind_filters.is_empty()
            || query.apps_running_only
            || query.apps_has_conns_only
            || !query.normalized_apps_search().is_empty();
        let empty_message = if vm.data.mode == BackendMode::LiveService {
            if !vm.data.connection.is_connected() {
                "未连接到后台服务，暂无应用流量数据".into()
            } else if let Some(err) = vm.data.apps_error.as_ref() {
                format!("应用流量查询异常：{err}")
            } else if (vm.data.apps_loading || vm.data.apps_proxy_loading || query_mismatch)
                && rows.is_empty()
            {
                "正在加载应用流量列表…".into()
            } else if vm.data.apps.is_empty() && !has_active_filters {
                "暂无应用流量记录".into()
            } else {
                "当前筛选条件下无匹配应用".into()
            }
        } else if vm.data.apps.is_empty() && !has_active_filters {
            "暂无应用流量记录".into()
        } else {
            "当前筛选条件下无匹配应用".into()
        };

        Self {
            rows,
            visible_columns,
            sort_field: query.apps_sort_field,
            sort_desc: query.apps_sort_desc,
            selected_keys,
            rate_unit: vm.prefs.rate_unit,
            size_base: vm.prefs.size_base,
            show_proportion_bars: vm.prefs.show_proportion_bars,
            proportion_basis: vm.prefs.proportion_basis,
            max_total_bytes,
            sum_total_bytes,
            proxy_max_total_bytes,
            proxy_sum_total_bytes,
            row_height: metrics.table_row_h,
            font_scale: vm.prefs.ui_scale.factor(),
            icon_cache,
            palette,
            empty_message,
            last_click_modifiers: Rc::new(Cell::new(Modifiers::default())),
            last_click_row: Rc::new(Cell::new(None)),
            awaiting_root_menu: Rc::new(Cell::new(false)),
            on_sort_changed: None,
            on_icon_enqueued: None,
        }
    }

    pub fn ordered_row_keys(&self) -> Vec<LogicRowKey> {
        self.rows
            .iter()
            .filter_map(|r| match r {
                AppsVisibleRow::Item(item) => Some(row_key_for_app_row(item)),
                AppsVisibleRow::ProxyGroupHeader { .. }
                | AppsVisibleRow::RegularGroupHeader { .. } => None,
            })
            .collect()
    }

    /// Returns the visible row index of the given stable `RowKey` (if currently visible).
    pub fn visible_index_for_key(&self, key: &LogicRowKey) -> Option<usize> {
        self.rows.iter().position(|r| match r {
            AppsVisibleRow::Item(item) => &row_key_for_app_row(item) == key,
            _ => false,
        })
    }

    /// Finds the next/previous selectable real `AppRow` index when keyboard navigation lands on a header.
    pub fn find_nearest_item_index(&self, from_ix: usize, moving_down: bool) -> Option<usize> {
        if moving_down {
            (from_ix + 1..self.rows.len())
                .find(|&i| matches!(self.rows.get(i), Some(AppsVisibleRow::Item(_))))
                .or_else(|| {
                    (0..from_ix)
                        .rev()
                        .find(|&i| matches!(self.rows.get(i), Some(AppsVisibleRow::Item(_))))
                })
        } else {
            (0..from_ix)
                .rev()
                .find(|&i| matches!(self.rows.get(i), Some(AppsVisibleRow::Item(_))))
                .or_else(|| {
                    (from_ix + 1..self.rows.len())
                        .find(|&i| matches!(self.rows.get(i), Some(AppsVisibleRow::Item(_))))
                })
        }
    }

    pub fn visible_column_keys(&self) -> Vec<&'static str> {
        self.visible_columns.iter().map(|(d, _)| d.key).collect()
    }

    pub fn row_at(&self, row_ix: usize) -> Option<&AppsVisibleRow> {
        self.rows.get(row_ix)
    }

    /// Computes the proportion bar fill ratio (`0.0..=1.0`) for `item` using its own group's
    /// independent denominator (Proxy Core vs Regular net).
    pub fn proportion_bar_fraction(&self, item: &AppRow) -> f32 {
        let bytes = item.total.bytes.total();
        let denom = if item.rule.flags.is_proxy_core {
            match self.proportion_basis {
                ProportionBasis::Relative => self.proxy_max_total_bytes,
                ProportionBasis::Total => self.proxy_sum_total_bytes,
            }
        } else {
            match self.proportion_basis {
                ProportionBasis::Relative => self.max_total_bytes,
                ProportionBasis::Total => self.sum_total_bytes,
            }
        }
        .max(1);
        (bytes as f32 / denom as f32).clamp(0.0, 1.0)
    }

    fn cell_text(&self, row: usize, col: usize) -> Option<SharedString> {
        let col_key = self.visible_columns.get(col)?.0.key;
        match self.rows.get(row)? {
            AppsVisibleRow::ProxyGroupHeader { count, collapsed } => (col == 0).then(|| {
                format!(
                    "{} 代理核心（{count}）",
                    if *collapsed { "▸" } else { "▾" }
                )
                .into()
            }),
            AppsVisibleRow::RegularGroupHeader { count } => {
                (col == 0).then(|| format!("常规应用（{count}）").into())
            }
            AppsVisibleRow::Item(item) => match col_key {
                "app" => {
                    let mut name = item.app.display_name.clone();
                    if let RowKey::Process(pk) = item.key {
                        name = format!("{name} (PID {})", pk.pid);
                    }
                    Some(name.into())
                }
                "rate_down" => Some(self.fmt_rate_cell(item, true).into()),
                "rate_up" => Some(self.fmt_rate_cell(item, false).into()),
                "cum_down" => Some(self.fmt_total_cell(item, item.total.bytes.rx).into()),
                "cum_up" => Some(self.fmt_total_cell(item, item.total.bytes.tx).into()),
                "total" => Some(self.fmt_total_cell(item, item.total.bytes.total()).into()),
                _ => None,
            },
        }
    }

    fn fmt_rate_cell(&self, item: &AppRow, down: bool) -> String {
        match item.rate_state {
            Availability::Disabled => "停采".into(),
            Availability::NoData | Availability::NotApplicable => "—".into(),
            Availability::Complete | Availability::Partial => match item.rate {
                Some(r) => {
                    let bps = if down {
                        r.rx_bytes_per_sec
                    } else {
                        r.tx_bytes_per_sec
                    };
                    fmt_rate(bps, self.rate_unit)
                }
                None => "—".into(),
            },
        }
    }

    fn fmt_total_cell(&self, item: &AppRow, bytes: u64) -> String {
        match item.total.availability {
            Availability::Disabled if bytes == 0 => "停采".into(),
            Availability::NoData | Availability::NotApplicable if bytes == 0 => "—".into(),
            _ => fmt_size(bytes, self.size_base),
        }
    }
}

fn tri_state_label(base: &str, state: TriState) -> String {
    match state {
        TriState::Mixed => format!("{base}（混合）"),
        _ => base.to_string(),
    }
}

impl TableDelegate for AppsTableDelegate {
    fn columns_count(&self, _: &App) -> usize {
        self.visible_columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        let (def, width) = self
            .visible_columns
            .get(col_ix)
            .copied()
            .unwrap_or((ALL_APPS_COLUMNS[0], 120.0));
        let sort = if self.sort_field == def.field {
            if self.sort_desc {
                ColumnSort::Descending
            } else {
                ColumnSort::Ascending
            }
        } else {
            ColumnSort::Default
        };
        let mut c = Column::new(def.key, def.title)
            .width(px(width))
            .sortable()
            .sort(sort)
            .resizable(true)
            .movable(true);
        if def.key == "app" {
            c = c.min_width(px(minimum_app_name_column_width(self.font_scale)));
        }
        if def.right_align {
            c = c.text_right();
        }
        c
    }

    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let Some((def, _)) = self.visible_columns.get(col_ix).copied() else {
            return;
        };
        let desc = match sort {
            ColumnSort::Ascending => false,
            ColumnSort::Descending => true,
            ColumnSort::Default => def.field != SortField::Name,
        };
        self.sort_field = def.field;
        self.sort_desc = desc;
        if let Some(cb) = &self.on_sort_changed {
            cb(def.field, desc, window, cx);
        }
    }

    fn move_column(
        &mut self,
        col_ix: usize,
        to_ix: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) {
        if col_ix < self.visible_columns.len()
            && to_ix < self.visible_columns.len()
            && col_ix != to_ix
        {
            let col = self.visible_columns.remove(col_ix);
            self.visible_columns.insert(to_ix, col);
        }
    }

    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let Some(AppsVisibleRow::Item(clicked)) = self.rows.get(row_ix) else {
            return menu;
        };
        self.awaiting_root_menu.set(true);
        let batch = self.selected_keys.len() > 1
            && self.selected_keys.contains(&row_key_for_app_row(clicked));
        if !batch {
            let has_path = clicked
                .app
                .exe_path
                .as_deref()
                .is_some_and(|path| !path.is_empty());
            return menu
                .accessibility_label(clicked.app.display_name.clone())
                .menu_with_icon("查看详情", IconName::Info, Box::new(CtxViewDetails))
                .menu("网络连接", Box::new(CtxViewConnections))
                .when(has_path, |menu| {
                    menu.separator()
                        .menu_with_icon(
                            "打开文件位置",
                            IconName::FolderOpen,
                            Box::new(CtxOpenFileLocation),
                        )
                        .menu("复制路径", Box::new(CtxCopyAppPath))
                })
                .separator()
                .menu_with_icon("编辑规则…", IconName::Pencil, Box::new(CtxEditAppRule))
                .menu("新建防火墙规则…", Box::new(CtxCreateFirewallRule));
        }

        let items: Vec<_> = self
            .rows
            .iter()
            .filter_map(|row| match row {
                AppsVisibleRow::Item(item) if self.selected_keys.contains(&row_key_for_app_row(item)) => {
                    Some(item)
                }
                _ => None,
            })
            .collect();
        let hide_ts = TriState::from_bools(items.iter().map(|r| r.rule.flags.hide_from_ranking));
        let excl_ts =
            TriState::from_bools(items.iter().map(|r| r.rule.flags.exclude_from_app_total));
        let proxy_ts = TriState::from_bools(items.iter().map(|r| r.rule.flags.is_proxy_core));
        let dis_ts = TriState::from_bools(items.iter().map(|r| r.rule.flags.disable_app_capture));

        menu.accessibility_label(format!("批量编辑 {} 项规则", self.selected_keys.len()))
            .menu_with_check(
                tri_state_label("从排行隐藏", hide_ts),
                hide_ts == TriState::On,
                Box::new(CtxToggleHideFromRanking),
            )
            .menu_with_check(
                tri_state_label("从应用汇总排除", excl_ts),
                excl_ts == TriState::On,
                Box::new(CtxToggleExcludeFromTotal),
            )
            .menu_with_check(
                tri_state_label("标记为代理核心", proxy_ts),
                proxy_ts == TriState::On,
                Box::new(CtxToggleProxyCore),
            )
            .separator()
            .item(
                PopupMenuItem::new(if dis_ts == TriState::On {
                    "恢复应用采集".to_owned()
                } else {
                    tri_state_label("停止应用采集", dis_ts)
                })
                .action(Box::new(CtxToggleDisableCapture))
                .when(dis_ts != TriState::On, |item| item.danger()),
            )
    }

    fn render_tr(
        &mut self,
        row: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> Stateful<gpui_kit::Div> {
        let pal = self.palette;
        let mods_cell = self.last_click_modifiers.clone();
        let click_row_cell = self.last_click_row.clone();
        match self.rows.get(row) {
            Some(AppsVisibleRow::ProxyGroupHeader { .. }) => div()
                .id("proxy-group-header")
                .h(px(self.row_height))
                .bg(pal.bg_subtle)
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_, _, _| {
                    click_row_cell.set(Some(row));
                }),
            Some(AppsVisibleRow::RegularGroupHeader { .. }) => div()
                .id("regular-group-header")
                .h(px(self.row_height))
                .bg(pal.bg_subtle)
                .border_t_1()
                .border_color(pal.border_strong)
                .on_mouse_down(MouseButton::Left, move |_, _, _| {
                    click_row_cell.set(Some(row));
                }),
            Some(AppsVisibleRow::Item(item)) => {
                let selected = self.selected_keys.contains(&row_key_for_app_row(item));
                let is_proxy = item.rule.flags.is_proxy_core;
                div()
                    .id(("app-row", row))
                    .h(px(self.row_height))
                    .when(selected, |el| {
                        el.bg(pal.bg_selected)
                            .border_l_2()
                            .border_color(pal.accent)
                    })
                    .when(!selected && is_proxy, |el| {
                        el.border_l_2().border_color(pal.proxy)
                    })
                    .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, _, _| {
                        mods_cell.set(ev.modifiers);
                        click_row_cell.set(Some(row));
                    })
            }
            None => div().id(("empty-row", row)),
        }
    }

    fn cell_label(&self, row: usize, col: usize, _: &App) -> Option<SharedString> {
        self.cell_text(row, col)
    }

    fn render_td(
        &mut self,
        row: usize,
        col: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let pal = self.palette;
        let col_key = self
            .visible_columns
            .get(col)
            .map(|(d, _)| d.key)
            .unwrap_or("");
        match self.rows.get(row) {
            Some(AppsVisibleRow::ProxyGroupHeader { count, collapsed }) if col == 0 => h_flex()
                .w_full()
                .h_full()
                .min_w_0()
                .items_center()
                .gap_2()
                .overflow_hidden()
                .child(
                    div()
                        .w(px(20.))
                        .h(px(20.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(ui_icon(
                            if *collapsed {
                                IconName::ChevronRight
                            } else {
                                IconName::ChevronDown
                            },
                            13.0,
                            pal.proxy,
                        )),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(text_rem(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(pal.proxy)
                        .child("代理核心"),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .py(px(1.))
                        .rounded_full()
                        .bg(pal.proxy_soft)
                        .text_size(text_rem(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(pal.proxy)
                        .child(format!("{count}")),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(help_tip(
                            "apps-proxy-group-tip",
                            "代理核心流量单独分组统计，不重复计入常规应用净总量。",
                            pal,
                        )),
                )
                .into_any_element(),
            Some(AppsVisibleRow::ProxyGroupHeader { .. }) => div().size_full().into_any_element(),
            Some(AppsVisibleRow::RegularGroupHeader { count }) if col == 0 => h_flex()
                .w_full()
                .h_full()
                .min_w_0()
                .items_center()
                .gap_2()
                .overflow_hidden()
                .child(
                    div()
                        .w(px(20.))
                        .h(px(20.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(ui_icon(IconName::Layers, 13.0, pal.text_3)),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(text_rem(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(pal.text_2)
                        .child("常规应用"),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .py(px(1.))
                        .rounded_full()
                        .bg(pal.bg_card)
                        .border_1()
                        .border_color(pal.border)
                        .text_size(text_rem(12.))
                        .text_color(pal.text_3)
                        .child(format!("{count}")),
                )
                .into_any_element(),
            Some(AppsVisibleRow::RegularGroupHeader { .. }) => div().size_full().into_any_element(),
            Some(AppsVisibleRow::Item(item)) if col_key == "app" => {
                let mut enqueued = false;
                let cached_icon = item.app.exe_path.as_deref().and_then(|path| {
                    match self.icon_cache.borrow_mut().lookup_for_render(path) {
                        IconLookup::Hit(img_opt) => img_opt,
                        IconLookup::Enqueued => {
                            enqueued = true;
                            None
                        }
                        IconLookup::Pending | IconLookup::Empty => None,
                    }
                });
                if enqueued {
                    if let Some(cb) = &self.on_icon_enqueued {
                        cb(cx);
                    }
                }
                let icon_el = if let Some(icon) = cached_icon {
                    img(icon)
                        .flex_shrink_0()
                        .w(px(20.))
                        .h(px(20.))
                        .rounded(px(4.))
                        .into_any_element()
                } else {
                    let (fallback_icon, fallback_col) = app_kind_fallback_icon(item.app.kind, pal);
                    div()
                        .flex_shrink_0()
                        .w(px(20.))
                        .h(px(20.))
                        .rounded(px(4.))
                        .bg(pal.bg_subtle)
                        .border_1()
                        .border_color(pal.border)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(ui_icon(fallback_icon, 13.0, fallback_col))
                        .into_any_element()
                };

                let col_width = self
                    .visible_columns
                    .get(col)
                    .map(|(_, w)| *w)
                    .unwrap_or(260.0);
                let layout =
                    compute_app_name_cell_layout(item.rule.flags, col_width, self.font_scale);
                let full_name = self.cell_text(row, col).unwrap_or_default();
                let kind_lbl = app_kind_label(item.app.kind);
                let path = item.app.exe_path.as_deref().map(clean_display_path);
                let base_tip = layout.name_tooltip(full_name.as_ref(), path.as_deref());
                let name_tip = SharedString::from(format!("{base_tip}\n类型：{kind_lbl}"));

                let name_el = div()
                    .id(("apps-name-cell", row))
                    .flex_1()
                    .min_w(px(layout.min_name_px))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(text_rem(14.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(pal.text_1)
                    .tooltip(move |window, cx| Tooltip::new(name_tip.clone()).build(window, cx))
                    .child(full_name);

                let mut row_el = h_flex()
                    .w_full()
                    .h_full()
                    .min_w_0()
                    .gap_2()
                    .items_center()
                    .overflow_hidden()
                    .child(icon_el)
                    .child(name_el);

                if !layout.visible_badges.is_empty() || !layout.overflow_badges.is_empty() {
                    let mut badges_el = h_flex().flex_shrink_0().items_center().gap_1();
                    for b in &layout.visible_badges {
                        let (bg, fg, border_opt) = match b.kind {
                            AppBadgeKind::DisabledCapture => (pal.err_soft, pal.err, None),
                            AppBadgeKind::ProxyCore => (pal.proxy_soft, pal.proxy, None),
                            AppBadgeKind::ExcludedFromTotal => {
                                (pal.bg_subtle, pal.text_2, Some(pal.border))
                            }
                            AppBadgeKind::HiddenFromRanking => {
                                (pal.bg_subtle, pal.text_3, Some(pal.border))
                            }
                        };
                        badges_el = badges_el.child(
                            div()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .px_1p5()
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(bg)
                                .when_some(border_opt, |el, bc| el.border_1().border_color(bc))
                                .text_size(text_rem(13.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(fg)
                                .child(b.label),
                        );
                    }
                    if let Some(overflow_tip) = layout.overflow_tooltip() {
                        let overflow_count = layout.overflow_badges.len();
                        let tip = SharedString::from(overflow_tip);
                        let hidden_labels: Vec<&'static str> =
                            layout.overflow_badges.iter().map(|b| b.label).collect();
                        badges_el = badges_el.child(
                            div()
                                .id(("apps-badge-more", row))
                                .test_support()
                                .aria_label(format!("+{overflow_count}:{}", hidden_labels.join(",")))
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .px_1p5()
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(pal.bg_subtle)
                                .border_1()
                                .border_color(pal.border_strong)
                                .text_size(text_rem(13.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(pal.text_2)
                                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                                .child(format!("+{overflow_count}")),
                        );
                    }
                    row_el = row_el.child(badges_el);
                }
                row_el.into_any_element()
            }
            Some(AppsVisibleRow::Item(item)) if col_key == "total" && self.show_proportion_bars => {
                let frac = self.proportion_bar_fraction(item);
                v_flex()
                    .w_full()
                    .h_full()
                    .gap_1()
                    .justify_center()
                    .items_end()
                    .child(
                        div()
                            .text_size(text_rem(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.text_1)
                            .children(self.cell_text(row, col)),
                    )
                    .child(
                        div()
                            .w(px(76.))
                            .h(px(4.))
                            .rounded_full()
                            .bg(pal.bar_track)
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(frac))
                                    .rounded_full()
                                    .bg(if item.rule.flags.is_proxy_core {
                                        pal.proxy
                                    } else {
                                        pal.accent
                                    }),
                            ),
                    )
                    .into_any_element()
            }
            _ => {
                let color = match col_key {
                    "rate_down" => pal.down,
                    "rate_up" => pal.up,
                    "cum_up" => pal.text_2,
                    _ => pal.text_1,
                };
                let right = self
                    .visible_columns
                    .get(col)
                    .is_some_and(|(d, _)| d.right_align);
                h_flex()
                    .w_full()
                    .h_full()
                    .items_center()
                    .when(right, |el| el.justify_end())
                    .text_size(text_rem(14.))
                    .text_color(color)
                    .children(self.cell_text(row, col))
                    .into_any_element()
            }
        }
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        v_flex()
            .size_full()
            .justify_center()
            .items_center()
            .gap_2()
            .child(ui_icon(IconName::Layers, 26.0, self.palette.text_3))
            .child(
                div()
                    .text_size(text_rem(14.))
                    .text_color(self.palette.text_2)
                    .child(self.empty_message.clone()),
            )
    }
}

pub struct AppsPageHandlers<V: 'static> {
    pub on_segment: Rc<dyn Fn(&mut V, AppSegment, &mut Window, &mut Context<V>)>,
    pub on_period: Rc<dyn Fn(&mut V, PeriodPreset, &mut Window, &mut Context<V>)>,
    pub on_calendar_open_change: Rc<dyn Fn(&mut V, bool, &mut Window, &mut Context<V>)>,
    pub on_apply_calendar_range: Rc<dyn Fn(&mut V, i32, i32, &mut Window, &mut Context<V>)>,
    pub on_toggle_grouping: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_toggle_column: Rc<dyn Fn(&mut V, &'static str, &mut Window, &mut Context<V>)>,
    pub on_table_hover: Rc<dyn Fn(&mut V, bool, &mut Window, &mut Context<V>)>,
    pub on_toggle_rule_filter: Rc<dyn Fn(&mut V, &'static str, &mut Window, &mut Context<V>)>,
    pub on_toggle_kind_filter: Rc<dyn Fn(&mut V, AppKind, &mut Window, &mut Context<V>)>,
    pub on_clear_kind_filters: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_toggle_running_only: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_toggle_has_conns_only: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_clear_filters: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_open_selected_detail: Rc<dyn Fn(&mut V, i64, &mut Window, &mut Context<V>)>,
    pub on_open_selected_connections: Rc<dyn Fn(&mut V, i64, &mut Window, &mut Context<V>)>,
    pub on_table_width_changed: Rc<dyn Fn(&mut V, f32, &mut Context<V>)>,
    pub on_copied: Rc<dyn Fn(&mut V, String, &mut Context<V>)>,
}

fn grouping_popover<V: 'static>(
    current: AppGrouping,
    pal: Palette,
    cx: &Context<V>,
    on_toggle: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
) -> AnyElement {
    let owner = cx.entity().downgrade();
    let label = match current {
        AppGrouping::App => "分组：按应用",
        AppGrouping::Process => "分组：按进程",
    };
    Popover::new("apps-grouping-pop")
        .anchor(Anchor::TopRight)
        .trigger(select_trigger("apps-grouping", label, current == AppGrouping::Process, pal))
        .content(move |_, _, cx| {
            let choice = |id: &'static str, label: &'static str, group, hint| {
                let owner = owner.clone();
                let popup = cx.entity().downgrade();
                let toggle = on_toggle.clone();
                popover_check_item(id, label, current == group, false, Some(hint), pal)
                    .on_click(move |_, window, cx| {
                        if current != group {
                            let _ = owner.update(cx, |this, cx| toggle(this, window, cx));
                        }
                        let _ = popup.update(cx, |state, cx| state.dismiss(window, cx));
                    })
            };
            v_flex()
                .font(ui_font(cx))
                .w(super::ui_kit::menu_width::standard())
                .gap_0p5()
                .child(popover_section_header("分组方式", pal))
                .child(choice("apps-group-app", "按应用", AppGrouping::App, "合并多进程"))
                .child(choice("apps-group-process", "按进程", AppGrouping::Process, "按 PID 展开"))
        })
        .into_any_element()
}

pub(super) fn columns_popover<V: 'static>(
    ids: (&'static str, &'static str, &'static str),
    columns: impl Iterator<Item = (&'static str, &'static str, bool)>,
    layout: &TableLayoutPrefs,
    pal: Palette,
    cx: &Context<V>,
    on_toggle: Rc<dyn Fn(&mut V, &'static str, &mut Window, &mut Context<V>)>,
) -> AnyElement {
    let (popover_id, button_id, item_id) = ids;
    let items: Vec<_> = columns.map(|(key, label, pinned)| {
        (key, label, pinned, pinned || !layout.hidden_columns.contains(key))
    }).collect();
    let owner = cx.entity().downgrade();
    Popover::new(popover_id)
        .anchor(Anchor::TopRight)
        .trigger(
            select_trigger(button_id, "列配置", false, pal)
                .icon(IconName::Columns3)
                .tooltip("显示或隐藏表格列"),
        )
        .content(move |_, _, cx| {
            v_flex()
                .font(ui_font(cx))
                .w(if items.iter().any(|(_, title, pinned, _)| *pinned && title.chars().count() > 4) {
                    super::ui_kit::menu_width::standard()
                } else {
                    super::ui_kit::menu_width::compact()
                })
                .gap_0p5()
                .child(popover_section_header("显示列", pal))
                .children(items.iter().enumerate().map(|(index, &(key, label, pinned, visible))| {
                    let weak = owner.clone();
                    let toggle = on_toggle.clone();
                    popover_check_item((item_id, index), label, visible, pinned, pinned.then_some("固定"), pal)
                        .on_click(move |_, window, cx| {
                            if !pinned {
                                let _ = weak.update(cx, |this, cx| toggle(this, key, window, cx));
                            }
                        })
                }))
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub fn render_apps_page<V: 'static>(
    vm: &NetFacetViewModel,
    pal: Palette,
    search_input: &Entity<InputState>,
    calendar_state: SharedCalendarRange<'_>,
    table: &Entity<TableState<AppsTableDelegate>>,
    table_width_cell: Rc<Cell<f32>>,
    cx: &mut Context<V>,
    handlers: AppsPageHandlers<V>,
) -> impl IntoElement {
    let filter_popover = build_apps_filter_popover(vm, pal, cx, &handlers);
    let cols_popover = columns_popover(
        ("apps-cols-pop", "apps-cols-btn", "apps-col-item"),
        ALL_APPS_COLUMNS.iter().map(|col| (col.key, col.title, col.key == "app")),
        &vm.prefs.apps_table_layout,
        pal,
        cx,
        handlers.on_toggle_column.clone(),
    );

    let today_opt = current_service_today_day(vm);
    let presets_today = today_opt.unwrap_or(20261210);
    let active_preset = active_preset_for_selection(vm.query.apps_period, today_opt);
    let display_query = vm.data.apps_display_query(&vm.query);
    let range_label = display_query.apps_period.label(today_opt);
    let display_valid = vm.data.apps_matches_current_query(&display_query);
    let switching = display_valid
        && (display_query.apps_rule_filters != vm.query.apps_rule_filters
            || !vm.data.apps_matches_current_query(&vm.query));

    let (vis_proxies, vis_normal) = filter_apps_for_query(vm, &display_query);
    let summary = compute_apps_real_summary(&vis_proxies, &vis_normal);
    let data_unavailable = vm.data.mode == BackendMode::LiveService
        && (!vm.data.connection.is_connected()
            || vm.data.apps_error.is_some()
            || !display_valid
            || (vm.data.apps_loading && vm.data.apps.is_empty()));

    let summary_strip = build_apps_summary_strip(
        vm,
        &summary,
        &range_label,
        data_unavailable,
        table_width_cell.get() < 920.0 * vm.prefs.ui_scale.factor(),
        pal,
    );
    let selection_bar = build_apps_selection_bar(vm, &vis_proxies, &vis_normal, pal, cx, &handlers);

    let seg_btn = |id: &'static str, label: &'static str, seg: AppSegment| {
        let active = vm.query.apps_segment == seg;
        let cb = handlers.on_segment.clone();
        Button::new(id)
            .small()
            .ghost()
            .label(label)
            .when(active, |b| b.primary())
            .on_click(cx.listener(move |this, _, window, cx| cb(this, seg, window, cx)))
    };

    let grouping = grouping_popover(vm.query.apps_grouping, pal, cx, handlers.on_toggle_grouping.clone());
    let on_hover = handlers.on_table_hover.clone();
    let on_clear_kinds = handlers.on_clear_kind_filters.clone();
    let no_kind_filter = vm.query.apps_kind_filters.is_empty();

    let kind_chip = |id: &'static str, kind: AppKind| {
        let active = vm.query.apps_kind_filters.contains(&kind);
        let cb = handlers.on_toggle_kind_filter.clone();
        Button::new(id)
            .xsmall()
            .ghost()
            .label(app_kind_short_label(kind))
            .when(active, |b| b.primary())
            .on_click(cx.listener(move |this, _, window, cx| cb(this, kind, window, cx)))
    };

    let metrics = vm.prefs.metrics();
    let width_cell = table_width_cell;
    let entity_weak_w = cx.entity().downgrade();
    let on_width_cb = handlers.on_table_width_changed.clone();

    v_flex()
        .size_full()
        .bg(pal.bg_canvas)
        .px(px(metrics.page_pad_x))
        .py(px(metrics.page_pad_y))
        .gap(px(metrics.section_gap))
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
                        .child(page_title("应用流量", pal))
                        .child(help_tip(
                            "apps-rate-scope-tip",
                            "实时上传与实时下载显示当前瞬时速率；时段列显示所选日期范围的累计流量。代理核心单独分组，不重复计入常规应用净总量。",
                            pal,
                        ))
                        .when(switching, |row| {
                            row.child(div().id("apps-syncing").test_support()
                                .text_size(TypeToken::Meta.rem()).text_color(pal.text_3)
                                .child("同步中…"))
                        }),
                )
                .child(render_shared_date_range_bar(
                    "apps-period",
                    calendar_state,
                    presets_today,
                    active_preset,
                    true,
                    pal,
                    cx,
                    Some(handlers.on_period.clone()),
                    handlers.on_calendar_open_change.clone(),
                    handlers.on_apply_calendar_range.clone(),
                )),
        )
        .child(summary_strip)
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .flex_wrap()
                .gap_2p5()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .flex_wrap()
                        .child(super::ui_kit::search_input(search_input, "apps-search").w(px(216.)))
                        .child(
                            segmented_bar(pal)
                                .child(seg_btn("seg-all", "全部应用", AppSegment::All))
                                .child(seg_btn(
                                    "seg-active",
                                    "有流量",
                                    AppSegment::ActiveLastFiveSeconds,
                                ))
                                .child(seg_btn("seg-proxy", "代理核心", AppSegment::ProxyCore)),
                        )
                        .child(
                            segmented_bar(pal)
                                .id("apps-kind-bar")
                                .test_support()
                                .child(
                                    Button::new("ak-all")
                                        .xsmall()
                                        .ghost()
                                        .label("全类型")
                                        .when(no_kind_filter, |b| b.primary())
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            on_clear_kinds(this, window, cx);
                                        })),
                                )
                                .child(kind_chip("ak-desktop", AppKind::Desktop))
                                .child(kind_chip("ak-store", AppKind::Store))
                                .child(kind_chip("ak-service", AppKind::Service))
                                .child(kind_chip("ak-bg", AppKind::Background)),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .flex_wrap()
                        .child(filter_popover)
                        .child(grouping)
                        .child(cols_popover),
                ),
        )
        .when_some(
            (vm.data.mode == BackendMode::LiveService)
                .then(|| {
                    if !vm.data.connection.is_connected() {
                        Some((
                            "未连接到后台服务，无法查询应用流量列表".to_string(),
                            pal.text_2,
                            "apps-status-notice",
                        ))
                    } else if let Some(err) = &vm.data.apps_error {
                        Some((format!("应用流量查询异常：{err}"), pal.err, "apps-status-notice"))
                    } else if let Some(perr) = &vm.data.apps_proxy_error {
                        Some((
                            format!("代理核心统计查询异常：{perr}"),
                            pal.err,
                            "apps-status-notice",
                        ))
                    } else if display_valid {
                        vm.data
                            .apps_truncation_notice()
                            .map(|msg| (msg, pal.up, "apps-truncation-notice"))
                    } else {
                        None
                    }
                })
                .flatten(),
            |el, (msg, col, notice_id)| {
                el.child(notice_strip(msg, col, pal).id(notice_id).test_support())
            },
        )
        .child(
            panel_card(pal)
                .id("apps-table-wrap")
                .test_support()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .on_prepaint(move |bounds, _window, cx| {
                    let w = f32::from(bounds.size.width);
                    let prev = width_cell.get();
                    if w > 240.0 && (w - prev).abs() > 8.0 {
                        width_cell.set(w);
                        let weak = entity_weak_w.clone();
                        let cb = on_width_cb.clone();
                        cx.defer(move |cx| {
                            let _ = weak.update(cx, |this, cx| cb(this, w, cx));
                        });
                    }
                })
                .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                    on_hover(this, *hovered, window, cx);
                }))
                .child(
                    DataTable::new(table)
                        .with_size(metrics.kit_size())
                        .bordered(false)
                        .stripe(false)
                        .scrollbar_visible(true, true),
                )
                .when(display_query.apps_grouping != vm.query.apps_grouping, |table| {
                    table.relative().child(div().absolute().inset_0().occlude())
                }),
        )
        .children(selection_bar)
}

#[inline(never)]
fn build_apps_summary_strip(
    vm: &NetFacetViewModel,
    summary: &AppsRealSummary,
    range_label: &str,
    unavailable: bool,
    stacked: bool,
    pal: Palette,
) -> AnyElement {
    let net_total = summary.net_rx_bytes.saturating_add(summary.net_tx_bytes);
    let totals_unavailable = unavailable || !summary.has_recorded_total;
    let count_val = if unavailable {
        "—".to_string()
    } else {
        format!("{}", summary.regular_count)
    };
    let count_sub = if unavailable {
        "暂无数据".to_string()
    } else if summary.proxy_count > 0 {
        format!(
            "{} 运行中 · {} 连接 · 代理 {} 另计",
            summary.running_regular_count, summary.active_connections, summary.proxy_count
        )
    } else {
        format!(
            "{} 运行中 · {} 条活动连接",
            summary.running_regular_count, summary.active_connections
        )
    };
    let down_val = if totals_unavailable {
        "—".to_string()
    } else {
        fmt_size(summary.net_rx_bytes, vm.prefs.size_base)
    };
    let down_sub = if unavailable || !summary.has_live_rate {
        "实时速率 —".to_string()
    } else {
        format!("实时 ↓ {}", fmt_rate(summary.net_rx_bps, vm.prefs.rate_unit))
    };
    let up_val = if totals_unavailable {
        "—".to_string()
    } else {
        fmt_size(summary.net_tx_bytes, vm.prefs.size_base)
    };
    let up_sub = if unavailable || !summary.has_live_rate {
        "实时速率 —".to_string()
    } else {
        format!("实时 ↑ {}", fmt_rate(summary.net_tx_bps, vm.prefs.rate_unit))
    };
    let tot_val = if totals_unavailable {
        "—".to_string()
    } else {
        fmt_size(net_total, vm.prefs.size_base)
    };
    let tot_sub = if unavailable {
        format!("统计时段：{range_label}")
    } else if vm.data.apps_proxy_error.is_some() {
        "代理核心统计异常".to_string()
    } else if vm.data.apps_proxy_loading && vm.data.apps_proxy_rows.is_none() {
        "代理核心同步中…".to_string()
    } else if summary.proxy_count > 0 && summary.proxy_total_bytes > 0 {
        format!(
            "代理核心另计 {}",
            fmt_size(summary.proxy_total_bytes, vm.prefs.size_base)
        )
    } else {
        format!("{range_label} 净合计")
    };

    let stat_card = |id: &'static str,
                     title: &'static str,
                     val: String,
                     sub: String,
                     accent_fg: gpui_kit::Hsla,
                     icon: IconName| {
        panel_card(pal)
            .id(id)
            .test_support()
            .aria_label(format!("{title}:{val}"))
            .flex_1()
            .min_w(px(140.0 * vm.prefs.ui_scale.factor()))
            .px_2p5()
            .py_1p5()
            .gap_0p5()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .text_size(TypeToken::Micro.rem())
                            .text_color(pal.text_3)
                            .child(title),
                    )
                    .child(ui_icon(icon, 12.5, accent_fg)),
            )
            .child(
                h_flex()
                    .when(stacked, |row| row.flex_col().items_start())
                    .when(!stacked, |row| row.items_baseline().justify_between().gap_2())
                    .child(
                        div()
                            .text_size(TypeToken::KpiCompact.rem())
                            .line_height(TypeToken::KpiCompact.line_height_rem())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.text_1)
                            .whitespace_nowrap()
                            .child(val),
                    )
                    .child(
                        div()
                            .when(stacked, |sub| sub.w_full())
                            .when(!stacked, |sub| sub.flex_1().text_right())
                            .min_w_0()
                            .text_size(TypeToken::Micro.rem())
                            .text_color(pal.text_3)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(sub),
                    ),
            )
    };

    h_flex()
        .id("apps-summary-strip")
        .test_support()
        .w_full()
        .flex_wrap()
        .gap_2p5()
        .child(stat_card(
            "apps-kpi-count",
            "常规可见应用",
            count_val,
            count_sub,
            pal.accent_text,
            IconName::Layers,
        ))
        .child(stat_card(
            "apps-kpi-up",
            "时段净上传",
            up_val,
            up_sub,
            pal.up,
            IconName::Upload,
        ))
        .child(stat_card(
            "apps-kpi-down",
            "时段净下载",
            down_val,
            down_sub,
            pal.down,
            IconName::Download,
        ))
        .child(stat_card(
            "apps-kpi-total",
            "时段净总量",
            tot_val,
            tot_sub,
            pal.text_2,
            IconName::LayoutDashboard,
        ))
        .into_any_element()
}

#[inline(never)]
fn build_apps_selection_bar<V: 'static>(
    vm: &NetFacetViewModel,
    vis_proxies: &[AppRow],
    vis_normal: &[AppRow],
    pal: Palette,
    cx: &mut Context<V>,
    handlers: &AppsPageHandlers<V>,
) -> Option<AnyElement> {
    if vm.view.apps_selection.is_empty() {
        return None;
    }
    let selected_rows: Vec<&AppRow> = vis_proxies
        .iter()
        .chain(vis_normal.iter())
        .filter(|r| vm.view.apps_selection.is_selected(&row_key_for_app_row(r)))
        .collect();
    if selected_rows.is_empty() {
        return None;
    }

    if selected_rows.len() == 1 {
        let row = selected_rows[0];
        let app_id = row.app.id;
        let kind_lbl = app_kind_label(row.app.kind);
        let clean_path = row
            .app
            .exe_path
            .as_deref()
            .map(clean_display_path)
            .or_else(|| row.app.msix_key.clone());
        let path_str = clean_path.as_deref().unwrap_or("无可执行路径信息").to_string();
        let copy_path_val = clean_path.clone();
        let on_detail = handlers.on_open_selected_detail.clone();
        let on_conns = handlers.on_open_selected_connections.clone();

        return Some(
            panel_card(pal)
                .id("apps-selection-bar")
                .test_support()
                .w_full()
                .px_3()
                .py_1p5()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .gap_2p5()
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(TypeToken::BodyCompact.rem())
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(pal.text_1)
                                        .child(row.app.display_name.clone()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1p5()
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(if row.rule.flags.is_proxy_core {
                                            pal.proxy_soft
                                        } else {
                                            pal.bg_subtle
                                        })
                                        .border_1()
                                        .border_color(pal.border)
                                        .text_size(TypeToken::Micro.rem())
                                        .text_color(if row.rule.flags.is_proxy_core {
                                            pal.proxy
                                        } else {
                                            pal.text_2
                                        })
                                        .child(if row.rule.flags.is_proxy_core {
                                            format!("代理核心 · {kind_lbl}")
                                        } else {
                                            kind_lbl.to_string()
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .font(mono_font(cx))
                                        .text_size(TypeToken::Micro.rem())
                                        .text_color(pal.text_2)
                                        .child(format!(
                                            "{} 进程 · {} 连接",
                                            row.running_processes, row.connections
                                        )),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .font(mono_font(cx))
                                        .text_size(TypeToken::Micro.rem())
                                        .text_color(pal.text_3)
                                        .child(path_str),
                                )
                                .when_some(copy_path_val, |el, cp| {
                                    el.child(copy_icon_btn(
                                        "apps-sel-copy-path",
                                        "复制应用路径",
                                        cp,
                                        "已复制应用路径".into(),
                                        pal,
                                        cx,
                                        handlers.on_copied.clone(),
                                    ))
                                }),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .gap_1p5()
                                .items_center()
                                .child(
                                    Button::new("apps-sel-conns")
                                        .xsmall()
                                        .ghost()
                                        .border_1()
                                        .border_color(pal.border)
                                        .label("网络连接")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            on_conns(this, app_id, window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("apps-sel-detail")
                                        .xsmall()
                                        .primary()
                                        .label("查看详情")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            on_detail(this, app_id, window, cx);
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        );
    }

    let sel_net_total: u64 = selected_rows
        .iter()
        .filter(|r| !r.rule.flags.is_proxy_core && !r.rule.flags.exclude_from_app_total)
        .map(|r| r.total.bytes.total())
        .sum();
    Some(
        panel_card(pal)
            .id("apps-selection-bar")
            .test_support()
            .w_full()
            .px_3p5()
            .py_2()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_3()
                    .child(
                        h_flex()
                            .gap_3()
                            .items_center()
                            .child(
                                div()
                                    .text_size(text_rem(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text_1)
                                    .child(format!("已选择 {} 项应用", selected_rows.len())),
                            )
                            .child(
                                div()
                                    .text_size(text_rem(12.5))
                                    .text_color(pal.text_2)
                                    .child(format!(
                                        "所选常规项净合计 {}",
                                        fmt_size(sel_net_total, vm.prefs.size_base)
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .text_size(text_rem(12.))
                            .text_color(pal.text_3)
                            .child("右键可批量调整规则"),
                    ),
            )
            .into_any_element(),
    )
}

#[inline(never)]
fn build_apps_filter_popover<V: 'static>(
    vm: &NetFacetViewModel,
    pal: Palette,
    cx: &Context<V>,
    handlers: &AppsPageHandlers<V>,
) -> AnyElement {
    let active_filter_count = vm.query.apps_rule_filters.len()
        + vm.query.apps_kind_filters.len()
        + usize::from(vm.query.apps_running_only)
        + usize::from(vm.query.apps_has_conns_only);

    let rule_filters = vm.query.apps_rule_filters.clone();
    let kind_filters = vm.query.apps_kind_filters.clone();
    let running_only = vm.query.apps_running_only;
    let has_conns_only = vm.query.apps_has_conns_only;
    let entity_weak = cx.entity().downgrade();
    let on_rf = handlers.on_toggle_rule_filter.clone();
    let on_kf = handlers.on_toggle_kind_filter.clone();
    let on_run = handlers.on_toggle_running_only.clone();
    let on_con = handlers.on_toggle_has_conns_only.clone();
    let on_clr = handlers.on_clear_filters.clone();

    Popover::new("apps-filter-popover")
        .anchor(Anchor::TopLeft)
        .trigger(select_trigger(
            "apps-filter-btn",
            if active_filter_count > 0 { format!("筛选 ({active_filter_count})") } else { "筛选".to_string() },
            active_filter_count > 0,
            pal,
        ).icon(IconName::ListFilter))
        .content(move |_, _, cx| {
            let mk_rf = |id: &'static str, lbl: &'static str, tag: &'static str| {
                let checked = rule_filters.contains(tag);
                let w = entity_weak.clone();
                let cb = on_rf.clone();
                popover_check_item(id, lbl, checked, false, None, pal).on_click(
                    move |_, window, cx| {
                        let cb_i = cb.clone();
                        let _ = w.update(cx, |this, cx| cb_i(this, tag, window, cx));
                    },
                )
            };
            let mk_kf = |id: &'static str, lbl: &'static str, kind: AppKind| {
                let checked = kind_filters.contains(&kind);
                let w = entity_weak.clone();
                let cb = on_kf.clone();
                popover_check_item(id, lbl, checked, false, None, pal).on_click(
                    move |_, window, cx| {
                        let cb_i = cb.clone();
                        let _ = w.update(cx, |this, cx| cb_i(this, kind, window, cx));
                    },
                )
            };
            let w_run = entity_weak.clone();
            let cb_run = on_run.clone();
            let w_con = entity_weak.clone();
            let cb_con = on_con.clone();
            let w_clr = entity_weak.clone();
            let cb_clr = on_clr.clone();
            v_flex()
                .font(ui_font(cx))
                .w(super::ui_kit::menu_width::standard())
                .gap_0p5()
                .child(popover_section_header("规则状态", pal))
                .child(mk_rf("af-excl", "已排除汇总", "excluded"))
                .child(mk_rf("af-hide", "已从排行隐藏", "hidden"))
                .child(mk_rf("af-stop", "已停止采集", "stopped"))
                .child(mk_rf("af-proxy", "代理核心", "proxy"))
                .child(div().my_1().border_t_1().border_color(pal.border))
                .child(popover_section_header("应用类型", pal))
                .child(mk_kf("af-kind-desk", "桌面应用", AppKind::Desktop))
                .child(mk_kf("af-kind-store", "商店应用", AppKind::Store))
                .child(mk_kf("af-kind-svc", "系统服务", AppKind::Service))
                .child(mk_kf("af-kind-bg", "后台进程", AppKind::Background))
                .child(div().my_1().border_t_1().border_color(pal.border))
                .child(popover_section_header("运行状态", pal))
                .child(
                    popover_check_item("af-running", "仅看运行中", running_only, false, None, pal)
                        .on_click(move |_, window, cx| {
                            let cb_i = cb_run.clone();
                            let _ = w_run.update(cx, |this, cx| cb_i(this, window, cx));
                        }),
                )
                .child(
                    popover_check_item(
                        "af-conns",
                        "仅看有活动连接",
                        has_conns_only,
                        false,
                        None,
                        pal,
                    )
                    .on_click(move |_, window, cx| {
                        let cb_i = cb_con.clone();
                        let _ = w_con.update(cx, |this, cx| cb_i(this, window, cx));
                    }),
                )
                .when(active_filter_count > 0, |el| {
                    el.child(div().my_1().border_t_1().border_color(pal.border))
                        .child(
                            popover_action_item(
                                "af-clear-all",
                                Some(IconName::Close),
                                "清除全部筛选",
                                false,
                                pal,
                            )
                            .on_click(move |_, window, cx| {
                                let cb_i = cb_clr.clone();
                                let _ = w_clr.update(cx, |this, cx| cb_i(this, window, cx));
                            }),
                        )
                })
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use netfacet_protocol::{Amount, AppIdentity, Bytes, EffectiveRule, Rates, RuleFlags};

    #[allow(clippy::too_many_arguments)]
    fn make_row(
        id: i64,
        name: &str,
        kind: AppKind,
        flags: RuleFlags,
        rx: u64,
        tx: u64,
        rx_rate: f64,
        tx_rate: f64,
        running_processes: u32,
        connections: u32,
    ) -> AppRow {
        AppRow {
            key: RowKey::App(id),
            app: AppIdentity {
                id,
                display_name: name.into(),
                exe_path: Some(format!("C:\\Apps\\{name}.exe")),
                msix_key: None,
                kind,
            },
            rule: EffectiveRule {
                rule_id: None,
                revision: 1,
                flags,
            },
            running_processes,
            connections,
            active_last_five_seconds: rx_rate > 0.0 || tx_rate > 0.0,
            rate: Some(Rates {
                rx_bytes_per_sec: rx_rate,
                tx_bytes_per_sec: tx_rate,
            }),
            rate_state: Availability::Complete,
            total: Amount {
                bytes: Bytes { rx, tx },
                availability: Availability::Complete,
                quality_flags: Default::default(),
            },
            total_share: None,
            rank_share: None,
        }
    }

    #[test]
    fn apps_real_summary_excludes_proxy_raw_traffic_and_excluded_apps() {
        let proxy = make_row(
            1,
            "Clash",
            AppKind::Background,
            RuleFlags {
                is_proxy_core: true,
                ..Default::default()
            },
            5_000,
            2_000,
            1000.0,
            500.0,
            1,
            12,
        );
        let chrome = make_row(
            2,
            "Chrome",
            AppKind::Desktop,
            RuleFlags::default(),
            3_000,
            1_000,
            600.0,
            200.0,
            4,
            8,
        );
        let excluded = make_row(
            3,
            "LocalSync",
            AppKind::Service,
            RuleFlags {
                exclude_from_app_total: true,
                ..Default::default()
            },
            9_000,
            9_000,
            400.0,
            100.0,
            1,
            3,
        );
        let summary = compute_apps_real_summary(&[proxy], &[chrome, excluded]);
        assert_eq!(summary.regular_count, 2);
        assert_eq!(summary.proxy_count, 1);
        assert_eq!(summary.proxy_total_bytes, 7_000);
        // Net totals strictly include ONLY Chrome (never proxy raw traffic, never excluded apps!)
        assert_eq!(summary.net_rx_bytes, 3_000);
        assert_eq!(summary.net_tx_bytes, 1_000);
        assert!((summary.net_rx_bps - 600.0).abs() < 1e-6);
        assert!((summary.net_tx_bps - 200.0).abs() < 1e-6);
        assert!(summary.has_live_rate);
        assert_eq!(summary.running_regular_count, 2);
        assert_eq!(summary.active_connections, 11);
    }

    #[test]
    fn apps_real_summary_distinguishes_missing_history_from_recorded_zero() {
        let mut row = make_row(
            1, "App", AppKind::Desktop, RuleFlags::default(), 0, 0, 0.0, 0.0, 1, 0,
        );
        row.total.availability = Availability::NoData;
        let missing = compute_apps_real_summary(&[], &[row.clone()]);
        assert_eq!(missing.regular_count, 1);
        assert!(!missing.has_recorded_total);
        row.total.availability = Availability::Complete;
        assert!(compute_apps_real_summary(&[], &[row.clone()]).has_recorded_total);
        row.total.availability = Availability::Disabled;
        row.total.bytes.rx = 12;
        assert!(compute_apps_real_summary(&[], &[row]).has_recorded_total);
    }
}
