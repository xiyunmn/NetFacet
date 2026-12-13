//! Service Windows history time-zone resolution and local-to-UTC range conversion.
//!
//! Strictly uses the `Hello.history_time_zone` Windows TimeZoneKeyName reported by `NetFacetService`
//! via Win32 `EnumDynamicTimeZoneInformation` + `SystemTimeToTzSpecificLocalTimeEx`, with NO
//! dependency on `netfacet-service` or `netfacet-core` and NO hardcoded local timezone or UTC+8.
//! Preserves exact DST 23-hour (nonexistent hour) and 25-hour (repeated ambiguous hour) semantics.

use netfacet_protocol::TimeRange;
use netfacet_view_logic::history_nav::{
    add_days, days_in_month, hour_in_exact_range, ordinal_to_ymd, validate_exact_hours,
    ymd_to_ordinal, ymd_to_yyyymmdd, yyyymmdd_to_ymd,
};

use crate::state::PeriodPreset;

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;
const MINUTE_MS: i64 = 60_000;
const UNIX_TO_WIN_EPOCH_MS: i64 = 11_644_473_600_000;

/// A contiguous UTC span during which the time zone's UTC offset is constant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OffsetSpan {
    pub range: TimeRange,
    pub utc_offset_minutes: i32,
}

/// One local hour slot in the service's history time zone (mirrors `netfacet-core::history::HistoryHour`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalHourSlot {
    pub range: TimeRange,
    pub local_date: i32, // YYYYMMDD
    pub local_hour: u8,  // 0..=23
    pub utc_offset_minutes: i32,
}

/// Splits contiguous offset spans at both local-hour and DST-transition boundaries.
/// Preserves short/nonexistent hours (23h spring-forward day) and repeated hours (25h fall-back day).
pub fn generate_local_hours_from_segments(segments: &[OffsetSpan]) -> Result<Vec<LocalHourSlot>, String> {
    let mut hours = Vec::new();
    let mut previous_end = None;
    for seg in segments {
        if seg.range.start_ms >= seg.range.end_ms
            || previous_end.is_some_and(|end| end != seg.range.start_ms)
        {
            return Err("时区偏移段不连续或无序".into());
        }
        let offset_ms = i64::from(seg.utc_offset_minutes) * MINUTE_MS;
        let mut start = seg.range.start_ms;
        while start < seg.range.end_ms {
            let local = start
                .checked_add(offset_ms)
                .ok_or_else(|| "本地时间戳溢出".to_string())?;
            let end = start
                .checked_add(HOUR_MS - local.rem_euclid(HOUR_MS))
                .ok_or_else(|| "本地时间戳溢出".to_string())?
                .min(seg.range.end_ms);
            let local_ord = local.div_euclid(DAY_MS);
            let (y, m, d) = ordinal_to_ymd(local_ord);
            let local_hour = local.rem_euclid(DAY_MS).div_euclid(HOUR_MS) as u8;
            hours.push(LocalHourSlot {
                range: TimeRange {
                    start_ms: start,
                    end_ms: end,
                },
                local_date: ymd_to_yyyymmdd(y, m, d),
                local_hour,
                utc_offset_minutes: seg.utc_offset_minutes,
            });
            start = end;
        }
        previous_end = Some(seg.range.end_ms);
    }
    Ok(hours)
}

