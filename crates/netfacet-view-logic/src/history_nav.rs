//! History analytics drilldown stack, auto-granularity derivation, week-start alignment,
//! deterministic bottom-up hourly aggregation, proportional treemap geometry,
//! and single-source `HistoryDataset` consistency across summary, trend, breakdown, calendar,
//! treemap, table, and CSV export.

use std::collections::{BTreeMap, HashSet};

use netfacet_protocol::{
    AdapterClass, AppRow, DataSource, Direction, GroupBy, Id, NetworkIdentity, NetworkRow,
    NetworkSelection, Scope, SortField, TimeRange,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeekStart {
    Monday,
    Sunday,
    Saturday,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Granularity {
    Auto,
    Hour,
    Day,
    Week,
    Month,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HistoryView {
    Trend,
    Breakdown,
    Calendar,
    Treemap,
    Table,
}

/// Complete history query state snapshot pushed onto the drilldown stack and restored losslessly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryQuerySnapshot {
    pub from_day: i32, // YYYYMMDD
    pub to_day: i32,   // YYYYMMDD
    pub exact_hours: Option<(u8, u8)>,
    pub exact_interval: Option<TimeRange>,
    pub daily_window: Option<(u8, u8)>,
    pub direction: Direction,
    pub scope: Scope,
    pub source: DataSource,
    pub networks: NetworkSelection,
    pub granularity: Granularity,
    pub view: HistoryView,
    pub trend_line: bool,
    pub breakdown_limit: Option<usize>,
    pub breakdown_sort: Direction,
    pub table_group_by: GroupBy,
    pub table_sort_field: SortField,
    pub table_sort_desc: bool,
    pub drill_app_id: Option<i64>,
    pub treemap_levels: Vec<usize>,
}

#[derive(Debug, Clone, Default)]
pub struct HistoryDrillStack {
    entries: Vec<HistoryQuerySnapshot>,
}

impl HistoryDrillStack {
    pub fn push(&mut self, snap: HistoryQuerySnapshot) {
        self.entries.push(snap);
    }

    pub fn pop(&mut self) -> Option<HistoryQuerySnapshot> {
        self.entries.pop()
    }

    pub fn depth(&self) -> usize {
        self.entries.len()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

pub fn resolve_granularity(mode: Granularity, span_days: u32) -> Granularity {
    match mode {
        Granularity::Auto => {
            if span_days <= 3 {
                Granularity::Hour
            } else if span_days <= 90 {
                Granularity::Day
            } else if span_days <= 365 {
                Granularity::Week
            } else {
                Granularity::Month
            }
        }
        other => other,
    }
}

/// Checks if `hour` (`0..=23`) falls inside a daily window `[from, to)`, supporting cross-midnight (e.g. 22..6).
pub fn hour_in_daily_window(hour: u8, from: u8, to: u8) -> bool {
    if from == to {
        return true;
    }
    if from < to {
        hour >= from && hour < to
    } else {
        hour >= from || hour < to
    }
}

/// Checks if `hour` (`0..=23`) falls inside a continuous exact hour range `[from, to)` on a single day.
pub fn hour_in_exact_range(hour: u8, from: u8, to: u8) -> bool {
    if from >= to {
        return hour == from;
    }
    hour >= from && hour < to
}

/// Validates a continuous exact start/end hour window over `[from_day, to_day]`:
/// - `from_hour` is the start hour on `from_day` (`0..=23`)
/// - `to_hour` is the end hour on `to_day` (`0..=24`, where `24` = end of `to_day`)
/// - On a single day (`from_day == to_day`), `from_hour < to_hour` is strictly required.
/// - Across multiple days (`from_day < to_day`), any `from_hour <= 23` and `to_hour <= 24`
///   forms a continuous span `[from_day from_hour:00, to_day to_hour:00)`.
pub fn validate_exact_hours(
    from_day: i32,
    to_day: i32,
    from_hour: u8,
    to_hour: u8,
) -> Result<(u8, u8), String> {
    if from_hour > 23 {
        return Err("开始小时必须在 0~23 之间".into());
    }
    if to_hour > 24 {
        return Err("结束小时必须在 0~24 之间".into());
    }
    let (lo, hi) = if from_day <= to_day {
        (from_day, to_day)
    } else {
        (to_day, from_day)
    };
    if lo == hi && from_hour >= to_hour {
        return Err(
            "同一日期内连续起止小时必须满足 开始小时 < 结束小时（0~23 至 1~24）；如需跨午夜每天重复，请使用「每日时段」"
                .into(),
        );
    }
    Ok((from_hour, to_hour))
}

/// Parses and validates string hour inputs (e.g. `"9"`, `"09:00"`, `"24"`) for continuous exact hours.
pub fn parse_and_validate_exact_hours(
    from_day: i32,
    to_day: i32,
    from_raw: &str,
    to_raw: &str,
) -> Result<(u8, u8), String> {
    let f = parse_hour_token(from_raw, "开始小时")?;
    let t = parse_hour_token(to_raw, "结束小时")?;
    validate_exact_hours(from_day, to_day, f, t)
}

/// Validates a recurring daily hours window `[from_hour, to_hour)` matching `netfacet-core`:
/// - `from_hour <= 23`, `to_hour <= 24`, `from_hour != to_hour`.
/// - Supports cross-midnight recurring windows when `from_hour > to_hour` (e.g. `22..6`).
pub fn validate_daily_hours(from_hour: u8, to_hour: u8) -> Result<(u8, u8), String> {
    if from_hour > 23 {
        return Err("每日开始小时必须在 0~23 之间".into());
    }
    if to_hour > 24 {
        return Err("每日结束小时必须在 0~24 之间".into());
    }
    if from_hour == to_hour {
        return Err("每日开始与结束小时不能相同".into());
    }
    Ok((from_hour, to_hour))
}

/// Parses and validates string hour inputs for recurring daily hours (including cross-midnight).
pub fn parse_and_validate_daily_hours(from_raw: &str, to_raw: &str) -> Result<(u8, u8), String> {
    let f = parse_hour_token(from_raw, "开始小时")?;
    let t = parse_hour_token(to_raw, "结束小时")?;
    validate_daily_hours(f, t)
}

fn parse_hour_token(raw: &str, field_name: &str) -> Result<u8, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("请输入{field_name}"));
    }
    let hour_part = if let Some((h, m)) = trimmed.split_once(':') {
        if m.trim() != "00" {
            return Err(format!("{field_name}仅支持整点（例如 08 或 08:00）"));
        }
        h.trim()
    } else {
        trimmed
    };
    hour_part
        .parse::<u8>()
        .map_err(|_| format!("{field_name}格式无效：{trimmed}（请输入 0~24 的整数）"))
}

/// Offset (`0..=6`) of a weekday (`0=Sun..=6=Sat`) relative to the configured `WeekStart`.
pub fn weekday_offset(dow_sun0: u8, week_start: WeekStart) -> u8 {
    let start = match week_start {
        WeekStart::Sunday => 0,
        WeekStart::Monday => 1,
        WeekStart::Saturday => 6,
    };
    (dow_sun0 + 7 - start) % 7
}

pub fn yyyymmdd_to_ymd(day: i32) -> (i32, u8, u8) {
    let y = day / 10_000;
    let m = ((day / 100) % 100).clamp(1, 12) as u8;
    let d = (day % 100).clamp(1, days_in_month(y, m) as i32) as u8;
    (y, m, d)
}

pub fn ymd_to_yyyymmdd(year: i32, month: u8, day: u8) -> i32 {
    year * 10_000 + (month as i32) * 100 + (day as i32)
}

pub fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

pub fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Returns `0 = Sunday ..= 6 = Saturday` using Sakamoto's algorithm.
pub fn day_of_week_sun0(year: i32, month: u8, day: u8) -> u8 {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if month < 3 { year - 1 } else { year };
    let m = (month as usize).saturating_sub(1).min(11);
    ((y + y / 4 - y / 100 + y / 400 + T[m] + day as i32).rem_euclid(7)) as u8
}

/// Converts a civil date to a continuous day ordinal (days since 1970-01-01, Howard Hinnant's algorithm).
pub fn ymd_to_ordinal(year: i32, month: u8, day: u8) -> i64 {
    let y = year as i64 - if month <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400) as u64;
    let m = month as u64;
    let d = day as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// Converts a continuous day ordinal (days since 1970-01-01) back to civil `(year, month, day)`.
pub fn ordinal_to_ymd(ordinal: i64) -> (i32, u8, u8) {
    let z = ordinal + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u8;
    let year = (y + if m <= 2 { 1 } else { 0 }) as i32;
    (year, m, d)
}

/// Shifts a `YYYYMMDD` date by `delta` calendar days.
pub fn add_days(day: i32, delta: i64) -> i32 {
    let (y, m, d) = yyyymmdd_to_ymd(day);
    let ord = ymd_to_ordinal(y, m, d).saturating_add(delta);
    let (ny, nm, nd) = ordinal_to_ymd(ord);
    ymd_to_yyyymmdd(ny, nm, nd)
}

pub fn enumerate_days(from_day: i32, to_day: i32) -> Vec<i32> {
    let (lo, hi) = if from_day <= to_day {
        (from_day, to_day)
    } else {
        (to_day, from_day)
    };
    let (mut y, mut m, mut d) = yyyymmdd_to_ymd(lo);
    let mut out = Vec::new();
    for _ in 0..2000 {
        let cur = ymd_to_yyyymmdd(y, m, d);
        out.push(cur);
        if cur >= hi {
            break;
        }
        d += 1;
        if d > days_in_month(y, m) {
            d = 1;
            m += 1;
            if m > 12 {
                m = 1;
                y += 1;
            }
        }
    }
    out
}

/// Enumerates every `(year, month)` covered by `[from_day, to_day]` inclusive.
pub fn enumerate_months(from_day: i32, to_day: i32) -> Vec<(i32, u8)> {
    let (lo, hi) = if from_day <= to_day {
        (from_day, to_day)
    } else {
        (to_day, from_day)
    };
    let (mut y, mut m, _) = yyyymmdd_to_ymd(lo);
    let (hi_y, hi_m, _) = yyyymmdd_to_ymd(hi);
    let mut out = Vec::new();
    for _ in 0..120 {
        out.push((y, m));
        if y > hi_y || (y == hi_y && m >= hi_m) {
            break;
        }
        m += 1;
        if m > 12 {
            m = 1;
            y += 1;
        }
    }
    out
}

pub fn directional_bytes(rx: u64, tx: u64, direction: Direction) -> u64 {
    match direction {
        Direction::Total => rx.saturating_add(tx),
        Direction::Download => rx,
        Direction::Upload => tx,
    }
}

/// Returns whether a network row is eligible for selection under `scope`.
pub fn is_network_eligible_for_scope(scope: Scope, net: &NetworkRow) -> bool {
    match (&scope, &net.identity) {
        (
            Scope::Physical,
            NetworkIdentity::Adapter {
                class: AdapterClass::Virtual,
                ..
            },
        ) => false,
        (
            Scope::Virtual,
            NetworkIdentity::Adapter {
                class: AdapterClass::Virtual,
                ..
            },
        ) => true,
        (Scope::Virtual, _) => false,
        _ => true,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryHourPoint {
    pub day: i32,
    pub hour: u8,
    pub label: String,
    pub rx: u64,
    pub tx: u64,
    pub has_data: bool,
}

impl HistoryHourPoint {
    pub fn value(&self, direction: Direction) -> u64 {
        directional_bytes(self.rx, self.tx, direction)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryDayPoint {
    pub day: i32,
    pub label: String,
    pub rx: u64,
    pub tx: u64,
    pub has_data: bool,
}

impl HistoryDayPoint {
    pub fn value(&self, direction: Direction) -> u64 {
        directional_bytes(self.rx, self.tx, direction)
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct CalendarStats {
    pub recorded_days: u32,
    pub total: u64,
    pub peak: Option<(i32, u64)>,
}

impl CalendarStats {
    pub fn from_days<'a>(days: impl Iterator<Item = &'a HistoryDayPoint>, direction: Direction) -> Self {
        let mut stats = Self::default();
        for point in days.filter(|point| point.has_data) {
            let bytes = point.value(direction);
            stats.recorded_days += 1;
            stats.total = stats.total.saturating_add(bytes);
            if bytes > 0 && stats.peak.is_none_or(|(day, peak)| {
                bytes > peak || (bytes == peak && point.day < day)
            }) {
                stats.peak = Some((point.day, bytes));
            }
        }
        stats
    }

    pub fn average(&self) -> Option<u64> {
        self.total.checked_div(u64::from(self.recorded_days))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryBucketKey {
    Hour {
        day: i32,
        hour: u8,
        /// Exact UTC interval when sourced from protocol (disambiguates DST repeated hours).
        utc_interval: Option<TimeRange>,
    },
    Day { day: i32 },
    Week { start_day: i32, end_day: i32 },
    Month { year: i32, month: u8, start_day: i32, end_day: i32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryTrendBucket {
    pub key: HistoryBucketKey,
    pub label: String,
    pub csv_key: String,
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
    pub utc_offset_minutes: Option<i32>,
    pub rx: u64,
    pub tx: u64,
    pub has_data: bool,
}

impl HistoryTrendBucket {
    pub fn value(&self, direction: Direction) -> u64 {
        directional_bytes(self.rx, self.tx, direction)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryBreakdownItem {
    pub entity_id: i64,
    pub label: String,
    pub rx: u64,
    pub tx: u64,
    pub is_interface: bool,
    pub is_other: bool,
}

impl HistoryBreakdownItem {
    pub fn value(&self, direction: Direction) -> u64 {
        directional_bytes(self.rx, self.tx, direction)
    }
}

/// Returns the service-compatible `Request::HistoryExport` CSV column list for each view & grain.
/// - `Trend` (`Hour` grain): preserves `local_label`, exact UTC `start_ms`, `end_ms`, `utc_offset_minutes`
///   to disambiguate DST transitions and repeated local hours.
/// - `Trend` (`Day`/`Week`/`Month`/`Auto`) & `Calendar`: preserves `local_label` + `start_ms`/`end_ms`.
/// - `Breakdown`/`Treemap`/`Table`: exports entity `label` + directional bytes + availability/quality.
pub fn history_export_columns(view: HistoryView, resolved_grain: Granularity) -> Vec<String> {
    match view {
        HistoryView::Trend if resolved_grain == Granularity::Hour => vec![
            "local_label".into(),
            "start_ms".into(),
            "end_ms".into(),
            "utc_offset_minutes".into(),
            "rx_bytes".into(),
            "tx_bytes".into(),
            "total_bytes".into(),
            "availability".into(),
            "quality_flags".into(),
        ],
        HistoryView::Trend | HistoryView::Calendar => vec![
            "local_label".into(),
            "start_ms".into(),
            "end_ms".into(),
            "rx_bytes".into(),
            "tx_bytes".into(),
            "total_bytes".into(),
            "availability".into(),
            "quality_flags".into(),
        ],
        HistoryView::Breakdown | HistoryView::Treemap | HistoryView::Table => vec![
            "label".into(),
            "rx_bytes".into(),
            "tx_bytes".into(),
            "total_bytes".into(),
            "availability".into(),
            "quality_flags".into(),
        ],
    }
}

/// Projects Breakdown items using the exact same TopN + explicit `Other` remainder bucket + sort
/// rule across on-screen Breakdown view and CSV export (never silently dropping truncated items).
pub fn project_breakdown_items(
    items: &[HistoryBreakdownItem],
    limit: Option<usize>,
    sort_dir: Direction,
    already_server_projected: bool,
) -> Vec<HistoryBreakdownItem> {
    if already_server_projected {
        return items.to_vec();
    }
    let mut existing_other: Option<HistoryBreakdownItem> = None;
    let mut normal: Vec<HistoryBreakdownItem> = Vec::with_capacity(items.len());
    for item in items {
        if item.is_other {
            if let Some(acc) = existing_other.as_mut() {
                acc.rx = acc.rx.saturating_add(item.rx);
                acc.tx = acc.tx.saturating_add(item.tx);
            } else {
                existing_other = Some(item.clone());
            }
        } else {
            normal.push(item.clone());
        }
    }
    normal.sort_by(|a, b| {
        b.value(sort_dir)
            .cmp(&a.value(sort_dir))
            .then_with(|| a.entity_id.cmp(&b.entity_id))
    });
    if let Some(lim) = limit {
        if normal.len() > lim {
            let mut rem_count = 0usize;
            for tail in normal.drain(lim..) {
                rem_count += 1;
                if let Some(acc) = existing_other.as_mut() {
                    acc.rx = acc.rx.saturating_add(tail.rx);
                    acc.tx = acc.tx.saturating_add(tail.tx);
                } else {
                    existing_other = Some(HistoryBreakdownItem {
                        entity_id: -3,
                        label: String::new(),
                        rx: tail.rx,
                        tx: tail.tx,
                        is_interface: tail.is_interface,
                        is_other: true,
                    });
                }
            }
            if let Some(acc) = existing_other.as_mut() {
                if acc.label.is_empty() {
                    acc.label = format!("其他（余量 {rem_count} 项）");
                } else if rem_count > 0 {
                    acc.label = format!("{} + 余量 {rem_count} 项", acc.label);
                }
            }
        }
    }
    if let Some(other) = existing_other {
        normal.push(other);
    }
    normal
}

/// Projects Table items using the exact same sort field/order across Table view and CSV export.
pub fn project_table_items(
    items: &[HistoryBreakdownItem],
    sort_field: SortField,
    sort_desc: bool,
    direction: Direction,
    already_server_projected: bool,
) -> Vec<HistoryBreakdownItem> {
    if already_server_projected {
        return items.to_vec();
    }
    let mut out = items.to_vec();
    out.sort_by(|a, b| {
        let ord = match sort_field {
            SortField::Name => a
                .label
                .to_ascii_lowercase()
                .cmp(&b.label.to_ascii_lowercase()),
            SortField::RxBytes => a.rx.cmp(&b.rx),
            SortField::TxBytes => a.tx.cmp(&b.tx),
            _ => a.value(direction).cmp(&b.value(direction)),
        };
        let ord = if sort_desc { ord.reverse() } else { ord };
        ord.then_with(|| a.entity_id.cmp(&b.entity_id))
    });
    out
}

/// Options controlling local CSV projection so DemoMock CSV matches the exact on-screen view.
#[derive(Debug, Clone, Copy)]
pub struct HistoryCsvOptions {
    pub breakdown_limit: Option<usize>,
    pub breakdown_sort: Direction,
    pub table_group_by: GroupBy,
    pub table_sort_field: SortField,
    pub table_sort_desc: bool,
    pub already_server_projected: bool,
}

impl Default for HistoryCsvOptions {
    fn default() -> Self {
        Self {
            breakdown_limit: None,
            breakdown_sort: Direction::Total,
            table_group_by: GroupBy::App,
            table_sort_field: SortField::TotalBytes,
            table_sort_desc: true,
            already_server_projected: false,
        }
    }
}

/// Normalized `[0.0, 1.0]` treemap tile rectangle whose area (`w * h`) is proportional to `bytes`.
#[derive(Debug, Clone, PartialEq)]
pub struct TreemapRect {
    pub entity_id: Option<i64>,
    pub label: String,
    pub bytes: u64,
    pub share: f64,
    pub is_interface: bool,
    pub is_remainder: bool,
    pub remainder_count: usize,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Parameters controlling `HistoryDataset::build`.
#[derive(Debug, Clone)]
pub struct HistoryDatasetQuery<'a> {
    pub from_day: i32,
    pub to_day: i32,
    pub exact_hours: Option<(u8, u8)>,
    pub daily_window: Option<(u8, u8)>,
    pub scope: Scope,
    pub direction: Direction,
    pub networks: &'a NetworkSelection,
    pub granularity: Granularity,
    pub week_start: WeekStart,
    pub drill_app_id: Option<i64>,
}

/// Deterministic hourly traffic weight for a given `(entity_id, network_id, day, hour)`.
/// Bottom-up truth for Mock mode — never guessed by dividing a real daily total!
fn deterministic_hourly_bytes(
    base_rx_per_day: u64,
    base_tx_per_day: u64,
    entity_id: i64,
    network_id: i64,
    day: i32,
    hour: u8,
) -> (u64, u64) {
    // Realistic diurnal curve across 0..=23 (quiet overnight, active morning/evening).
    const DIURNAL: [u64; 24] = [
        18, 12, 9, 8, 9, 14, 24, 38, 56, 74, 86, 82, 76, 80, 88, 92, 96, 105, 118, 132, 140, 126,
        92, 46,
    ];
    let diurnal = DIURNAL[hour as usize];
    let mix = ((day as u64)
        .wrapping_mul(2654435761)
        ^ (entity_id as u64).wrapping_mul(2246822519)
        ^ (network_id as u64).wrapping_mul(3266489917)
        ^ (hour as u64).wrapping_mul(668265263))
        % 41;
    let factor = diurnal + mix; // range 8..=180, average ~90
    let rx = base_rx_per_day.saturating_mul(factor) / 2400;
    let tx = base_tx_per_day.saturating_mul(factor + (hour as u64 % 7)) / 2400;
    (rx, tx)
}

/// Single consistent dataset driving Summary, Trend, Breakdown, Calendar, Treemap, Table, and CSV export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryDataset {
    pub from_day: i32,
    pub to_day: i32,
    pub scope: Scope,
    pub direction: Direction,
    pub resolved_granularity: Granularity,
    pub total_rx: u64,
    pub total_tx: u64,
    pub hours: Vec<HistoryHourPoint>,
    pub days: Vec<HistoryDayPoint>,
    pub trend_buckets: Vec<HistoryTrendBucket>,
    pub items: Vec<HistoryBreakdownItem>,
}

impl HistoryDataset {
    pub fn build(
        query: &HistoryDatasetQuery<'_>,
        apps: &[AppRow],
        networks_catalog: &[NetworkRow],
    ) -> Self {
        let day_list = enumerate_days(query.from_day, query.to_day);
        let span_days = day_list.len().max(1) as u32;
        let resolved_granularity = resolve_granularity(query.granularity, span_days);

        // Determine active network IDs matching scope & selection.
        let eligible_nets: Vec<&NetworkRow> = networks_catalog
            .iter()
            .filter(|n| is_network_eligible_for_scope(query.scope, n))
            .collect();
        let selected_net_ids: Vec<Id> = match query.networks {
            NetworkSelection::AllEligible {} => eligible_nets.iter().map(|n| n.id).collect(),
            NetworkSelection::Selected { ids, .. } => {
                let allowed: HashSet<Id> = eligible_nets.iter().map(|n| n.id).collect();
                ids.iter().copied().filter(|id| allowed.contains(id)).collect()
            }
        };
        let active_net_ids: Vec<Id> = if selected_net_ids.is_empty() && matches!(query.networks, NetworkSelection::AllEligible {}) {
            vec![10]
        } else {
            selected_net_ids
        };

        let empty_explicit_selection = matches!(
            query.networks,
            NetworkSelection::Selected {
                include_unknown: false,
                ..
            }
        ) && active_net_ids.is_empty();

        // Determine candidate entities (entity_id, label, base_rx_per_day, base_tx_per_day, is_interface, fixed_net_id).
        struct EntitySpec {
            id: i64,
            label: String,
            base_rx: u64,
            base_tx: u64,
            is_interface: bool,
            fixed_net_id: Option<Id>,
        }

        let entities: Vec<EntitySpec> = if empty_explicit_selection {
            Vec::new()
        } else {
            match query.scope {
            Scope::Physical => eligible_nets
                .iter()
                .filter(|n| {
                    matches!(
                        n.identity,
                        NetworkIdentity::Adapter {
                            class: AdapterClass::Physical,
                            ..
                        }
                    ) && active_net_ids.contains(&n.id)
                })
                .enumerate()
                .map(|(ix, net)| EntitySpec {
                    id: net.id,
                    label: net.name.clone(),
                    base_rx: 4_800_000_000_u64.saturating_sub(ix as u64 * 900_000_000),
                    base_tx: 640_000_000_u64.saturating_sub(ix as u64 * 120_000_000),
                    is_interface: true,
                    fixed_net_id: Some(net.id),
                })
                .collect(),
            Scope::Virtual => eligible_nets
                .iter()
                .filter(|n| {
                    matches!(
                        n.identity,
                        NetworkIdentity::Adapter {
                            class: AdapterClass::Virtual,
                            ..
                        }
                    ) && active_net_ids.contains(&n.id)
                })
                .enumerate()
                .map(|(ix, net)| EntitySpec {
                    id: net.id,
                    label: net.name.clone(),
                    base_rx: 3_100_000_000_u64.saturating_sub(ix as u64 * 1_400_000_000),
                    base_tx: 420_000_000_u64.saturating_sub(ix as u64 * 180_000_000),
                    is_interface: true,
                    fixed_net_id: Some(net.id),
                })
                .collect(),
            Scope::Proxy => apps
                .iter()
                .filter(|a| a.rule.flags.is_proxy_core)
                .filter(|a| query.drill_app_id.is_none_or(|id| a.app.id == id))
                .map(|a| EntitySpec {
                    id: a.app.id,
                    label: a.app.display_name.clone(),
                    base_rx: a.total.bytes.rx,
                    base_tx: a.total.bytes.tx,
                    is_interface: false,
                    fixed_net_id: None,
                })
                .collect(),
            Scope::Lan => apps
                .iter()
                .filter(|a| !a.rule.flags.is_proxy_core && !a.rule.flags.exclude_from_app_total)
                .filter(|a| query.drill_app_id.is_none_or(|id| a.app.id == id))
                .map(|a| EntitySpec {
                    id: a.app.id,
                    label: a.app.display_name.clone(),
                    base_rx: a.total.bytes.rx / 8,
                    base_tx: a.total.bytes.tx / 6,
                    is_interface: false,
                    fixed_net_id: None,
                })
                .collect(),
            Scope::Unattributed => vec![EntitySpec {
                id: -1,
                label: "未归属流量".to_string(),
                base_rx: 120_000_000,
                base_tx: 35_000_000,
                is_interface: false,
                fixed_net_id: None,
            }],
            Scope::App => apps
                .iter()
                .filter(|a| !a.rule.flags.is_proxy_core && !a.rule.flags.exclude_from_app_total)
                .filter(|a| query.drill_app_id.is_none_or(|id| a.app.id == id))
                .map(|a| EntitySpec {
                    id: a.app.id,
                    label: a.app.display_name.clone(),
                    base_rx: a.total.bytes.rx,
                    base_tx: a.total.bytes.tx,
                    is_interface: false,
                    fixed_net_id: None,
                })
                .collect(),
        }
        };

        let mut entity_totals: Vec<(u64, u64)> = vec![(0, 0); entities.len()];
        let mut hours = Vec::with_capacity(day_list.len() * 24);
        let mut days = Vec::with_capacity(day_list.len());
        let multi_day = day_list.len() > 1;
        let net_divisor = eligible_nets.len().max(1) as u64;

        // Bottom-up aggregation from deterministic hourly records:
        // sum(hours) === sum(days) === sum(trend_buckets) === sum(items) === (total_rx, total_tx).
        let first_day = *day_list.first().unwrap_or(&query.from_day);
        let last_day = *day_list.last().unwrap_or(&query.to_day);
        for &day in &day_list {
            let (_, m, d) = yyyymmdd_to_ymd(day);
            // Day 20261202 simulates a NoData gap (unrecorded day) distinct from 0 B traffic.
            let day_has_data = day != 20261202;
            let mut day_rx = 0_u64;
            let mut day_tx = 0_u64;

            for hour in 0..24_u8 {
                if let Some((ef, et)) = query.exact_hours {
                    let included = if first_day == last_day {
                        hour_in_exact_range(hour, ef, et)
                    } else if day == first_day {
                        hour >= ef
                    } else if day == last_day {
                        hour < et
                    } else {
                        true
                    };
                    if !included {
                        continue;
                    }
                }
                if let Some((df, dt)) = query.daily_window {
                    if !hour_in_daily_window(hour, df, dt) {
                        continue;
                    }
                }

                let mut hour_rx = 0_u64;
                let mut hour_tx = 0_u64;
                if day_has_data && !active_net_ids.is_empty() {
                    for (e_ix, ent) in entities.iter().enumerate() {
                        let (erx, etx) = if let Some(net_id) = ent.fixed_net_id {
                            deterministic_hourly_bytes(
                                ent.base_rx,
                                ent.base_tx,
                                ent.id,
                                net_id,
                                day,
                                hour,
                            )
                        } else {
                            let mut srx = 0_u64;
                            let mut stx = 0_u64;
                            for &net_id in &active_net_ids {
                                let (nrx, ntx) = deterministic_hourly_bytes(
                                    ent.base_rx / net_divisor,
                                    ent.base_tx / net_divisor,
                                    ent.id,
                                    net_id,
                                    day,
                                    hour,
                                );
                                srx = srx.saturating_add(nrx);
                                stx = stx.saturating_add(ntx);
                            }
                            (srx, stx)
                        };
                        entity_totals[e_ix].0 = entity_totals[e_ix].0.saturating_add(erx);
                        entity_totals[e_ix].1 = entity_totals[e_ix].1.saturating_add(etx);
                        hour_rx = hour_rx.saturating_add(erx);
                        hour_tx = hour_tx.saturating_add(etx);
                    }
                }

                day_rx = day_rx.saturating_add(hour_rx);
                day_tx = day_tx.saturating_add(hour_tx);
                let label = if multi_day {
                    format!("{m:02}/{d:02} {hour:02}:00")
                } else {
                    format!("{hour:02}:00")
                };
                hours.push(HistoryHourPoint {
                    day,
                    hour,
                    label,
                    rx: hour_rx,
                    tx: hour_tx,
                    has_data: day_has_data,
                });
            }

            days.push(HistoryDayPoint {
                day,
                label: format!("{m:02}/{d:02}"),
                rx: day_rx,
                tx: day_tx,
                has_data: day_has_data,
            });
        }

        let mut items: Vec<HistoryBreakdownItem> = entities
            .into_iter()
            .zip(entity_totals)
            .map(|(ent, (rx, tx))| HistoryBreakdownItem {
                entity_id: ent.id,
                label: ent.label,
                rx,
                tx,
                is_interface: ent.is_interface,
                is_other: false,
            })
            .collect();
        items.sort_by(|a, b| {
            b.value(query.direction)
                .cmp(&a.value(query.direction))
                .then_with(|| a.entity_id.cmp(&b.entity_id))
        });

        let total_rx: u64 = items.iter().map(|i| i.rx).sum();
        let total_tx: u64 = items.iter().map(|i| i.tx).sum();

        let trend_buckets = build_trend_buckets(
            resolved_granularity,
            &hours,
            &days,
            query.week_start,
        );

        Self {
            from_day: *day_list.first().unwrap_or(&query.from_day),
            to_day: *day_list.last().unwrap_or(&query.to_day),
            scope: query.scope,
            direction: query.direction,
            resolved_granularity,
            total_rx,
            total_tx,
            hours,
            days,
            trend_buckets,
            items,
        }
    }

    pub fn shown_total(&self) -> u64 {
        directional_bytes(self.total_rx, self.total_tx, self.direction)
    }

    /// Constructs a `HistoryDataset` directly from real `netfacet-protocol` `HistoryResult` responses.
    /// Never synthesizes mock data and NEVER silently falls back to `from_day` on label parse failure:
    /// - `Grain::Month` parses real `"YYYY-MM"` labels and resolves exact `[start_day, end_day]` using
    ///   `row.interval` in the service's history time zone (when `utc_ms_to_local_day` is provided)
    ///   or the month's calendar bounds.
    /// - `Grain::Week` parses real `"YYYY-MM-DD"` week-start labels and resolves the full week span
    ///   (up to 7 days, bounded by `row.interval` in the service's history time zone when provided),
    ///   NEVER collapsing `end_day` to a single day.
    /// - `Grain::Hour` parses `"YYYY-MM-DD HH:MM[ ±HH:MM]"` and preserves `row.interval` to
    ///   disambiguate DST fall-back repeated hours.
    /// - Any malformed label returns `Err(String)` explicitly.
    #[allow(clippy::too_many_arguments)]
    pub fn from_protocol(
        from_day: i32,
        to_day: i32,
        scope: Scope,
        direction: Direction,
        trend: Option<&netfacet_protocol::HistoryResult>,
        composition: Option<&netfacet_protocol::HistoryResult>,
        calendar: Option<&netfacet_protocol::HistoryResult>,
        utc_ms_to_local_day: Option<&dyn Fn(i64) -> Option<i32>>,
    ) -> Result<Self, String> {
        use netfacet_protocol::{Availability, Grain, GroupKey};

        let (lo_day, hi_day) = if from_day <= to_day {
            (from_day, to_day)
        } else {
            (to_day, from_day)
        };

        let resolved_granularity = trend
            .map(|r| match r.resolved_grain {
                Grain::Auto => Granularity::Auto,
                Grain::Hour => Granularity::Hour,
                Grain::Day => Granularity::Day,
                Grain::Week => Granularity::Week,
                Grain::Month => Granularity::Month,
            })
            .unwrap_or(Granularity::Day);

        let parse_ymd_strict = |s: &str| -> Result<i32, String> {
            let trimmed = s.trim();
            if trimmed.len() != 10 {
                return Err(format!("非法日期标签 '{s}'（期望 YYYY-MM-DD）"));
            }
            let parts: Vec<&str> = trimmed.split('-').collect();
            if parts.len() != 3 || parts[0].len() != 4 || parts[1].len() != 2 || parts[2].len() != 2
            {
                return Err(format!("非法日期标签 '{s}'（期望 YYYY-MM-DD）"));
            }
            let y: i32 = parts[0]
                .parse()
                .map_err(|_| format!("非法年份 '{s}'"))?;
            let m: u8 = parts[1]
                .parse()
                .map_err(|_| format!("非法月份 '{s}'"))?;
            let d: u8 = parts[2]
                .parse()
                .map_err(|_| format!("非法日期 '{s}'"))?;
            if !(1..=9999).contains(&y) || !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m)
            {
                return Err(format!("日期超出有效范围 '{s}'"));
            }
            Ok(ymd_to_yyyymmdd(y, m, d))
        };

        let parse_ym_strict = |s: &str| -> Result<(i32, u8), String> {
            let trimmed = s.trim();
            if trimmed.len() != 7 {
                return Err(format!("非法按月标签 '{s}'（期望 YYYY-MM）"));
            }
            let parts: Vec<&str> = trimmed.split('-').collect();
            if parts.len() != 2 || parts[0].len() != 4 || parts[1].len() != 2 {
                return Err(format!("非法按月标签 '{s}'（期望 YYYY-MM）"));
            }
            let y: i32 = parts[0]
                .parse()
                .map_err(|_| format!("非法年份 '{s}'"))?;
            let m: u8 = parts[1]
                .parse()
                .map_err(|_| format!("非法月份 '{s}'"))?;
            if !(1..=9999).contains(&y) || !(1..=12).contains(&m) {
                return Err(format!("月份超出有效范围 '{s}'"));
            }
            Ok((y, m))
        };

        let parse_hour_strict = |s: &str| -> Result<(i32, u8), String> {
            let trimmed = s.trim();
            let mut split = trimmed.split(|c| c == ' ' || c == 'T');
            let date_part = split
                .next()
                .ok_or_else(|| format!("非法小时标签 '{s}'（缺少日期）"))?;
            let time_part = split
                .next()
                .ok_or_else(|| format!("非法小时标签 '{s}'（缺少时间）"))?;
            let day = parse_ymd_strict(date_part)?;
            let mut hm = time_part.split(':');
            let hour_str = hm
                .next()
                .ok_or_else(|| format!("非法小时标签 '{s}'（缺少小时）"))?;
            let min_str = hm
                .next()
                .ok_or_else(|| format!("非法小时标签 '{s}'（缺少分钟）"))?;
            if hour_str.len() != 2 || min_str.len() != 2 || hm.next().is_some() {
                return Err(format!("非法小时标签 '{s}'（期望 HH:MM）"));
            }
            let hour: u8 = hour_str
                .parse()
                .map_err(|_| format!("非法小时数值 '{s}'"))?;
            let minute: u8 = min_str
                .parse()
                .map_err(|_| format!("非法分钟数值 '{s}'"))?;
            if hour > 23 || minute > 59 {
                return Err(format!("小时或分钟超出有效范围 '{s}'"));
            }
            Ok((day, hour))
        };

        let interval_local_days = |interval: TimeRange| -> Option<(i32, i32)> {
            let resolver = utc_ms_to_local_day?;
            if interval.start_ms >= interval.end_ms {
                return None;
            }
            let s = resolver(interval.start_ms)?;
            let e = resolver(interval.end_ms.saturating_sub(1))?;
            (s <= e).then_some((s, e))
        };

        let is_present = |av: Availability| matches!(av, Availability::Complete | Availability::Partial);

        let mut trend_buckets = Vec::new();
        let mut hours = Vec::new();
        if let Some(res) = trend {
            for row in &res.page.rows {
                let has_data = is_present(row.amount.availability);
                let key = match resolved_granularity {
                    Granularity::Hour => {
                        let (day, hour) = parse_hour_strict(&row.local_label)?;
                        hours.push(HistoryHourPoint {
                            day,
                            hour,
                            label: row.local_label.clone(),
                            rx: row.amount.bytes.rx,
                            tx: row.amount.bytes.tx,
                            has_data,
                        });
                        HistoryBucketKey::Hour {
                            day,
                            hour,
                            utc_interval: (row.interval.start_ms < row.interval.end_ms)
                                .then_some(row.interval),
                        }
                    }
                    Granularity::Week => {
                        let week_start_day = parse_ymd_strict(&row.local_label)?;
                        let week_max_end = add_days(week_start_day, 6);
                        let (start_day, end_day) =
                            if let Some((iv_s, iv_e)) = interval_local_days(row.interval) {
                                if iv_s < week_start_day || iv_e > week_max_end {
                                    return Err(format!(
                                        "按周时间桶 '{}' 的 UTC 区间解析为 {iv_s}..={iv_e}，超出该周范围 {week_start_day}..={week_max_end}",
                                        row.local_label
                                    ));
                                }
                                (iv_s, iv_e)
                            } else {
                                let clamped_s = week_start_day.max(lo_day);
                                let clamped_e = week_max_end.min(hi_day);
                                if clamped_s <= clamped_e {
                                    (clamped_s, clamped_e)
                                } else {
                                    (week_start_day, week_max_end)
                                }
                            };
                        HistoryBucketKey::Week { start_day, end_day }
                    }
                    Granularity::Month => {
                        let (year, month) = parse_ym_strict(&row.local_label)?;
                        let month_start = ymd_to_yyyymmdd(year, month, 1);
                        let month_end = ymd_to_yyyymmdd(year, month, days_in_month(year, month));
                        let (start_day, end_day) =
                            if let Some((iv_s, iv_e)) = interval_local_days(row.interval) {
                                if iv_s < month_start || iv_e > month_end {
                                    return Err(format!(
                                        "按月时间桶 '{}' 的 UTC 区间解析为 {iv_s}..={iv_e}，超出该月范围 {month_start}..={month_end}",
                                        row.local_label
                                    ));
                                }
                                (iv_s, iv_e)
                            } else {
                                let clamped_s = month_start.max(lo_day);
                                let clamped_e = month_end.min(hi_day);
                                if clamped_s <= clamped_e {
                                    (clamped_s, clamped_e)
                                } else {
                                    (month_start, month_end)
                                }
                            };
                        HistoryBucketKey::Month {
                            year,
                            month,
                            start_day,
                            end_day,
                        }
                    }
                    Granularity::Day | Granularity::Auto => {
                        let day = parse_ymd_strict(&row.local_label)?;
                        HistoryBucketKey::Day { day }
                    }
                };
                trend_buckets.push(HistoryTrendBucket {
                    key,
                    label: row.local_label.clone(),
                    csv_key: row.local_label.clone(),
                    start_ms: (row.interval.start_ms < row.interval.end_ms)
                        .then_some(row.interval.start_ms),
                    end_ms: (row.interval.start_ms < row.interval.end_ms)
                        .then_some(row.interval.end_ms),
                    utc_offset_minutes: Some(row.utc_offset_minutes),
                    rx: row.amount.bytes.rx,
                    tx: row.amount.bytes.tx,
                    has_data,
                });
            }
        }

        let mut days = Vec::new();
        let day_source = calendar.or_else(|| {
            trend.filter(|r| matches!(r.resolved_grain, Grain::Day))
        });
        if let Some(cal) = day_source {
            for row in &cal.page.rows {
                let day = parse_ymd_strict(&row.local_label)?;
                let (_, m, d) = yyyymmdd_to_ymd(day);
                days.push(HistoryDayPoint {
                    day,
                    label: format!("{m:02}/{d:02}"),
                    rx: row.amount.bytes.rx,
                    tx: row.amount.bytes.tx,
                    has_data: is_present(row.amount.availability),
                });
            }
        }

        let mut items = Vec::new();
        if let Some(comp) = composition {
            for row in &comp.page.rows {
                let is_other = matches!(row.key, Some(GroupKey::Other));
                let (entity_id, is_interface, default_lbl) = match &row.key {
                    Some(GroupKey::App(id)) => (*id, false, format!("App #{id}")),
                    Some(GroupKey::Interface(id)) => (*id, true, format!("接口 #{id}")),
                    Some(GroupKey::Host(h)) => (-2, false, h.clone()),
                    Some(GroupKey::Unknown) => (-1, false, "未知".to_string()),
                    Some(GroupKey::Other) => (-3, false, "其他（含隐藏/余量）".to_string()),
                    None => (0, false, row.local_label.clone()),
                };
                // Preserve exact server sort order & Other remainder bucket returned by HistoryQuery.
                items.push(HistoryBreakdownItem {
                    entity_id,
                    label: row.label.clone().unwrap_or(default_lbl),
                    rx: row.amount.bytes.rx,
                    tx: row.amount.bytes.tx,
                    is_interface,
                    is_other,
                });
            }
        }

        let summary_source = trend.or(composition).or(calendar);
        let (total_rx, total_tx) = summary_source
            .map(|r| (r.summary.net.bytes.rx, r.summary.net.bytes.tx))
            .unwrap_or((0, 0));

        Ok(Self {
            from_day: lo_day,
            to_day: hi_day,
            scope,
            direction,
            resolved_granularity,
            total_rx,
            total_tx,
            hours,
            days,
            trend_buckets,
            items,
        })
    }

    /// Exports the currently active History view as CSV whose numeric totals match the on-screen view exactly.
    pub fn export_csv(&self, view: HistoryView) -> String {
        self.export_csv_with_options(view, &HistoryCsvOptions::default())
    }

    /// Exports the currently active History view applying the exact view projection (TopN + Other,
    /// breakdown/table sort, group_by, direction, and hourly UTC metadata).
    pub fn export_csv_with_options(&self, view: HistoryView, opts: &HistoryCsvOptions) -> String {
        let mut out = String::new();
        let dir_col = match self.direction {
            Direction::Total => "total_bytes",
            Direction::Download => "download_bytes",
            Direction::Upload => "upload_bytes",
        };
        match view {
            HistoryView::Trend => {
                if self.resolved_granularity == Granularity::Hour {
                    out.push_str(&format!(
                        "local_label,start_ms,end_ms,utc_offset_minutes,has_data,rx_bytes,tx_bytes,{dir_col}\n"
                    ));
                    for b in &self.trend_buckets {
                        let (s_ms, e_ms, off) = match (b.start_ms, b.end_ms, b.utc_offset_minutes) {
                            (Some(s), Some(e), Some(o)) => (s, e, o),
                            _ => match b.key {
                                HistoryBucketKey::Hour {
                                    day,
                                    hour,
                                    utc_interval,
                                } => {
                                    if let Some(iv) = utc_interval {
                                        (iv.start_ms, iv.end_ms, b.utc_offset_minutes.unwrap_or(0))
                                    } else {
                                        let (y, m, d) = yyyymmdd_to_ymd(day);
                                        let s = ymd_to_ordinal(y, m, d) * 86_400_000
                                            + i64::from(hour) * 3_600_000;
                                        (s, s + 3_600_000, 0)
                                    }
                                }
                                _ => (0, 0, 0),
                            },
                        };
                        out.push_str(&format!(
                            "{},{},{},{},{},{},{},{}\n",
                            b.csv_key,
                            s_ms,
                            e_ms,
                            off,
                            b.has_data,
                            b.rx,
                            b.tx,
                            b.value(self.direction)
                        ));
                    }
                } else {
                    out.push_str(&format!(
                        "local_label,has_data,rx_bytes,tx_bytes,{dir_col}\n"
                    ));
                    for b in &self.trend_buckets {
                        out.push_str(&format!(
                            "{},{},{},{},{}\n",
                            b.csv_key,
                            b.has_data,
                            b.rx,
                            b.tx,
                            b.value(self.direction)
                        ));
                    }
                }
            }
            HistoryView::Calendar => {
                out.push_str(&format!(
                    "local_label,has_data,rx_bytes,tx_bytes,{dir_col}\n"
                ));
                for d in &self.days {
                    let (y, m, day) = yyyymmdd_to_ymd(d.day);
                    out.push_str(&format!(
                        "{y:04}-{m:02}-{day:02},{},{},{},{}\n",
                        d.has_data,
                        d.rx,
                        d.tx,
                        d.value(self.direction)
                    ));
                }
            }
            HistoryView::Breakdown => {
                let kind_hdr = if matches!(self.scope, Scope::Physical | Scope::Virtual) {
                    "interface"
                } else {
                    "app"
                };
                let projected = project_breakdown_items(
                    &self.items,
                    opts.breakdown_limit,
                    opts.breakdown_sort,
                    opts.already_server_projected,
                );
                out.push_str(&format!("{kind_hdr},rx_bytes,tx_bytes,{dir_col}\n"));
                for it in &projected {
                    let escaped = it.label.replace('"', "\"\"");
                    out.push_str(&format!(
                        "\"{escaped}\",{},{},{}\n",
                        it.rx,
                        it.tx,
                        it.value(self.direction)
                    ));
                }
            }
            HistoryView::Table => {
                let kind_hdr = if matches!(self.scope, Scope::Physical | Scope::Virtual)
                    || opts.table_group_by == GroupBy::Interface
                {
                    "interface"
                } else if opts.table_group_by == GroupBy::Host {
                    "host"
                } else {
                    "app"
                };
                let projected = project_table_items(
                    &self.items,
                    opts.table_sort_field,
                    opts.table_sort_desc,
                    self.direction,
                    opts.already_server_projected,
                );
                out.push_str(&format!("{kind_hdr},rx_bytes,tx_bytes,{dir_col}\n"));
                for it in &projected {
                    let escaped = it.label.replace('"', "\"\"");
                    out.push_str(&format!(
                        "\"{escaped}\",{},{},{}\n",
                        it.rx,
                        it.tx,
                        it.value(self.direction)
                    ));
                }
            }
            HistoryView::Treemap => {
                let kind_hdr = if matches!(self.scope, Scope::Physical | Scope::Virtual) {
                    "interface"
                } else {
                    "app"
                };
                out.push_str(&format!("{kind_hdr},rx_bytes,tx_bytes,{dir_col}\n"));
                for it in &self.items {
                    let escaped = it.label.replace('"', "\"\"");
                    out.push_str(&format!(
                        "\"{escaped}\",{},{},{}\n",
                        it.rx,
                        it.tx,
                        it.value(self.direction)
                    ));
                }
            }
        }
        out
    }
}

fn build_trend_buckets(
    granularity: Granularity,
    hours: &[HistoryHourPoint],
    days: &[HistoryDayPoint],
    week_start: WeekStart,
) -> Vec<HistoryTrendBucket> {
    match granularity {
        Granularity::Hour => hours
            .iter()
            .map(|h| {
                let (y, m, d) = yyyymmdd_to_ymd(h.day);
                HistoryTrendBucket {
                    key: HistoryBucketKey::Hour {
                        day: h.day,
                        hour: h.hour,
                        utc_interval: None,
                    },
                    label: h.label.clone(),
                    csv_key: format!("{y:04}-{m:02}-{d:02} {:02}:00", h.hour),
                    start_ms: None,
                    end_ms: None,
                    utc_offset_minutes: None,
                    rx: h.rx,
                    tx: h.tx,
                    has_data: h.has_data,
                }
            })
            .collect(),
        Granularity::Day | Granularity::Auto => days
            .iter()
            .map(|d| {
                let (y, m, day) = yyyymmdd_to_ymd(d.day);
                HistoryTrendBucket {
                    key: HistoryBucketKey::Day { day: d.day },
                    label: d.label.clone(),
                    csv_key: format!("{y:04}-{m:02}-{day:02}"),
                    start_ms: None,
                    end_ms: None,
                    utc_offset_minutes: None,
                    rx: d.rx,
                    tx: d.tx,
                    has_data: d.has_data,
                }
            })
            .collect(),
        Granularity::Week => {
            let mut groups: BTreeMap<i64, (i32, i32, u64, u64, bool)> = BTreeMap::new();
            for d in days {
                let (y, m, day) = yyyymmdd_to_ymd(d.day);
                let dow = day_of_week_sun0(y, m, day);
                let offset = weekday_offset(dow, week_start) as i64;
                let week_id = ymd_to_ordinal(y, m, day) - offset;
                let entry = groups
                    .entry(week_id)
                    .or_insert((d.day, d.day, 0, 0, false));
                entry.0 = entry.0.min(d.day);
                entry.1 = entry.1.max(d.day);
                entry.2 = entry.2.saturating_add(d.rx);
                entry.3 = entry.3.saturating_add(d.tx);
                entry.4 |= d.has_data;
            }
            groups
                .into_values()
                .map(|(start_day, end_day, rx, tx, has_data)| {
                    let (sy, sm, sd) = yyyymmdd_to_ymd(start_day);
                    let (ey, em, ed) = yyyymmdd_to_ymd(end_day);
                    HistoryTrendBucket {
                        key: HistoryBucketKey::Week { start_day, end_day },
                        label: format!("{sm:02}/{sd:02}~{em:02}/{ed:02}"),
                        csv_key: format!("{sy:04}-{sm:02}-{sd:02}..{ey:04}-{em:02}-{ed:02}"),
                        start_ms: None,
                        end_ms: None,
                        utc_offset_minutes: None,
                        rx,
                        tx,
                        has_data,
                    }
                })
                .collect()
        }
        Granularity::Month => {
            let mut groups: BTreeMap<(i32, u8), (i32, i32, u64, u64, bool)> = BTreeMap::new();
            for d in days {
                let (y, m, _) = yyyymmdd_to_ymd(d.day);
                let entry = groups
                    .entry((y, m))
                    .or_insert((d.day, d.day, 0, 0, false));
                entry.0 = entry.0.min(d.day);
                entry.1 = entry.1.max(d.day);
                entry.2 = entry.2.saturating_add(d.rx);
                entry.3 = entry.3.saturating_add(d.tx);
                entry.4 |= d.has_data;
            }
            groups
                .into_iter()
                .map(|((year, month), (start_day, end_day, rx, tx, has_data))| HistoryTrendBucket {
                    key: HistoryBucketKey::Month {
                        year,
                        month,
                        start_day,
                        end_day,
                    },
                    label: format!("{year}-{month:02}"),
                    csv_key: format!("{year:04}-{month:02}"),
                    start_ms: None,
                    end_ms: None,
                    utc_offset_minutes: None,
                    rx,
                    tx,
                    has_data,
                })
                .collect()
        }
    }
}

pub fn build_treemap_rects(
    items: &[HistoryBreakdownItem],
    direction: Direction,
) -> Vec<TreemapRect> {
    build_treemap_for_canvas(items, direction, 192.0, 112.0, 0)
}

pub fn build_treemap_for_canvas(
    items: &[HistoryBreakdownItem],
    direction: Direction,
    width: f32,
    height: f32,
    skip: usize,
) -> Vec<TreemapRect> {
    if width <= 0.0 || height <= 0.0 {
        return Vec::new();
    }
    let mut positive: Vec<_> = items
        .iter()
        .map(|item| (item, item.value(direction)))
        .filter(|&(_, bytes)| bytes > 0)
        .collect();
    if skip >= positive.len() {
        return Vec::new();
    }
    positive.sort_by_key(|&(item, bytes)| (std::cmp::Reverse(bytes), item.entity_id));
    let focused = &positive[skip..];
    let total: u64 = focused.iter().map(|&(_, bytes)| bytes).sum();
    let area = f64::from(width) * f64::from(height);
    let capacity = ((area / (56.0 * 32.0)) as usize).max(2);
    let threshold = (total as f64 * (28.0 * 22.0) / area).min(focused[0].1 as f64);
    let mut split = focused
        .iter()
        .take(capacity)
        .take_while(|&&(_, bytes)| bytes as f64 >= threshold)
        .count();
    if focused.len() == split + 1 {
        split += 1;
    }
    let mut rects = Vec::with_capacity(split + 1);
    let mut push_tile = |item: Option<&HistoryBreakdownItem>, bytes: u64| {
        let remainder_count = if item.is_none() { focused.len() - split } else { 0 };
        rects.push(TreemapRect {
            entity_id: item.map(|item| item.entity_id),
            label: item.map_or_else(|| format!("其他（{remainder_count} 项）"), |item| item.label.clone()),
            bytes,
            share: bytes as f64 / total as f64,
            is_interface: item.is_some_and(|item| item.is_interface),
            is_remainder: item.is_none(),
            remainder_count,
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 0.0,
        });
    };
    for &(item, bytes) in &focused[..split] {
        push_tile(Some(item), bytes);
    }
    if split < focused.len() {
        push_tile(None, focused[split..].iter().map(|&(_, bytes)| bytes).sum());
    }
    let remainder_index = rects.last().filter(|tile| tile.is_remainder).map(|tail| {
        rects[..split].partition_point(|tile| tile.bytes >= tail.bytes)
    });
    if let Some(index) = remainder_index {
        rects[index..].rotate_right(1);
    }
    squarify_treemap(&mut rects, total, f64::from(width), f64::from(height));
    if let Some(index) = remainder_index {
        rects[index..].rotate_left(1);
    }
    rects
}

fn squarify_treemap(mut tiles: &mut [TreemapRect], mut remaining: u64, width: f64, height: f64) {
    let (mut left, mut top) = (0.0, 0.0);
    let (mut available_w, mut available_h) = (width, height);
    while let Some(first) = tiles.first() {
        let column = available_w >= available_h;
        let short = available_w.min(available_h);
        let long = available_w.max(available_h);
        let worst_ratio = |sum: u64, smallest: u64| {
            let thickness = long * (sum as f64 / remaining as f64);
            let unit = short / sum as f64;
            (unit * first.bytes as f64 / thickness).max(thickness / (unit * smallest as f64))
        };
        let mut sum = first.bytes;
        let mut count = 1;
        let mut ratio = worst_ratio(sum, first.bytes);
        for next in &tiles[1..] {
            let candidate = worst_ratio(sum + next.bytes, next.bytes);
            if candidate > ratio {
                break;
            }
            ratio = candidate;
            sum += next.bytes;
            count += 1;
        }
        let thickness = long * (sum as f64 / remaining as f64);
        let (strip, rest) = tiles.split_at_mut(count);
        let mut offset = 0.0;
        for tile in strip {
            let length = short * (tile.bytes as f64 / sum as f64);
            let (tile_left, tile_top, tile_w, tile_h) = if column {
                (left, top + offset, thickness, length)
            } else {
                (left + offset, top, length, thickness)
            };
            tile.x = (tile_left / width) as f32;
            tile.y = (tile_top / height) as f32;
            tile.w = (tile_w / width) as f32;
            tile.h = (tile_h / height) as f32;
            offset += length;
        }
        let leftover = long * ((remaining - sum) as f64 / remaining as f64);
        if column {
            left += thickness;
            available_w = leftover;
        } else {
            top += thickness;
            available_h = leftover;
        }
        remaining -= sum;
        tiles = rest;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock_backend::MockBackend;
    use netfacet_protocol::{
        AppGrouping, AppSegment, AppStateFilter, AppsQuery, ClientMessage, Outcome,
        PROTOCOL_VERSION, PageRequest, Reply, Request, ServerMessage, TimeRange, TrafficFilter,
    };

    fn mock_apps_and_nets() -> (Vec<AppRow>, Vec<NetworkRow>) {
        let mut mock = MockBackend::new(true);
        let apps = match mock.handle(ClientMessage {
            protocol_version: PROTOCOL_VERSION,
            request_id: 1,
            request: Request::AppsList(AppsQuery {
                traffic: TrafficFilter {
                    scope: Scope::App,
                    networks: NetworkSelection::AllEligible {},
                    app_ids: vec![],
                    direction: Direction::Total,
                },
                segment: AppSegment::All,
                grouping: AppGrouping::App,
                states: AppStateFilter::default(),
                search: String::new(),
                totals_range: TimeRange {
                    start_ms: 0,
                    end_ms: 86_400_000,
                },
                sort: vec![],
                page: PageRequest {
                    limit: 100,
                    cursor: None,
                },
            }),
        }) {
            ServerMessage::Response {
                outcome: Outcome::Ok(Reply::Apps(p)),
                ..
            } => p.rows,
            _ => panic!("expected apps"),
        };
        (apps, mock.networks)
    }

    #[test]
    fn drill_stack_restores_full_snapshot_including_direction_scope_and_networks() {
        let mut stack = HistoryDrillStack::default();
        let initial = HistoryQuerySnapshot {
            from_day: 20261111,
            to_day: 20261210,
            exact_hours: Some((9, 12)),
            exact_interval: None,
            daily_window: Some((22, 6)),
            direction: Direction::Upload,
            scope: Scope::Physical,
            source: DataSource::CapturedWithSrumBeforeInstall,
            networks: NetworkSelection::Selected {
                ids: vec![11],
                include_unknown: false,
            },
            granularity: Granularity::Day,
            view: HistoryView::Calendar,
            trend_line: true,
            breakdown_limit: Some(10),
            breakdown_sort: Direction::Upload,
            table_group_by: GroupBy::Interface,
            table_sort_field: SortField::RxBytes,
            table_sort_desc: false,
            drill_app_id: Some(1),
            treemap_levels: Vec::new(),
        };
        stack.push(initial.clone());
        assert_eq!(stack.depth(), 1);
        assert_eq!(stack.pop(), Some(initial));
        assert_eq!(stack.depth(), 0);
    }

    #[test]
    fn cross_midnight_daily_window_matches_correctly() {
        assert!(hour_in_daily_window(23, 22, 6));
        assert!(hour_in_daily_window(3, 22, 6));
        assert!(!hour_in_daily_window(12, 22, 6));
        assert!(hour_in_daily_window(10, 8, 18));
        assert!(!hour_in_daily_window(20, 8, 18));
    }

    #[test]
    fn week_start_offset_respects_all_three_options() {
        assert_eq!(weekday_offset(0, WeekStart::Sunday), 0);
        assert_eq!(weekday_offset(0, WeekStart::Monday), 6);
        assert_eq!(weekday_offset(0, WeekStart::Saturday), 1);
    }

    #[test]
    fn single_day_uses_real_hourly_buckets_and_three_months_never_truncates() {
        let (apps, nets) = mock_apps_and_nets();
        let all_nets = NetworkSelection::AllEligible {};

        // Single day -> Auto resolves to Hour and produces 24 real hourly trend buckets!
        let single_day = HistoryDataset::build(
            &HistoryDatasetQuery {
                from_day: 20261210,
                to_day: 20261210,
                exact_hours: None,
                daily_window: None,
                scope: Scope::App,
                direction: Direction::Total,
                networks: &all_nets,
                granularity: Granularity::Auto,
                week_start: WeekStart::Monday,
                drill_app_id: None,
            },
            &apps,
            &nets,
        );
        assert_eq!(single_day.resolved_granularity, Granularity::Hour);
        assert_eq!(single_day.trend_buckets.len(), 24);
        assert_eq!(
            single_day.trend_buckets.iter().map(|b| b.value(Direction::Total)).sum::<u64>(),
            single_day.shown_total()
        );

        // Near 3 months (2026-09-11 .. 2026-12-10 = 91 days) spans 4 calendar months and resolves to Week
        let months = enumerate_months(20260911, 20261210);
        assert_eq!(months, vec![(2026, 9), (2026, 10), (2026, 11), (2026, 12)]);

        let three_mo_day = HistoryDataset::build(
            &HistoryDatasetQuery {
                from_day: 20260911,
                to_day: 20261210,
                exact_hours: None,
                daily_window: None,
                scope: Scope::App,
                direction: Direction::Download,
                networks: &all_nets,
                granularity: Granularity::Day,
                week_start: WeekStart::Monday,
                drill_app_id: None,
            },
            &apps,
            &nets,
        );
        assert_eq!(three_mo_day.days.len(), 91);
        assert_eq!(three_mo_day.trend_buckets.len(), 91, "must NOT truncate at 31 days");
        assert_eq!(
            three_mo_day.trend_buckets.iter().map(|b| b.value(Direction::Download)).sum::<u64>(),
            three_mo_day.shown_total()
        );

        let three_mo_auto = HistoryDataset::build(
            &HistoryDatasetQuery {
                from_day: 20260911,
                to_day: 20261210,
                exact_hours: None,
                daily_window: None,
                scope: Scope::App,
                direction: Direction::Download,
                networks: &all_nets,
                granularity: Granularity::Auto,
                week_start: WeekStart::Monday,
                drill_app_id: None,
            },
            &apps,
            &nets,
        );
        assert_eq!(three_mo_auto.resolved_granularity, Granularity::Week);
        assert!(three_mo_auto.trend_buckets.len() >= 13);
        assert_eq!(
            three_mo_auto.trend_buckets.iter().map(|b| b.value(Direction::Download)).sum::<u64>(),
            three_mo_auto.shown_total()
        );
    }

    #[test]
    fn treemap_areas_match_directional_bytes_and_fold_remainder_losslessly() {
        let mut items = Vec::new();
        for i in 1..=15_i64 {
            items.push(HistoryBreakdownItem {
                entity_id: i,
                label: format!("App {i}"),
                rx: (20 - i as u64) * 100_000_000,
                tx: i as u64 * 50_000_000,
                is_interface: false,
                is_other: false,
            });
        }
        for dir in [Direction::Total, Direction::Download, Direction::Upload] {
            let rects = build_treemap_rects(&items, dir);
            let total_bytes: u64 = items.iter().map(|it| it.value(dir)).sum();
            let rect_bytes: u64 = rects.iter().map(|r| r.bytes).sum();
            assert_eq!(rect_bytes, total_bytes, "treemap must account for 100% of bytes");
            assert!(
                rects.iter().any(|r| r.is_remainder),
                "15 items should produce an explicit remainder tile instead of silently dropping items"
            );
            let total_area: f64 = rects.iter().map(|r| (r.w as f64) * (r.h as f64)).sum();
            assert!((total_area - 1.0).abs() < 1e-4);
            for r in &rects {
                let area = (r.w as f64) * (r.h as f64);
                let expected_share = r.bytes as f64 / total_bytes as f64;
                assert!(
                    (area - expected_share).abs() < 1e-3,
                    "tile {} area {area} != share {expected_share}",
                    r.label
                );
            }
        }
    }

    #[test]
    fn calendar_stats_distinguish_missing_zero_and_directional_peaks() {
        let point = |day, rx, tx, has_data| HistoryDayPoint {
            day,
            label: String::new(),
            rx,
            tx,
            has_data,
        };
        let days = [
            point(20261129, 9000, 9000, false),
            point(20261130, 0, 0, true),
            point(20261201, 120, 30, true),
            point(20261202, 50, 100, true),
        ];
        let missing = CalendarStats::from_days(days[..1].iter(), Direction::Total);
        assert_eq!(missing.average(), None);
        assert_eq!(missing.peak, None);
        let zero = CalendarStats::from_days(days[..2].iter(), Direction::Total);
        assert_eq!(zero.average(), Some(0));
        assert_eq!(zero.peak, None);
        let total = CalendarStats::from_days(days.iter().rev(), Direction::Total);
        assert_eq!(total.recorded_days, 3);
        assert_eq!(total.average(), Some(100));
        assert_eq!(total.peak, Some((20261201, 150)));
        let upload = CalendarStats::from_days(days.iter(), Direction::Upload);
        assert_eq!(upload.total, 130);
        assert_eq!(upload.peak, Some((20261202, 100)));
        let download = CalendarStats::from_days(days.iter(), Direction::Download);
        assert_eq!(download.total, 170);
        assert_eq!(download.peak, Some((20261201, 120)));
    }

    #[test]
    fn ui12_history_dataset_is_consistent_across_summary_trend_breakdown_and_csv() {
        let (apps, nets) = mock_apps_and_nets();
        let all_nets = NetworkSelection::AllEligible {};

        for scope in [Scope::App, Scope::Physical, Scope::Proxy] {
            for dir in [Direction::Total, Direction::Download, Direction::Upload] {
                let ds = HistoryDataset::build(
                    &HistoryDatasetQuery {
                        from_day: 20261201,
                        to_day: 20261207,
                        exact_hours: None,
                        daily_window: None,
                        scope,
                        direction: dir,
                        networks: &all_nets,
                        granularity: Granularity::Auto,
                        week_start: WeekStart::Monday,
                        drill_app_id: None,
                    },
                    &apps,
                    &nets,
                );
                let trend_sum: u64 = ds.trend_buckets.iter().map(|d| d.value(dir)).sum();
                let day_sum: u64 = ds.days.iter().map(|d| d.value(dir)).sum();
                let item_sum: u64 = ds.items.iter().map(|i| i.value(dir)).sum();
                assert_eq!(ds.shown_total(), trend_sum);
                assert_eq!(ds.shown_total(), day_sum);
                assert_eq!(ds.shown_total(), item_sum);

                for view in [HistoryView::Trend, HistoryView::Calendar, HistoryView::Table] {
                    let csv = ds.export_csv(view);
                    let csv_sum: u64 = csv
                        .lines()
                        .skip(1)
                        .map(|l| l.rsplit(',').next().unwrap().parse::<u64>().unwrap())
                        .sum();
                    assert_eq!(csv_sum, ds.shown_total());
                }
            }
        }
    }

    #[test]
    fn empty_selected_networks_returns_empty_result_never_all_eligible() {
        let (apps, nets) = mock_apps_and_nets();
        let empty_sel = NetworkSelection::Selected {
            ids: vec![],
            include_unknown: false,
        };
        for scope in [Scope::App, Scope::Physical, Scope::Proxy, Scope::Virtual] {
            let ds = HistoryDataset::build(
                &HistoryDatasetQuery {
                    from_day: 20261204,
                    to_day: 20261210,
                    exact_hours: None,
                    daily_window: None,
                    scope,
                    direction: Direction::Total,
                    networks: &empty_sel,
                    granularity: Granularity::Day,
                    week_start: WeekStart::Monday,
                    drill_app_id: None,
                },
                &apps,
                &nets,
            );
            assert_eq!(ds.shown_total(), 0);
            assert!(ds.items.is_empty());
        }
    }

    #[test]
    fn protocol_month_and_week_labels_parse_real_ranges_and_reject_malformed_labels() {
        use netfacet_protocol::{
            Amount, Availability, Bytes, Grain, HistoryResult, HistoryRow, HistorySummary, Page,
            TimeRange,
        };

        const HOUR_MS: i64 = 3_600_000;
        const DAY_MS: i64 = 86_400_000;
        let cst_midnight_utc = |y: i32, m: u8, d: u8| -> i64 {
            ymd_to_ordinal(y, m, d) * DAY_MS - 8 * HOUR_MS
        };
        let cst_local_day = |utc_ms: i64| -> Option<i32> {
            let local_ord = (utc_ms + 8 * HOUR_MS).div_euclid(DAY_MS);
            let (y, m, d) = ordinal_to_ymd(local_ord);
            Some(ymd_to_yyyymmdd(y, m, d))
        };
        let summary = HistorySummary {
            net: Amount {
                bytes: Bytes { rx: 4000, tx: 1000 },
                availability: Availability::Complete,
                quality_flags: 0,
            },
            captured: Amount {
                bytes: Bytes { rx: 4000, tx: 1000 },
                availability: Availability::Complete,
                quality_flags: 0,
            },
            srum: Amount {
                bytes: Bytes::default(),
                availability: Availability::NotApplicable,
                quality_flags: 0,
            },
            excluded_bytes: Bytes::default(),
            hidden_bytes: Bytes::default(),
            covered_ms: 0,
            requested_ms: 0,
        };

        // 1. Real monthly labels "YYYY-MM" across 4 months (partial start & end months)
        let month_res = HistoryResult {
            query_id: "q-m".into(),
            rule_revision: 1,
            time_zone: "China Standard Time".into(),
            effective_windows: vec![],
            resolved_grain: Grain::Month,
            summary: summary.clone(),
            page: Page {
                snapshot_id: "q-m".into(),
                as_of_ms: 0,
                rows: vec![
                    HistoryRow {
                        interval: TimeRange {
                            start_ms: cst_midnight_utc(2026, 9, 11),
                            end_ms: cst_midnight_utc(2026, 10, 1),
                        },
                        local_label: "2026-09".into(),
                        utc_offset_minutes: 480,
                        key: None,
                        label: None,
                        amount: Amount {
                            bytes: Bytes { rx: 1000, tx: 250 },
                            availability: Availability::Complete,
                            quality_flags: 0,
                        },
                    },
                    HistoryRow {
                        interval: TimeRange {
                            start_ms: cst_midnight_utc(2026, 10, 1),
                            end_ms: cst_midnight_utc(2026, 11, 1),
                        },
                        local_label: "2026-10".into(),
                        utc_offset_minutes: 480,
                        key: None,
                        label: None,
                        amount: Amount {
                            bytes: Bytes { rx: 1000, tx: 250 },
                            availability: Availability::Complete,
                            quality_flags: 0,
                        },
                    },
                    HistoryRow {
                        interval: TimeRange {
                            start_ms: cst_midnight_utc(2026, 11, 1),
                            end_ms: cst_midnight_utc(2026, 12, 1),
                        },
                        local_label: "2026-11".into(),
                        utc_offset_minutes: 480,
                        key: None,
                        label: None,
                        amount: Amount {
                            bytes: Bytes { rx: 1000, tx: 250 },
                            availability: Availability::Complete,
                            quality_flags: 0,
                        },
                    },
                    HistoryRow {
                        interval: TimeRange {
                            start_ms: cst_midnight_utc(2026, 12, 1),
                            end_ms: cst_midnight_utc(2026, 12, 11),
                        },
                        local_label: "2026-12".into(),
                        utc_offset_minutes: 480,
                        key: None,
                        label: None,
                        amount: Amount {
                            bytes: Bytes { rx: 1000, tx: 250 },
                            availability: Availability::Complete,
                            quality_flags: 0,
                        },
                    },
                ],
                next_cursor: None,
            },
        };
        let ds_m = HistoryDataset::from_protocol(
            20260911,
            20261210,
            Scope::App,
            Direction::Total,
            Some(&month_res),
            None,
            None,
            Some(&cst_local_day),
        )
        .expect("real YYYY-MM month labels must parse cleanly");
        assert_eq!(ds_m.trend_buckets.len(), 4);
        assert_eq!(
            ds_m.trend_buckets[0].key,
            HistoryBucketKey::Month {
                year: 2026,
                month: 9,
                start_day: 20260911,
                end_day: 20260930,
            }
        );
        assert_eq!(
            ds_m.trend_buckets[1].key,
            HistoryBucketKey::Month {
                year: 2026,
                month: 10,
                start_day: 20261001,
                end_day: 20261031,
            }
        );
        assert_eq!(
            ds_m.trend_buckets[2].key,
            HistoryBucketKey::Month {
                year: 2026,
                month: 11,
                start_day: 20261101,
                end_day: 20261130,
            }
        );
        assert_eq!(
            ds_m.trend_buckets[3].key,
            HistoryBucketKey::Month {
                year: 2026,
                month: 12,
                start_day: 20261201,
                end_day: 20261210,
            }
        );

        // 2. Real weekly labels "YYYY-MM-DD" resolve full 7-day / interval-bounded week (NEVER 1 day!)
        let week_res = HistoryResult {
            query_id: "q-w".into(),
            rule_revision: 1,
            time_zone: "China Standard Time".into(),
            effective_windows: vec![],
            resolved_grain: Grain::Week,
            summary: summary.clone(),
            page: Page {
                snapshot_id: "q-w".into(),
                as_of_ms: 0,
                rows: vec![
                    HistoryRow {
                        interval: TimeRange {
                            start_ms: cst_midnight_utc(2026, 11, 30),
                            end_ms: cst_midnight_utc(2026, 12, 7),
                        },
                        local_label: "2026-11-30".into(),
                        utc_offset_minutes: 480,
                        key: None,
                        label: None,
                        amount: Amount {
                            bytes: Bytes { rx: 2000, tx: 500 },
                            availability: Availability::Complete,
                            quality_flags: 0,
                        },
                    },
                    HistoryRow {
                        interval: TimeRange {
                            start_ms: cst_midnight_utc(2026, 12, 7),
                            end_ms: cst_midnight_utc(2026, 12, 11),
                        },
                        local_label: "2026-12-07".into(),
                        utc_offset_minutes: 480,
                        key: None,
                        label: None,
                        amount: Amount {
                            bytes: Bytes { rx: 2000, tx: 500 },
                            availability: Availability::Complete,
                            quality_flags: 0,
                        },
                    },
                ],
                next_cursor: None,
            },
        };
        let ds_w = HistoryDataset::from_protocol(
            20261130,
            20261210,
            Scope::App,
            Direction::Total,
            Some(&week_res),
            None,
            None,
            Some(&cst_local_day),
        )
        .expect("real weekly labels must parse cleanly");
        assert_eq!(
            ds_w.trend_buckets[0].key,
            HistoryBucketKey::Week {
                start_day: 20261130,
                end_day: 20261206,
            }
        );
        assert_eq!(
            ds_w.trend_buckets[1].key,
            HistoryBucketKey::Week {
                start_day: 20261207,
                end_day: 20261210,
            }
        );

        // 3. Malformed labels MUST return explicit Err instead of silently falling back to from_day
        let mut bad_month = month_res.clone();
        bad_month.page.rows = vec![HistoryRow {
            interval: TimeRange {
                start_ms: 0,
                end_ms: DAY_MS,
            },
            local_label: "2026-13".into(),
            utc_offset_minutes: 480,
            key: None,
            label: None,
            amount: Amount {
                bytes: Bytes { rx: 1, tx: 0 },
                availability: Availability::Complete,
                quality_flags: 0,
            },
        }];
        assert!(
            HistoryDataset::from_protocol(
                20260911,
                20261210,
                Scope::App,
                Direction::Total,
                Some(&bad_month),
                None,
                None,
                None,
            )
            .is_err(),
            "malformed month label must error explicitly"
        );

        let mut bad_week = week_res;
        bad_week.page.rows[0].local_label = "not-a-week".into();
        assert!(
            HistoryDataset::from_protocol(
                20261130,
                20261210,
                Scope::App,
                Direction::Total,
                Some(&bad_week),
                None,
                None,
                None,
            )
            .is_err(),
            "malformed week label must error explicitly"
        );
    }

    #[test]
    fn history_export_columns_vary_by_view_and_preserve_hourly_utc_metadata() {
        let hour_cols = history_export_columns(HistoryView::Trend, Granularity::Hour);
        assert!(hour_cols.contains(&"local_label".to_string()));
        assert!(hour_cols.contains(&"start_ms".to_string()));
        assert!(hour_cols.contains(&"end_ms".to_string()));
        assert!(hour_cols.contains(&"utc_offset_minutes".to_string()));
        assert!(hour_cols.contains(&"rx_bytes".to_string()));
        assert!(hour_cols.contains(&"tx_bytes".to_string()));
        assert!(hour_cols.contains(&"total_bytes".to_string()));

        let cal_cols = history_export_columns(HistoryView::Calendar, Granularity::Day);
        assert!(cal_cols.contains(&"local_label".to_string()));
        assert!(cal_cols.contains(&"start_ms".to_string()));
        assert!(cal_cols.contains(&"end_ms".to_string()));

        let comp_cols = history_export_columns(HistoryView::Breakdown, Granularity::Day);
        assert!(comp_cols.contains(&"label".to_string()));
        assert!(!comp_cols.contains(&"local_label".to_string()));
    }

    #[test]
    fn project_breakdown_folds_remainder_into_other_and_matches_csv() {
        let items: Vec<HistoryBreakdownItem> = (1..=5_i64)
            .map(|i| HistoryBreakdownItem {
                entity_id: i,
                label: format!("App {i}"),
                rx: (6 - i as u64) * 1000,
                tx: i as u64 * 100,
                is_interface: false,
                is_other: false,
            })
            .collect();
        let projected = project_breakdown_items(&items, Some(2), Direction::Total, false);
        assert_eq!(projected.len(), 3);
        assert!(projected[2].is_other);
        let orig_rx: u64 = items.iter().map(|i| i.rx).sum();
        let orig_tx: u64 = items.iter().map(|i| i.tx).sum();
        assert_eq!(projected.iter().map(|i| i.rx).sum::<u64>(), orig_rx);
        assert_eq!(projected.iter().map(|i| i.tx).sum::<u64>(), orig_tx);

        // Sort by Upload puts App 5 first, App 4 second, remainder 1..=3 into Other
        let by_up = project_breakdown_items(&items, Some(2), Direction::Upload, false);
        assert_eq!(by_up[0].entity_id, 5);
        assert_eq!(by_up[1].entity_id, 4);
        assert!(by_up[2].is_other);
        assert_eq!(by_up[2].tx, 100 + 200 + 300);

        let ds = HistoryDataset {
            from_day: 20261210,
            to_day: 20261210,
            scope: Scope::App,
            direction: Direction::Upload,
            resolved_granularity: Granularity::Day,
            total_rx: orig_rx,
            total_tx: orig_tx,
            hours: vec![],
            days: vec![],
            trend_buckets: vec![],
            items,
        };
        let csv = ds.export_csv_with_options(
            HistoryView::Breakdown,
            &HistoryCsvOptions {
                breakdown_limit: Some(2),
                breakdown_sort: Direction::Upload,
                ..Default::default()
            },
        );
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines.len(), 4); // header + 2 top + 1 other
        assert!(lines[1].starts_with("\"App 5\""));
        assert!(lines[2].starts_with("\"App 4\""));
        assert!(lines[3].contains("其他"));
        let sum_csv: u64 = lines[1..]
            .iter()
            .map(|l| l.rsplit(',').next().unwrap().parse::<u64>().unwrap())
            .sum();
        assert_eq!(sum_csv, orig_tx);
    }

    #[test]
    fn exact_and_cross_midnight_daily_hour_validation_enforces_bounds() {
        // Continuous exact hours: same day requires from < to
        assert_eq!(
            parse_and_validate_exact_hours(20261210, 20261210, "09", "17").unwrap(),
            (9, 17)
        );
        assert_eq!(
            parse_and_validate_exact_hours(20261210, 20261210, "00:00", "24:00").unwrap(),
            (0, 24)
        );
        assert!(parse_and_validate_exact_hours(20261210, 20261210, "17", "09").is_err());
        assert!(parse_and_validate_exact_hours(20261210, 20261210, "10", "10").is_err());
        assert!(parse_and_validate_exact_hours(20261210, 20261210, "24", "24").is_err());
        assert!(parse_and_validate_exact_hours(20261210, 20261210, "09:30", "12:00").is_err());

        // Continuous exact hours across multiple days allows 22:00 on day 1 -> 06:00 on day 2
        assert_eq!(
            parse_and_validate_exact_hours(20261209, 20261210, "22", "06").unwrap(),
            (22, 6)
        );

        // Daily recurring hours supports cross-midnight (22..6), rejects equal or out-of-range
        assert_eq!(parse_and_validate_daily_hours("22", "6").unwrap(), (22, 6));
        assert_eq!(parse_and_validate_daily_hours("08:00", "18:00").unwrap(), (8, 18));
        assert!(parse_and_validate_daily_hours("10", "10").is_err());
        assert!(parse_and_validate_daily_hours("24", "6").is_err());
        assert!(parse_and_validate_daily_hours("0", "25").is_err());
    }
}
