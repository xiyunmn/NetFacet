//! Byte/bit rate and volume formatting following NetFacet's v5 display standards.
//!
//! Zero bytes/sec formats explicitly as `0 B/s` (or `0 bps`), never as an ambiguous dash.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateUnit {
    BytesPerSec,
    BitsPerSec,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeBase {
    /// Binary 1024 (KiB / MiB / GiB / TiB)
    Iec1024,
    /// Decimal 1000 (KB / MB / GB / TB)
    Si1000,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormattedParts {
    pub value: String,
    pub unit: &'static str,
}

impl FormattedParts {
    pub fn joined(&self) -> String {
        format!("{} {}", self.value, self.unit)
    }
}

pub fn fmt_size_parts(bytes: u64, base: SizeBase) -> FormattedParts {
    if bytes == 0 {
        return FormattedParts {
            value: "0".to_string(),
            unit: "B",
        };
    }

    let (k, units): (f64, [&'static str; 5]) = match base {
        SizeBase::Iec1024 => (1024.0, ["B", "KiB", "MiB", "GiB", "TiB"]),
        SizeBase::Si1000 => (1000.0, ["B", "KB", "MB", "GB", "TB"]),
    };

    let mut v = bytes as f64;
    let mut idx = 0usize;
    while v >= k && idx + 1 < units.len() {
        v /= k;
        idx += 1;
    }

    let value = if idx == 0 {
        format!("{}", bytes)
    } else if v >= 100.0 {
        format!("{:.0}", v)
    } else if v >= 10.0 {
        format!("{:.1}", v)
    } else {
        format!("{:.2}", v)
    };

    FormattedParts {
        value,
        unit: units[idx],
    }
}

pub fn fmt_size(bytes: u64, base: SizeBase) -> String {
    fmt_size_parts(bytes, base).joined()
}

pub fn fmt_rate(bytes_per_sec: f64, unit: RateUnit) -> String {
    let clamped = if bytes_per_sec.is_finite() && bytes_per_sec > 0.0 {
        bytes_per_sec
    } else {
        0.0
    };

    match unit {
        RateUnit::BytesPerSec => {
            if clamped < 1.0 {
                "0 B/s".to_string()
            } else if clamped < 1024.0 {
                format!("{:.0} B/s", clamped)
            } else if clamped < 1024.0 * 1024.0 {
                let kb = clamped / 1024.0;
                if kb >= 100.0 {
                    format!("{:.0} KB/s", kb)
                } else {
                    format!("{:.1} KB/s", kb)
                }
            } else if clamped < 1024.0 * 1024.0 * 1024.0 {
                let mb = clamped / (1024.0 * 1024.0);
                if mb >= 100.0 {
                    format!("{:.1} MB/s", mb)
                } else {
                    format!("{:.2} MB/s", mb)
                }
            } else {
                format!("{:.2} GB/s", clamped / (1024.0 * 1024.0 * 1024.0))
            }
        }
        RateUnit::BitsPerSec => {
            let bps = clamped * 8.0;
            if bps < 1.0 {
                "0 bps".to_string()
            } else if bps < 1000.0 {
                format!("{:.0} bps", bps)
            } else if bps < 1_000_000.0 {
                format!("{:.0} Kbps", bps / 1000.0)
            } else if bps < 1_000_000_000.0 {
                format!("{:.1} Mbps", bps / 1_000_000.0)
            } else {
                format!("{:.2} Gbps", bps / 1_000_000_000.0)
            }
        }
    }
}

/// Formats unix millisecond timestamp as local-offset HH:MM:SS (or HH:MM:SS.mmm when `with_ms` is true).
pub fn fmt_clock_hms(unix_ms: i64, tz_offset_secs: i32, with_ms: bool) -> String {
    let total_ms = unix_ms + (tz_offset_secs as i64) * 1000;
    let ms = total_ms.rem_euclid(1000);
    let secs_of_day = total_ms.div_euclid(1000).rem_euclid(86_400);
    let h = secs_of_day / 3600;
    let m = (secs_of_day % 3600) / 60;
    let s = secs_of_day % 60;
    if with_ms {
        format!("{h:02}:{m:02}:{s:02}.{ms:03}")
    } else {
        format!("{h:02}:{m:02}:{s:02}")
    }
}

/// Strips Windows verbatim device prefixes (`\\?\` and `\\?\UNC\`) for clean UI display and copying
/// without modifying underlying rule/Win32 paths.
pub fn clean_display_path(raw: &str) -> String {
    let raw = raw.trim();
    let normalized;
    let path = if raw.contains('/') {
        normalized = raw.replace('/', "\\");
        normalized.as_str()
    } else {
        raw
    };
    if let Some(rest) = path
        .strip_prefix(r"\\?\")
        .or_else(|| path.strip_prefix(r"\??\"))
    {
        if rest
            .get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(r"UNC\"))
        {
            return format!(r"\\{}", &rest[4..]);
        }
        if matches!(rest.as_bytes(), [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic()) {
            return rest.to_string();
        }
    }
    path.to_string()
}

/// Formats a compact human-readable duration (e.g. `4.5s`, `1m 32s`, `15m 00s`).
pub fn fmt_duration_compact(secs: f64) -> String {
    let s = if secs.is_finite() && secs > 0.0 {
        secs
    } else {
        0.0
    };
    if s < 10.0 {
        format!("{s:.1}s")
    } else if s < 60.0 {
        format!("{:.0}s", s.round())
    } else {
        let total = s.round() as u64;
        let m = total / 60;
        let rem = total % 60;
        if m < 60 {
            format!("{m}m {rem:02}s")
        } else {
            let h = m / 60;
            let rm = m % 60;
            format!("{h}h {rm:02}m")
        }
    }
}

/// Compact byte-size label used on dense callouts/axes (e.g. `1.2 GiB`, `442 MiB`).
pub fn fmt_size_compact(bytes: u64, base: SizeBase) -> String {
    let parts = fmt_size_parts(bytes, base);
    if parts.unit == "B" {
        return parts.joined();
    }
    let val = if let Ok(v) = parts.value.parse::<f64>() {
        if v >= 100.0 {
            format!("{v:.0}")
        } else if v >= 10.0 {
            format!("{v:.1}")
        } else {
            format!("{v:.1}")
        }
    } else {
        parts.value
    };
    format!("{val} {}", parts.unit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_distinguishes_zero_and_small_bytes() {
        assert_eq!(fmt_rate(0.0, RateUnit::BytesPerSec), "0 B/s");
        assert_eq!(fmt_rate(256.0, RateUnit::BytesPerSec), "256 B/s");
        assert_eq!(fmt_rate(1536.0, RateUnit::BytesPerSec), "1.5 KB/s");
        assert_eq!(fmt_rate(1024.0 * 1024.0 * 8.42, RateUnit::BytesPerSec), "8.42 MB/s");
        assert_eq!(fmt_rate(0.0, RateUnit::BitsPerSec), "0 bps");
        assert_eq!(fmt_rate(125_000.0, RateUnit::BitsPerSec), "1.0 Mbps");
    }

    #[test]
    fn size_respects_binary_and_decimal_bases() {
        assert_eq!(fmt_size(0, SizeBase::Iec1024), "0 B");
        assert_eq!(fmt_size(1024 * 1024 * 1024, SizeBase::Iec1024), "1.00 GiB");
        assert_eq!(fmt_size(1_000_000_000, SizeBase::Si1000), "1.00 GB");
    }

    #[test]
    fn clock_formats_with_and_without_ms() {
        // 16:05:09.250 UTC+8 => 08:05:09.250 UTC
        let unix_ms = (8 * 3600 + 5 * 60 + 9) * 1000 + 250;
        assert_eq!(fmt_clock_hms(unix_ms, 8 * 3600, false), "16:05:09");
        assert_eq!(fmt_clock_hms(unix_ms, 8 * 3600, true), "16:05:09.250");
    }

    #[test]
    fn clean_display_path_strips_verbatim_prefixes() {
        assert_eq!(clean_display_path(r"\??\D:\Magpie\magpie.exe"), r"D:\Magpie\magpie.exe");
        assert_eq!(clean_display_path(r"//?/UnC/nas/软件/测试.exe"), r"\\nas\软件\测试.exe");
        assert_eq!(clean_display_path(r"\??\unc\nas\share\app.exe"), r"\\nas\share\app.exe");
        for path in [r"\\?\Volume{abc}\app.exe", r"\\.\pipe\app", r"\Device\HarddiskVolume2\app.exe", r"\\nas\share\app.exe"] {
            assert_eq!(clean_display_path(path), path);
        }
        assert_eq!(
            clean_display_path(r"\\?\C:\Users\fixture\AppData\Local\agy\bin\agy.exe"),
            r"C:\Users\fixture\AppData\Local\agy\bin\agy.exe"
        );
        assert_eq!(
            clean_display_path(r"\\?\UNC\fileserver\share\tool.exe"),
            r"\\fileserver\share\tool.exe"
        );
        assert_eq!(
            clean_display_path(r"C:\Windows\System32\svchost.exe"),
            r"C:\Windows\System32\svchost.exe"
        );
    }

    #[test]
    fn duration_compact_formats_cleanly() {
        assert_eq!(fmt_duration_compact(4.5), "4.5s");
        assert_eq!(fmt_duration_compact(42.0), "42s");
        assert_eq!(fmt_duration_compact(92.0), "1m 32s");
        assert_eq!(fmt_duration_compact(3660.0), "1h 01m");
    }
}