/// Resolves a single-day local hour selection against the day's actual `LocalHourSlot`s.
/// - Nonexistent DST hour (e.g. 02:00 on a 23h spring-forward day) returns an explicit error.
/// - Repeated DST hour (e.g. 01:00 on a 25h fall-back day) spans BOTH occurrences unless an
///   explicit `exact_interval` disambiguates a specific occurrence.
pub fn resolve_day_slots_range(
    day: i32,
    day_slots: &[LocalHourSlot],
    exact_hours: Option<(u8, u8)>,
    exact_interval: Option<TimeRange>,
) -> Result<TimeRange, String> {
    if let Some(iv) = exact_interval {
        if iv.start_ms >= iv.end_ms {
            return Err("精确小时时间范围非法".into());
        }
        return Ok(iv);
    }
    if day_slots.is_empty() {
        return Err(format!("日期 {day} 在历史时区中无有效小时槽"));
    }
    match exact_hours {
        None => Ok(TimeRange {
            start_ms: day_slots.first().unwrap().range.start_ms,
            end_ms: day_slots.last().unwrap().range.end_ms,
        }),
        Some((ef, et)) => {
            let matching: Vec<&LocalHourSlot> = day_slots
                .iter()
                .filter(|s| hour_in_exact_range(s.local_hour, ef, et))
                .collect();
            if matching.is_empty() {
                return Err(format!(
                    "所选时段 {ef:02}:00~{et:02}:00 在 {day}（夏令时跳变日）不存在"
                ));
            }
            Ok(TimeRange {
                start_ms: matching.first().unwrap().range.start_ms,
                end_ms: matching.last().unwrap().range.end_ms,
            })
        }
    }
}

/// Resolves a multi-day (`lo < hi`) continuous local hour selection `[lo ef:00, hi et:00)` against
/// the start day's and end day's exact `LocalHourSlot`s, preserving DST spring-forward/fall-back semantics.
pub fn resolve_multiday_slots_range(
    lo: i32,
    start_slots: &[LocalHourSlot],
    hi: i32,
    end_slots: &[LocalHourSlot],
    exact_hours: Option<(u8, u8)>,
    exact_interval: Option<TimeRange>,
) -> Result<TimeRange, String> {
    if let Some(iv) = exact_interval {
        if iv.start_ms >= iv.end_ms {
            return Err("精确小时时间范围非法".into());
        }
        return Ok(iv);
    }
    if start_slots.is_empty() {
        return Err(format!("起始日期 {lo} 在历史时区中无有效小时槽"));
    }
    if end_slots.is_empty() {
        return Err(format!("结束日期 {hi} 在历史时区中无有效小时槽"));
    }
    match exact_hours {
        None => Ok(TimeRange {
            start_ms: start_slots.first().unwrap().range.start_ms,
            end_ms: end_slots.last().unwrap().range.end_ms,
        }),
        Some((ef, et)) => {
            validate_exact_hours(lo, hi, ef, et)?;
            let start_slot = start_slots
                .iter()
                .find(|s| s.local_hour == ef)
                .ok_or_else(|| {
                    format!("起始时段 {lo} {ef:02}:00 在夏令时跳变日不存在")
                })?;
            let end_ms = if et == 0 {
                end_slots.first().unwrap().range.start_ms
            } else if et == 24 {
                end_slots.last().unwrap().range.end_ms
            } else {
                let end_slot = end_slots
                    .iter()
                    .find(|s| s.local_hour == et)
                    .ok_or_else(|| {
                        format!("结束时段 {hi} {et:02}:00 在夏令时跳变日不存在")
                    })?;
                end_slot.range.start_ms
            };
            if start_slot.range.start_ms >= end_ms {
                return Err("所选跨日连续时段起止边界非法".into());
            }
            Ok(TimeRange {
                start_ms: start_slot.range.start_ms,
                end_ms,
            })
        }
    }
}

#[cfg(windows)]
mod win_tz {
    use super::*;
    use windows::Win32::{
        Foundation::{ERROR_NO_MORE_ITEMS, FILETIME, SYSTEMTIME},
        System::Time::{
            DYNAMIC_TIME_ZONE_INFORMATION, EnumDynamicTimeZoneInformation, FileTimeToSystemTime,
            SystemTimeToFileTime, SystemTimeToTzSpecificLocalTimeEx,
        },
    };

