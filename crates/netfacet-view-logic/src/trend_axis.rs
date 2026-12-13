//! Pure-Rust coordinate axis ticks, grid scaling, and pointer hit-testing for History Trend charts
//! (both bar and line modes).

use crate::format::{SizeBase, fmt_size};

/// A single Y-axis tick positioned at normalized fraction `frac` (`0.0` = bottom, `1.0` = top).
#[derive(Debug, Clone, PartialEq)]
pub struct TrendYTick {
    pub frac: f32,
    pub bytes: u64,
    pub label: String,
}

/// Computed nice ceiling and evenly spaced ticks for the History Trend Y-axis.
#[derive(Debug, Clone, PartialEq)]
pub struct TrendYAxis {
    pub ceiling_bytes: u64,
    /// Ordered from top (`1.0`) to bottom (`0.0`).
    pub ticks: Vec<TrendYTick>,
}

/// Computes a clean, human-readable ceiling and 5 evenly spaced Y-axis ticks (`100%`, `75%`,
/// `50%`, `25%`, `0%`) aligned to binary (`1024`) or decimal (`1000`) byte steps.
pub fn compute_nice_y_axis(max_bytes: u64, size_base: SizeBase) -> TrendYAxis {
    let ceiling_bytes = nice_byte_ceiling(max_bytes, size_base);
    let ticks = [1.0_f32, 0.75, 0.5, 0.25, 0.0]
        .into_iter()
        .map(|frac| {
            let bytes = if frac <= 0.0 {
                0
            } else {
                ((ceiling_bytes as f64) * (frac as f64)).round() as u64
            };
            let label = if bytes == 0 {
                "0".to_string()
            } else {
                fmt_size(bytes, size_base)
            };
            TrendYTick { frac, bytes, label }
        })
        .collect();
    TrendYAxis {
        ceiling_bytes,
        ticks,
    }
}

/// Rounds `max_bytes` up to a clean multiple in the appropriate unit tier (`B`, `KiB/KB`, `MiB/MB`,
/// `GiB/GB`, `TiB/TB`) so quarter intervals (`25%`, `50%`, `75%`) remain clean readable numbers.
pub fn nice_byte_ceiling(max_bytes: u64, size_base: SizeBase) -> u64 {
    let base: f64 = match size_base {
        SizeBase::Iec1024 => 1024.0,
        SizeBase::Si1000 => 1000.0,
    };
    if max_bytes == 0 {
        return base as u64;
    }

    let mut unit_scale = 1.0_f64;
    let mut scaled = max_bytes as f64;
    for _ in 0..4 {
        if scaled >= base {
            scaled /= base;
            unit_scale *= base;
        } else {
            break;
        }
    }

    // Choose a decade power inside the unit (1, 10, 100) and snap mantissa to clean steps
    // whose quarters stay tidy (1, 2, 4, 5, 6, 8, 10).
    let decade = 10.0_f64.powf(scaled.log10().floor().max(0.0));
    let norm = scaled / decade;
    let nice_norm = if norm <= 1.0 {
        1.0
    } else if norm <= 1.2 {
        1.2
    } else if norm <= 1.6 {
        1.6
    } else if norm <= 2.0 {
        2.0
    } else if norm <= 2.4 {
        2.4
    } else if norm <= 3.0 {
        3.0
    } else if norm <= 4.0 {
        4.0
    } else if norm <= 5.0 {
        5.0
    } else if norm <= 6.0 {
        6.0
    } else if norm <= 8.0 {
        8.0
    } else {
        10.0
    };

    ((nice_norm * decade * unit_scale).ceil() as u64).max(max_bytes).max(4)
}

/// A sampled X-axis tick with its bucket index, normalized X position (`0.0..=1.0`), and label.
#[derive(Debug, Clone, PartialEq)]
pub struct TrendXTick {
    pub index: usize,
    pub frac: f32,
    pub label: String,
}

