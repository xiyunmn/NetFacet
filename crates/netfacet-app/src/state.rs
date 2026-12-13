//! Strict four-layer state separation for NetFacet (`Preferences` / `QueryState` / `ViewState` / `DataSnapshot`).

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    time::Instant,
};

use netfacet_protocol::*;
use netfacet_view_logic::{
    date_range::{QuickDatePreset, format_date_range_label, is_month_to_date, normalize_day_range},
    detail_state::{DetailSourceContext, DetailState, DetailTarget},
    format::{RateUnit, SizeBase},
    history_nav::{
        Granularity, HistoryDrillStack, HistoryView as LogicHistoryView, WeekStart as LogicWeekStart,
        ymd_to_ordinal, yyyymmdd_to_ymd,
    },
    live_chart::{LiveChartViewState, LiveSample as ChartSample, YAxisMode},
    mock_backend::MockBackend,
    overview_pie::OverviewSliceKey,
    pages_logic::{RealtimeConnSortField, RealtimeConnectionRow, RealtimeStateFilter},
    selection::{RowKey as LogicRowKey, TableSelection},
};
use serde::{Deserialize, Serialize};

use crate::{
    autostart::AutostartStatus,
    pipe_client::{DisconnectReason, JobPurpose, ServiceConnectionState},
    theme::{AccentChoice, FontScale, ThemeMode, UiMetrics, UiScale},
};

pub const DEFAULT_APPS_COLUMN_ORDER: [&str; 6] = [
    "app",
    "rate_up",
    "rate_down",
    "cum_up",
    "cum_down",
    "total",
];

pub const DEFAULT_CONN_ACTIVE_COLUMNS: [&str; 12] = [
    "app",
    "pid",
    "proto",
    "local_addr",
    "local_port",
    "remote_addr",
    "remote_port",
    "state",
    "host",
    "tx",
    "rx",
    "total",
];

pub const DEFAULT_CONN_HOSTS_COLUMNS: [&str; 7] = [
    "host",
    "evidence",
    "app",
    "ips",
    "tx",
    "rx",
    "total",
];

pub const DEFAULT_CONN_PORTS_COLUMNS: [&str; 6] = [
    "kind",
    "local",
    "port",
    "pid",
    "app",
    "proxy",
];