    fn wide_str(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    fn ft_ticks(ft: FILETIME) -> i64 {
        ((u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)) as i64
    }

    fn utc_ms_to_filetime(utc_ms: i64) -> Result<(FILETIME, i64), String> {
        let win_ms = utc_ms
            .checked_add(UNIX_TO_WIN_EPOCH_MS)
            .ok_or_else(|| "UTC 时间戳溢出".to_string())?;
        if win_ms < 0 {
            return Err("UTC 时间戳早于 Windows FILETIME 纪元 (1601-01-01)".into());
        }
        let ticks = win_ms
            .checked_mul(10_000)
            .ok_or_else(|| "FILETIME tick 溢出".to_string())?;
        Ok((
            FILETIME {
                dwLowDateTime: ticks as u32,
                dwHighDateTime: (ticks >> 32) as u32,
            },
            ticks,
        ))
    }

    #[derive(Clone)]
    pub struct HistoryTimeZone {
        info: DYNAMIC_TIME_ZONE_INFORMATION,
        id: String,
    }

    impl std::fmt::Debug for HistoryTimeZone {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("HistoryTimeZone")
                .field("id", &self.id)
                .finish()
        }
    }

    impl PartialEq for HistoryTimeZone {
        fn eq(&self, other: &Self) -> bool {
            self.id == other.id
        }
    }

    impl Eq for HistoryTimeZone {}

    impl HistoryTimeZone {
        /// Resolves a Windows `TimeZoneKeyName` (as reported in `Hello.history_time_zone`) via
        /// `EnumDynamicTimeZoneInformation`. Never falls back silently to current local timezone.
        pub fn named(id: &str) -> Result<Self, String> {
            let trimmed = id.trim();
            if trimmed.is_empty() {
                return Err("服务端未提供有效的历史时区标识".into());
            }
            for index in 0..2048u32 {
                let mut info = DYNAMIC_TIME_ZONE_INFORMATION::default();
                let code = unsafe { EnumDynamicTimeZoneInformation(index, &mut info) };
                if code == ERROR_NO_MORE_ITEMS.0 {
                    break;
                }
                if code != 0 {
                    return Err(format!("枚举 Windows 时区失败（错误 {code}）"));
                }
                if wide_str(&info.TimeZoneKeyName) == trimmed {
                    return Ok(Self {
                        info,
                        id: trimmed.to_string(),
                    });
                }
            }
            Err(format!("未知的 Windows 历史时区：{trimmed}"))
        }

        pub fn id(&self) -> &str {
            &self.id
        }

        /// Converts a UTC timestamp (`ms`) into its local `(year, month, day, hour, minute)` and
        /// exact UTC offset in minutes in this Windows time zone.
        fn utc_ms_to_local_parts(&self, utc_ms: i64) -> Result<(SYSTEMTIME, i32), String> {
            let (ft, ticks) = utc_ms_to_filetime(utc_ms)?;
            let mut utc_st = SYSTEMTIME::default();
            let mut local_st = SYSTEMTIME::default();
            let mut local_ft = FILETIME::default();
            unsafe {
                FileTimeToSystemTime(&ft, &mut utc_st)
                    .map_err(|e| format!("FileTimeToSystemTime 失败：{e}"))?;
                SystemTimeToTzSpecificLocalTimeEx(Some(&self.info), &utc_st, &mut local_st)
                    .map_err(|e| format!("SystemTimeToTzSpecificLocalTimeEx 失败：{e}"))?;
                SystemTimeToFileTime(&local_st, &mut local_ft)
                    .map_err(|e| format!("SystemTimeToFileTime 失败：{e}"))?;
            }
            let offset_min = ((ft_ticks(local_ft) - ticks) / 600_000_000) as i32;
            Ok((local_st, offset_min))
        }

        pub fn offset_minutes(&self, utc_ms: i64) -> Result<i32, String> {
            Ok(self.utc_ms_to_local_parts(utc_ms)?.1)
        }

        /// Returns the local civil date (`YYYYMMDD`) corresponding to `utc_ms` in this time zone.
        pub fn utc_ms_to_local_day(&self, utc_ms: i64) -> Result<i32, String> {
            let (st, _) = self.utc_ms_to_local_parts(utc_ms)?;
            Ok(ymd_to_yyyymmdd(
                i32::from(st.wYear),
                st.wMonth as u8,
                st.wDay as u8,
            ))
        }

