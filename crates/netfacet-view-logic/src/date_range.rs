//! Shared civil-date range utilities reused by Overview, Apps, History, and Historical Hosts.
//!
//! Strictly operates on local civil dates (`YYYYMMDD`) without assuming any hardcoded timezone
//! or UTC offset. Converting civil dates to exact UTC `TimeRange` is always delegated to
//! `timezone::HistoryTimeZone` (derived from `Hello.history_time_zone`).

use crate::history_nav::{add_days, days_in_month, ymd_to_ordinal, ymd_to_yyyymmdd, yyyymmdd_to_ymd};

/// Common quick presets exposed alongside the free-form calendar & start/end date inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickDatePreset {
    Today,
    Yesterday,
    Last7Days,
    ThisMonth,
    Last30Days,
}

impl QuickDatePreset {
    pub const PRIMARY: [Self; 4] = [
        Self::Today,
        Self::Yesterday,
        Self::Last7Days,
        Self::ThisMonth,
    ];

    pub const ALL: [Self; 5] = [
        Self::Today,
        Self::Yesterday,
        Self::Last7Days,
        Self::ThisMonth,
        Self::Last30Days,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Today => "今日",
            Self::Yesterday => "昨日",
            Self::Last7Days => "近 7 天",
            Self::ThisMonth => "本月",
            Self::Last30Days => "近 30 天",
        }
    }

    /// Resolves this preset into inclusive `(from_day, to_day)` (`YYYYMMDD`) relative to `today_day`.
    pub fn resolve_days(self, today_day: i32) -> (i32, i32) {
        match self {
            Self::Today => (today_day, today_day),
            Self::Yesterday => {
                let y = add_days(today_day, -1);
                (y, y)
            }
            Self::Last7Days => (add_days(today_day, -6), today_day),
            Self::ThisMonth => {
                let (y, m, _) = yyyymmdd_to_ymd(today_day);
                (ymd_to_yyyymmdd(y, m, 1), today_day)
            }
            Self::Last30Days => (add_days(today_day, -29), today_day),
        }
    }
}

/// Validates whether `day` (`YYYYMMDD`) is a real Gregorian calendar date in `1970..=2100`.
pub fn is_valid_yyyymmdd(day: i32) -> bool {
    if day < 19_700_101 || day > 21_001_231 {
        return false;
    }
    let y = day / 10_000;
    let m = ((day / 100) % 100) as u8;
    let d = (day % 100) as u8;
    if !(1..=12).contains(&m) || d == 0 {
        return false;
    }
    d <= days_in_month(y, m)
}

/// Parses user-entered date text (`YYYY-MM-DD`, `YYYY/MM/DD`, or `YYYYMMDD`) into a validated `YYYYMMDD`.
pub fn parse_date_input(raw: &str) -> Result<i32, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请输入日期（格式 YYYY-MM-DD）".into());
    }
    let (y, m, d) = if trimmed.len() == 8 && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let y: i32 = trimmed[0..4].parse().map_err(|_| "年份无效".to_string())?;
        let m: u8 = trimmed[4..6].parse().map_err(|_| "月份无效".to_string())?;
        let d: u8 = trimmed[6..8].parse().map_err(|_| "日期无效".to_string())?;
        (y, m, d)
    } else {
        let sep = if trimmed.contains('-') {
            '-'
        } else if trimmed.contains('/') {
            '/'
        } else {
            return Err("日期格式请使用 YYYY-MM-DD（例如 2026-12-01）".into());
        };
        let parts: Vec<&str> = trimmed.split(sep).collect();
        if parts.len() != 3 {
            return Err("日期格式请使用 YYYY-MM-DD（例如 2026-12-01）".into());
        }
        let y: i32 = parts[0]
            .trim()
            .parse()
            .map_err(|_| "年份必须为 4 位数字".to_string())?;
        let m: u8 = parts[1]
            .trim()
            .parse()
            .map_err(|_| "月份必须为 1~12 的数字".to_string())?;
        let d: u8 = parts[2]
            .trim()
            .parse()
            .map_err(|_| "日期必须为有效数字".to_string())?;
        (y, m, d)
    };
    if !(1970..=2100).contains(&y) {
        return Err("年份超出支持范围（1970~2100）".into());
    }
    if !(1..=12).contains(&m) {
        return Err("月份必须在 1~12 之间".into());
    }
    let max_d = days_in_month(y, m);
    if d == 0 || d > max_d {
        return Err(format!("{y:04}-{m:02} 仅包含 1~{max_d} 日"));
    }
    Ok(ymd_to_yyyymmdd(y, m, d))
}