pub const DEFAULT_DEVICES_COLUMNS: [&str; 6] = [
    "label",
    "ip",
    "mac",
    "vendor",
    "presence",
    "last_seen",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavTab {
    Overview,
    Apps,
    History,
    Connections,
    Firewall,
    Devices,
    Notifications,
    Settings,
    About,
}

impl NavTab {
    pub const TOP: [Self; 7] = [
        Self::Overview,
        Self::Apps,
        Self::History,
        Self::Connections,
        Self::Firewall,
        Self::Devices,
        Self::Notifications,
    ];

    pub const BOTTOM: [Self; 2] = [Self::Settings, Self::About];

    pub fn label(self) -> &'static str {
        match self {
            Self::Overview => "概览",
            Self::Apps => "应用流量",
            Self::History => "历史统计",
            Self::Connections => "网络连接",
            Self::Firewall => "防火墙",
            Self::Devices => "局域网设备",
            Self::Notifications => "通知",
            Self::Settings => "设置",
            Self::About => "关于",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Density {
    Compact,
    Standard,
    Relaxed,
}

impl Density {
    pub fn row_height(self) -> f32 {
        match self {
            Self::Compact => 36.0,
            Self::Standard => 40.0,
            Self::Relaxed => 44.0,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Compact => "紧凑",
            Self::Standard => "标准",
            Self::Relaxed => "舒展",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CurveStyle {
    Linear,
    Smooth,
    Step,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProportionBasis {
    Total,
    Relative,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OverviewLayout {
    Auto,
    SideBySide,
    Stacked,
}

/// Stable identifiers for user-reorderable & resizable Overview dashboard widgets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OverviewWidgetId {
    KpiStrip,
    LiveChart,
    PeriodTrend,
    AppRanking,
    AppPie,
}

impl OverviewWidgetId {
    pub const DEFAULT_ORDER: [Self; 5] = [
        Self::KpiStrip,
        Self::LiveChart,
        Self::PeriodTrend,
        Self::AppRanking,
        Self::AppPie,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::KpiStrip => "核心指标",
            Self::LiveChart => "实时流量",
            Self::PeriodTrend => "周期趋势",
            Self::AppRanking => "应用排行",
            Self::AppPie => "应用占比",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::KpiStrip => "kpi",
            Self::LiveChart => "live",
            Self::PeriodTrend => "trend",
            Self::AppRanking => "ranking",
            Self::AppPie => "pie",
        }
    }

    pub fn default_layout(self) -> OverviewWidgetLayout {
        let (col_span, height_px) = match self {
            Self::KpiStrip => (12, 76.0),
            Self::LiveChart => (8, 284.0),
            Self::PeriodTrend => (4, 284.0),
            Self::AppRanking => (8, 303.0),
            Self::AppPie => (4, 303.0),
        };
        OverviewWidgetLayout {
            id: self,
            col_span,
            height_px,
            inset_cols: 0,
            inset_top_px: 0.,
        }
    }

    pub fn height_bounds(self) -> (f32, f32) {
        match self {
            Self::KpiStrip => (64.0, 140.0),
            Self::LiveChart | Self::PeriodTrend => (180.0, 520.0),
            Self::AppRanking | Self::AppPie => (200.0, 560.0),
        }
    }
}

/// Persisted size & placement metadata for a single Overview widget inside the 12-column grid.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct OverviewWidgetLayout {
    pub id: OverviewWidgetId,
    /// Discrete 12-column span: `4` (1/3), `6` (1/2), `8` (2/3), or `12` (full row).
    pub col_span: u8,
    /// Explicit card height in logical pixels (clamped to safe per-widget bounds).
    pub height_px: f32,
    #[serde(default, skip_serializing_if = "OverviewWidgetLayout::no_cols")]
    pub inset_cols: u8,
    #[serde(default, skip_serializing_if = "OverviewWidgetLayout::no_inset")]
    pub inset_top_px: f32,
}

impl OverviewWidgetLayout {
    pub fn edit_height(self) -> f32 {
        self.height_px + if self.id == OverviewWidgetId::KpiStrip { 38. } else { 0. }
    }

    pub fn fixed_width(id: OverviewWidgetId, include_pie: bool) -> bool {
        !include_pie && id == OverviewWidgetId::AppRanking
    }

    fn no_cols(cols: &u8) -> bool {
        *cols == 0
    }

    fn no_inset(height: &f32) -> bool {
        *height == 0.
    }

    pub fn min_col_span(id: OverviewWidgetId) -> u8 {
        match id {
            OverviewWidgetId::KpiStrip => 6,
            _ => 4,
        }
    }

    pub fn normalized(self) -> Self {
        let min_span = Self::min_col_span(self.id);
        let col_span = if self.col_span == 0 {
            self.id.default_layout().col_span
        } else {
            self.col_span.clamp(min_span, 12)
        };
        let (min_h, max_h) = self.id.height_bounds();
        let def = self.id.default_layout().height_px;
        let height_px = if self.height_px.is_finite() {
            self.height_px.clamp(min_h, max_h)
        } else {
            def
        };
        Self {
            id: self.id,
            col_span,
            height_px,
            inset_cols: self.inset_cols.min(12 - col_span),
            inset_top_px: self.inset_top_px.max(0.).min(max_h - min_h),
        }
    }
}

/// Persisted Overview dashboard widget order & dimensions (`#[serde(default)]` for old `prefs.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverviewLayoutPrefs {
    pub widgets: Vec<OverviewWidgetLayout>,
}

impl Default for OverviewLayoutPrefs {
    fn default() -> Self {
        Self {
            widgets: OverviewWidgetId::DEFAULT_ORDER
                .into_iter()
                .map(OverviewWidgetId::default_layout)
                .collect(),
        }
    }
}

impl OverviewLayoutPrefs {
    /// Migrates legacy `overview_layout` when `overview_widgets` is absent from an older `prefs.json`.
    pub fn from_legacy_layout(layout: OverviewLayout) -> Self {
        let mut prefs = Self::default();
        if layout == OverviewLayout::Stacked {
            prefs.set_col_span(OverviewWidgetId::LiveChart, 12);
            prefs.set_col_span(OverviewWidgetId::PeriodTrend, 12);
        }
        prefs
    }

    pub fn normalized(self) -> Self {
        let mut seen = HashSet::new();
        let mut out = Vec::with_capacity(OverviewWidgetId::DEFAULT_ORDER.len());
        for w in self.widgets {
            if seen.insert(w.id) {
                out.push(w.normalized());
            }
        }
        for id in OverviewWidgetId::DEFAULT_ORDER {
            if seen.insert(id) {
                out.push(id.default_layout());
            }
        }
        Self { widgets: out }
    }

    pub fn is_default(&self) -> bool {
        let def = Self::default();
        self.widgets.len() == def.widgets.len()
            && self
                .widgets
                .iter()
                .zip(def.widgets.iter())
                .all(|(current, default)| {
                    current.id == default.id && current.col_span == default.col_span
                        && (current.height_px - default.height_px).abs() < 0.5
                        && current.inset_cols == 0 && current.inset_top_px == 0.
                })
    }

    pub fn move_widget(&mut self, from_id: OverviewWidgetId, target_id: OverviewWidgetId) -> bool {
        if from_id == target_id {
            return false;
        }
        let Some(from_ix) = self.widgets.iter().position(|w| w.id == from_id) else {
            return false;
        };
        let Some(target_ix) = self.widgets.iter().position(|w| w.id == target_id) else {
            return false;
        };
        let item = self.widgets.remove(from_ix);
        self.widgets.insert(target_ix, item);
        true
    }

    pub fn shift_widget(&mut self, id: OverviewWidgetId, delta: isize) -> bool {
        let Some(ix) = self.widgets.iter().position(|w| w.id == id) else {
            return false;
        };
        let next = ix as isize + delta;
        if next < 0 || next >= self.widgets.len() as isize {
            return false;
        }
        self.widgets.swap(ix, next as usize);
        true
    }

    pub fn set_col_span(&mut self, id: OverviewWidgetId, span: u8) -> bool {
        if let Some(w) = self.widgets.iter_mut().find(|w| w.id == id) {
            let next = OverviewWidgetLayout { col_span: span, inset_cols: 0, ..*w }.normalized();
            if next != *w {
                *w = next;
                return true;
            }
        }
        false
    }

    pub fn set_height_px(&mut self, id: OverviewWidgetId, height_px: f32) -> bool {
        if let Some(w) = self.widgets.iter_mut().find(|w| w.id == id) {
            let next = OverviewWidgetLayout { height_px, ..*w }.normalized();
            if (next.height_px - w.height_px).abs() >= 0.5 {
                *w = next;
                return true;
            }
        }
        false
    }

    /// Groups ordered visible widgets into 12-column rows without overlapping.
    pub fn pack_rows(&self, include_pie: bool) -> Vec<Vec<OverviewWidgetLayout>> {
        let mut rows: Vec<Vec<OverviewWidgetLayout>> = Vec::new();
        let mut cur_row: Vec<OverviewWidgetLayout> = Vec::new();
        let mut cur_span: u8 = 0;
        for w in &self.widgets {
            if !include_pie && w.id == OverviewWidgetId::AppPie {
                continue;
            }
            let item = if OverviewWidgetLayout::fixed_width(w.id, include_pie) {
                OverviewWidgetLayout { col_span: 12, inset_cols: 0, ..*w }
            } else {
                *w
            };
            let effective_span = item.col_span + item.inset_cols;
            if cur_span > 0 && cur_span + effective_span > 12 {
                rows.push(std::mem::take(&mut cur_row));
                cur_span = 0;
            }
            cur_row.push(item);
            cur_span += effective_span;
            if cur_span >= 12 {
                rows.push(std::mem::take(&mut cur_row));
                cur_span = 0;
            }
        }
        if !cur_row.is_empty() {
            rows.push(cur_row);
        }
        rows
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeriodPreset {
    Today,
    Yesterday,
    Last7Days,
    ThisMonth,
}

impl PeriodPreset {
    pub const ALL: [Self; 4] = [Self::Today, Self::Yesterday, Self::Last7Days, Self::ThisMonth];

    pub fn label(self) -> &'static str {
        match self {
            Self::Today => "今日",
            Self::Yesterday => "昨日",
            Self::Last7Days => "近 7 天",
            Self::ThisMonth => "本月",
        }
    }

    pub fn range_ms(self, now_ms: i64) -> TimeRange {
        const DAY: i64 = 86_400_000;
        let today_start = now_ms - (now_ms % DAY);
        match self {
            Self::Today => TimeRange {
                start_ms: today_start,
                end_ms: today_start + DAY,
            },
            Self::Yesterday => TimeRange {
                start_ms: today_start - DAY,
                end_ms: today_start,
            },
            Self::Last7Days => TimeRange {
                start_ms: today_start - 6 * DAY,
                end_ms: today_start + DAY,
            },
            Self::ThisMonth => TimeRange {
                start_ms: today_start - 9 * DAY,
                end_ms: today_start + DAY,
            },
        }
    }

    pub fn to_quick_preset(self) -> QuickDatePreset {
        match self {
            Self::Today => QuickDatePreset::Today,
            Self::Yesterday => QuickDatePreset::Yesterday,
            Self::Last7Days => QuickDatePreset::Last7Days,
            Self::ThisMonth => QuickDatePreset::ThisMonth,
        }
    }
}

/// Shared date selection supporting both quick presets (dynamically anchored to service "today")
/// and arbitrary user-chosen inclusive civil date ranges (`YYYYMMDD..=YYYYMMDD`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateSelection {
    Preset(PeriodPreset),
    Custom { from_day: i32, to_day: i32 },
}

impl DateSelection {
    pub fn custom(from_day: i32, to_day: i32) -> Self {
        let (lo, hi) = normalize_day_range(from_day, to_day);
        Self::Custom {
            from_day: lo,
            to_day: hi,
        }
    }

    pub fn preset(self) -> Option<PeriodPreset> {
        match self {
            Self::Preset(p) => Some(p),
            Self::Custom { .. } => None,
        }
    }

    pub fn resolve_days(self, today_day: i32) -> (i32, i32) {
        match self {
            Self::Preset(p) => p.to_quick_preset().resolve_days(today_day),
            Self::Custom { from_day, to_day } => normalize_day_range(from_day, to_day),
        }
    }

    pub fn label(self, _today_day: Option<i32>) -> String {
        match self {
            Self::Preset(p) => p.label().to_string(),
            Self::Custom { from_day, to_day } => {
                // Custom date selections always display their explicit fixed start/end dates
                // rather than re-labeling themselves as a rolling quick preset.
                format_date_range_label(from_day, to_day, None)
            }
        }
    }

    pub fn is_this_month(self, today_day: Option<i32>) -> bool {
        match self {
            Self::Preset(PeriodPreset::ThisMonth) => true,
            Self::Preset(_) => false,
            Self::Custom { from_day, to_day } => {
                today_day.is_some_and(|t| is_month_to_date(from_day, to_day, t))
            }
        }
    }

    /// Resolves to exact UTC `TimeRange`.
    /// - In `LiveService` mode, strictly requires `tz: Some(...)` from `Hello.history_time_zone`
    ///   (preserving exact DST 23h/25h transitions and NEVER silently guessing UTC/local TZ).
    /// - In `DemoMock` mode, resolves deterministically on UTC civil day boundaries.
    pub fn resolve_utc(
        self,
        tz: Option<&crate::timezone::HistoryTimeZone>,
        now_ms: i64,
        is_live: bool,
    ) -> Result<TimeRange, String> {
        if is_live {
            let tz = tz.ok_or_else(|| {
                "尚未获取有效的服务历史时区（Hello.history_time_zone），无法转换日期范围".to_string()
            })?;
            return match self {
                Self::Preset(p) => tz.period_preset_range_utc(p, now_ms),
                Self::Custom { from_day, to_day } => tz.date_range_to_utc(from_day, to_day, None, None),
            };
        }
        Ok(self.demo_range_ms(now_ms))
    }

    pub fn demo_range_ms(self, now_ms: i64) -> TimeRange {
        const DAY: i64 = 86_400_000;
        match self {
            Self::Preset(p) => p.range_ms(now_ms),
            Self::Custom { from_day, to_day } => {
                let (lo, hi) = normalize_day_range(from_day, to_day);
                let (y1, m1, d1) = yyyymmdd_to_ymd(lo);
                let (y2, m2, d2) = yyyymmdd_to_ymd(hi);
                TimeRange {
                    start_ms: ymd_to_ordinal(y1, m1, d1) * DAY,
                    end_ms: (ymd_to_ordinal(y2, m2, d2) + 1) * DAY,
                }
            }
        }
    }
}

fn default_apps_column_order_vec() -> Vec<String> {
    DEFAULT_APPS_COLUMN_ORDER
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

/// Persisted per-table column widths, visibility, and column order.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TableLayoutPrefs {
    #[serde(default)]
    pub column_widths: HashMap<String, f32>,
    #[serde(default)]
    pub hidden_columns: HashSet<String>,
    #[serde(default = "default_apps_column_order_vec")]
    pub column_order: Vec<String>,
}

impl Default for TableLayoutPrefs {
    fn default() -> Self {
        let mut column_widths = HashMap::new();
        column_widths.insert("app".into(), 380.0);
        column_widths.insert("rate_down".into(), 108.0);
        column_widths.insert("rate_up".into(), 108.0);
        column_widths.insert("cum_down".into(), 108.0);
        column_widths.insert("cum_up".into(), 108.0);
        column_widths.insert("total".into(), 136.0);
        Self {
            column_widths,
            hidden_columns: HashSet::new(),
            column_order: default_apps_column_order_vec(),
        }
    }
}

impl TableLayoutPrefs {
    pub fn for_defaults(defaults: &[(&str, f32)]) -> Self {
        let mut column_widths = HashMap::new();
        let mut column_order = Vec::with_capacity(defaults.len());
        for &(k, w) in defaults {
            column_widths.insert(k.to_string(), w);
            column_order.push(k.to_string());
        }
        Self {
            column_widths,
            hidden_columns: HashSet::new(),
            column_order,
        }
    }

    pub fn width_for(&self, key: &str, default_px: f32) -> f32 {
        self.column_widths
            .get(key)
            .copied()
            .unwrap_or(default_px)
            .clamp(56.0, 640.0)
    }

    pub fn is_visible(&self, key: &str) -> bool {
        self.is_visible_with_pinned(key, "app")
    }

    pub fn is_visible_with_pinned(&self, key: &str, pinned: &str) -> bool {
        key == pinned || !self.hidden_columns.contains(key)
    }

    pub fn set_visible(&mut self, key: &str, visible: bool) {
        self.set_visible_with_pinned(key, visible, "app");
    }

    pub fn set_visible_with_pinned(&mut self, key: &str, visible: bool, pinned: &str) {
        if key == pinned {
            return;
        }
        if visible {
            self.hidden_columns.remove(key);
        } else {
            self.hidden_columns.insert(key.to_string());
        }
    }

    /// Returns all known column keys deduplicated in persisted order, appending any missing defaults.
    pub fn normalized_order(&self) -> Vec<&'static str> {
        self.normalized_order_for(&DEFAULT_APPS_COLUMN_ORDER)
    }

    pub fn normalized_order_for(&self, defaults: &[&'static str]) -> Vec<&'static str> {
        let mut out = Vec::with_capacity(defaults.len());
        for key in &self.column_order {
            if let Some(&known) = defaults.iter().find(|&&k| k == key.as_str()) {
                if !out.contains(&known) {
                    out.push(known);
                }
            }
        }
        for &known in defaults {
            if !out.contains(&known) {
                out.push(known);
            }
        }
        out
    }

    /// Reorders `column_order` when moving visible column `from_visible_ix` to `to_visible_ix`,
    /// preserving the relative positions of hidden columns.
    pub fn move_visible_column(&mut self, from_visible_ix: usize, to_visible_ix: usize) {
        self.move_visible_column_for(&DEFAULT_APPS_COLUMN_ORDER, "app", from_visible_ix, to_visible_ix);
    }

    pub fn move_visible_column_for(
        &mut self,
        defaults: &[&'static str],
        pinned: &str,
        from_visible_ix: usize,
        to_visible_ix: usize,
    ) {
        if from_visible_ix == to_visible_ix {
            return;
        }
        let mut full: Vec<String> = self
            .normalized_order_for(defaults)
            .into_iter()
            .map(str::to_string)
            .collect();
        let visible: Vec<String> = full
            .iter()
            .filter(|k| self.is_visible_with_pinned(k, pinned))
            .cloned()
            .collect();
        let (Some(from_key), Some(target_key)) =
            (visible.get(from_visible_ix), visible.get(to_visible_ix))
        else {
            return;
        };
        if let Some(pos) = full.iter().position(|k| k == from_key) {
            let moved = full.remove(pos);
            if let Some(target_pos) = full.iter().position(|k| k == target_key) {
                let insert_pos = if from_visible_ix < to_visible_ix {
                    target_pos + 1
                } else {
                    target_pos
                };
                full.insert(insert_pos.min(full.len()), moved);
                self.column_order = full;
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
enum PersistedRateUnit {
    BytesPerSec,
    BitsPerSec,
}

impl From<RateUnit> for PersistedRateUnit {
    fn from(v: RateUnit) -> Self {
        match v {
            RateUnit::BytesPerSec => Self::BytesPerSec,
            RateUnit::BitsPerSec => Self::BitsPerSec,
        }
    }
}

impl From<PersistedRateUnit> for RateUnit {
    fn from(v: PersistedRateUnit) -> Self {
        match v {
            PersistedRateUnit::BytesPerSec => Self::BytesPerSec,
            PersistedRateUnit::BitsPerSec => Self::BitsPerSec,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
enum PersistedSizeBase {
    Iec1024,
    Si1000,
}

impl From<SizeBase> for PersistedSizeBase {
    fn from(v: SizeBase) -> Self {
        match v {
            SizeBase::Iec1024 => Self::Iec1024,
            SizeBase::Si1000 => Self::Si1000,
        }
    }
}

impl From<PersistedSizeBase> for SizeBase {
    fn from(v: PersistedSizeBase) -> Self {
        match v {
            PersistedSizeBase::Iec1024 => Self::Iec1024,
            PersistedSizeBase::Si1000 => Self::Si1000,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
enum PersistedWeekStart {
    Monday,
    Sunday,
    Saturday,
}

impl From<LogicWeekStart> for PersistedWeekStart {
    fn from(v: LogicWeekStart) -> Self {
        match v {
            LogicWeekStart::Monday => Self::Monday,
            LogicWeekStart::Sunday => Self::Sunday,
            LogicWeekStart::Saturday => Self::Saturday,
        }
    }
}

impl From<PersistedWeekStart> for LogicWeekStart {
    fn from(v: PersistedWeekStart) -> Self {
        match v {
            PersistedWeekStart::Monday => Self::Monday,
            PersistedWeekStart::Sunday => Self::Sunday,
            PersistedWeekStart::Saturday => Self::Saturday,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
enum PersistedYAxisMode {
    AutoLinear,
    Log,
    Fixed(f64),
}

impl From<YAxisMode> for PersistedYAxisMode {
    fn from(v: YAxisMode) -> Self {
        match v {
            YAxisMode::AutoLinear => Self::AutoLinear,
            YAxisMode::Log => Self::Log,
            YAxisMode::Fixed(lim) => Self::Fixed(lim),
        }
    }
}

impl From<PersistedYAxisMode> for YAxisMode {
    fn from(v: PersistedYAxisMode) -> Self {
        match v {
            PersistedYAxisMode::AutoLinear => Self::AutoLinear,
            PersistedYAxisMode::Log => Self::Log,
            PersistedYAxisMode::Fixed(lim) => Self::Fixed(lim),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct PersistedPrefsDoc {
    theme: ThemeMode,
    follow_system_theme: bool,
    accent: AccentChoice,
    /// Unified bounded UI scale (`85..=115`). `None` in older `prefs.json` triggers a one-time
    /// lossless migration from legacy `(font_scale, density)` while preserving all other fields.
    ui_scale_pct: Option<u8>,
    density: Density,
    font_scale: FontScale,
    open_detail_on_single_click: bool,
    show_proportion_bars: bool,
    proportion_basis: ProportionBasis,
    overview_layout: OverviewLayout,
    overview_widgets: Option<OverviewLayoutPrefs>,
    sidebar_width: f32,
    detail_width: f32,
    default_wave_window_secs: u32,
    sample_interval_ms: u32,
    curve_style: CurveStyle,
    area_fill: bool,
    y_axis_mode: PersistedYAxisMode,
    show_peak_mean_guides: bool,
    show_wave_legend: bool,
    overlay_proxy: bool,
    smooth_scroll: bool,
    rate_unit: PersistedRateUnit,
    size_base: PersistedSizeBase,
    default_scope: Scope,
    week_start: PersistedWeekStart,
    daily_limit_gb: Option<u64>,
    monthly_limit_gb: Option<u64>,
    month_reset_day: u8,
    limit_warn_pct: u8,
    start_with_windows: bool,
    start_hidden: bool,
    minimize_to_tray: bool,
    close_to_tray: bool,
    notify_new_app: bool,
    merge_multi_proc: bool,
    win_notifications: bool,
    tray_low_memory_mode: bool,
    lan_auto_scan: bool,
    lan_notify_watched_only: bool,
    apps_table_layout: TableLayoutPrefs,
    conn_active_layout: TableLayoutPrefs,
    conn_hosts_layout: TableLayoutPrefs,
    conn_ports_layout: TableLayoutPrefs,
    devices_table_layout: TableLayoutPrefs,
}

impl Default for PersistedPrefsDoc {
    fn default() -> Self {
        let mut doc = Self::from(&Preferences::default());
        // Leave `ui_scale_pct` & `overview_widgets` as `None` when absent in JSON so legacy fields migrate cleanly.
        doc.ui_scale_pct = None;
        // Defaults used only when an older document omitted the scale fields.
        doc.font_scale = FontScale::Standard;
        doc.density = Density::Standard;
        doc.overview_widgets = None;
        doc
    }
}

impl From<&Preferences> for PersistedPrefsDoc {
    fn from(p: &Preferences) -> Self {
        Self {
            theme: p.theme,
            follow_system_theme: p.follow_system_theme,
            accent: p.accent,
            ui_scale_pct: Some(p.ui_scale.pct()),
            density: p.derived_legacy_density(),
            font_scale: p.ui_scale.to_legacy_font_scale(),
            open_detail_on_single_click: p.open_detail_on_single_click,
            show_proportion_bars: p.show_proportion_bars,
            proportion_basis: p.proportion_basis,
            overview_layout: p.overview_layout,
            overview_widgets: Some(p.overview_widgets.clone().normalized()),
            sidebar_width: p.sidebar_width,
            detail_width: p.detail_width,
            default_wave_window_secs: p.default_wave_window_secs,
            sample_interval_ms: p.sample_interval_ms,
            curve_style: p.curve_style,
            area_fill: p.area_fill,
            y_axis_mode: p.y_axis_mode.into(),
            show_peak_mean_guides: p.show_peak_mean_guides,
            show_wave_legend: p.show_wave_legend,
            overlay_proxy: p.overlay_proxy,
            smooth_scroll: p.smooth_scroll,
            rate_unit: p.rate_unit.into(),
            size_base: p.size_base.into(),
            default_scope: p.default_scope,
            week_start: p.week_start.into(),
            daily_limit_gb: p.daily_limit_gb,
            monthly_limit_gb: p.monthly_limit_gb,
            month_reset_day: p.month_reset_day,
            limit_warn_pct: p.limit_warn_pct,
            start_with_windows: p.start_with_windows,
            start_hidden: p.start_hidden,
            minimize_to_tray: p.minimize_to_tray,
            close_to_tray: p.close_to_tray,
            notify_new_app: p.notify_new_app,
            merge_multi_proc: p.merge_multi_proc,
            win_notifications: p.win_notifications,
            tray_low_memory_mode: p.tray_low_memory_mode,
            lan_auto_scan: p.lan_auto_scan,
            lan_notify_watched_only: p.lan_notify_watched_only,
            apps_table_layout: p.apps_table_layout.clone(),
            conn_active_layout: p.conn_active_layout.clone(),
            conn_hosts_layout: p.conn_hosts_layout.clone(),
            conn_ports_layout: p.conn_ports_layout.clone(),
            devices_table_layout: p.devices_table_layout.clone(),
        }
    }
}

/// Standard user preferences file path: `%LocalAppData%\NetFacet\prefs.json`.
pub fn default_prefs_path() -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        PathBuf::from(local).join("NetFacet").join("prefs.json")
    } else {
        std::env::temp_dir().join("NetFacet").join("prefs.json")
    }
}

/// Outcome of loading preferences from disk.
#[derive(Debug, Clone)]
pub struct PrefsLoadOutcome {
    pub prefs: Preferences,
    /// Non-empty when the existing file could not be read or parsed; surfaced to the user cleanly.
    pub warning: Option<String>,
    /// True when a corrupt prefs file was left intact on disk and must be backed up before overwriting.
    pub corrupt_source_preserved: bool,
}

/// Layer 1: Persisted frontend user preferences (never silently mutated by temporary zoom/pan).
#[derive(Debug, Clone)]
pub struct Preferences {
    pub theme: ThemeMode,
    pub follow_system_theme: bool,
    pub accent: AccentChoice,
    /// Unified bounded UI scale (`85%`–`115%`, default `100%`) governing both typography and layout density.
    pub ui_scale: UiScale,
    /// Legacy density projection kept synchronized with `ui_scale` for backwards compatibility.
    pub density: Density,
    /// Legacy font scale projection kept synchronized with `ui_scale` for backwards compatibility.
    pub font_scale: FontScale,
    pub open_detail_on_single_click: bool,
    pub show_proportion_bars: bool,
    pub proportion_basis: ProportionBasis,
    pub overview_layout: OverviewLayout,
    pub overview_widgets: OverviewLayoutPrefs,
    pub sidebar_width: f32,
    pub detail_width: f32,
    pub default_wave_window_secs: u32,
    pub sample_interval_ms: u32,
    pub curve_style: CurveStyle,
    pub area_fill: bool,
    pub y_axis_mode: YAxisMode,
    pub show_peak_mean_guides: bool,
    pub show_wave_legend: bool,
    pub overlay_proxy: bool,
    pub smooth_scroll: bool,
    pub rate_unit: RateUnit,
    pub size_base: SizeBase,
    pub default_scope: Scope,
    pub week_start: LogicWeekStart,
    pub daily_limit_gb: Option<u64>,
    pub monthly_limit_gb: Option<u64>,
    pub month_reset_day: u8,
    pub limit_warn_pct: u8,
    pub start_with_windows: bool,
    pub start_hidden: bool,
    pub minimize_to_tray: bool,
    pub close_to_tray: bool,
    pub notify_new_app: bool,
    pub merge_multi_proc: bool,
    pub win_notifications: bool,
    pub tray_low_memory_mode: bool,
    pub lan_auto_scan: bool,
    pub lan_notify_watched_only: bool,
    pub apps_table_layout: TableLayoutPrefs,
    pub conn_active_layout: TableLayoutPrefs,
    pub conn_hosts_layout: TableLayoutPrefs,
    pub conn_ports_layout: TableLayoutPrefs,
    pub devices_table_layout: TableLayoutPrefs,
}

impl Preferences {
    pub fn effective_theme(&self, system_mode: ThemeMode) -> ThemeMode {
        if self.follow_system_theme {
            system_mode
        } else {
            self.theme
        }
    }

    pub fn set_ui_scale(&mut self, scale: UiScale) {
        self.ui_scale = UiScale::new(scale.pct());
        self.font_scale = self.ui_scale.to_legacy_font_scale();
        self.density = self.derived_legacy_density();
    }

    pub fn derived_legacy_density(&self) -> Density {
        if self.ui_scale.factor() <= 0.92 {
            Density::Compact
        } else if self.ui_scale.factor() >= 1.08 {
            Density::Relaxed
        } else {
            Density::Standard
        }
    }

    pub fn metrics(&self) -> UiMetrics {
        UiMetrics::from_scale(self.ui_scale)
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(&PersistedPrefsDoc::from(self))
    }

    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        let doc: PersistedPrefsDoc = serde_json::from_str(json)?;
        let ui_scale = match doc.ui_scale_pct {
            Some(pct) => UiScale::new(pct),
            None => {
                let density_offset = match doc.density {
                    Density::Compact => -5,
                    Density::Standard => 0,
                    Density::Relaxed => 5,
                };
                UiScale::from_legacy_font_and_density_offset(doc.font_scale, density_offset)
            }
        };
        let (overview_layout, overview_widgets) = match doc.overview_widgets {
            Some(raw_widgets) => {
                let widgets = raw_widgets.normalized();
                let live_span = widgets
                    .widgets
                    .iter()
                    .find(|w| w.id == OverviewWidgetId::LiveChart)
                    .map(|w| w.col_span)
                    .unwrap_or(8);
                let trend_span = widgets
                    .widgets
                    .iter()
                    .find(|w| w.id == OverviewWidgetId::PeriodTrend)
                    .map(|w| w.col_span)
                    .unwrap_or(4);
                let derived = if live_span >= 12 && trend_span >= 12 {
                    OverviewLayout::Stacked
                } else {
                    OverviewLayout::SideBySide
                };
                (derived, widgets)
            }
            None => (
                doc.overview_layout,
                OverviewLayoutPrefs::from_legacy_layout(doc.overview_layout),
            ),
        };
        let mut prefs = Self {
            theme: doc.theme,
            follow_system_theme: doc.follow_system_theme,
            accent: doc.accent,
            ui_scale,
            density: doc.density,
            font_scale: doc.font_scale,
            open_detail_on_single_click: doc.open_detail_on_single_click,
            show_proportion_bars: doc.show_proportion_bars,
            proportion_basis: doc.proportion_basis,
            overview_layout,
            overview_widgets,
            sidebar_width: doc.sidebar_width.clamp(140.0, 280.0),
            detail_width: doc.detail_width.clamp(240.0, 480.0),
            default_wave_window_secs: doc.default_wave_window_secs,
            sample_interval_ms: doc.sample_interval_ms.clamp(250, 2000),
            curve_style: doc.curve_style,
            area_fill: doc.area_fill,
            y_axis_mode: doc.y_axis_mode.into(),
            show_peak_mean_guides: doc.show_peak_mean_guides,
            show_wave_legend: doc.show_wave_legend,
            overlay_proxy: doc.overlay_proxy,
            smooth_scroll: doc.smooth_scroll,
            rate_unit: doc.rate_unit.into(),
            size_base: doc.size_base.into(),
            default_scope: doc.default_scope,
            week_start: doc.week_start.into(),
            daily_limit_gb: doc.daily_limit_gb,
            monthly_limit_gb: doc.monthly_limit_gb,
            month_reset_day: doc.month_reset_day,
            limit_warn_pct: doc.limit_warn_pct,
            start_with_windows: doc.start_with_windows,
            start_hidden: doc.start_hidden,
            minimize_to_tray: doc.minimize_to_tray,
            close_to_tray: doc.close_to_tray,
            notify_new_app: doc.notify_new_app,
            merge_multi_proc: doc.merge_multi_proc,
            win_notifications: doc.win_notifications,
            tray_low_memory_mode: doc.tray_low_memory_mode,
            lan_auto_scan: doc.lan_auto_scan,
            lan_notify_watched_only: doc.lan_notify_watched_only,
            apps_table_layout: doc.apps_table_layout,
            conn_active_layout: normalize_conn_active_layout(doc.conn_active_layout),
            conn_hosts_layout: doc.conn_hosts_layout,
            conn_ports_layout: doc.conn_ports_layout,
            devices_table_layout: doc.devices_table_layout,
        };
        prefs.set_ui_scale(ui_scale);
        Ok(prefs)
    }

    /// Loads preferences from `path`. Missing files fall back silently to defaults;
    /// corrupt or unreadable files are NEVER overwritten on load and produce an explicit warning.
    pub fn load_from_path(path: &Path) -> PrefsLoadOutcome {
        if !path.exists() {
            return PrefsLoadOutcome {
                prefs: Self::default(),
                warning: None,
                corrupt_source_preserved: false,
            };
        }
        match std::fs::read_to_string(path) {
            Ok(raw) => match Self::from_json(&raw) {
                Ok(prefs) => PrefsLoadOutcome {
                    prefs,
                    warning: None,
                    corrupt_source_preserved: false,
                },
                Err(err) => PrefsLoadOutcome {
                    prefs: Self::default(),
                    warning: Some(format!(
                        "偏好配置文件已损坏（{err}），已保留原文件 {} 并回退默认设置",
                        path.display()
                    )),
                    corrupt_source_preserved: true,
                },
            },
            Err(err) => PrefsLoadOutcome {
                prefs: Self::default(),
                warning: Some(format!(
                    "无法读取偏好配置文件 {}（{err}），已回退默认设置",
                    path.display()
                )),
                corrupt_source_preserved: true,
            },
        }
    }

    /// Atomically persists preferences to `path`. If `backup_existing_corrupt` is true and `path` exists,
    /// preserves the corrupt file as `<name>.corrupt` first; if backup or atomic rename fails, returns an
    /// error immediately without overwriting the original file and cleans up the temporary file.
    pub fn save_to_path(&self, path: &Path, backup_existing_corrupt: bool) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建配置目录失败：{e}"))?;
        }
        if backup_existing_corrupt && path.exists() {
            let backup_name = format!(
                "{}.corrupt",
                path.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("prefs.json")
            );
            let backup_path = path.with_file_name(backup_name);
            std::fs::copy(path, &backup_path).map_err(|e| {
                format!(
                    "备份损坏的偏好配置至 {} 失败，已保留原文件未覆盖：{e}",
                    backup_path.display()
                )
            })?;
        }
        let json = self
            .to_json()
            .map_err(|e| format!("序列化偏好配置失败：{e}"))?;
        let tmp_name = format!(
            ".{}.tmp",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("prefs.json")
        );
        let tmp_path = path.with_file_name(tmp_name);
        std::fs::write(&tmp_path, json.as_bytes()).map_err(|e| {
            let _ = std::fs::remove_file(&tmp_path);
            format!("写入临时配置文件失败：{e}")
        })?;
        if let Err(rename_err) = std::fs::rename(&tmp_path, path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!(
                "原子替换偏好配置文件失败，已保留原文件未覆盖：{rename_err}"
            ));
        }
        Ok(())
    }
}

fn default_conn_active_layout() -> TableLayoutPrefs {
    let mut layout = TableLayoutPrefs::for_defaults(&[
        ("app", 210.0),
        ("pid", 72.0),
        ("proto", 82.0),
        ("local_addr", 136.0),
        ("local_port", 82.0),
        ("remote_addr", 142.0),
        ("remote_port", 82.0),
        ("state", 102.0),
        ("host", 176.0),
        ("tx", 92.0),
        ("rx", 92.0),
        ("total", 98.0),
    ]);
    // Optional telemetry columns stay hidden by default to preserve compact density,
    // while remaining toggleable via the column configuration popover.
    for key in ["host", "rx", "tx", "total"] {
        layout.hidden_columns.insert(key.to_string());
    }
    layout
}

fn normalize_conn_active_layout(layout: TableLayoutPrefs) -> TableLayoutPrefs {
    let has_v2_cols = layout.column_order.iter().any(|k| k == "local_port")
        && layout.column_order.iter().any(|k| k == "pid");
    if !has_v2_cols {
        return default_conn_active_layout();
    }
    layout
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            theme: ThemeMode::Dark,
            follow_system_theme: true,
            accent: AccentChoice::Blue,
            ui_scale: UiScale::default_scale(),
            density: Density::Relaxed,
            font_scale: FontScale::Large,
            open_detail_on_single_click: false,
            show_proportion_bars: true,
            proportion_basis: ProportionBasis::Total,
            overview_layout: OverviewLayout::Auto,
            overview_widgets: OverviewLayoutPrefs::default(),
            sidebar_width: 178.0,
            detail_width: 296.0,
            default_wave_window_secs: 120,
            sample_interval_ms: 1000,
            curve_style: CurveStyle::Linear,
            area_fill: true,
            y_axis_mode: YAxisMode::AutoLinear,
            show_peak_mean_guides: false,
            show_wave_legend: true,
            overlay_proxy: false,
            smooth_scroll: true,
            rate_unit: RateUnit::BytesPerSec,
            size_base: SizeBase::Iec1024,
            default_scope: Scope::App,
            week_start: LogicWeekStart::Monday,
            daily_limit_gb: None,
            monthly_limit_gb: Some(200),
            month_reset_day: 1,
            limit_warn_pct: 80,
            // Strict rule: never auto-register startup on first launch; user must opt in explicitly.
            start_with_windows: false,
            start_hidden: false,
            minimize_to_tray: true,
            close_to_tray: true,
            notify_new_app: false,
            merge_multi_proc: true,
            win_notifications: true,
            tray_low_memory_mode: false,
            lan_auto_scan: false,
            lan_notify_watched_only: true,
            apps_table_layout: TableLayoutPrefs::default(),
            conn_active_layout: default_conn_active_layout(),
            conn_hosts_layout: TableLayoutPrefs::for_defaults(&[
                ("host", 220.0),
                ("evidence", 104.0),
                ("app", 140.0),
                ("ips", 140.0),
                ("tx", 96.0),
                ("rx", 96.0),
                ("total", 102.0),
            ]),
            conn_ports_layout: TableLayoutPrefs::for_defaults(&[
                ("kind", 96.0),
                ("local", 150.0),
                ("port", 76.0),
                ("pid", 84.0),
                ("app", 170.0),
                ("proxy", 110.0),
            ]),
            devices_table_layout: TableLayoutPrefs::for_defaults(&[
                ("label", 180.0),
                ("ip", 130.0),
                ("mac", 148.0),
                ("vendor", 130.0),
                ("presence", 92.0),
                ("last_seen", 146.0),
            ]),
        }
    }
}

fn default_nets_by_scope() -> HashMap<Scope, NetworkSelection> {
    let mut nets = HashMap::new();
    for scope in [
        Scope::App,
        Scope::Physical,
        Scope::Proxy,
        Scope::Lan,
        Scope::Virtual,
        Scope::Unattributed,
    ] {
        nets.insert(scope, NetworkSelection::AllEligible {});
    }
    nets
}

/// Layer 2: QueryState per analytical domain (independent across tabs; explicitly inherited on drill jumps).
#[derive(Debug, Clone)]
pub struct QueryState {
    pub overview_period: DateSelection,
    pub overview_scope: Scope,
    pub breakdown_scope: Option<Scope>,
    pub overview_nets_by_scope: HashMap<Scope, NetworkSelection>,

    pub apps_period: DateSelection,
    pub apps_segment: AppSegment,
    pub apps_grouping: AppGrouping,
    pub apps_search: String,
    pub apps_sort_field: SortField,
    pub apps_sort_desc: bool,
    pub apps_rule_filters: HashSet<&'static str>,
    pub apps_kind_filters: Vec<AppKind>,
    pub apps_running_only: bool,
    pub apps_has_conns_only: bool,

    pub history_from_day: i32,
    pub history_to_day: i32,
    /// True once the user explicitly edits or drills the History date range; prevents initial
    /// `Hello.history_time_zone` arrival from overwriting a user-chosen range.
    pub history_range_user_edited: bool,
    pub history_exact_hours: Option<(u8, u8)>,
    /// Exact UTC interval for a drilled-down protocol hour bucket (disambiguates DST repeated hours).
    pub history_exact_interval: Option<TimeRange>,
    pub history_daily_hours: Option<(u8, u8)>,
    pub history_direction: Direction,
    pub history_scope: Scope,
    pub history_source: DataSource,
    pub history_nets_by_scope: HashMap<Scope, NetworkSelection>,
    pub history_granularity: Granularity,
    pub history_view: LogicHistoryView,
    pub history_trend_line: bool,
    pub history_breakdown_limit: Option<usize>,
    pub history_breakdown_sort: Direction,
    pub history_table_group_by: GroupBy,
    pub history_table_sort_field: SortField,
    pub history_table_sort_desc: bool,
    pub history_drill_app_id: Option<Id>,

    pub connections_subtab: ConnectionsSubTab,
    pub connections_search: String,
    pub connections_app_filter: Option<Id>,
    pub connections_transport: Option<Transport>,
    pub connections_state: Option<ConnectionState>,
    pub connections_state_filter: RealtimeStateFilter,
    pub connections_sort_field: RealtimeConnSortField,
    pub connections_sort_desc: bool,
    pub connections_paused: bool,
    pub hosts_period: DateSelection,
    pub hosts_grouping: HostGrouping,
    pub hosts_sort_field: SortField,
    pub hosts_sort_desc: bool,
    pub ports_kind: Option<PortKind>,
    pub ports_sort_field: SortField,
    pub ports_sort_desc: bool,

    pub devices_search: String,
    pub devices_presence: Option<DevicePresence>,
    pub devices_network_id: Option<Id>,
    pub devices_scan_adapter_id: Option<Id>,
    pub devices_scan_cidr: String,
    pub devices_sort_field: SortField,
    pub devices_sort_desc: bool,
    pub devices_card_mode: bool,

    pub notifications_unread_only: bool,
    pub notifications_kind: Option<NotificationKind>,
}

impl QueryState {
    pub fn overview_breakdown_scope(&self) -> Scope {
        match self.overview_scope {
            Scope::App | Scope::Proxy => self.breakdown_scope.unwrap_or(self.overview_scope),
            scope => scope,
        }
    }
    pub fn history_network_selection(&self) -> &NetworkSelection {
        static ALL: NetworkSelection = NetworkSelection::AllEligible {};
        self.history_nets_by_scope
            .get(&self.history_scope)
            .unwrap_or(&ALL)
    }

    pub fn overview_network_selection(&self) -> &NetworkSelection {
        static ALL: NetworkSelection = NetworkSelection::AllEligible {};
        self.overview_nets_by_scope
            .get(&self.overview_scope)
            .unwrap_or(&ALL)
    }

    /// Normalized Apps search query shared identically between wire `AppsQuery.search`,
    /// `AppsQueryBindKey`, and client-side `filter_apps_for_view`.
    pub fn normalized_apps_search(&self) -> String {
        self.apps_search.trim().to_lowercase()
    }

    /// Builds wire `AppStateFilter`.
    ///
    /// Wire `AppStateFilter` evaluates set boolean flags as a conjunction (AND), whereas the Apps
    /// page rule-tag multi-select (`excluded`, `hidden`, `stopped`, `proxy`) is a union (OR).
    /// Therefore we forward a rule-tag boolean on the wire ONLY when a single expressible rule tag
    /// is selected; when multiple tags are active we leave rule-tag booleans unset so the server
    /// returns the compatible superset (still honoring `running`, `has_connections`, and `kinds`)
    /// and the client computes the exact union.
    pub fn build_app_state_filter(&self) -> AppStateFilter {
        let single_tag = (self.apps_rule_filters.len() == 1)
            .then(|| self.apps_rule_filters.iter().next().copied())
            .flatten();
        AppStateFilter {
            hidden: (single_tag == Some("hidden")).then_some(true),
            excluded: (single_tag == Some("excluded")).then_some(true),
            capture_disabled: (single_tag == Some("stopped")).then_some(true),
            running: self.apps_running_only.then_some(true),
            has_connections: self.apps_has_conns_only.then_some(true),
            kinds: self.apps_kind_filters.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionsSubTab {
    /// Unified real-time endpoint table merging active connections (`connections.live`)
    /// and local listening/bound ports (`ports.local`).
    Active,
    /// Separate historical host communication archive (`hosts.history`) with explicit date range.
    Hosts,
}

impl Default for QueryState {
    fn default() -> Self {
        Self {
            overview_period: DateSelection::Preset(PeriodPreset::Today),
            overview_scope: Scope::App,
            breakdown_scope: None,
            overview_nets_by_scope: default_nets_by_scope(),
            apps_period: DateSelection::Preset(PeriodPreset::Today),
            apps_segment: AppSegment::All,
            apps_grouping: AppGrouping::App,
            apps_search: String::new(),
            apps_sort_field: SortField::TotalBytes,
            apps_sort_desc: true,
            apps_rule_filters: HashSet::new(),
            apps_kind_filters: Vec::new(),
            apps_running_only: false,
            apps_has_conns_only: false,
            history_from_day: 20261204,
            history_to_day: 20261210,
            history_range_user_edited: false,
            history_exact_hours: None,
            history_exact_interval: None,
            history_daily_hours: None,
            history_direction: Direction::Total,
            history_scope: Scope::App,
            history_source: DataSource::Captured,
            history_nets_by_scope: default_nets_by_scope(),
            history_granularity: Granularity::Auto,
            history_view: LogicHistoryView::Trend,
            history_trend_line: false,
            history_breakdown_limit: Some(10),
            history_breakdown_sort: Direction::Total,
            history_table_group_by: GroupBy::App,
            history_table_sort_field: SortField::TotalBytes,
            history_table_sort_desc: true,
            history_drill_app_id: None,
            connections_subtab: ConnectionsSubTab::Active,
            connections_search: String::new(),
            connections_app_filter: None,
            connections_transport: None,
            connections_state: None,
            connections_state_filter: RealtimeStateFilter::All,
            connections_sort_field: RealtimeConnSortField::State,
            connections_sort_desc: false,
            connections_paused: false,
            hosts_period: DateSelection::Preset(PeriodPreset::Today),
            hosts_grouping: HostGrouping::Host,
            hosts_sort_field: SortField::TotalBytes,
            hosts_sort_desc: true,
            ports_kind: None,
            ports_sort_field: SortField::LocalPort,
            ports_sort_desc: false,
            devices_search: String::new(),
            devices_presence: None,
            devices_network_id: None,
            devices_scan_adapter_id: None,
            devices_scan_cidr: String::new(),
            devices_sort_field: SortField::State,
            devices_sort_desc: false,
            devices_card_mode: false,
            notifications_unread_only: false,
            notifications_kind: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobOwner {
    /// Owned by the main UI's `NetFacetService` named-pipe connection.
    MainPipe,
    /// Owned by a one-shot elevated helper keeping its own `NetFacetService` connection alive until terminal state.
    ElevatedHelper,
}

#[derive(Debug, Clone)]
pub struct ActiveJobEntry {
    pub job_id: u64,
    pub purpose: JobPurpose,
    pub owner: JobOwner,
    pub cancelling: bool,
    pub status: JobStatus,
    pub dest_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverviewResizeEdge {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl OverviewResizeEdge {
    pub fn has_left(self) -> bool {
        matches!(self, Self::Left | Self::TopLeft | Self::BottomLeft)
    }

    pub fn has_right(self) -> bool {
        matches!(self, Self::Right | Self::TopRight | Self::BottomRight)
    }

    pub fn has_top(self) -> bool {
        matches!(self, Self::Top | Self::TopLeft | Self::TopRight)
    }

    pub fn has_bottom(self) -> bool {
        matches!(self, Self::Bottom | Self::BottomLeft | Self::BottomRight)
    }

    pub fn horizontal(self) -> bool {
        self.has_left() || self.has_right()
    }

    pub fn vertical(self) -> bool {
        self.has_top() || self.has_bottom()
    }
}

#[derive(Debug, Clone)]
pub enum OverviewEditDrag {
    Reorder {
        widget_id: OverviewWidgetId,
        original_layout: OverviewLayoutPrefs,
        preview_layout: OverviewLayoutPrefs,
        start_x: f32,
        start_y: f32,
        cursor_x: f32,
        cursor_y: f32,
        has_moved: bool,
        last_swapped: Option<(OverviewWidgetId, f32, f32)>,
    },
    Resize {
        widget_id: OverviewWidgetId,
        edge: OverviewResizeEdge,
        original_layout: OverviewLayoutPrefs,
        preview_layout: OverviewLayoutPrefs,
        start_x: f32,
        start_y: f32,
        grid_width_px: f32,
        include_pie: bool,
        live_width_delta: f32,
        width_peer: Option<OverviewWidgetId>,
        snap_x: bool,
        snap_y: bool,
    },
}

impl OverviewEditDrag {
    pub fn resize_to(&mut self, cursor_x: f32, cursor_y: f32) {
        let Self::Resize {
            widget_id,
            edge,
            original_layout,
            preview_layout,
            start_x,
            start_y,
            grid_width_px,
            include_pie,
            live_width_delta,
            width_peer,
            snap_x,
            snap_y,
        } = self else { return };
        preview_layout.clone_from(original_layout);
        let rows = original_layout.pack_rows(*include_pie);
        let Some(row_ix) = rows.iter().position(|row| row.iter().any(|item| item.id == *widget_id)) else {
            return;
        };
        let row = &rows[row_ix];
        let index = row.iter().position(|item| item.id == *widget_id).unwrap();
        let start = row[index];
        let mut next = start;
        let fixed_width = OverviewWidgetLayout::fixed_width(start.id, *include_pie);
        if edge.horizontal() && !fixed_width {
            let left = edge.has_left();
            let neighbor = if left && start.inset_cols == 0 && index > 0 {
                Some(row[index - 1])
            } else {
                None
            };
            let max_span = if left {
                start.col_span + neighbor.map_or(start.inset_cols, |peer| {
                    peer.col_span - OverviewWidgetLayout::min_col_span(peer.id)
                })
            } else {
                12 - start.inset_cols - row[..index].iter().map(|item| item.col_span + item.inset_cols).sum::<u8>()
            };
            let col_px = *grid_width_px / 12.;
            let delta = (cursor_x - *start_x) / col_px;
            let span = (start.col_span as f32 + if left { -delta } else { delta }).clamp(
                OverviewWidgetLayout::min_col_span(start.id) as f32,
                max_span as f32,
            );
            next.col_span = span.round() as u8;
            let remainder = (span - span.round()) * col_px;
            *snap_x = remainder.abs() <= 7.;
            *live_width_delta = if *snap_x { 0. } else { remainder / *grid_width_px };
            *width_peer = neighbor.map(|peer| peer.id);
            if let Some(peer) = neighbor {
                let partner = preview_layout.widgets.iter_mut().find(|item| item.id == peer.id).unwrap();
                partner.col_span = peer.col_span + start.col_span - next.col_span;
            } else if left {
                next.inset_cols = start.inset_cols + start.col_span - next.col_span;
            }
        }
        let target = preview_layout.widgets.iter_mut().find(|item| item.id == start.id).unwrap();
        if !fixed_width {
            *target = next;
        }
        if !edge.vertical() {
            return;
        }
        let (min_height, max_height) = start.id.height_bounds();
        let delta = cursor_y - *start_y;
        if edge.has_top() {
            // Corner drags can wrap a neighbor onto another row before resizing vertically.
            let rows = preview_layout.pack_rows(*include_pie);
            let row_ix = rows.iter().position(|r| r.iter().any(|item| item.id == start.id)).unwrap();
            let row = &rows[row_ix];
            let mut lower = start.height_px - max_height;
            let mut upper = start.height_px - min_height;
            let previous = row_ix.checked_sub(1).map(|ix| rows[ix].as_slice()).unwrap_or_default();
            let extent = |item: &OverviewWidgetLayout| item.inset_top_px + item.edit_height();
            let row_height = previous.iter().map(extent).fold(0., f32::max);
            let use_inset = previous.is_empty() || start.inset_top_px > 0.;
            // Moving a shared row boundary must not stagger previously aligned bottoms.
            let aligned = || row.iter().filter(|peer| {
                peer.id != start.id && (extent(peer) - extent(&start)).abs() < 0.5
            });
            if use_inset {
                lower = lower.max(-start.inset_top_px);
                upper = upper.min(max_height - min_height - start.inset_top_px);
            } else {
                for peer in aligned() {
                    let (min, max) = peer.id.height_bounds();
                    lower = lower.max(peer.height_px - max);
                    upper = upper.min(peer.height_px - min);
                }
                for peer in previous {
                    let (min, max) = peer.id.height_bounds();
                    let slack = row_height - extent(peer);
                    lower = lower.max(min - peer.height_px - slack);
                    if slack == 0. {
                        upper = upper.min(max - peer.height_px);
                    }
                }
            }
            let mut shift = delta.clamp(lower, upper);
            let align = row.iter().filter(|peer| peer.id != start.id && use_inset)
                .map(|peer| peer.inset_top_px - start.inset_top_px)
                .filter(|offset| (lower..=upper).contains(offset) && (shift - offset).abs() <= 7.)
                .min_by(|first, second| (shift - first).abs().total_cmp(&(shift - second).abs()));
            *snap_y = align.is_some();
            shift = align.unwrap_or(shift);
            let target = preview_layout.widgets.iter_mut().find(|item| item.id == start.id).unwrap();
            target.height_px = start.height_px - shift;
            if use_inset {
                target.inset_top_px = start.inset_top_px + shift;
            } else {
                for peer in aligned() {
                    preview_layout.set_height_px(peer.id, peer.height_px - shift);
                }
                for peer in previous {
                    let slack = row_height - extent(peer);
                    if slack == 0. || slack + shift < 0. {
                        preview_layout.set_height_px(peer.id, peer.height_px + shift + slack);
                    }
                }
            }
        } else {
            let height = (start.height_px + delta).clamp(min_height, max_height);
            let align = preview_layout.pack_rows(*include_pie).into_iter()
                .find(|items| items.iter().any(|item| item.id == start.id))
                .into_iter().flatten()
                .filter(|peer| peer.id != start.id && peer.id != OverviewWidgetId::KpiStrip)
                .map(|peer| peer.inset_top_px + peer.height_px - start.inset_top_px)
                .filter(|value| (min_height..=max_height).contains(value) && (height - value).abs() <= 7.)
                .min_by(|first, second| (height - first).abs().total_cmp(&(height - second).abs()));
            *snap_y = align.is_some();
            preview_layout.set_height_px(start.id, align.unwrap_or(height));
        }
    }

    pub fn widget_id(&self) -> OverviewWidgetId {
        match self {
            Self::Reorder { widget_id, .. } | Self::Resize { widget_id, .. } => *widget_id,
        }
    }

    pub fn preview_layout(&self) -> &OverviewLayoutPrefs {
        match self {
            Self::Reorder { preview_layout, .. } | Self::Resize { preview_layout, .. } => {
                preview_layout
            }
        }
    }
}

/// On-demand route trace state for the selected real-time connection (`connections.route` +
/// extensible local proxy controller report slot). Never polled automatically in the background.
#[derive(Debug, Clone, Default)]
pub struct ConnectionRouteTraceState {
    pub open: bool,
    pub connection_id: Option<u64>,
    pub service_epoch: String,
    pub selected_row: Option<RealtimeConnectionRow>,
    pub request_seq: u64,
    pub loading: bool,
    pub route: Option<ConnectionRoute>,
    pub error: Option<String>,
    /// Optional local proxy controller report (`proxy_trace.rs`), purely in-memory & on-demand.
    pub core_loading: bool,
    pub core_result: Option<crate::proxy_trace::TraceResult>,
    pub core_configured_addr: Option<String>,
    pub core_config_open: bool,
    pub core_detecting: bool,
    pub core_config_op_gen: u64,
    pub core_config_error: Option<String>,
}

/// Temporary return context captured on cross-page quick jumps (e.g., Quota -> Settings,
/// Trend -> History, Apps/Detail -> Connections, Notifications -> Target) so a floating pill can
/// restore the exact prior page, filters, selection, detail drawer, and scroll position without
/// permanently occupying chrome space.
#[derive(Debug, Clone)]
pub struct QuickReturnContext {
    pub source_tab: NavTab,
    pub source_label: String,
    pub query_snapshot: QueryState,
    pub detail_snapshot: DetailState,
    pub live_chart_snapshot: LiveChartViewState,
    pub overview_pie_selected: Option<OverviewSliceKey>,
    pub overview_trend_selected: Option<usize>,
    pub history_drill_stack: HistoryDrillStack,
    pub settings_section: &'static str,
    pub scroll_y: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusChartKind {
    LiveWaveform,
    OverviewTrend,
}

#[derive(Debug, Clone, Default)]
pub struct OverviewTrendViewState {
    pub hovered_idx: Option<usize>,
    pub selected_idx: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyCatalogTab {
    Builtin,
    CustomRules,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyCatalogFilter {
    All,
    Overridden,
    DetectedRunning,
}

/// Layer 3: Ephemeral interactive UI state (never persisted as Preferences).
#[derive(Debug, Clone)]
pub struct ViewState {
    pub active_tab: NavTab,
    pub system_theme: ThemeMode,
    pub sidebar_collapsed: bool,
    pub sidebar_width: f32,
    pub detail: DetailState,
    pub detail_width: f32,
    pub live_chart: LiveChartViewState,
    pub apps_selection: TableSelection,
    pub apps_table_hovered: bool,
    pub apps_context_menu_open: bool,
    pub apps_frozen_order: Vec<LogicRowKey>,
    pub apps_context_target: Option<LogicRowKey>,
    pub apps_columns_user_resized: bool,
    pub proxy_group_collapsed: bool,
    pub overview_edit_mode: bool,
    pub overview_edit_drag: Option<OverviewEditDrag>,
    pub overview_pie_hovered: Option<OverviewSliceKey>,
    pub overview_pie_hover_pos: Option<(f32, f32)>,
    pub overview_pie_selected: Option<OverviewSliceKey>,
    pub overview_trend_view: OverviewTrendViewState,
    pub quick_return: Option<QuickReturnContext>,
    pub focus_chart: Option<FocusChartKind>,
    pub proxy_catalog_modal_open: bool,
    pub proxy_catalog_tab: ProxyCatalogTab,
    pub proxy_catalog_filter: ProxyCatalogFilter,
    pub settings_pre_modal_scroll_y: Option<f32>,
    pub selected_realtime_conn: Option<RealtimeConnectionRow>,
    pub selected_realtime_conn_epoch: Option<String>,
    pub conn_route_trace: ConnectionRouteTraceState,
    pub overview_calendar_open: bool,
    pub apps_calendar_open: bool,
    pub hosts_calendar_open: bool,
    pub history_calendar_open: bool,
    pub history_trend_hovered: Option<usize>,
    pub history_calendar_hovered: Option<i32>,
    pub history_calendar_selected: Option<i32>,
    pub history_drill_stack: HistoryDrillStack,
    pub last_exported_csv: Option<String>,
    pub last_exported_path: Option<PathBuf>,
    pub settings_active_section: &'static str,
    pub settings_search: String,
    pub settings_search_open: bool,
    pub settings_search_index: usize,
    pub settings_highlight: Option<&'static str>,
    pub diagnostics_expanded: bool,
    pub builtin_proxy_search: String,
    pub expanded_proxy_families: HashSet<String>,
    pub status_toast: Option<String>,
    pub live_hover_ts_ms: Option<i64>,
    pub live_hover_ratio: Option<f64>,
    pub dragging_live_chart: bool,
    pub drag_start_x: f32,
    pub drag_start_anchor_ms: i64,
    pub devices_scanning: bool,
    pub active_jobs: HashMap<u64, ActiveJobEntry>,
    pub pending_export_dests: HashMap<JobPurpose, PathBuf>,
    pub restore_upload_progress: Option<(u64, u64)>,
    pub expanded_notifications: HashSet<Id>,
    pub autostart_status: AutostartStatus,
    pub uac_elevating: bool,
    pub devices_scan_cidr_error: Option<String>,
    pub history_exact_hours_error: Option<String>,
    pub history_daily_hours_error: Option<String>,
    pub last_system_notification_status: Option<crate::tray::SystemNotificationDelivery>,
}

impl ViewState {
    pub fn new(default_window_secs: u32, sidebar_width: f32, detail_width: f32) -> Self {
        Self {
            active_tab: NavTab::Overview,
            system_theme: ThemeMode::Dark,
            sidebar_collapsed: false,
            sidebar_width: sidebar_width.clamp(140.0, 280.0),
            detail: DetailState::default(),
            detail_width: detail_width.clamp(240.0, 480.0),
            live_chart: LiveChartViewState::new(default_window_secs),
            apps_selection: TableSelection::default(),
            apps_table_hovered: false,
            apps_context_menu_open: false,
            apps_frozen_order: Vec::new(),
            apps_context_target: None,
            apps_columns_user_resized: false,
            proxy_group_collapsed: false,
            overview_edit_mode: false,
            overview_edit_drag: None,
            overview_pie_hovered: None,
            overview_pie_hover_pos: None,
            overview_pie_selected: None,
            overview_trend_view: OverviewTrendViewState::default(),
            quick_return: None,
            focus_chart: None,
            proxy_catalog_modal_open: false,
            proxy_catalog_tab: ProxyCatalogTab::Builtin,
            proxy_catalog_filter: ProxyCatalogFilter::All,
            settings_pre_modal_scroll_y: None,
            selected_realtime_conn: None,
            selected_realtime_conn_epoch: None,
            conn_route_trace: ConnectionRouteTraceState::default(),
            overview_calendar_open: false,
            apps_calendar_open: false,
            hosts_calendar_open: false,
            history_calendar_open: false,
            history_trend_hovered: None,
            history_calendar_hovered: None,
            history_calendar_selected: None,
            history_drill_stack: HistoryDrillStack::default(),
            last_exported_csv: None,
            last_exported_path: None,
            settings_active_section: "general",
            settings_search: String::new(),
            settings_search_open: false,
            settings_search_index: 0,
            settings_highlight: None,
            diagnostics_expanded: false,
            builtin_proxy_search: String::new(),
            expanded_proxy_families: HashSet::new(),
            status_toast: None,
            live_hover_ts_ms: None,
            live_hover_ratio: None,
            dragging_live_chart: false,
            drag_start_x: 0.0,
            drag_start_anchor_ms: 0,
            devices_scanning: false,
            active_jobs: HashMap::new(),
            pending_export_dests: HashMap::new(),
            restore_upload_progress: None,
            expanded_notifications: HashSet::new(),
            autostart_status: AutostartStatus::Disabled,
            uac_elevating: false,
            devices_scan_cidr_error: None,
            history_exact_hours_error: None,
            history_daily_hours_error: None,
            last_system_notification_status: None,
        }
    }

    /// True whenever real-time row reordering should be automatically deferred while
    /// hovering over the Apps table or interacting with a row context menu.
    pub fn is_apps_reorder_deferred(&self) -> bool {
        self.apps_table_hovered || self.apps_context_menu_open
    }

    pub fn active_job_for(&self, purpose: JobPurpose) -> Option<&ActiveJobEntry> {
        self.active_jobs
            .values()
            .find(|j| j.purpose == purpose && matches!(j.status.state, JobState::Queued | JobState::Running))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendMode {
    /// Production mode: connects to real `NetFacetService` over `\\.\pipe\NetFacet`; never silently falls back to mock.
    LiveService,
    /// Explicit `--demo` or headless UI test mode using deterministic `MockBackend`.
    DemoMock,
}

fn current_utc_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(1_796_890_000_000_i64)
}

/// Filter + resolved UTC range identity bound to each Overview `HistoryResult` so stale Trend /
/// Composition snapshots from an earlier day (e.g. across service timezone midnight for rolling
/// `Preset(Today)`), date range, scope, or network selection are NEVER rendered under new labels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewQueryKey {
    pub period: DateSelection,
    pub resolved_range: TimeRange,
    pub scope: Scope,
    pub networks: NetworkSelection,
}

impl OverviewQueryKey {
    pub fn from_query_and_range(query: &QueryState, resolved_range: TimeRange) -> Self {
        Self {
            period: query.overview_period,
            resolved_range,
            scope: query.overview_scope,
            networks: query.overview_network_selection().clone(),
        }
    }

    pub fn resolve(
        query: &QueryState,
        tz: Option<&crate::timezone::HistoryTimeZone>,
        now_ms: i64,
        is_live: bool,
    ) -> Option<Self> {
        let range = query.overview_period.resolve_utc(tz, now_ms, is_live).ok()?;
        Some(Self::from_query_and_range(query, range))
    }
}

#[derive(Debug, Clone)]
struct CachedOverviewRange {
    is_live: bool,
    tz_id: Option<String>,
    period: DateSelection,
    /// Exact civil-day UTC validity span `[start_ms, end_ms)` for rolling presets (`None` for fixed `Custom`).
    valid_day_span: Option<TimeRange>,
    resolved_range: TimeRange,
}

/// Independent cached snapshot for one History page vertical section, bound to its exact
/// `HistoryQuery` fingerprint so sections never cross-contaminate one another or export wrong `query_id`s.
#[derive(Debug, Clone)]
pub struct HistorySectionSnapshot {
    pub fingerprint: HistoryQuery,
    pub result: HistoryResult,
    pub fetched_at: Instant,
}

/// Per-section snapshot store for all 5 simultaneously visible History sections.
#[derive(Debug, Default, Clone)]
pub struct HistorySectionSnapshots {
    pub trend: Option<HistorySectionSnapshot>,
    pub breakdown: Option<HistorySectionSnapshot>,
    pub calendar: Option<HistorySectionSnapshot>,
    pub treemap: Option<HistorySectionSnapshot>,
    pub table: Option<HistorySectionSnapshot>,
}

impl HistorySectionSnapshots {
    pub fn get(&self, view: LogicHistoryView) -> Option<&HistorySectionSnapshot> {
        match view {
            LogicHistoryView::Trend => self.trend.as_ref(),
            LogicHistoryView::Breakdown => self.breakdown.as_ref(),
            LogicHistoryView::Calendar => self.calendar.as_ref(),
            LogicHistoryView::Treemap => self.treemap.as_ref(),
            LogicHistoryView::Table => self.table.as_ref(),
        }
    }

    pub fn set(&mut self, view: LogicHistoryView, snap: HistorySectionSnapshot) {
        match view {
            LogicHistoryView::Trend => self.trend = Some(snap),
            LogicHistoryView::Breakdown => self.breakdown = Some(snap),
            LogicHistoryView::Calendar => self.calendar = Some(snap),
            LogicHistoryView::Treemap => self.treemap = Some(snap),
            LogicHistoryView::Table => self.table = Some(snap),
        }
    }

    pub fn clear_view(&mut self, view: LogicHistoryView) {
        match view {
            LogicHistoryView::Trend => self.trend = None,
            LogicHistoryView::Breakdown => self.breakdown = None,
            LogicHistoryView::Calendar => self.calendar = None,
            LogicHistoryView::Treemap => self.treemap = None,
            LogicHistoryView::Table => self.table = None,
        }
    }

    pub fn clear_all(&mut self) {
        self.trend = None;
        self.breakdown = None;
        self.calendar = None;
        self.treemap = None;
        self.table = None;
    }

    pub fn matching(
        &self,
        view: LogicHistoryView,
        expected: &HistoryQuery,
    ) -> Option<&HistorySectionSnapshot> {
        self.get(view).filter(|s| &s.fingerprint == expected)
    }

    pub fn any_result(&self) -> Option<&HistoryResult> {
        self.trend
            .as_ref()
            .or(self.breakdown.as_ref())
            .or(self.table.as_ref())
            .or(self.treemap.as_ref())
            .or(self.calendar.as_ref())
            .map(|s| &s.result)
    }
}

/// Builds the exact protocol `HistoryQuery` fingerprint for a specific History vertical section.
pub fn build_history_section_query(
    query: &QueryState,
    week_start: LogicWeekStart,
    range: TimeRange,
    section: LogicHistoryView,
) -> HistoryQuery {
    let scope = query.history_scope;
    let app_ids = if matches!(scope, Scope::Physical | Scope::Virtual | Scope::Unattributed) {
        vec![]
    } else {
        query.history_drill_app_id.into_iter().collect()
    };
    let traffic = TrafficFilter {
        scope,
        networks: query.history_network_selection().clone(),
        app_ids,
        direction: query.history_direction,
    };
    let daily_hours = query
        .history_daily_hours
        .map(|(from_hour, to_hour)| DailyHours { from_hour, to_hour });
    let source = query.history_source;
    let comp_group_by = if matches!(scope, Scope::Physical | Scope::Virtual) {
        GroupBy::Interface
    } else {
        GroupBy::App
    };
    let table_group_by = if matches!(scope, Scope::Physical | Scope::Virtual) {
        GroupBy::Interface
    } else if query.history_table_group_by == GroupBy::Host && source != DataSource::Captured {
        GroupBy::App
    } else {
        query.history_table_group_by
    };
    let proto_week_start = match week_start {
        LogicWeekStart::Monday => WeekStart::Monday,
        LogicWeekStart::Sunday => WeekStart::Sunday,
        LogicWeekStart::Saturday => WeekStart::Saturday,
    };
    let page = PageRequest {
        limit: 500,
        cursor: None,
    };

    match section {
        LogicHistoryView::Trend => {
            let grain = match query.history_granularity {
                Granularity::Auto => Grain::Auto,
                Granularity::Hour => Grain::Hour,
                Granularity::Day => Grain::Day,
                Granularity::Week => Grain::Week,
                Granularity::Month => Grain::Month,
            };
            HistoryQuery {
                traffic,
                range,
                daily_hours,
                source,
                view: HistoryView::Trend,
                grain,
                group_by: comp_group_by,
                week_start: proto_week_start,
                top_n: None,
                sort: vec![],
                page,
            }
        }
        LogicHistoryView::Breakdown => {
            let sf = match query.history_breakdown_sort {
                Direction::Total => SortField::TotalBytes,
                Direction::Download => SortField::RxBytes,
                Direction::Upload => SortField::TxBytes,
            };
            HistoryQuery {
                traffic,
                range,
                daily_hours,
                source,
                view: HistoryView::Composition,
                grain: Grain::Auto,
                group_by: comp_group_by,
                week_start: proto_week_start,
                top_n: query.history_breakdown_limit.map(|n| n as u16),
                sort: vec![Sort {
                    field: sf,
                    descending: true,
                }],
                page,
            }
        }
        LogicHistoryView::Calendar => HistoryQuery {
            traffic,
            range,
            daily_hours,
            source,
            view: HistoryView::Calendar,
            grain: Grain::Day,
            group_by: comp_group_by,
            week_start: proto_week_start,
            top_n: None,
            sort: vec![],
            page,
        },
        LogicHistoryView::Treemap => {
            let sf = match query.history_direction {
                Direction::Total => SortField::TotalBytes,
                Direction::Download => SortField::RxBytes,
                Direction::Upload => SortField::TxBytes,
            };
            HistoryQuery {
                traffic,
                range,
                daily_hours,
                source,
                view: HistoryView::Composition,
                grain: Grain::Auto,
                group_by: comp_group_by,
                week_start: proto_week_start,
                top_n: None,
                sort: vec![Sort {
                    field: sf,
                    descending: true,
                }],
                page,
            }
        }
        LogicHistoryView::Table => HistoryQuery {
            traffic,
            range,
            daily_hours,
            source,
            view: HistoryView::Details,
            grain: Grain::Auto,
            group_by: table_group_by,
            week_start: proto_week_start,
            top_n: None,
            sort: vec![Sort {
                field: query.history_table_sort_field,
                descending: query.history_table_sort_desc,
            }],
            page,
        },
    }
}

/// Single source of truth for the Overview Period Trend `HistoryQuery`.
/// Used identically when requesting Overview trend data AND when constructing drill-down / jump
/// targets into the History page so hidden History filters never contaminate Overview drill-downs.
pub fn build_overview_trend_query(
    query: &QueryState,
    week_start: LogicWeekStart,
    range: TimeRange,
) -> HistoryQuery {
    let scope = query.overview_scope;
    let networks = query.overview_network_selection().clone();
    let group_by = if matches!(scope, Scope::Physical | Scope::Virtual) {
        GroupBy::Interface
    } else {
        GroupBy::App
    };
    let proto_week_start = match week_start {
        LogicWeekStart::Monday => WeekStart::Monday,
        LogicWeekStart::Sunday => WeekStart::Sunday,
        LogicWeekStart::Saturday => WeekStart::Saturday,
    };
    HistoryQuery {
        traffic: TrafficFilter {
            scope,
            networks,
            app_ids: vec![],
            direction: Direction::Total,
        },
        range,
        daily_hours: None,
        source: DataSource::Captured,
        view: HistoryView::Trend,
        grain: Grain::Auto,
        group_by,
        week_start: proto_week_start,
        top_n: None,
        sort: vec![],
        page: PageRequest {
            limit: 500,
            cursor: None,
        },
    }
}

/// Binds cached Apps table rows, summaries, and `Scope::Proxy` telemetry strictly to the exact
/// resolved UTC range & wire filter set so changing date/grouping/filters NEVER renders stale rows
/// under new titles, and Proxy Core rows NEVER mix stale-range or `Scope::App` bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppsQueryBindKey {
    pub totals_range: TimeRange,
    pub grouping: AppGrouping,
    pub segment: AppSegment,
    pub states: AppStateFilter,
    pub search: String,
}

impl AppsQueryBindKey {
    pub fn from_query_and_range(query: &QueryState, totals_range: TimeRange) -> Self {
        Self {
            totals_range,
            grouping: query.apps_grouping,
            segment: query.apps_segment,
            states: query.build_app_state_filter(),
            search: query.normalized_apps_search(),
        }
    }
}

/// Binds Detail panel `detail_hosts` strictly to the exact target app, scope, and resolved UTC range
/// so hosts from another app or an earlier async reply can NEVER display under a different target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailHostsBindKey {
    pub app_id: Id,
    pub scope: Scope,
    pub range: TimeRange,
}

/// Logical identity of the active live telemetry stream.
/// Changing only `window_seconds` (e.g., expanding 300s -> 900s) within the same `stream_epoch`,
/// `rule_revision`, and traffic/overlay filter preserves the same stream key so `LiveAccepted`
/// merges older historical bootstrap frames into `live_ring` instead of wiping it; any service
/// restart (`stream_epoch`), rule change (`rule_revision`), or traffic/overlay change cleanly resets
/// the ring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveStreamKey {
    pub traffic: TrafficFilter,
    pub include_per_app: bool,
    pub include_per_network: bool,
    pub overlay_proxy: bool,
    pub sample_interval_ms: u32,
    pub stream_epoch: String,
    pub rule_revision: Revision,
}

impl LiveStreamKey {
    pub fn from_accepted(query: &LiveSubscribe, accepted: &LiveAccepted) -> Self {
        Self {
            traffic: query.traffic.clone(),
            include_per_app: query.include_per_app,
            include_per_network: query.include_per_network,
            overlay_proxy: query.overlay_proxy,
            sample_interval_ms: accepted.sample_interval_ms,
            stream_epoch: accepted.stream_epoch.clone(),
            rule_revision: accepted.rule_revision,
        }
    }

    /// Verifies whether this logical stream matches the current desired `LiveSubscribe` target
    /// (excluding `window_seconds`, which acts as a high-water expansion on the same stream).
    pub fn matches_target(&self, target: &LiveSubscribe) -> bool {
        self.traffic == target.traffic
            && self.include_per_app == target.include_per_app
            && self.include_per_network == target.include_per_network
            && self.overlay_proxy == target.overlay_proxy
    }
}

/// Active wire-accepted live subscription identity used to validate incoming `LiveBootstrap` and
/// `LiveFrame` events by `(subscription_id, stream_epoch)` and target filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptedLiveStream {
    pub subscription_id: u64,
    pub stream_epoch: String,
    pub query: LiveSubscribe,
    pub key: LiveStreamKey,
}

/// Layer 4: Latest read-only data snapshot served by real `NetFacetService` IPC (or explicit `DemoMock`).
pub struct DataSnapshot {
    pub mode: BackendMode,
    pub connection: ServiceConnectionState,
    pub backend: Option<MockBackend>,
    pub now_ms: i64,
    pub live_ring: VecDeque<ChartSample>,
    pub live_ring_stream_key: Option<LiveStreamKey>,
    pub live_active_subscription: Option<AcceptedLiveStream>,
    pub live_subscribed_window_secs: u32,
    pub live_series_version: u64,
    pub live_last_sample_at: Option<Instant>,
    pub live_latest_availability: Option<Availability>,
    pub live_error: Option<String>,
    pub ring_has_evicted: bool,
    pub ring_evictions: u64,
    pub apps: Vec<AppRow>,
    pub apps_bind_key: Option<AppsQueryBindKey>,
    pub published_apps_query: Option<Box<QueryState>>,
    pub apps_query_seq: u64,
    pub apps_loading: bool,
    pub apps_error: Option<String>,
    pub apps_app_truncated_rows: Option<usize>,
    pub apps_proxy_truncated_rows: Option<usize>,
    /// Authentic `Scope::Proxy` rows bound to `apps_proxy_bind_key` (never fabricated from `Scope::App`).
    pub apps_proxy_rows: Option<Vec<AppRow>>,
    pub apps_proxy_bind_key: Option<AppsQueryBindKey>,
    pub apps_proxy_loading: bool,
    pub apps_proxy_error: Option<String>,
    /// Cached `AppIdentity` metadata across scopes so Connections / Detail / Dialogs always resolve
    /// icon paths & names even when Apps tab is filtered to `ProxyCore` or narrowed.
    pub known_app_identities: HashMap<Id, AppIdentity>,
    pub rules: Vec<RuleRow>,
    pub rule_revision: Revision,
    pub rule_preview: Option<RulePreview>,
    pub rule_preview_error: Option<String>,
    pub networks: Vec<NetworkRow>,
    pub connections: Vec<ConnectionRow>,
    pub connections_snapshot_epoch: Option<String>,
    pub connections_query_seq: u64,
    pub connections_loading: bool,
    pub connections_error: Option<String>,
    pub connections_truncated_rows: Option<usize>,
    pub hosts: Vec<HostRow>,
    pub hosts_query_seq: u64,
    pub hosts_loading: bool,
    pub hosts_error: Option<String>,
    pub hosts_truncated_rows: Option<usize>,
    pub detail_hosts: Vec<HostRow>,
    pub detail_hosts_app_id: Option<Id>,
    pub detail_hosts_bind_key: Option<DetailHostsBindKey>,
    pub detail_hosts_pending_key: Option<DetailHostsBindKey>,
    pub detail_hosts_query_seq: u64,
    pub detail_hosts_loading: bool,
    pub detail_hosts_error: Option<String>,
    pub detail_hosts_truncated_rows: Option<usize>,
    pub ports: Vec<PortRow>,
    pub ports_query_seq: u64,
    pub ports_loading: bool,
    pub ports_error: Option<String>,
    pub ports_truncated_rows: Option<usize>,
    pub firewall_rules: Vec<FirewallRow>,
    pub firewall_revision: Revision,
    pub firewall_management_enabled: bool,
    pub firewall_query_seq: u64,
    pub firewall_loading: bool,
    pub firewall_error: Option<String>,
    pub firewall_truncated_rows: Option<usize>,
    pub devices: Vec<DeviceRow>,
    pub devices_query_seq: u64,
    pub devices_loading: bool,
    pub devices_error: Option<String>,
    pub devices_truncated_rows: Option<usize>,
    pub notifications: Vec<NotificationRow>,
    pub unread_notifications: u64,
    pub notifications_query_seq: u64,
    pub notifications_loading: bool,
    pub notifications_error: Option<String>,
    pub notifications_truncated_rows: Option<usize>,
    pub diagnostics: Option<Diagnostics>,
    pub service_settings: Option<SettingsSnapshot>,
    pub srum_status: Option<SrumStatus>,
    pub srum_error: Option<String>,
    pub history_timezone: Option<crate::timezone::HistoryTimeZone>,
    pub history_query_seq: u64,
    pub history_pending_parts: u8,
    pub history_loading: bool,
    pub history_error: Option<String>,
    pub history_staging_trend: Option<HistoryResult>,
    pub history_staging_composition: Option<HistoryResult>,
    pub history_staging_calendar: Option<HistoryResult>,
    pub history_trend: Option<HistoryResult>,
    pub history_composition: Option<HistoryResult>,
    pub history_calendar: Option<HistoryResult>,
    pub history_sections: HistorySectionSnapshots,
    pub history_section_loading: HashSet<LogicHistoryView>,
    pub history_section_errors: HashMap<LogicHistoryView, String>,
    pub history_fetched_at: Option<std::time::Instant>,
    pub consumed_history_query_ids: HashSet<String>,
    pub overview_query_seq: u64,
    pub overview_pending_parts: u8,
    pub overview_pending_key: Option<OverviewQueryKey>,
    pub overview_trend: Option<HistoryResult>,
    pub overview_trend_key: Option<OverviewQueryKey>,
    pub overview_composition: Option<HistoryResult>,
    pub overview_composition_key: Option<OverviewQueryKey>,
    pub overview_error: Option<String>,
    overview_range_cache: RefCell<Option<CachedOverviewRange>>,
}

impl DataSnapshot {
    /// Resolves the Overview period into its exact UTC `TimeRange`, using an O(1) civil-day
    /// validity cache so repeated `render()` frames never re-invoke Win32 timezone scans within
    /// the same service day, while immediately advancing when `now_ms` crosses service midnight.
    /// In `LiveService` with unknown `history_timezone`, returns `Err` and NEVER guesses.
    pub fn resolve_overview_range(&self, period: DateSelection) -> Result<TimeRange, String> {
        let is_live = self.mode == BackendMode::LiveService;
        let tz_id = self.history_timezone.as_ref().map(|tz| tz.id());
        if let Some(cached) = self.overview_range_cache.borrow().as_ref() {
            if cached.is_live == is_live
                && cached.tz_id.as_deref() == tz_id
                && cached.period == period
                && cached
                    .valid_day_span
                    .is_none_or(|span| self.now_ms >= span.start_ms && self.now_ms < span.end_ms)
            {
                return Ok(cached.resolved_range);
            }
        }
        let resolved_range =
            period.resolve_utc(self.history_timezone.as_ref(), self.now_ms, is_live)?;
        let valid_day_span = match period {
            DateSelection::Custom { .. } => None,
            DateSelection::Preset(PeriodPreset::Today) => Some(resolved_range),
            DateSelection::Preset(_) => DateSelection::Preset(PeriodPreset::Today)
                .resolve_utc(self.history_timezone.as_ref(), self.now_ms, is_live)
                .ok(),
        };
        *self.overview_range_cache.borrow_mut() = Some(CachedOverviewRange {
            is_live,
            tz_id: tz_id.map(str::to_string),
            period,
            valid_day_span,
            resolved_range,
        });
        Ok(resolved_range)
    }

    /// Returns `true` when the resolved Overview UTC `TimeRange` overlaps the service's current
    /// civil day (e.g., `Preset(Today)`, `Preset(Last7Days)`, `Preset(ThisMonth)`, or a `Custom`
    /// range containing today). Returns `false` for strictly historical ranges (e.g., `Yesterday`
    /// or past `Custom` ranges) or when service timezone is unknown in live mode.
    pub fn overview_range_includes_today(&self, period: DateSelection) -> bool {
        let Ok(range) = self.resolve_overview_range(period) else {
            return false;
        };
        let is_live = self.mode == BackendMode::LiveService;
        let Ok(today_range) = DateSelection::Preset(PeriodPreset::Today).resolve_utc(
            self.history_timezone.as_ref(),
            self.now_ms,
            is_live,
        ) else {
            return false;
        };
        range.start_ms < today_range.end_ms && today_range.start_ms < range.end_ms
    }

    /// Resolves the exact `(app_id, scope, range)` binding key for Detail panel communication hosts.
    pub fn resolve_detail_hosts_bind_key(
        &self,
        app_id: Id,
        query: &QueryState,
        active_tab: NavTab,
    ) -> Result<DetailHostsBindKey, String> {
        let active_period = if active_tab == NavTab::Overview {
            query.overview_period
        } else {
            query.apps_period
        };
        let is_live = self.mode == BackendMode::LiveService;
        let range = active_period.resolve_utc(self.history_timezone.as_ref(), self.now_ms, is_live)?;
        let is_proxy_app = self
            .apps
            .iter()
            .chain(self.apps_proxy_rows.iter().flatten())
            .any(|a| a.app.id == app_id && a.rule.flags.is_proxy_core);
        let scope = if is_proxy_app {
            Scope::Proxy
        } else {
            Scope::App
        };
        Ok(DetailHostsBindKey {
            app_id,
            scope,
            range,
        })
    }

    /// Returns `true` ONLY when `self.detail_hosts` is bound to `app_id` and its active query key.
    pub fn detail_hosts_matches_app(
        &self,
        app_id: Id,
        query: &QueryState,
        active_tab: NavTab,
    ) -> bool {
        let Some(bound) = self.detail_hosts_bind_key.as_ref() else {
            return false;
        };
        if bound.app_id != app_id {
            return false;
        }
        match self.resolve_detail_hosts_bind_key(app_id, query, active_tab) {
            Ok(expected) => bound == &expected,
            Err(_) => false,
        }
    }

    /// Returns `true` when an in-flight Detail hosts request is specifically for `app_id`.
    pub fn detail_hosts_loading_for_app(&self, app_id: Id) -> bool {
        self.detail_hosts_loading
            && self
                .detail_hosts_pending_key
                .as_ref()
                .is_some_and(|k| k.app_id == app_id)
    }

    /// Clears cached Detail panel hosts and advances `detail_hosts_query_seq` so any in-flight
    /// async `HostsLoaded { for_detail: true }` reply for an earlier target is strictly dropped.
    pub fn clear_detail_hosts(&mut self) {
        self.detail_hosts_query_seq = self.detail_hosts_query_seq.wrapping_add(1).max(1);
        self.detail_hosts.clear();
        self.detail_hosts_app_id = None;
        self.detail_hosts_bind_key = None;
        self.detail_hosts_pending_key = None;
        self.detail_hosts_loading = false;
        self.detail_hosts_error = None;
        self.detail_hosts_truncated_rows = None;
    }

    /// Computes the active Overview query identity bound to the current resolved UTC `TimeRange`.
    /// Returns `None` in `LiveService` when `history_timezone` is not yet known (never guesses).
    pub fn current_overview_query_key(&self, query: &QueryState) -> Option<OverviewQueryKey> {
        let range = self.resolve_overview_range(query.overview_period).ok()?;
        Some(OverviewQueryKey::from_query_and_range(query, range))
    }

    /// Returns the cached Overview trend result ONLY if its bound `(period, resolved_range, scope, networks)`
    /// matches the currently active Overview filter selection and current service civil day.
    pub fn matching_overview_trend(&self, query: &QueryState) -> Option<&HistoryResult> {
        let cur = self.current_overview_query_key(query)?;
        (self.overview_trend_key.as_ref() == Some(&cur))
            .then_some(self.overview_trend.as_ref())
            .flatten()
    }

    /// Returns the cached Overview composition result ONLY if its bound `(period, resolved_range, scope, networks)`
    /// matches the currently active Overview filter selection and current service civil day.
    pub fn matching_overview_composition(&self, query: &QueryState) -> Option<&HistoryResult> {
        let mut cur = self.current_overview_query_key(query)?;
        cur.scope = query.overview_breakdown_scope();
        (self.overview_composition_key.as_ref() == Some(&cur))
            .then_some(self.overview_composition.as_ref())
            .flatten()
    }

    /// Computes the active Apps query identity bound to the resolved UTC `totals_range`, grouping,
    /// segment, wire state filter, and normalized search text.
    pub fn current_apps_bind_key(&self, query: &QueryState) -> Option<AppsQueryBindKey> {
        let is_live = self.mode == BackendMode::LiveService;
        let range = query
            .apps_period
            .resolve_utc(self.history_timezone.as_ref(), self.now_ms, is_live)
            .ok()?;
        Some(AppsQueryBindKey::from_query_and_range(query, range))
    }

    /// Returns `true` only when `self.apps` is bound to the currently active Apps query key
    /// (preventing stale previous-period or previous-grouping data from rendering under new headers).
    pub fn apps_matches_current_query(&self, query: &QueryState) -> bool {
        if self.mode == BackendMode::DemoMock {
            return true;
        }
        let Some(expected) = self.current_apps_bind_key(query) else {
            return false;
        };
        self.apps_bind_key.as_ref() == Some(&expected)
    }

    pub fn apps_display_query(&self, query: &QueryState) -> QueryState {
        if self.mode == BackendMode::LiveService && self.apps_loading
            && self.connection.is_connected()
            && !self.apps_matches_current_query(query)
            && let Some(old) = self.published_apps_query.as_deref()
            && old.apps_period == query.apps_period && self.apps_matches_current_query(old)
        {
            return old.clone();
        }
        query.clone()
    }

    pub fn apps_truncation_notice(&self) -> Option<String> {
        match (self.apps_app_truncated_rows, self.apps_proxy_truncated_rows) {
            (Some(a), Some(p)) => Some(format!(
                "仅显示前 {} 条常规应用与前 {} 条代理核心，请缩小筛选",
                a, p
            )),
            (Some(a), None) => Some(format!("仅显示前 {} 条，请缩小筛选", a)),
            (None, Some(p)) => Some(format!("代理核心仅显示前 {} 条，请缩小筛选", p)),
            (None, None) => None,
        }
    }

    pub fn realtime_connections_truncation_notice(&self) -> Option<String> {
        match (self.connections_truncated_rows, self.ports_truncated_rows) {
            (Some(c), Some(p)) => Some(format!(
                "连接仅显示前 {} 条、端口仅显示前 {} 条，请缩小筛选",
                c, p
            )),
            (Some(c), None) => Some(format!("仅显示前 {} 条连接，请缩小筛选", c)),
            (None, Some(p)) => Some(format!("仅显示前 {} 条端口，请缩小筛选", p)),
            (None, None) => None,
        }
    }

    pub fn clear_all_truncation_notices(&mut self) {
        self.apps_app_truncated_rows = None;
        self.apps_proxy_truncated_rows = None;
        self.connections_truncated_rows = None;
        self.ports_truncated_rows = None;
        self.hosts_truncated_rows = None;
        self.detail_hosts_truncated_rows = None;
        self.firewall_truncated_rows = None;
        self.devices_truncated_rows = None;
        self.notifications_truncated_rows = None;
    }

    pub fn live_disconnected(reason: DisconnectReason, detail: impl Into<String>) -> Self {
        Self {
            mode: BackendMode::LiveService,
            connection: ServiceConnectionState::Disconnected {
                reason,
                detail: detail.into(),
            },
            backend: None,
            now_ms: current_utc_ms(),
            live_ring: VecDeque::new(),
            live_ring_stream_key: None,
            live_active_subscription: None,
            live_subscribed_window_secs: 0,
            live_series_version: 0,
            live_last_sample_at: None,
            live_latest_availability: None,
            live_error: None,
            ring_has_evicted: false,
            ring_evictions: 0,
            apps: Vec::new(),
            apps_bind_key: None,
            published_apps_query: None,
            apps_query_seq: 0,
            apps_loading: false,
            apps_error: None,
            apps_app_truncated_rows: None,
            apps_proxy_truncated_rows: None,
            apps_proxy_rows: None,
            apps_proxy_bind_key: None,
            apps_proxy_loading: false,
            apps_proxy_error: None,
            known_app_identities: HashMap::new(),
            rules: Vec::new(),
            rule_revision: 0,
            rule_preview: None,
            rule_preview_error: None,
            networks: Vec::new(),
            connections: Vec::new(),
            connections_snapshot_epoch: None,
            connections_query_seq: 0,
            connections_loading: false,
            connections_error: None,
            connections_truncated_rows: None,
            hosts: Vec::new(),
            hosts_query_seq: 0,
            hosts_loading: false,
            hosts_error: None,
            hosts_truncated_rows: None,
            detail_hosts: Vec::new(),
            detail_hosts_app_id: None,
            detail_hosts_bind_key: None,
            detail_hosts_pending_key: None,
            detail_hosts_query_seq: 0,
            detail_hosts_loading: false,
            detail_hosts_error: None,
            detail_hosts_truncated_rows: None,
            ports: Vec::new(),
            ports_query_seq: 0,
            ports_loading: false,
            ports_error: None,
            ports_truncated_rows: None,
            firewall_rules: Vec::new(),
            firewall_revision: 0,
            firewall_management_enabled: false,
            firewall_query_seq: 0,
            firewall_loading: false,
            firewall_error: None,
            firewall_truncated_rows: None,
            devices: Vec::new(),
            devices_query_seq: 0,
            devices_loading: false,
            devices_error: None,
            devices_truncated_rows: None,
            notifications: Vec::new(),
            unread_notifications: 0,
            notifications_query_seq: 0,
            notifications_loading: false,
            notifications_error: None,
            notifications_truncated_rows: None,
            diagnostics: None,
            service_settings: None,
            srum_status: None,
            srum_error: None,
            history_timezone: None,
            history_query_seq: 0,
            history_pending_parts: 0,
            history_loading: false,
            history_error: None,
            history_staging_trend: None,
            history_staging_composition: None,
            history_staging_calendar: None,
            history_trend: None,
            history_composition: None,
            history_calendar: None,
            history_sections: HistorySectionSnapshots::default(),
            history_section_loading: HashSet::new(),
            history_section_errors: HashMap::new(),
            history_fetched_at: None,
            consumed_history_query_ids: HashSet::new(),
            overview_query_seq: 0,
            overview_pending_parts: 0,
            overview_pending_key: None,
            overview_trend: None,
            overview_trend_key: None,
            overview_composition: None,
            overview_composition_key: None,
            overview_error: None,
            overview_range_cache: RefCell::new(None),
        }
    }

    pub fn live_connecting() -> Self {
        let mut s = Self::live_disconnected(DisconnectReason::ServiceUnavailable, "正在连接 NetFacetService…");
        s.connection = ServiceConnectionState::Connecting;
        s
    }

    pub fn from_mock() -> Self {
        let now_ms = 1_796_890_000_000_i64;
        let mut live_ring = VecDeque::with_capacity(600);
        for i in (0..360_i64).rev() {
            let t = i as f64;
            let down =
                (6.5 + (t * 0.11).sin() * 3.8 + (t * 0.27).cos() * 1.9).max(0.2) * 1_048_576.0;
            let up = (1.1 + (t * 0.17).cos() * 0.65).max(0.05) * 1_048_576.0;
            live_ring.push_back(ChartSample::complete(
                now_ms - i * 1000,
                down,
                up,
                down * 0.74 + up * 0.65,
            ));
        }

        let mut snap = Self {
            mode: BackendMode::DemoMock,
            connection: ServiceConnectionState::DemoMode,
            backend: Some(MockBackend::new(true)),
            now_ms,
            live_ring,
            live_ring_stream_key: Some(LiveStreamKey {
                traffic: TrafficFilter {
                    scope: Scope::App,
                    networks: NetworkSelection::AllEligible {},
                    app_ids: vec![],
                    direction: Direction::Total,
                },
                include_per_app: false,
                include_per_network: false,
                overlay_proxy: false,
                sample_interval_ms: 1000,
                stream_epoch: "demo-epoch".into(),
                rule_revision: 1,
            }),
            live_active_subscription: None,
            live_subscribed_window_secs: 360,
            live_series_version: 1,
            live_last_sample_at: Some(Instant::now()),
            live_latest_availability: Some(Availability::Complete),
            live_error: None,
            ring_has_evicted: false,
            ring_evictions: 0,
            apps: Vec::new(),
            apps_bind_key: None,
            published_apps_query: None,
            apps_query_seq: 0,
            apps_loading: false,
            apps_error: None,
            apps_app_truncated_rows: None,
            apps_proxy_truncated_rows: None,
            apps_proxy_rows: None,
            apps_proxy_bind_key: None,
            apps_proxy_loading: false,
            apps_proxy_error: None,
            known_app_identities: HashMap::new(),
            rules: Vec::new(),
            rule_revision: 1,
            rule_preview: None,
            rule_preview_error: None,
            networks: Vec::new(),
            connections: Vec::new(),
            connections_snapshot_epoch: Some("mock-epoch-1".into()),
            connections_query_seq: 0,
            connections_loading: false,
            connections_error: None,
            connections_truncated_rows: None,
            hosts: Vec::new(),
            hosts_query_seq: 0,
            hosts_loading: false,
            hosts_error: None,
            hosts_truncated_rows: None,
            detail_hosts: Vec::new(),
            detail_hosts_app_id: None,
            detail_hosts_bind_key: None,
            detail_hosts_pending_key: None,
            detail_hosts_query_seq: 0,
            detail_hosts_loading: false,
            detail_hosts_error: None,
            detail_hosts_truncated_rows: None,
            ports: Vec::new(),
            ports_query_seq: 0,
            ports_loading: false,
            ports_error: None,
            ports_truncated_rows: None,
            firewall_rules: Vec::new(),
            firewall_revision: 1,
            firewall_management_enabled: true,
            firewall_query_seq: 0,
            firewall_loading: false,
            firewall_error: None,
            firewall_truncated_rows: None,
            devices: Vec::new(),
            devices_query_seq: 0,
            devices_loading: false,
            devices_error: None,
            devices_truncated_rows: None,
            notifications: Vec::new(),
            unread_notifications: 0,
            notifications_query_seq: 0,
            notifications_loading: false,
            notifications_error: None,
            notifications_truncated_rows: None,
            diagnostics: None,
            service_settings: None,
            srum_status: None,
            srum_error: None,
            history_timezone: None,
            history_query_seq: 0,
            history_pending_parts: 0,
            history_loading: false,
            history_error: None,
            history_staging_trend: None,
            history_staging_composition: None,
            history_staging_calendar: None,
            history_trend: None,
            history_composition: None,
            history_calendar: None,
            history_sections: HistorySectionSnapshots::default(),
            history_section_loading: HashSet::new(),
            history_section_errors: HashMap::new(),
            history_fetched_at: None,
            consumed_history_query_ids: HashSet::new(),
            overview_query_seq: 0,
            overview_pending_parts: 0,
            overview_pending_key: None,
            overview_trend: None,
            overview_trend_key: None,
            overview_composition: None,
            overview_composition_key: None,
            overview_error: None,
            overview_range_cache: RefCell::new(None),
        };
        snap.refresh_all(&QueryState::default());
        snap
    }

    /// Releases frontend live snapshot buffers when hidden/minimized to tray
    /// or when detaching an incompatible live stream target.
    pub fn release_live_snapshot(&mut self) {
        self.live_ring.clear();
        self.live_ring.shrink_to_fit();
        self.live_ring_stream_key = None;
        self.live_active_subscription = None;
        self.live_subscribed_window_secs = 0;
        self.live_series_version = self.live_series_version.wrapping_add(1);
        self.live_last_sample_at = None;
        self.live_latest_availability = None;
    }

    /// Prepares `live_ring` for an accepted live subscription.
    /// - Different stream key (scope, networks, proxy overlay, sample interval, or `stream_epoch`):
    ///   clears old incompatible samples cleanly and records the new subscribed window.
    /// - Same stream key (e.g., expanding window 300s -> 900s or re-bootstrapping in the same epoch):
    ///   PRESERVES existing buffered samples and merges incoming bootstrap snapshots chronologically
    ///   without wiping history.
    pub fn begin_live_stream(&mut self, key: LiveStreamKey, subscribed_window_secs: u32) {
        if self.live_ring_stream_key.as_ref() != Some(&key) {
            self.live_ring.clear();
            self.ring_has_evicted = false;
            self.ring_evictions = 0;
            self.live_latest_availability = None;
            self.live_ring_stream_key = Some(key);
            self.live_subscribed_window_secs = subscribed_window_secs;
            self.live_series_version = self.live_series_version.wrapping_add(1);
        } else {
            self.live_subscribed_window_secs =
                self.live_subscribed_window_secs.max(subscribed_window_secs);
        }
    }

    /// Merges one real protocol `LiveSample` chronologically into the frontend live ring buffer.
    /// Preserves `available = false` whenever primary `rate` is `None` or unavailable (never zero-fills),
    /// and deduplicates by `ts_ms` so historical bootstrap backfills merge seamlessly on window expansion.
    pub fn apply_protocol_live_sample(
        &mut self,
        sample: &netfacet_protocol::LiveSample,
        scope: Scope,
        overlay_proxy: bool,
        live_view: &mut LiveChartViewState,
    ) {
        self.now_ms = self.now_ms.max(sample.ts_ms);
        let primary = sample.scope_rates.iter().find(|r| r.scope == scope);
        let proxy = if overlay_proxy {
            sample.scope_rates.iter().find(|r| r.scope == Scope::Proxy)
        } else {
            None
        };
        let av = primary
            .map(|r| r.amount.availability)
            .unwrap_or(Availability::NoData);
        let quality_flags = primary.map(|r| r.amount.quality_flags).unwrap_or(0);
        let primary_valid_av = matches!(av, Availability::Complete | Availability::Partial);
        let (available, down_bps, up_bps) = match primary.and_then(|r| r.rate) {
            Some(r) if primary_valid_av => (
                true,
                r.rx_bytes_per_sec.max(0.0),
                r.tx_bytes_per_sec.max(0.0),
            ),
            _ => (false, 0.0, 0.0),
        };
        let (proxy_available, proxy_bps) = match proxy {
            Some(p)
                if matches!(
                    p.amount.availability,
                    Availability::Complete | Availability::Partial
                ) =>
            {
                match p.rate {
                    Some(r) => (true, (r.rx_bytes_per_sec + r.tx_bytes_per_sec).max(0.0)),
                    None => (false, 0.0),
                }
            }
            _ => (false, 0.0),
        };

        let entry = ChartSample {
            ts_ms: sample.ts_ms,
            down_bps,
            up_bps,
            proxy_bps,
            available,
            proxy_available,
            quality_flags,
        };

        // Chronological deduplicating merge (O(1) fast path for normal live ticks; O(log N) search for backfill).
        match self.live_ring.back() {
            None => {
                self.live_ring.push_back(entry);
                self.live_latest_availability = Some(av);
                self.live_last_sample_at = Some(Instant::now());
            }
            Some(last) if sample.ts_ms > last.ts_ms => {
                self.live_ring.push_back(entry);
                self.live_latest_availability = Some(av);
                self.live_last_sample_at = Some(Instant::now());
            }
            Some(last) if sample.ts_ms == last.ts_ms => {
                if let Some(back) = self.live_ring.back_mut() {
                    *back = entry;
                }
                self.live_latest_availability = Some(av);
            }
            Some(_) => {
                match self.live_ring.binary_search_by_key(&sample.ts_ms, |s| s.ts_ms) {
                    Ok(idx) => {
                        self.live_ring[idx] = entry;
                    }
                    Err(idx) => {
                        self.live_ring.insert(idx, entry);
                    }
                }
            }
        }

        let latest_ts = self.latest_live_ts_ms();
        let cutoff = latest_ts - 3_600_000;
        while self.live_ring.len() > 10 && self.live_ring.front().is_some_and(|s| s.ts_ms < cutoff)
        {
            self.live_ring.pop_front();
            self.ring_has_evicted = true;
            self.ring_evictions = self.ring_evictions.saturating_add(1);
        }
        self.live_series_version = self.live_series_version.wrapping_add(1);
        live_view.on_background_tick_at(latest_ts);
    }

    pub fn latest_live_ts_ms(&self) -> i64 {
        self.live_ring
            .back()
            .map(|s| s.ts_ms)
            .unwrap_or(self.now_ms)
    }

    pub fn oldest_live_ts_ms(&self) -> Option<i64> {
        self.live_ring.front().map(|s| s.ts_ms)
    }

    pub fn push_simulated_live_tick(&mut self, sample_ms: u32, live_view: &mut LiveChartViewState) {
        self.now_ms += sample_ms as i64;
        let t = (self.now_ms / 1000) as f64;
        let prev = self.live_ring.back().copied().unwrap_or(ChartSample::complete(
            self.now_ms,
            5_000_000.0,
            900_000.0,
            3_800_000.0,
        ));
        let target_d =
            (7.2 + (t * 0.13).sin() * 4.2 + (t * 0.31).cos() * 2.1).max(0.15) * 1_048_576.0;
        let target_u = (1.2 + (t * 0.19).cos() * 0.7).max(0.04) * 1_048_576.0;
        let down = prev.down_bps * 0.58 + target_d * 0.42;
        let up = prev.up_bps * 0.62 + target_u * 0.38;
        self.live_ring.push_back(ChartSample::complete(
            self.now_ms,
            down,
            up,
            down * 0.73 + up * 0.68,
        ));
        let cutoff = self.now_ms - 3_600_000;
        while self.live_ring.len() > 10 && self.live_ring.front().is_some_and(|s| s.ts_ms < cutoff) {
            self.live_ring.pop_front();
            self.ring_has_evicted = true;
            self.ring_evictions = self.ring_evictions.saturating_add(1);
        }
        self.live_series_version = self.live_series_version.wrapping_add(1);
        self.live_last_sample_at = Some(Instant::now());
        live_view.on_background_tick_at(self.latest_live_ts_ms());
    }

    pub fn buffer_span_secs(&self) -> f64 {
        match (self.live_ring.front(), self.live_ring.back()) {
            (Some(a), Some(b)) => ((b.ts_ms - a.ts_ms).max(0) as f64) / 1000.0,
            _ => 0.0,
        }
    }

    pub fn refresh_all(&mut self, query: &QueryState) {
        let Some(backend) = self.backend.as_mut() else {
            return;
        };
        if let ServerMessage::Response {
            outcome: Outcome::Ok(Reply::Networks(page)),
            ..
        } = backend.handle(ClientMessage {
            protocol_version: PROTOCOL_VERSION,
            request_id: 1,
            request: Request::NetworksList {
                page: PageRequest {
                    limit: 100,
                    cursor: None,
                },
            },
        }) {
            self.networks = page.rows;
        }

        if let ServerMessage::Response {
            outcome: Outcome::Ok(Reply::Apps(page)),
            ..
        } = backend.handle(ClientMessage {
            protocol_version: PROTOCOL_VERSION,
            request_id: 2,
            request: Request::AppsList(AppsQuery {
                traffic: TrafficFilter {
                    scope: Scope::App,
                    networks: NetworkSelection::AllEligible {},
                    app_ids: vec![],
                    direction: Direction::Total,
                },
                segment: AppSegment::All,
                grouping: query.apps_grouping,
                states: AppStateFilter::default(),
                search: query.apps_search.clone(),
                totals_range: query.apps_period.demo_range_ms(self.now_ms),
                sort: vec![Sort {
                    field: query.apps_sort_field,
                    descending: query.apps_sort_desc,
                }],
                page: PageRequest {
                    limit: 200,
                    cursor: None,
                },
            }),
        }) {
            let mut merged: Vec<AppRow> = page
                .rows
                .into_iter()
                .filter(|r| !r.rule.flags.is_proxy_core)
                .collect();
            let mut proxy_rows = Vec::new();
            if let ServerMessage::Response {
                outcome: Outcome::Ok(Reply::Apps(proxy_page)),
                ..
            } = backend.handle(ClientMessage {
                protocol_version: PROTOCOL_VERSION,
                request_id: 21,
                request: Request::AppsList(AppsQuery {
                    traffic: TrafficFilter {
                        scope: Scope::Proxy,
                        networks: NetworkSelection::AllEligible {},
                        app_ids: vec![],
                        direction: Direction::Total,
                    },
                    segment: AppSegment::ProxyCore,
                    grouping: query.apps_grouping,
                    states: AppStateFilter::default(),
                    search: query.apps_search.clone(),
                    totals_range: query.apps_period.demo_range_ms(self.now_ms),
                    sort: vec![Sort {
                        field: query.apps_sort_field,
                        descending: query.apps_sort_desc,
                    }],
                    page: PageRequest {
                        limit: 200,
                        cursor: None,
                    },
                }),
            }) {
                proxy_rows = proxy_page.rows;
            }
            let demo_range = query.apps_period.demo_range_ms(self.now_ms);
            let bind_key = AppsQueryBindKey::from_query_and_range(query, demo_range);
            merged.extend(proxy_rows.iter().cloned());
            for r in &merged {
                self.known_app_identities
                    .insert(r.app.id, r.app.clone());
            }
            self.apps_bind_key = Some(bind_key.clone());
            self.apps_proxy_rows = Some(proxy_rows);
            self.apps_proxy_bind_key = Some(bind_key);
            self.apps_proxy_loading = false;
            self.apps_proxy_error = None;
            self.apps = merged;
        }

        if let ServerMessage::Response {
            outcome: Outcome::Ok(Reply::Rules(snap)),
            ..
        } = backend.handle(ClientMessage {
            protocol_version: PROTOCOL_VERSION,
            request_id: 3,
            request: Request::RulesList,
        }) {
            self.rule_revision = snap.revision;
            self.rules = snap.rows;
        }

        if let ServerMessage::Response {
            outcome: Outcome::Ok(Reply::Firewall(snap)),
            ..
        } = backend.handle(ClientMessage {
            protocol_version: PROTOCOL_VERSION,
            request_id: 4,
            request: Request::FirewallList {
                page: PageRequest {
                    limit: 100,
                    cursor: None,
                },
            },
        }) {
            self.firewall_revision = snap.revision;
            self.firewall_management_enabled = snap.management_enabled;
            self.firewall_rules = snap.page.rows;
        }

        if let ServerMessage::Response {
            outcome: Outcome::Ok(Reply::Connections(page)),
            ..
        } = backend.handle(ClientMessage {
            protocol_version: PROTOCOL_VERSION,
            request_id: 41,
            request: Request::ConnectionsLive(ConnectionsQuery {
                app_ids: vec![],
                networks: NetworkSelection::AllEligible {},
                transport: None,
                states: vec![],
                search: String::new(),
                sort: vec![],
                page: PageRequest {
                    limit: 200,
                    cursor: None,
                },
            }),
        }) {
            self.connections = page.rows;
            self.connections_snapshot_epoch = Some("mock-epoch-1".into());
        }

        if let ServerMessage::Response {
            outcome: Outcome::Ok(Reply::Hosts(page)),
            ..
        } = backend.handle(ClientMessage {
            protocol_version: PROTOCOL_VERSION,
            request_id: 42,
            request: Request::HostsHistory(HostsQuery {
                traffic: TrafficFilter {
                    scope: Scope::App,
                    networks: NetworkSelection::AllEligible {},
                    app_ids: vec![],
                    direction: Direction::Total,
                },
                range: query.hosts_period.demo_range_ms(self.now_ms),
                daily_hours: None,
                grouping: query.hosts_grouping,
                search: String::new(),
                sort: vec![],
                page: PageRequest {
                    limit: 200,
                    cursor: None,
                },
            }),
        }) {
            self.hosts = page.rows;
        }

        if let ServerMessage::Response {
            outcome: Outcome::Ok(Reply::Ports(page)),
            ..
        } = backend.handle(ClientMessage {
            protocol_version: PROTOCOL_VERSION,
            request_id: 43,
            request: Request::PortsLocal(PortsQuery {
                app_ids: vec![],
                kind: None,
                search: String::new(),
                sort: vec![],
                page: PageRequest {
                    limit: 200,
                    cursor: None,
                },
            }),
        }) {
            self.ports = page.rows;
        }

        if let ServerMessage::Response {
            outcome: Outcome::Ok(Reply::Settings(settings)),
            ..
        } = backend.handle(ClientMessage {
            protocol_version: PROTOCOL_VERSION,
            request_id: 44,
            request: Request::SettingsGet,
        }) {
            self.service_settings = Some(settings);
        }

        if let ServerMessage::Response {
            outcome: Outcome::Ok(Reply::Devices(page)),
            ..
        } = backend.handle(ClientMessage {
            protocol_version: PROTOCOL_VERSION,
            request_id: 5,
            request: Request::DevicesList(DevicesQuery {
                networks: NetworkSelection::AllEligible {},
                presence: None,
                search: String::new(),
                sort: vec![],
                page: PageRequest {
                    limit: 100,
                    cursor: None,
                },
            }),
        }) {
            self.devices = page.rows;
        }

        if let ServerMessage::Response {
            outcome: Outcome::Ok(Reply::Notifications(snap)),
            ..
        } = backend.handle(ClientMessage {
            protocol_version: PROTOCOL_VERSION,
            request_id: 6,
            request: Request::NotificationsList(NotificationsQuery {
                unread_only: false,
                kinds: vec![],
                page: PageRequest {
                    limit: 100,
                    cursor: None,
                },
            }),
        }) {
            self.unread_notifications = snap.unread_count;
            self.notifications = snap.page.rows;
        }

        if let ServerMessage::Response {
            outcome: Outcome::Ok(Reply::Diagnostics(diag)),
            ..
        } = backend.handle(ClientMessage {
            protocol_version: PROTOCOL_VERSION,
            request_id: 7,
            request: Request::DiagnosticsSnapshot,
        }) {
            self.diagnostics = Some(diag);
        }

        if let ServerMessage::Response {
            outcome: Outcome::Ok(Reply::Srum(srum)),
            ..
        } = backend.handle(ClientMessage {
            protocol_version: PROTOCOL_VERSION,
            request_id: 8,
            request: Request::SrumStatus,
        }) {
            self.srum_status = Some(srum);
        }
    }

    pub fn handle_mock(&mut self, request: Request) -> Outcome {
        let Some(backend) = self.backend.as_mut() else {
            return Outcome::Error(ApiError {
                code: ErrorCode::SourceUnavailable,
                message: "未连接到 NetFacetService".into(),
                native_code: None,
                related_job_id: None,
            });
        };
        match backend.handle(ClientMessage {
            protocol_version: PROTOCOL_VERSION,
            request_id: 99,
            request,
        }) {
            ServerMessage::Response { outcome, .. } => outcome,
            _ => Outcome::Error(ApiError {
                code: ErrorCode::Internal,
                message: "MockBackend 返回非响应消息".into(),
                native_code: None,
                related_job_id: None,
            }),
        }
    }

    pub fn record_app_identities(&mut self, rows: &[AppRow]) {
        for r in rows {
            self.known_app_identities
                .insert(r.app.id, r.app.clone());
        }
    }

    pub fn app_identities_map(&self) -> HashMap<Id, AppIdentity> {
        let mut map = self.known_app_identities.clone();
        for r in &self.apps {
            map.insert(r.app.id, r.app.clone());
        }
        if let Some(proxy_rows) = &self.apps_proxy_rows {
            for r in proxy_rows {
                map.insert(r.app.id, r.app.clone());
            }
        }
        map
    }

    pub fn app_names_map(&self) -> HashMap<Id, String> {
        self.app_identities_map()
            .into_iter()
            .map(|(id, app)| (id, app.display_name))
            .collect()
    }

    /// Explicitly clears all cached Overview, History, and Apps snapshots whose
    /// denominators or attribution depend on effective SSOT rules so stale snapshots are NEVER
    /// mixed with updated rule labels even when no live subscription is active.
    pub fn invalidate_rule_dependent_snapshots(&mut self) {
        self.overview_trend = None;
        self.overview_trend_key = None;
        self.overview_composition = None;
        self.overview_composition_key = None;
        self.overview_pending_key = None;
        self.overview_pending_parts = 0;
        self.overview_error = None;
        self.clear_detail_hosts();
        if self
            .live_ring_stream_key
            .as_ref()
            .is_some_and(|k| k.rule_revision < self.rule_revision)
            || self
                .live_active_subscription
                .as_ref()
                .is_some_and(|a| a.key.rule_revision < self.rule_revision)
        {
            self.release_live_snapshot();
        }
        self.history_sections.clear_all();
        self.history_section_loading.clear();
        self.history_section_errors.clear();
        self.history_trend = None;
        self.history_composition = None;
        self.history_calendar = None;
        self.history_staging_trend = None;
        self.history_staging_composition = None;
        self.history_staging_calendar = None;
        self.history_pending_parts = 0;
        self.history_loading = false;
        self.history_error = None;
        self.history_fetched_at = None;
        self.apps_bind_key = None;
        self.apps_loading = false;
        self.apps_proxy_loading = false;
        self.apps_proxy_rows = None;
        self.apps_proxy_bind_key = None;
        self.apps_proxy_error = None;
        self.apps_app_truncated_rows = None;
        self.apps_proxy_truncated_rows = None;
    }

    pub fn device_names_map(&self) -> HashMap<Id, String> {
        self.devices
            .iter()
            .map(|d| (d.id, d.label.clone()))
            .collect()
    }

    pub fn patch_apps_rule(
        &mut self,
        app_ids: Vec<Id>,
        patch: RulePatch,
        query: &QueryState,
    ) -> Result<(), ApiError> {
        let Some(backend) = self.backend.as_mut() else {
            return Err(ApiError {
                code: ErrorCode::SourceUnavailable,
                message: "未连接到 NetFacetService".into(),
                native_code: None,
                related_job_id: None,
            });
        };
        match backend.handle(ClientMessage {
            protocol_version: PROTOCOL_VERSION,
            request_id: 99,
            request: Request::RulesPatchApps {
                app_ids,
                patch,
                expected_revision: self.rule_revision,
            },
        }) {
            ServerMessage::Response {
                outcome: Outcome::Ok(Reply::Mutation(m)),
                ..
            } => {
                self.rule_revision = m.revision;
                self.refresh_all(query);
                Ok(())
            }
            ServerMessage::Response {
                outcome: Outcome::Error(err),
                ..
            } => Err(err),
            _ => Ok(()),
        }
    }

    /// Executes an on-demand `connections.route` query against the in-process `DemoMock` backend.
    pub fn fetch_demo_connection_route(
        &mut self,
        connection_id: u64,
    ) -> Result<ConnectionRoute, String> {
        let Some(backend) = self.backend.as_mut() else {
            return Err("演示后端不可用".into());
        };
        match backend.handle(ClientMessage {
            protocol_version: PROTOCOL_VERSION,
            request_id: 901,
            request: Request::ConnectionRoute {
                connection_id,
                service_epoch: "mock-epoch-1".into(),
            },
        }) {
            ServerMessage::Response {
                outcome: Outcome::Ok(Reply::ConnectionRoute(route)),
                ..
            } => Ok(route),
            ServerMessage::Response {
                outcome: Outcome::Error(err),
                ..
            } => Err(match err.code {
                ErrorCode::QueryExpired => "服务会话已更新，请刷新实时连接后重试".into(),
                ErrorCode::SourceUnavailable => "该连接快照已过期或连接已关闭，请刷新后重试".into(),
                _ => err.message,
            }),
            _ => Err("连接追溯响应异常".into()),
        }
    }
}

/// Composite four-layer holder owned by the root GPUI `NetFacetApp` Entity.
pub struct NetFacetViewModel {
    pub prefs: Preferences,
    pub query: QueryState,
    pub view: ViewState,
    pub data: DataSnapshot,
}

impl NetFacetViewModel {
    pub fn new() -> Self {
        Self::with_preferences(Preferences::default())
    }

    pub fn with_preferences(prefs: Preferences) -> Self {
        Self::with_preferences_and_mode(prefs, BackendMode::DemoMock)
    }

    pub fn with_preferences_and_mode(prefs: Preferences, mode: BackendMode) -> Self {
        let mut query = QueryState::default();
        let view = ViewState::new(
            prefs.default_wave_window_secs,
            prefs.sidebar_width,
            prefs.detail_width,
        );
        let data = match mode {
            BackendMode::DemoMock => DataSnapshot::from_mock(),
            BackendMode::LiveService => {
                let d = DataSnapshot::live_connecting();
                // Align default history range to real current UTC date in live mode.
                let today = unix_ms_to_yyyymmdd_utc(d.now_ms);
                let week_ago = unix_ms_to_yyyymmdd_utc(d.now_ms - 6 * 86_400_000);
                query.history_from_day = week_ago;
                query.history_to_day = today;
                query.overview_scope = prefs.default_scope;
                query.history_scope = prefs.default_scope;
                d
            }
        };
        Self {
            prefs,
            query,
            view,
            data,
        }
    }
}

fn unix_ms_to_yyyymmdd_utc(ms: i64) -> i32 {
    // Howard Hinnant civil-from-days algorithm
    let z = ms.div_euclid(86_400_000) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (y + if m <= 2 { 1 } else { 0 }) as i32;
    year * 10_000 + (m as i32) * 100 + (d as i32)
}

pub fn make_detail_source_ctx(
    period: DateSelection,
    tz: Option<&crate::timezone::HistoryTimeZone>,
    now_ms: i64,
    is_live: bool,
    net_label: &str,
) -> DetailSourceContext {
    let today_day = tz
        .and_then(|t| t.utc_ms_to_local_day(now_ms).ok())
        .or_else(|| (!is_live).then(|| unix_ms_to_yyyymmdd_utc(now_ms)));
    let range = period
        .resolve_utc(tz, now_ms, is_live)
        .unwrap_or_else(|_| period.demo_range_ms(now_ms));
    DetailSourceContext {
        period_label: period.label(today_day),
        from_unix: range.start_ms / 1000,
        to_unix: range.end_ms / 1000,
        network_label: net_label.to_string(),
    }
}

/// Returns the service's current civil date (`YYYYMMDD`) in `Hello.history_time_zone` when known,
/// or Demo UTC date in DemoMock mode. Returns `None` in LiveService mode if timezone is unknown
/// (never falls back to guessing).
pub fn current_service_today_day(vm: &NetFacetViewModel) -> Option<i32> {
    if vm.data.mode == BackendMode::LiveService {
        vm.data
            .history_timezone
            .as_ref()
            .and_then(|tz| tz.utc_ms_to_local_day(vm.data.now_ms).ok())
    } else {
        Some(unix_ms_to_yyyymmdd_utc(vm.data.now_ms))
    }
}

pub fn row_key_for_app_row(row: &AppRow) -> LogicRowKey {
    match &row.key {
        RowKey::App(id) => LogicRowKey::App(*id),
        RowKey::Process(pk) => LogicRowKey::Process {
            app_id: row.app.id,
            pid: pk.pid,
            start_time_utc: pk.start_time_utc,
        },
        RowKey::Interface(id) => LogicRowKey::App(*id),
    }
}

pub fn detail_target_for_app(row: &AppRow) -> DetailTarget {
    match &row.key {
        RowKey::Process(pk) => DetailTarget::Process {
            app_id: row.app.id,
            pid: pk.pid,
            start_time_utc: pk.start_time_utc,
        },
        _ => DetailTarget::App { app_id: row.app.id },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_preferences_follow_system_without_overriding_explicit_choices() {
        let defaults = Preferences::default();
        assert!(defaults.follow_system_theme);
        assert_eq!(defaults.effective_theme(ThemeMode::Light), ThemeMode::Light);
        assert_eq!(defaults.effective_theme(ThemeMode::Dark), ThemeMode::Dark);
        let explicit = Preferences::from_json(r#"{"theme":"Dark","follow_system_theme":false}"#).unwrap();
        assert!(!explicit.follow_system_theme);
        assert_eq!(explicit.effective_theme(ThemeMode::Light), ThemeMode::Dark);
    }
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "netfacet_state_{tag}_{}_{}",
            std::process::id(),
            n
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn save_to_path_aborts_and_preserves_corrupt_original_when_backup_fails() {
        let dir = temp_dir("backup_fail");
        let prefs_path = dir.join("prefs.json");
        let backup_blocker = dir.join("prefs.json.corrupt");
        let corrupt_content = "{ broken json payload";
        std::fs::write(&prefs_path, corrupt_content).unwrap();
        // Blocking backup path with a directory guarantees std::fs::copy fails cleanly.
        std::fs::create_dir(&backup_blocker).unwrap();

        let prefs = Preferences::default();
        let err = prefs.save_to_path(&prefs_path, true).unwrap_err();
        assert!(err.contains("备份"), "unexpected error: {err}");
        assert_eq!(
            std::fs::read_to_string(&prefs_path).unwrap(),
            corrupt_content,
            "original corrupt prefs.json MUST remain untouched when backup fails"
        );
        assert!(
            !dir.join(".prefs.json.tmp").exists(),
            "no temp file should be left behind"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_to_path_fails_cleanly_without_direct_write_when_atomic_rename_fails() {
        let dir = temp_dir("rename_fail");
        // Make target path itself a non-empty directory so atomic rename MUST fail.
        let target = dir.join("prefs.json");
        std::fs::create_dir(&target).unwrap();
        let marker = target.join("keep.txt");
        std::fs::write(&marker, "untouched").unwrap();

        let prefs = Preferences::default();
        let err = prefs.save_to_path(&target, false).unwrap_err();
        assert!(err.contains("原子替换"), "unexpected error: {err}");
        assert!(
            !dir.join(".prefs.json.tmp").exists(),
            "failed atomic rename MUST clean up temp file"
        );
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "untouched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_stacked_overview_layout_migrates_without_overview_widgets_and_preserves_other_prefs() {
        let legacy_stacked_json = r#"{
            "theme": "Light",
            "follow_system_theme": false,
            "accent": "Teal",
            "rate_unit": "BitsPerSec",
            "size_base": "Si1000",
            "overview_layout": "Stacked",
            "sidebar_width": 234.0
        }"#;
        let parsed = Preferences::from_json(legacy_stacked_json).expect("legacy stacked prefs");
        assert_eq!(parsed.overview_layout, OverviewLayout::Stacked);
        let live = parsed
            .overview_widgets
            .widgets
            .iter()
            .find(|w| w.id == OverviewWidgetId::LiveChart)
            .unwrap();
        let trend = parsed
            .overview_widgets
            .widgets
            .iter()
            .find(|w| w.id == OverviewWidgetId::PeriodTrend)
            .unwrap();
        assert_eq!(live.col_span, 12, "legacy Stacked must migrate LiveChart to span 12");
        assert_eq!(trend.col_span, 12, "legacy Stacked must migrate PeriodTrend to span 12");
        // Unrelated prefs must be strictly preserved
        assert_eq!(parsed.theme, ThemeMode::Light);
        assert!(!parsed.follow_system_theme);
        assert_eq!(parsed.accent, AccentChoice::Teal);
        assert_eq!(parsed.rate_unit, RateUnit::BitsPerSec);
        assert_eq!(parsed.size_base, SizeBase::Si1000);
        assert!((parsed.sidebar_width - 234.0).abs() < 0.01);

        // When explicit `overview_widgets` IS present, it MUST take precedence over legacy `overview_layout`
        let explicit_widgets_json = r#"{
            "overview_layout": "Stacked",
            "overview_widgets": {
                "widgets": [
                    { "id": "KpiStrip", "col_span": 12, "height_px": 100.0 },
                    { "id": "LiveChart", "col_span": 8, "height_px": 244.0 },
                    { "id": "PeriodTrend", "col_span": 4, "height_px": 244.0 },
                    { "id": "AppRanking", "col_span": 8, "height_px": 296.0 },
                    { "id": "AppPie", "col_span": 4, "height_px": 296.0 }
                ]
            }
        }"#;
        let explicit = Preferences::from_json(explicit_widgets_json).expect("explicit widgets");
        let ex_live = explicit
            .overview_widgets
            .widgets
            .iter()
            .find(|w| w.id == OverviewWidgetId::LiveChart)
            .unwrap();
        let ex_trend = explicit
            .overview_widgets
            .widgets
            .iter()
            .find(|w| w.id == OverviewWidgetId::PeriodTrend)
            .unwrap();
        assert_eq!(ex_live.col_span, 8, "explicit overview_widgets must override legacy Stacked");
        assert_eq!(ex_trend.col_span, 4);
        assert_eq!(explicit.overview_layout, OverviewLayout::SideBySide);
    }

    #[test]
    fn overview_query_key_rolls_over_at_service_timezone_midnight_and_never_guesses_unknown_tz() {
        let mut data = DataSnapshot::live_connecting();
        let mut query = QueryState::default();
        query.overview_period = DateSelection::Preset(PeriodPreset::Today);

        // Unknown / missing service timezone in LiveService mode MUST return None (never guess!)
        data.history_timezone = None;
        // 2026-12-10 15:59:50 UTC == 2026-12-10 23:59:50 China Standard Time (UTC+8)
        let before_mid_1 = jiff::tz::TimeZone::UTC
            .to_timestamp(jiff::civil::date(2026, 12, 10).at(15, 59, 50, 0))
            .unwrap()
            .as_millisecond();
        let before_mid_2 = before_mid_1 + 8_000; // 23:59:58 CST (same civil day)
        let after_mid = before_mid_1 + 15_000; // 2026-12-11 00:00:05 CST (next civil day!)

        data.now_ms = before_mid_1;
        assert!(
            data.current_overview_query_key(&query).is_none(),
            "missing service timezone in LiveService must not fabricate an OverviewQueryKey"
        );

        data.history_timezone =
            Some(crate::timezone::HistoryTimeZone::named("China Standard Time").unwrap());
        data.now_ms = before_mid_1;
        let k1 = data
            .current_overview_query_key(&query)
            .expect("valid CST key before midnight");
        data.now_ms = before_mid_2;
        let k2 = data
            .current_overview_query_key(&query)
            .expect("valid CST key still same day");
        assert_eq!(
            k1, k2,
            "same service civil day must keep identical OverviewQueryKey (no per-tick requery)"
        );

        data.now_ms = after_mid;
        let k3 = data
            .current_overview_query_key(&query)
            .expect("valid CST key after midnight");
        assert_ne!(
            k1, k3,
            "crossing service TZ midnight must invalidate Preset(Today) OverviewQueryKey"
        );
        assert_eq!(
            k3.resolved_range.start_ms - k1.resolved_range.start_ms,
            86_400_000
        );

        // Custom range MUST stay completely stable across midnight rollover
        query.overview_period = DateSelection::custom(20261208, 20261209);
        data.now_ms = before_mid_1;
        let kc1 = data.current_overview_query_key(&query).unwrap();
        data.now_ms = after_mid;
        let kc2 = data.current_overview_query_key(&query).unwrap();
        assert_eq!(kc1, kc2, "Custom range OverviewQueryKey must stay immutable across midnight");
    }

    #[test]
    fn dashboard_reference_size_and_zoom_are_stable() {
        assert_eq!(Preferences::from_json("{}").unwrap().ui_scale.pct(), 100);
        let mut prefs = Preferences::default();
        assert_eq!(prefs.ui_scale.rem_px(), 17.6);
        let packed = prefs.overview_widgets.pack_rows(true);
        assert_eq!(packed.len(), 3);
        assert_eq!(packed[1][0].height_px, packed[1][1].height_px);
        assert_eq!(packed[2][0].height_px, packed[2][1].height_px);
        prefs.set_ui_scale(UiScale::new(110));
        let saved = Preferences::from_json(&prefs.to_json().unwrap()).unwrap();
        assert_eq!(saved.ui_scale.pct(), 110);
        assert_eq!(QueryState::default().history_breakdown_limit, Some(10));
    }

    #[test]
    fn legacy_font_scale_and_density_migrate_to_ui_scale_without_wiping_other_prefs() {
        let legacy_json = r#"{
            "theme": "Light",
            "follow_system_theme": false,
            "accent": "Purple",
            "font_scale": "Large",
            "density": "Compact",
            "monthly_limit_gb": 500,
            "rate_unit": "BitsPerSec",
            "close_to_tray": false
        }"#;
        let migrated = Preferences::from_json(legacy_json).expect("legacy prefs");
        assert_eq!(migrated.ui_scale.pct(), 105);
        assert_eq!(migrated.theme, ThemeMode::Light);
        assert!(!migrated.follow_system_theme);
        assert_eq!(migrated.accent, AccentChoice::Purple);
        assert_eq!(migrated.monthly_limit_gb, Some(500));
        assert_eq!(migrated.rate_unit, RateUnit::BitsPerSec);
        assert!(!migrated.close_to_tray);

        // Out-of-range persisted ui_scale_pct MUST be clamped safely inside [85, 115]
        let clamped_lo = Preferences::from_json(r#"{"ui_scale_pct": 20}"#).unwrap();
        assert_eq!(clamped_lo.ui_scale.pct(), UiScale::MIN_PCT);
        let clamped_hi = Preferences::from_json(r#"{"ui_scale_pct": 240}"#).unwrap();
        assert_eq!(clamped_hi.ui_scale.pct(), UiScale::MAX_PCT);
    }

    #[test]
    fn live_stream_same_key_merges_backfill_and_preserves_rate_none_as_gap() {
        let mut data = DataSnapshot::live_connecting();
        let mut live_view = LiveChartViewState::new(300);
        let key = LiveStreamKey {
            traffic: TrafficFilter {
                scope: Scope::App,
                networks: NetworkSelection::AllEligible {},
                app_ids: vec![],
                direction: Direction::Total,
            },
            include_per_app: false,
            include_per_network: false,
            overlay_proxy: false,
            sample_interval_ms: 1000,
            stream_epoch: "epoch-1".into(),
            rule_revision: 1,
        };
        data.begin_live_stream(key.clone(), 300);

        let mk_sample = |ts_ms: i64, rate: Option<(f64, f64)>, av: Availability| {
            netfacet_protocol::LiveSample {
                seq: (ts_ms / 1000) as u64,
                start_ms: ts_ms - 1000,
                ts_ms,
                elapsed_ms: 1000,
                scope_rates: vec![ScopeRate {
                    scope: Scope::App,
                    amount: Amount {
                        bytes: Bytes::default(),
                        availability: av,
                        quality_flags: 0,
                    },
                    rate: rate.map(|(rx, tx)| Rates {
                        rx_bytes_per_sec: rx,
                        tx_bytes_per_sec: tx,
                    }),
                }],
                per_app_rates: Vec::new(),
                per_network_rates: Vec::new(),
            }
        };

        // Initial recent samples [200s..202s]
        data.apply_protocol_live_sample(
            &mk_sample(200_000, Some((1000.0, 200.0)), Availability::Complete),
            Scope::App,
            false,
            &mut live_view,
        );
        data.apply_protocol_live_sample(
            &mk_sample(201_000, None, Availability::NoData),
            Scope::App,
            false,
            &mut live_view,
        );
        data.apply_protocol_live_sample(
            &mk_sample(202_000, Some((3000.0, 400.0)), Availability::Complete),
            Scope::App,
            false,
            &mut live_view,
        );

        // Window expansion (300s -> 900s) on the SAME stream key must NOT clear live_ring!
        data.begin_live_stream(key.clone(), 900);
        assert_eq!(data.live_ring.len(), 3);

        // Older bootstrap backfill arrives out-of-order + overlapping timestamp 200_000
        data.apply_protocol_live_sample(
            &mk_sample(150_000, Some((500.0, 100.0)), Availability::Complete),
            Scope::App,
            false,
            &mut live_view,
        );
        data.apply_protocol_live_sample(
            &mk_sample(200_000, Some((1200.0, 250.0)), Availability::Complete),
            Scope::App,
            false,
            &mut live_view,
        );

        let ts_list: Vec<i64> = data.live_ring.iter().map(|s| s.ts_ms).collect();
        assert_eq!(ts_list, vec![150_000, 200_000, 201_000, 202_000]);
        assert!((data.live_ring[1].down_bps - 1200.0).abs() < 1e-6);
        assert!(
            !data.live_ring[2].available,
            "rate=None / NoData must be preserved as unavailable gap, NEVER fake 0"
        );

        // Same key with smaller requested window preserves high-water subscribed window
        data.begin_live_stream(key.clone(), 300);
        assert_eq!(data.live_subscribed_window_secs, 900);
        assert_eq!(data.live_ring.len(), 4);

        // Changing stream_epoch (service restart) clears old epoch samples cleanly
        let next_epoch_key = LiveStreamKey {
            stream_epoch: "epoch-2".into(),
            ..key.clone()
        };
        data.begin_live_stream(next_epoch_key, 300);
        assert!(data.live_ring.is_empty());
        assert_eq!(data.live_subscribed_window_secs, 300);

        // Repopulate then verify changing scope also clears incompatible samples cleanly
        data.apply_protocol_live_sample(
            &mk_sample(205_000, Some((1000.0, 200.0)), Availability::Complete),
            Scope::App,
            false,
            &mut live_view,
        );
        assert_eq!(data.live_ring.len(), 1);
        let diff_key = LiveStreamKey {
            traffic: TrafficFilter {
                scope: Scope::Physical,
                ..key.traffic.clone()
            },
            ..key.clone()
        };
        data.begin_live_stream(diff_key, 300);
        assert!(data.live_ring.is_empty());

        // Same stream_epoch with incremented rule_revision MUST clear old ring and reset high-water window!
        data.begin_live_stream(key.clone(), 900);
        data.apply_protocol_live_sample(
            &mk_sample(205_000, Some((1000.0, 200.0)), Availability::Complete),
            Scope::App,
            false,
            &mut live_view,
        );
        assert_eq!(data.live_ring.len(), 1);
        assert_eq!(data.live_subscribed_window_secs, 900);
        let next_rule_key = LiveStreamKey {
            rule_revision: 2,
            ..key.clone()
        };
        data.begin_live_stream(next_rule_key, 300);
        assert!(
            data.live_ring.is_empty(),
            "same-epoch rule_revision change must clear old-rule ring"
        );
        assert_eq!(
            data.live_subscribed_window_secs, 300,
            "rule_revision change must reset high-water window"
        );

        // Changing networks / app_ids / direction also clears incompatible samples cleanly
        data.begin_live_stream(key.clone(), 300);
        data.apply_protocol_live_sample(
            &mk_sample(210_000, Some((1000.0, 200.0)), Availability::Complete),
            Scope::App,
            false,
            &mut live_view,
        );
        let diff_net_key = LiveStreamKey {
            traffic: TrafficFilter {
                networks: NetworkSelection::Selected {
                    ids: vec![7],
                    include_unknown: false,
                },
                ..key.traffic.clone()
            },
            ..key.clone()
        };
        data.begin_live_stream(diff_net_key, 300);
        assert!(data.live_ring.is_empty());

        data.begin_live_stream(key.clone(), 300);
        data.apply_protocol_live_sample(
            &mk_sample(211_000, Some((1000.0, 200.0)), Availability::Complete),
            Scope::App,
            false,
            &mut live_view,
        );
        let diff_dir_key = LiveStreamKey {
            traffic: TrafficFilter {
                direction: Direction::Upload,
                ..key.traffic.clone()
            },
            ..key
        };
        data.begin_live_stream(diff_dir_key, 300);
        assert!(data.live_ring.is_empty());
    }

    #[test]
    fn overview_range_includes_today_distinguishes_today_from_historical_dates() {
        let mut data = DataSnapshot::live_connecting();
        data.history_timezone = Some(
            crate::timezone::HistoryTimeZone::named("China Standard Time").unwrap(),
        );
        // 2026-12-11 10:00:00 CST == 2026-12-11 02:00:00 UTC
        data.now_ms = jiff::tz::TimeZone::UTC
            .to_timestamp(jiff::civil::date(2026, 12, 11).at(2, 0, 0, 0))
            .unwrap()
            .as_millisecond();

        assert!(data.overview_range_includes_today(DateSelection::Preset(PeriodPreset::Today)));
        assert!(data.overview_range_includes_today(DateSelection::Preset(PeriodPreset::Last7Days)));
        assert!(data.overview_range_includes_today(DateSelection::Preset(PeriodPreset::ThisMonth)));
        assert!(data.overview_range_includes_today(DateSelection::custom(20261209, 20261211)));
        assert!(data.overview_range_includes_today(DateSelection::custom(20261211, 20261211)));

        assert!(!data.overview_range_includes_today(DateSelection::Preset(PeriodPreset::Yesterday)));
        assert!(!data.overview_range_includes_today(DateSelection::custom(20261208, 20261210)));
        assert!(!data.overview_range_includes_today(DateSelection::custom(20261212, 20261213)));
    }
}