        /// Generates contiguous offset spans across `[start_ms, end_ms)` by probing hour boundaries
        /// and binary-searching exact minute transitions whenever offset changes.
        fn offset_spans(&self, start_ms: i64, end_ms: i64) -> Result<Vec<OffsetSpan>, String> {
            if start_ms >= end_ms {
                return Err("时区扫描窗口非法".into());
            }
            let mut spans = Vec::new();
            let mut seg_start = start_ms;
            let mut cur_offset = self.offset_minutes(start_ms)?;
            let mut probe = start_ms;

            while probe < end_ms {
                let next_probe = (probe + HOUR_MS).min(end_ms);
                let next_offset = self.offset_minutes(next_probe)?;
                if next_offset != cur_offset {
                    // Windows time-zone transitions are minute-aligned: binary search exact minute.
                    let mut lo_min = 0i64;
                    let mut hi_min = (next_probe - probe + MINUTE_MS - 1) / MINUTE_MS;
                    while lo_min + 1 < hi_min {
                        let mid = (lo_min + hi_min) / 2;
                        let at = (probe + mid * MINUTE_MS).min(next_probe);
                        if self.offset_minutes(at)? == cur_offset {
                            lo_min = mid;
                        } else {
                            hi_min = mid;
                        }
                    }
                    let transition = (probe + hi_min * MINUTE_MS).min(next_probe);
                    let trans_offset = self.offset_minutes(transition)?;
                    if transition > seg_start {
                        spans.push(OffsetSpan {
                            range: TimeRange {
                                start_ms: seg_start,
                                end_ms: transition,
                            },
                            utc_offset_minutes: cur_offset,
                        });
                    }
                    seg_start = transition;
                    cur_offset = trans_offset;
                }
                probe = next_probe;
            }
            if end_ms > seg_start {
                spans.push(OffsetSpan {
                    range: TimeRange {
                        start_ms: seg_start,
                        end_ms,
                    },
                    utc_offset_minutes: cur_offset,
                });
            }
            Ok(spans)
        }

        /// Returns the exact ordered `LocalHourSlot`s belonging to local civil date `day` (`YYYYMMDD`).
        /// Produces 23 slots on DST spring-forward days, 24 on normal days, and 25 on DST fall-back days.
        pub fn day_hours(&self, day: i32) -> Result<Vec<LocalHourSlot>, String> {
            let (y, m, d) = yyyymmdd_to_ymd(day);
            let approx_utc = ymd_to_ordinal(y, m, d).saturating_mul(DAY_MS);
            // Scan +/-16h around UTC midnight of `day` and `day+1` to cover every UTC-14..UTC+14 zone.
            let scan_start = approx_utc - 16 * HOUR_MS;
            let scan_end = approx_utc + 40 * HOUR_MS;
            let spans = self.offset_spans(scan_start, scan_end)?;
            let all_hours = generate_local_hours_from_segments(&spans)?;
            let filtered: Vec<LocalHourSlot> = all_hours
                .into_iter()
                .filter(|h| h.local_date == day)
                .collect();
            if filtered.is_empty() {
                return Err(format!(
                    "无法在历史时区 {} 中解析日期 {day} 的本地小时边界",
                    self.id
                ));
            }
            Ok(filtered)
        }

        /// Converts UI selected local date range `[from_day, to_day]` (inclusive) and optional
        /// single-day exact hour / exact UTC interval into an exact UTC `TimeRange`.
        pub fn date_range_to_utc(
            &self,
            from_day: i32,
            to_day: i32,
            exact_hours: Option<(u8, u8)>,
            exact_interval: Option<TimeRange>,
        ) -> Result<TimeRange, String> {
            let (lo, hi) = if from_day <= to_day {
                (from_day, to_day)
            } else {
                (to_day, from_day)
            };
            if lo == hi {
                if let Some(iv) = exact_interval {
                    if iv.start_ms < iv.end_ms {
                        return Ok(iv);
                    }
                    return Err("精确小时时间范围非法".into());
                }
                let slots = self.day_hours(lo)?;
                return resolve_day_slots_range(lo, &slots, exact_hours, None);
            }
            let start_slots = self.day_hours(lo)?;
            let end_slots = self.day_hours(hi)?;
            resolve_multiday_slots_range(
                lo,
                &start_slots,
                hi,
                &end_slots,
                exact_hours,
                exact_interval,
            )
        }