/// Parses and validates a start/end date input pair, rejecting reversed bounds (`start > end`).
pub fn parse_and_validate_date_range(start_raw: &str, end_raw: &str) -> Result<(i32, i32), String> {
    let start = parse_date_input(start_raw).map_err(|e| format!("起始日期：{e}"))?;
    let end = if end_raw.trim().is_empty() {
        start
    } else {
        parse_date_input(end_raw).map_err(|e| format!("结束日期：{e}"))?
    };
    if start > end {
        return Err("起始日期不能晚于结束日期".into());
    }
    Ok((start, end))
}

/// Normalizes `(from_day, to_day)` so `lo <= hi`.
pub fn normalize_day_range(from_day: i32, to_day: i32) -> (i32, i32) {
    if from_day <= to_day {
        (from_day, to_day)
    } else {
        (to_day, from_day)
    }
}

/// Inclusive number of civil days spanned by `[from_day, to_day]`.
pub fn span_days_inclusive(from_day: i32, to_day: i32) -> u32 {
    let (lo, hi) = normalize_day_range(from_day, to_day);
    let (y1, m1, d1) = yyyymmdd_to_ymd(lo);
    let (y2, m2, d2) = yyyymmdd_to_ymd(hi);
    (ymd_to_ordinal(y2, m2, d2) - ymd_to_ordinal(y1, m1, d1) + 1).max(1) as u32
}

/// Formats `YYYYMMDD` as `YYYY-MM-DD`.
pub fn format_yyyymmdd(day: i32) -> String {
    let (y, m, d) = yyyymmdd_to_ymd(day);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Checks if `(from_day, to_day)` exactly equals one of the standard presets for `today_day`.
pub fn matching_preset(from_day: i32, to_day: i32, today_day: i32) -> Option<QuickDatePreset> {
    let (lo, hi) = normalize_day_range(from_day, to_day);
    for preset in QuickDatePreset::ALL {
        if preset.resolve_days(today_day) == (lo, hi) {
            return Some(preset);
        }
    }
    None
}

/// Formats a user-facing range label: uses the matching preset name when `today_day` matches,
/// otherwise displays explicit `YYYY-MM-DD` or `YYYY-MM-DD ~ YYYY-MM-DD`.
pub fn format_date_range_label(from_day: i32, to_day: i32, today_day: Option<i32>) -> String {
    let (lo, hi) = normalize_day_range(from_day, to_day);
    if let Some(today) = today_day {
        if let Some(preset) = matching_preset(lo, hi, today) {
            return preset.label().to_string();
        }
    }
    if lo == hi {
        format_yyyymmdd(lo)
    } else {
        format!("{} ~ {}", format_yyyymmdd(lo), format_yyyymmdd(hi))
    }
}

/// True when `[from_day, to_day]` covers the exact month-to-date window for `today_day`.
pub fn is_month_to_date(from_day: i32, to_day: i32, today_day: i32) -> bool {
    normalize_day_range(from_day, to_day) == QuickDatePreset::ThisMonth.resolve_days(today_day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_and_rejects_invalid_calendar_dates() {
        assert_eq!(parse_date_input("2026-12-01").unwrap(), 20261201);
        assert_eq!(parse_date_input("2026/02/28").unwrap(), 20260228);
        assert_eq!(parse_date_input("20240229").unwrap(), 20240229); // leap year
        assert!(parse_date_input("2026-02-29").is_err()); // non-leap year
        assert!(parse_date_input("2026-13-01").is_err());
        assert!(parse_date_input("2026-04-31").is_err());
        assert!(parse_date_input("").is_err());
    }

    #[test]
    fn validates_range_order_and_single_day_shorthand() {
        assert_eq!(
            parse_and_validate_date_range("2026-12-03", "2026-12-10").unwrap(),
            (20261203, 20261210)
        );
        assert_eq!(
            parse_and_validate_date_range("2026-12-05", "").unwrap(),
            (20261205, 20261205)
        );
        assert!(parse_and_validate_date_range("2026-12-10", "2026-12-03").is_err());
    }

    #[test]
    fn presets_and_labels_stay_consistent() {
        let today = 20261210;
        assert_eq!(
            QuickDatePreset::Today.resolve_days(today),
            (20261210, 20261210)
        );
        assert_eq!(
            QuickDatePreset::Yesterday.resolve_days(today),
            (20261209, 20261209)
        );
        assert_eq!(
            QuickDatePreset::Last7Days.resolve_days(today),
            (20261204, 20261210)
        );
        assert_eq!(
            QuickDatePreset::ThisMonth.resolve_days(today),
            (20261201, 20261210)
        );
        assert_eq!(
            format_date_range_label(20261201, 20261210, Some(today)),
            "本月"
        );
        assert_eq!(
            format_date_range_label(20261115, 20261120, Some(today)),
            "2026-11-15 ~ 2026-11-20"
        );
        assert_eq!(
            format_date_range_label(20261115, 20261115, Some(today)),
            "2026-11-15"
        );
        assert!(is_month_to_date(20261201, 20261210, today));
        assert!(!is_month_to_date(20261204, 20261210, today));
    }
}