/// Samples up to `max_ticks` non-crowded X-axis labels across `labels`, preserving endpoints
/// whenever there is room.
pub fn compute_x_axis_ticks(labels: &[String], max_ticks: usize, is_line: bool) -> Vec<TrendXTick> {
    let n = labels.len();
    if n == 0 || max_ticks == 0 {
        return Vec::new();
    }
    let pos_for = |idx: usize| -> f32 {
        if n <= 1 {
            0.5
        } else if is_line {
            idx as f32 / (n - 1) as f32
        } else {
            (idx as f32 + 0.5) / n as f32
        }
    };

    if n <= max_ticks {
        return labels
            .iter()
            .enumerate()
            .map(|(index, label)| TrendXTick {
                index,
                frac: pos_for(index),
                label: label.clone(),
            })
            .collect();
    }

    let step = ((n - 1) as f64 / (max_ticks - 1).max(1) as f64).ceil() as usize;
    let step = step.max(1);
    let mut indices = Vec::with_capacity(max_ticks + 1);
    let mut idx = 0;
    while idx < n {
        indices.push(idx);
        idx += step;
    }
    if let Some(&last) = indices.last() {
        let min_gap = (step / 2).max(1);
        if last + 1 < n {
            if n - 1 - last >= min_gap {
                indices.push(n - 1);
            } else if indices.len() > 1 {
                *indices.last_mut().unwrap() = n - 1;
            }
        }
    }

    indices
        .into_iter()
        .map(|index| TrendXTick {
            index,
            frac: pos_for(index),
            label: labels[index].clone(),
        })
        .collect()
}

/// Horizontal positioning strategy for an X-axis tick label inside the plot track (`0.0..=1.0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrendXTickAnchor {
    /// Pin label left edge to plot start (`0px`) when centering at `frac` would overflow left.
    LeftEdge,
    /// Center label directly on `tick.frac` (`left = frac * plot_width - box_width / 2`).
    CenterAtFrac,
    /// Pin label right edge to plot end (`plot_width`) when centering at `frac` would overflow right.
    RightEdge,
}

/// Resolved plot-aligned X-axis tick placement derived strictly from `TrendXTick.frac`.
#[derive(Debug, Clone, PartialEq)]
pub struct TrendXTickPlacement {
    pub index: usize,
    pub frac: f32,
    pub label: String,
    pub box_width_px: f32,
    pub anchor: TrendXTickAnchor,
    /// Clamped left pixel coordinate inside `[0.0, (plot_width - box_width_px).max(0.0)]`.
    pub resolved_left_px: f32,
    /// Resulting label center pixel coordinate inside the plot track.
    pub resolved_center_px: f32,
}

/// Positions sampled X-axis ticks directly at each tick's `frac` across `plot_width_px`, applying
/// boundary clamping ONLY when centering would overflow `[0.0, plot_width_px]` and NEVER replacing
/// `frac` with uniform flex spacing or altering a tick's time position.
pub fn compute_x_axis_tick_placements(
    ticks: &[TrendXTick],
    plot_width_px: f32,
    char_width_px: f32,
) -> Vec<TrendXTickPlacement> {
    if ticks.is_empty() {
        return Vec::new();
    }
    let width = plot_width_px.max(1.0);
    let char_w = char_width_px.max(4.0);
    let mut out = Vec::with_capacity(ticks.len());
    for tick in ticks {
        let frac = tick.frac.clamp(0.0, 1.0);
        let raw_box = (tick.label.chars().count().max(1) as f32) * char_w + 4.0;
        let box_width_px = raw_box.clamp(24.0, width.max(24.0));
        let half = box_width_px * 0.5;
        let ideal_center = frac * width;
        let (anchor, resolved_left_px) = if box_width_px >= width || ideal_center < half {
            (TrendXTickAnchor::LeftEdge, 0.0)
        } else if width - ideal_center < half {
            (TrendXTickAnchor::RightEdge, (width - box_width_px).max(0.0))
        } else {
            (TrendXTickAnchor::CenterAtFrac, ideal_center - half)
        };
        let resolved_center_px = resolved_left_px + half;
        out.push(TrendXTickPlacement {
            index: tick.index,
            frac,
            label: tick.label.clone(),
            box_width_px,
            anchor,
            resolved_left_px,
            resolved_center_px,
        });
    }
    out
}

