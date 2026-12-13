use crate::win::*;
use netfacet_core::CoreError;
use netfacet_core::history::{HistoryHour, OffsetSegment, generate_hours};
use netfacet_protocol::TimeRange;
use windows::{
    Win32::{
        Foundation::{ERROR_NO_MORE_ITEMS, FILETIME, SYSTEMTIME},
        System::Time::*,
    },
    core::{Error, Result},
};
pub struct Zone {
    info: DYNAMIC_TIME_ZONE_INFORMATION,
    pub id: String,
}
impl Zone {
    pub fn current() -> Result<Self> {
        let mut info = DYNAMIC_TIME_ZONE_INFORMATION::default();
        if unsafe { GetDynamicTimeZoneInformation(&mut info) } == u32::MAX {
            return Err(Error::from_thread());
        }
        Ok(Self {
            id: string(&info.TimeZoneKeyName),
            info,
        })
    }
    pub fn named(id: &str) -> Result<Self> {
        for index in 0..1024 {
            let mut info = DYNAMIC_TIME_ZONE_INFORMATION::default();
            let code = unsafe { EnumDynamicTimeZoneInformation(index, &mut info) };
            if code == ERROR_NO_MORE_ITEMS.0 {
                break;
            }
            if code != 0 {
                return Err(Error::from_hresult(crate::win::hresult(code)));
            }
            if string(&info.TimeZoneKeyName) == id {
                return Ok(Self {
                    info,
                    id: id.into(),
                });
            }
        }
        Err(crate::security::denied())
    }
    fn offset(&self, ms: i64) -> Result<i32> {
        let ticks = (ms + 11_644_473_600_000) * 10_000;
        let ft = FILETIME {
            dwLowDateTime: ticks as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        };
        let mut utc = SYSTEMTIME::default();
        let mut local = SYSTEMTIME::default();
        let mut local_ft = FILETIME::default();
        unsafe {
            FileTimeToSystemTime(&ft, &mut utc)?;
            SystemTimeToTzSpecificLocalTimeEx(Some(&self.info), &utc, &mut local)?;
            SystemTimeToFileTime(&local, &mut local_ft)?;
        }
        Ok(((crate::win::ticks(local_ft) - ticks) / 600_000_000) as i32)
    }
    /// Windows time-zone transitions and offsets are minute-aligned. Preserve short/repeated hours.
    pub fn hours(&self, around: i64) -> Result<Vec<HistoryHour>> {
        let start = (around.div_euclid(86_400_000) - 2) * 86_400_000;
        let end = start + 5 * 86_400_000;
        let mut segments = Vec::new();
        let mut segment = start;
        let mut offset = self.offset(start)?;
        for minute in 1..=5 * 24 * 60 {
            let at = start + minute * 60_000;
            if at == end {
                break;
            }
            let next = self.offset(at)?;
            if next != offset {
                segments.push(OffsetSegment {
                    range: TimeRange {
                        start_ms: segment,
                        end_ms: at,
                    },
                    utc_offset_minutes: offset,
                });
                segment = at;
                offset = next;
            }
        }
        segments.push(OffsetSegment {
            range: TimeRange {
                start_ms: segment,
                end_ms: end,
            },
            utc_offset_minutes: offset,
        });
        generate_hours(&segments).map_err(|_| crate::security::denied())
    }

    /// Resolve missing query calendar hours using the database zone's Windows rules.
    pub fn history_hours(
        &self,
        range: TimeRange,
        check: impl Fn() -> netfacet_core::Result<()>,
    ) -> netfacet_core::Result<Vec<HistoryHour>> {
        const MINUTE: i64 = 60_000;
        const HOUR: i64 = 60 * MINUTE;
        // Pad both ends so arbitrary request endpoints cannot become artificial hour boundaries.
        let start = (range.start_ms.div_euclid(HOUR) - 1) * HOUR;
        let end = (range.end_ms.div_euclid(HOUR) + 2) * HOUR;
        let offset_at = |ms| self.offset(ms).map_err(|_| CoreError::PrecisionUnavailable);
        let mut segments = Vec::new();
        let mut segment_start = start;
        let mut offset = offset_at(start)?;
        let mut probe = start + HOUR;
        while probe < end {
            check()?;
            let next = offset_at(probe)?;
            if next != offset {
                // Windows seasonal transitions are separated by more than an hour.
                // Find the exact transition minute inside the changed probe interval.
                let mut lo = (probe - HOUR) / MINUTE;
                let mut hi = probe / MINUTE;
                while hi - lo > 1 {
                    let mid = lo + (hi - lo) / 2;
                    if offset_at(mid * MINUTE)? == offset {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                let transition = hi * MINUTE;
                segments.push(OffsetSegment {
                    range: TimeRange {
                        start_ms: segment_start,
                        end_ms: transition,
                    },
                    utc_offset_minutes: offset,
                });
                segment_start = transition;
                offset = next;
            }
            probe += HOUR;
        }
        segments.push(OffsetSegment {
            range: TimeRange {
                start_ms: segment_start,
                end_ms: end,
            },
            utc_offset_minutes: offset,
        });
        let mut hours = generate_hours(&segments)?;
        hours.retain(|hour| {
            hour.range.start_ms < range.end_ms && hour.range.end_ms > range.start_ms
        });
        Ok(hours)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use netfacet_core::history::days_from_civil;

    #[test]
    fn history_calendar_preserves_repeated_and_short_windows_hours() {
        const HOUR: i64 = 3_600_000;
        const DAY: i64 = 24 * HOUR;
        let eastern = Zone::named("Eastern Standard Time").unwrap();
        let day = days_from_civil(2024, 11, 3) * DAY;
        let repeated = eastern
            .history_hours(
                TimeRange {
                    start_ms: day + 5 * HOUR,
                    end_ms: day + 7 * HOUR,
                },
                || Ok(()),
            )
            .unwrap();
        assert_eq!(repeated.len(), 2);
        assert!(repeated.iter().all(|h| h.local_hour == 1));
        assert_eq!(repeated[0].utc_offset_minutes, -240);
        assert_eq!(repeated[1].utc_offset_minutes, -300);

        let lord_howe = Zone::named("Lord Howe Standard Time").unwrap();
        let transition = days_from_civil(2026, 10, 3) * DAY + 15 * HOUR + HOUR / 2;
        let short = lord_howe
            .history_hours(
                TimeRange {
                    start_ms: transition,
                    end_ms: transition + HOUR / 2,
                },
                || Ok(()),
            )
            .unwrap();
        assert_eq!(short.len(), 1);
        assert_eq!(short[0].local_hour, 2);
        assert_eq!(short[0].utc_offset_minutes, 660);
        assert_eq!(short[0].range.end_ms - short[0].range.start_ms, HOUR / 2);
    }
}