        /// Resolves a `PeriodPreset` (`Today` / `Yesterday` / `Last7Days` / `ThisMonth`) relative
        /// to `now_ms` in this service history time zone.
        pub fn period_preset_range_utc(
            &self,
            preset: PeriodPreset,
            now_ms: i64,
        ) -> Result<TimeRange, String> {
            let today = self.utc_ms_to_local_day(now_ms)?;
            let (from_day, to_day) = match preset {
                PeriodPreset::Today => (today, today),
                PeriodPreset::Yesterday => {
                    let y = add_days(today, -1);
                    (y, y)
                }
                PeriodPreset::Last7Days => (add_days(today, -6), today),
                PeriodPreset::ThisMonth => {
                    let (y, m, _) = yyyymmdd_to_ymd(today);
                    (ymd_to_yyyymmdd(y, m, 1), today)
                }
            };
            self.date_range_to_utc(from_day, to_day, None, None)
        }

        /// Returns the last day of the month containing `day` (helper for preset alignment).
        pub fn month_end_day(day: i32) -> i32 {
            let (y, m, _) = yyyymmdd_to_ymd(day);
            ymd_to_yyyymmdd(y, m, days_in_month(y, m))
        }
    }
}

#[cfg(not(windows))]
mod win_tz {
    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct HistoryTimeZone {
        id: String,
    }

    impl HistoryTimeZone {
        pub fn named(id: &str) -> Result<Self, String> {
            if id.trim().eq_ignore_ascii_case("UTC") {
                Ok(Self { id: "UTC".into() })
            } else {
                Err(format!("非 Windows 平台不支持解析 Windows 时区：{id}"))
            }
        }

        pub fn id(&self) -> &str {
            &self.id
        }

        pub fn utc_ms_to_local_day(&self, utc_ms: i64) -> Result<i32, String> {
            let (y, m, d) = ordinal_to_ymd(utc_ms.div_euclid(DAY_MS));
            Ok(ymd_to_yyyymmdd(y, m, d))
        }

        pub fn day_hours(&self, day: i32) -> Result<Vec<LocalHourSlot>, String> {
            let (y, m, d) = yyyymmdd_to_ymd(day);
            let start = ymd_to_ordinal(y, m, d) * DAY_MS;
            generate_local_hours_from_segments(&[OffsetSpan {
                range: TimeRange {
                    start_ms: start,
                    end_ms: start + DAY_MS,
                },
                utc_offset_minutes: 0,
            }])
        }

        pub fn date_range_to_utc(
            &self,
            from_day: i32,
            to_day: i32,
            exact_hours: Option<(u8, u8)>,
            exact_interval: Option<TimeRange>,
        ) -> Result<TimeRange, String> {
            let (lo, hi) = if from_day <= to_day {
                (from_day, to_day)
            } else {
                (to_day, from_day)
            };
            if lo == hi {
                let slots = self.day_hours(lo)?;
                return resolve_day_slots_range(lo, &slots, exact_hours, exact_interval);
            }
            let s = self.day_hours(lo)?;
            let e = self.day_hours(hi)?;
            resolve_multiday_slots_range(lo, &s, hi, &e, exact_hours, exact_interval)
        }

        pub fn period_preset_range_utc(
            &self,
            preset: PeriodPreset,
            now_ms: i64,
        ) -> Result<TimeRange, String> {
            let today = self.utc_ms_to_local_day(now_ms)?;
            let (from_day, to_day) = match preset {
                PeriodPreset::Today => (today, today),
                PeriodPreset::Yesterday => {
                    let y = add_days(today, -1);
                    (y, y)
                }
                PeriodPreset::Last7Days => (add_days(today, -6), today),
                PeriodPreset::ThisMonth => {
                    let (y, m, _) = yyyymmdd_to_ymd(today);
                    (ymd_to_yyyymmdd(y, m, 1), today)
                }
            };
            self.date_range_to_utc(from_day, to_day, None, None)
        }
    }
}

pub use win_tz::HistoryTimeZone;

#[cfg(test)]
mod tests {
    use super::*;