/// Maps pointer X offset (`rel_x` in `0.0..=plot_width`) to the nearest bucket index.
pub fn hit_test_trend_bucket(
    rel_x: f32,
    plot_width: f32,
    count: usize,
    is_line: bool,
) -> Option<usize> {
    if count == 0 || plot_width <= 1.0 {
        return None;
    }
    if rel_x < 0.0 || rel_x > plot_width {
        return None;
    }
    let norm = (rel_x / plot_width).clamp(0.0, 1.0);
    if count == 1 {
        return Some(0);
    }
    let idx = if is_line {
        (norm * (count - 1) as f32).round() as usize
    } else {
        ((norm * count as f32).floor() as usize).min(count - 1)
    };
    Some(idx.min(count - 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nice_y_axis_has_five_monotonic_ticks_covering_max() {
        let max_val = 3_450_000_000_u64; // ~3.21 GiB
        let axis = compute_nice_y_axis(max_val, SizeBase::Iec1024);
        assert!(axis.ceiling_bytes >= max_val);
        assert_eq!(axis.ticks.len(), 5);
        assert_eq!(axis.ticks[0].frac, 1.0);
        assert_eq!(axis.ticks[4].frac, 0.0);
        assert_eq!(axis.ticks[4].label, "0");
        assert!(axis.ticks[0].label.contains("GiB"));
        for w in axis.ticks.windows(2) {
            assert!(w[0].bytes > w[1].bytes);
        }
    }

    #[test]
    fn nice_y_axis_handles_zero_and_decimal_units() {
        let axis_zero = compute_nice_y_axis(0, SizeBase::Si1000);
        assert!(axis_zero.ceiling_bytes >= 1000);
        assert_eq!(axis_zero.ticks.last().unwrap().label, "0");

        let axis_dec = compute_nice_y_axis(1_500_000, SizeBase::Si1000);
        assert!(axis_dec.ceiling_bytes >= 1_500_000);
        assert!(axis_dec.ticks[0].label.contains("MB"));
    }

    #[test]
    fn x_axis_ticks_sample_hourly_series_cleanly() {
        let labels: Vec<String> = (0..168).map(|i| format!("D{} {:02}:00", i / 24 + 1, i % 24)).collect();
        let ticks = compute_x_axis_ticks(&labels, 7, true);
        assert!(ticks.len() >= 5 && ticks.len() <= 8);
        assert_eq!(ticks.first().unwrap().index, 0);
        assert_eq!(ticks.last().unwrap().index, 167);
    }

    #[test]
    fn hit_test_maps_left_middle_and_right_buckets() {
        assert_eq!(hit_test_trend_bucket(0.0, 500.0, 10, true), Some(0));
        assert_eq!(hit_test_trend_bucket(500.0, 500.0, 10, true), Some(9));
        assert_eq!(hit_test_trend_bucket(250.0, 500.0, 10, false), Some(5));
        assert_eq!(hit_test_trend_bucket(-5.0, 500.0, 10, true), None);
        assert_eq!(hit_test_trend_bucket(505.0, 500.0, 10, true), None);
    }

    #[test]
    fn x_axis_placements_hourly_sparse_match_bucket_centers_and_clamp_edges() {
        let labels: Vec<String> = (0..24).map(|h| format!("{h:02}:00")).collect();
        let ticks = compute_x_axis_ticks(&labels, 5, false);
        assert_eq!(
            ticks.iter().map(|t| t.index).collect::<Vec<_>>(),
            vec![0, 6, 12, 18, 23]
        );
        let plot_w = 300.0_f32;
        let placements = compute_x_axis_tick_placements(&ticks, plot_w, 6.4);
        assert_eq!(placements.len(), 5);
        // Endpoints clamp softly to avoid overflowing [0, plot_w]
        assert_eq!(placements[0].anchor, TrendXTickAnchor::LeftEdge);
        assert_eq!(placements[0].resolved_left_px, 0.0);
        assert_eq!(placements[4].anchor, TrendXTickAnchor::RightEdge);
        assert!((placements[4].resolved_left_px + placements[4].box_width_px - plot_w).abs() < 0.01);

        // Interior ticks MUST center strictly at bucket center `(idx + 0.5) / 24 * plot_w`
        // (NOT justify_between's 0.25 / 0.50 / 0.75!)
        for p in &placements[1..4] {
            assert_eq!(p.anchor, TrendXTickAnchor::CenterAtFrac);
            let expected_center = ((p.index as f32 + 0.5) / 24.0) * plot_w;
            assert!(
                (p.resolved_center_px - expected_center).abs() < 0.01,
                "tick {} expected center {expected_center}, got {}",
                p.label,
                p.resolved_center_px
            );
            assert!(p.resolved_left_px >= 0.0);
            assert!(p.resolved_left_px + p.box_width_px <= plot_w + 0.01);
        }
        // Verify non-uniform gap: idx 12 is at 12.5/24 = 0.520833 (NOT 0.50)
        assert!((placements[2].frac - 12.5 / 24.0).abs() < 1e-5);
    }

    #[test]
    fn x_axis_placements_short_day_single_two_and_three_buckets_center_on_bars() {
        let plot_w = 300.0_f32;
        // 1 bucket -> dead center (0.5)
        let one = compute_x_axis_ticks(&["00:00".to_string()], 5, false);
        let p_one = compute_x_axis_tick_placements(&one, plot_w, 6.4);
        assert_eq!(p_one.len(), 1);
        assert_eq!(p_one[0].anchor, TrendXTickAnchor::CenterAtFrac);
        assert!((p_one[0].resolved_center_px - 150.0).abs() < 0.01);

        // 2 buckets -> 0.25 and 0.75 (NOT 0.0 and 1.0)
        let two = compute_x_axis_ticks(&["00:00".to_string(), "01:00".to_string()], 5, false);
        let p_two = compute_x_axis_tick_placements(&two, plot_w, 6.4);
        assert_eq!(p_two.len(), 2);
        assert_eq!(p_two[0].anchor, TrendXTickAnchor::CenterAtFrac);
        assert_eq!(p_two[1].anchor, TrendXTickAnchor::CenterAtFrac);
        assert!((p_two[0].resolved_center_px - 75.0).abs() < 0.01);
        assert!((p_two[1].resolved_center_px - 225.0).abs() < 0.01);

        // 3 buckets -> 1/6, 0.5, 5/6
        let three = compute_x_axis_ticks(
            &["12-09".to_string(), "12-10".to_string(), "12-11".to_string()],
            5,
            false,
        );
        let p_three = compute_x_axis_tick_placements(&three, plot_w, 6.4);
        assert_eq!(p_three.len(), 3);
        assert!((p_three[0].resolved_center_px - 50.0).abs() < 0.01);
        assert!((p_three[1].resolved_center_px - 150.0).abs() < 0.01);
        assert!((p_three[2].resolved_center_px - 250.0).abs() < 0.01);
    }

    #[test]
    fn x_axis_placements_empty_series_returns_empty() {
        let empty = compute_x_axis_ticks(&[], 5, false);
        assert!(empty.is_empty());
        assert!(compute_x_axis_tick_placements(&empty, 300.0, 6.4).is_empty());
    }
}