    fn utc_ms(y: i32, m: u8, d: u8, hour: u8) -> i64 {
        ymd_to_ordinal(y, m, d) * DAY_MS + i64::from(hour) * HOUR_MS
    }

    #[test]
    #[cfg(windows)]
    fn china_standard_time_full_day_boundaries_shift_eight_hours_from_utc() {
        let tz = HistoryTimeZone::named("China Standard Time").expect("resolve China Standard Time");
        let range = tz
            .date_range_to_utc(20261210, 20261210, None, None)
            .unwrap();
        // 2026-12-10 00:00 +08:00 == 2026-12-09 16:00 UTC
        // 2026-12-11 00:00 +08:00 == 2026-12-10 16:00 UTC
        assert_eq!(range.start_ms, utc_ms(2026, 12, 9, 16));
        assert_eq!(range.end_ms, utc_ms(2026, 12, 10, 16));
        assert_eq!(range.end_ms - range.start_ms, 24 * HOUR_MS);

        // Multi-day range 2026-12-08..=2026-12-10
        let multi = tz
            .date_range_to_utc(20261208, 20261210, None, None)
            .unwrap();
        assert_eq!(multi.start_ms, utc_ms(2026, 12, 7, 16));
        assert_eq!(multi.end_ms, utc_ms(2026, 12, 10, 16));
        assert_eq!(multi.end_ms - multi.start_ms, 72 * HOUR_MS);

        // Local date conversion respects +08:00 (2026-12-09 16:30 UTC is already 2026-12-10 in CST)
        assert_eq!(
            tz.utc_ms_to_local_day(utc_ms(2026, 12, 9, 16) + 30 * MINUTE_MS)
                .unwrap(),
            20261210
        );
        assert_eq!(
            tz.utc_ms_to_local_day(utc_ms(2026, 12, 9, 15) + 59 * MINUTE_MS)
                .unwrap(),
            20261209
        );
    }

    #[test]
    #[cfg(windows)]
    fn eastern_standard_time_preserves_dst_23h_nonexistent_and_25h_repeated_hours() {
        let tz = HistoryTimeZone::named("Eastern Standard Time")
            .expect("resolve Eastern Standard Time");

        // 2026-03-08: Spring forward (02:00 EST -> 03:00 EDT), 23-hour day!
        let spring_slots = tz.day_hours(20260308).unwrap();
        assert_eq!(spring_slots.len(), 23, "spring-forward day must have 23 hours");
        assert!(
            spring_slots.iter().all(|s| s.local_hour != 2),
            "02:00 does not exist on 2026-03-08 in Eastern Standard Time"
        );
        let spring_full = tz.date_range_to_utc(20260308, 20260308, None, None).unwrap();
        assert_eq!(spring_full.start_ms, utc_ms(2026, 3, 8, 5));
        assert_eq!(spring_full.end_ms, utc_ms(2026, 3, 9, 4));
        assert_eq!(spring_full.end_ms - spring_full.start_ms, 23 * HOUR_MS);

        // Selecting nonexistent hour [02:00, 03:00) MUST return an explicit error
        let missing_err = tz
            .date_range_to_utc(20260308, 20260308, Some((2, 3)), None)
            .unwrap_err();
        assert!(missing_err.contains("不存在"), "unexpected error: {missing_err}");

        // Selecting [01:00, 04:00) spans 01:00 EST (06:00 UTC) and 03:00 EDT (07:00..08:00 UTC) = 2h
        let span_across = tz
            .date_range_to_utc(20260308, 20260308, Some((1, 4)), None)
            .unwrap();
        assert_eq!(span_across.start_ms, utc_ms(2026, 3, 8, 6));
        assert_eq!(span_across.end_ms, utc_ms(2026, 3, 8, 8));
        assert_eq!(span_across.end_ms - span_across.start_ms, 2 * HOUR_MS);

        // 2026-11-01: Fall back (02:00 EDT -> 01:00 EST), 25-hour day!
        let fall_slots = tz.day_hours(20261101).unwrap();
        assert_eq!(fall_slots.len(), 25, "fall-back day must have 25 hours");
        let hour1: Vec<&LocalHourSlot> = fall_slots.iter().filter(|s| s.local_hour == 1).collect();
        assert_eq!(hour1.len(), 2, "01:00 occurs twice on 2026-11-01");
        assert_eq!(hour1[0].utc_offset_minutes, -240);
        assert_eq!(hour1[0].range.start_ms, utc_ms(2026, 11, 1, 5));
        assert_eq!(hour1[1].utc_offset_minutes, -300);
        assert_eq!(hour1[1].range.start_ms, utc_ms(2026, 11, 1, 6));

        let fall_full = tz.date_range_to_utc(20261101, 20261101, None, None).unwrap();
        assert_eq!(fall_full.start_ms, utc_ms(2026, 11, 1, 4));
        assert_eq!(fall_full.end_ms, utc_ms(2026, 11, 2, 5));
        assert_eq!(fall_full.end_ms - fall_full.start_ms, 25 * HOUR_MS);

        // Clock-hour query [01:00, 02:00) spans BOTH repeated 01:00 hours (2h total)
        let both_hour1 = tz
            .date_range_to_utc(20261101, 20261101, Some((1, 2)), None)
            .unwrap();
        assert_eq!(both_hour1.start_ms, utc_ms(2026, 11, 1, 5));
        assert_eq!(both_hour1.end_ms, utc_ms(2026, 11, 1, 7));
        assert_eq!(both_hour1.end_ms - both_hour1.start_ms, 2 * HOUR_MS);

        // Exact interval disambiguates first vs second 01:00 occurrence cleanly
        let first_only = tz
            .date_range_to_utc(20261101, 20261101, Some((1, 2)), Some(hour1[0].range))
            .unwrap();
        assert_eq!(first_only, hour1[0].range);
        let second_only = tz
            .date_range_to_utc(20261101, 20261101, Some((1, 2)), Some(hour1[1].range))
            .unwrap();
        assert_eq!(second_only, hour1[1].range);
    }

    #[test]
    #[cfg(windows)]
    fn multiday_continuous_exact_hours_resolve_exact_utc_and_dst_boundaries() {
        let cst = HistoryTimeZone::named("China Standard Time").expect("CST");
        // 2026-12-09 22:00 +08:00 == 2026-12-09 14:00 UTC
        // 2026-12-10 06:00 +08:00 == 2026-12-09 22:00 UTC (8 hours continuous span)
        let r = cst
            .date_range_to_utc(20261209, 20261210, Some((22, 6)), None)
            .expect("multiday CST exact hours");
        assert_eq!(r.start_ms, utc_ms(2026, 12, 9, 14));
        assert_eq!(r.end_ms, utc_ms(2026, 12, 9, 22));
        assert_eq!(r.end_ms - r.start_ms, 8 * HOUR_MS);

        // Cross-DST spring-forward continuous span in Eastern Standard Time:
        // 2026-03-07 23:00 EST (2026-03-08 04:00 UTC) .. 2026-03-08 04:00 EDT (2026-03-08 08:00 UTC) = 4h (02:00 skipped)
        let est = HistoryTimeZone::named("Eastern Standard Time").expect("EST");
        let spring = est
            .date_range_to_utc(20260307, 20260308, Some((23, 4)), None)
            .expect("cross-DST continuous span");
        assert_eq!(spring.start_ms, utc_ms(2026, 3, 8, 4));
        assert_eq!(spring.end_ms, utc_ms(2026, 3, 8, 8));
        assert_eq!(spring.end_ms - spring.start_ms, 4 * HOUR_MS);

        // Ending directly on nonexistent 02:00 on 2026-03-08 returns explicit error
        let missing_end = est
            .date_range_to_utc(20260307, 20260308, Some((23, 2)), None)
            .unwrap_err();
        assert!(missing_end.contains("不存在"), "unexpected err: {missing_end}");
    }

    #[test]
    #[cfg(windows)]
    fn unknown_timezone_returns_explicit_error_never_falls_back() {
        assert!(HistoryTimeZone::named("Invalid/Not_A_Windows_TZ").is_err());
        assert!(HistoryTimeZone::named("").is_err());
    }
}
