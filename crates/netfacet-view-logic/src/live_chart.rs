//! Three-state live waveform controller + independent per-channel min-max peak preservation.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveMode {
    Follow,
    Browse,
    ManualPaused,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum YAxisMode {
    AutoLinear,
    Log,
    Fixed(f64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveInteractionMode {
    Pan,
    Brush,
}

impl LiveInteractionMode {
    pub fn for_drag(self, shift: bool) -> Self {
        match (self, shift) {
            (Self::Pan, true) => Self::Brush,
            (Self::Brush, true) => Self::Pan,
            (mode, false) => mode,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LiveSample {
    pub ts_ms: i64,
    pub down_bps: f64,
    pub up_bps: f64,
    pub proxy_bps: f64,
    /// True when the primary scope reported a real rate (`rate.is_some()`).
    /// When false, charts MUST render a gap/line-break rather than fabricating `0 B/s`.
    pub available: bool,
    /// True when the optional proxy overlay scope reported a real rate.
    pub proxy_available: bool,
    /// Protocol `Amount.quality_flags` bitmask for honest quality reporting.
    pub quality_flags: u32,
}

impl LiveSample {
    pub fn complete(ts_ms: i64, down_bps: f64, up_bps: f64, proxy_bps: f64) -> Self {
        Self {
            ts_ms,
            down_bps,
            up_bps,
            proxy_bps,
            available: true,
            proxy_available: true,
            quality_flags: 0,
        }
    }

    pub fn gap(ts_ms: i64, quality_flags: u32) -> Self {
        Self {
            ts_ms,
            down_bps: 0.0,
            up_bps: 0.0,
            proxy_bps: 0.0,
            available: false,
            proxy_available: false,
            quality_flags,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampleGap {
    pub start_ms: i64,
    pub end_ms: i64,
    pub unavailable_samples: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveBrushSelection {
    pub start_ms: i64,
    pub end_ms: i64,
}

impl LiveBrushSelection {
    pub fn normalized(a_ms: i64, b_ms: i64) -> Self {
        if a_ms <= b_ms {
            Self {
                start_ms: a_ms,
                end_ms: b_ms,
            }
        } else {
            Self {
                start_ms: b_ms,
                end_ms: a_ms,
            }
        }
    }

    pub fn span_ms(self) -> i64 {
        (self.end_ms - self.start_ms).max(0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LiveBrushStats {
    pub start_ms: i64,
    pub end_ms: i64,
    pub span_ms: i64,
    pub available_samples: usize,
    pub unavailable_samples: usize,
    pub down_peak_bps: f64,
    pub down_mean_bps: f64,
    pub up_peak_bps: f64,
    pub up_mean_bps: f64,
    /// Interval-weighted bytes strictly over contiguous available intervals (never interpolates gaps).
    pub est_down_bytes: u64,
    pub est_up_bytes: u64,
    pub has_gaps: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RateYTick {
    pub value_bps: f64,
    /// Normalized vertical fraction (`0.0` at bottom axis, `1.0` at top axis).
    pub norm_y: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlotPoint {
    pub ts_ms: i64,
    pub value: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChannelStats {
    pub peak: f64,
    pub mean: f64,
}

/// Resolved absolute time window for rendering the live waveform and hover readout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LiveViewport {
    pub start_ms: i64,
    pub end_ms: i64,
    /// Lag behind the latest ring sample in seconds (`0.0` in `LiveMode::Follow`).
    pub lag_secs: f64,
    /// Seconds on the left edge of `[start_ms, end_ms]` already evicted from the ring buffer.
    pub evicted_left_secs: f64,
    /// True when the entire frozen viewport is older than the oldest retained sample.
    pub fully_evicted: bool,
}

pub const WINDOW_STEPS_SECS: &[u32] = &[30, 60, 120, 300, 900, 1800, 3600];

/// Temporary ViewState for the live waveform; strictly decoupled from persisted `Preferences`.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveChartViewState {
    pub mode: LiveMode,
    /// Temporary selected window in seconds (changed ONLY via explicit buttons/controls, NEVER wheel
    /// and NEVER mutates `Preferences.default_wave_window_sec`).
    pub temp_window_secs: u32,
    /// Optional exact span in milliseconds when zoomed into a brushed range (`None` for preset windows).
    pub custom_span_ms: Option<i64>,
    /// Absolute wall-clock right edge when paused or browsing history (`None` in `LiveMode::Follow`).
    /// Never clamped to `buffer_span - window`, so pausing at 3600s or with a short buffer remains strictly frozen.
    pub anchor_end_ms: Option<i64>,
    /// Derived lag into the past in seconds (`0.0` in `LiveMode::Follow`).
    pub pan_offset_secs: f64,
    pub show_down: bool,
    pub show_up: bool,
    /// Selected drag mode; Shift only changes the current gesture.
    pub interaction_mode: LiveInteractionMode,
    /// Active precision time-range brush selection in absolute UTC ms.
    pub brush: Option<LiveBrushSelection>,
}

impl LiveChartViewState {
    pub fn new(default_window_secs: u32) -> Self {
        Self {
            mode: LiveMode::Follow,
            temp_window_secs: default_window_secs,
            custom_span_ms: None,
            anchor_end_ms: None,
            pan_offset_secs: 0.0,
            show_down: true,
            show_up: true,
            interaction_mode: LiveInteractionMode::Pan,
            brush: None,
        }
    }

    /// Active visible viewport span in milliseconds (custom brush-zoom span or preset window).
    pub fn effective_window_ms(&self) -> i64 {
        self.custom_span_ms
            .unwrap_or_else(|| (self.temp_window_secs as i64) * 1000)
            .max(2_000)
    }

    /// Explicitly selects a preset window duration in seconds (clears any custom brush-zoom span).
    pub fn set_window_secs(&mut self, secs: u32) {
        self.temp_window_secs = secs.clamp(30, 3600);
        self.custom_span_ms = None;
    }

    /// Zooms the chart to the brushed range, freezing in `LiveMode::Browse`.
    pub fn zoom_to_brush(&mut self, sel: LiveBrushSelection, latest_ts_ms: i64) {
        let norm = LiveBrushSelection::normalized(sel.start_ms, sel.end_ms);
        let span = norm.span_ms().max(2_000);
        self.mode = LiveMode::Browse;
        self.anchor_end_ms = Some(norm.end_ms);
        self.custom_span_ms = Some(span);
        self.pan_offset_secs = ((latest_ts_ms - norm.end_ms).max(0) as f64) / 1000.0;
        self.brush = None;
    }

    pub fn clear_brush(&mut self) {
        self.brush = None;
    }

    /// Restores default window, clears custom zoom & brush, and resumes live Follow.
    pub fn reset_view(&mut self, default_window_secs: u32) {
        self.temp_window_secs = default_window_secs.clamp(30, 3600);
        self.interaction_mode = LiveInteractionMode::Pan;
        self.restore_follow();
    }

    /// Freezes the viewport at the exact wall-clock right edge `latest_ts_ms`.
    pub fn enter_manual_pause_at(&mut self, latest_ts_ms: i64) {
        self.mode = LiveMode::ManualPaused;
        if self.anchor_end_ms.is_none() {
            self.anchor_end_ms = Some(latest_ts_ms);
        }
        let anchor = self.anchor_end_ms.unwrap_or(latest_ts_ms);
        self.pan_offset_secs = ((latest_ts_ms - anchor).max(0) as f64) / 1000.0;
    }

    pub fn restore_follow(&mut self) {
        self.mode = LiveMode::Follow;
        self.anchor_end_ms = None;
        self.custom_span_ms = None;
        self.pan_offset_secs = 0.0;
        self.brush = None;
    }

    /// Background tick arrived at `latest_ts_ms`:
    /// keeps the absolute `anchor_end_ms` strictly pinned when in `Browse` or `ManualPaused`
    /// even when `temp_window_secs == 3600` or the ring buffer is shorter than `temp_window_secs`.
    pub fn on_background_tick_at(&mut self, latest_ts_ms: i64) {
        if self.mode != LiveMode::Follow {
            let anchor = *self.anchor_end_ms.get_or_insert(latest_ts_ms);
            self.pan_offset_secs = ((latest_ts_ms - anchor).max(0) as f64) / 1000.0;
        } else {
            self.anchor_end_ms = None;
            self.pan_offset_secs = 0.0;
        }
    }

    /// Apply horizontal drag delta (positive `delta_secs` pans backward into history).
    /// Dragging back within `snap_threshold_secs` of `latest_ts_ms` auto-snaps to `LiveMode::Follow`.
    pub fn apply_drag_at(
        &mut self,
        start_anchor_ms: i64,
        delta_secs: f64,
        oldest_ts_ms: i64,
        latest_ts_ms: i64,
    ) {
        let window_ms = self.effective_window_ms();
        let min_anchor_ms = (oldest_ts_ms.saturating_add(window_ms)).min(latest_ts_ms);
        let delta_ms = (delta_secs * 1000.0).round() as i64;
        let desired = start_anchor_ms
            .saturating_sub(delta_ms)
            .clamp(min_anchor_ms, latest_ts_ms);
        let lag_secs = ((latest_ts_ms - desired).max(0) as f64) / 1000.0;
        let eff_secs = (window_ms as f64) / 1000.0;
        let snap_threshold = (eff_secs * 0.01).clamp(1.0, 3.0);
        if self.custom_span_ms.is_none() && lag_secs <= snap_threshold {
            self.restore_follow();
        } else {
            self.mode = LiveMode::Browse;
            self.anchor_end_ms = Some(desired);
            self.pan_offset_secs = lag_secs;
        }
    }

    /// Resolves the exact visible time range `[start_ms, end_ms]` and explicit ring-eviction status.
    pub fn resolve_viewport(
        &self,
        oldest_ts_ms: Option<i64>,
        latest_ts_ms: i64,
        ring_has_evicted: bool,
    ) -> LiveViewport {
        let window_ms = self.effective_window_ms();
        let (end_ms, lag_secs) = match self.mode {
            LiveMode::Follow => (latest_ts_ms, 0.0),
            LiveMode::Browse | LiveMode::ManualPaused => {
                let anchor = self.anchor_end_ms.unwrap_or(latest_ts_ms);
                let lag = ((latest_ts_ms - anchor).max(0) as f64) / 1000.0;
                (anchor, lag)
            }
        };
        let start_ms = end_ms.saturating_sub(window_ms);

        let (evicted_left_secs, fully_evicted) = if self.mode != LiveMode::Follow && ring_has_evicted {
            if let Some(oldest) = oldest_ts_ms {
                let evicted_ms = (oldest - start_ms).max(0).min(window_ms);
                (evicted_ms as f64 / 1000.0, end_ms < oldest)
            } else {
                (0.0, false)
            }
        } else {
            (0.0, false)
        };

        LiveViewport {
            start_ms,
            end_ms,
            lag_secs,
            evicted_left_secs,
            fully_evicted,
        }
    }

    /// Explicit zoom step adjusts `temp_window_secs` along `WINDOW_STEPS_SECS` without touching preferences.
    pub fn zoom_step(&mut self, zoom_out: bool) {
        self.custom_span_ms = None;
        let cur = WINDOW_STEPS_SECS
            .iter()
            .position(|&s| s >= self.temp_window_secs)
            .unwrap_or(WINDOW_STEPS_SECS.len() - 1);
        let next = if zoom_out {
            (cur + 1).min(WINDOW_STEPS_SECS.len() - 1)
        } else {
            cur.saturating_sub(1)
        };
        self.temp_window_secs = WINDOW_STEPS_SECS[next];
    }

    /// Guarantees at least one primary channel remains visible.
    pub fn toggle_down(&mut self) -> bool {
        if self.show_down && !self.show_up {
            return false;
        }
        self.show_down = !self.show_down;
        true
    }

    pub fn toggle_up(&mut self) -> bool {
        if self.show_up && !self.show_down {
            return false;
        }
        self.show_up = !self.show_up;
        true
    }
}

/// Independent per-channel min-max downsampling scaled to canvas pixel width.
/// Preserves isolated spikes on each channel independently (e.g., an upload spike is never dropped due to a download peak).
pub fn downsample_min_max<F>(raw: &[LiveSample], max_buckets: usize, extract: F) -> Vec<PlotPoint>
where
    F: Fn(&LiveSample) -> f64,
{
    if raw.is_empty() || max_buckets == 0 {
        return Vec::new();
    }
    if raw.len() <= max_buckets {
        return raw
            .iter()
            .map(|s| PlotPoint {
                ts_ms: s.ts_ms,
                value: extract(s),
            })
            .collect();
    }

    let mut out = Vec::with_capacity(max_buckets * 2);
    let stride = raw.len() as f64 / max_buckets as f64;
    for i in 0..max_buckets {
        let a = (i as f64 * stride).floor() as usize;
        let b = (((i + 1) as f64 * stride).floor() as usize).clamp(a + 1, raw.len());
        let mut min_idx = a;
        let mut max_idx = a;
        let mut min_v = extract(&raw[a]);
        let mut max_v = min_v;

        for (offset, sample) in raw[a + 1..b].iter().enumerate() {
            let idx = a + 1 + offset;
            let v = extract(sample);
            if v < min_v {
                min_v = v;
                min_idx = idx;
            }
            if v > max_v {
                max_v = v;
                max_idx = idx;
            }
        }

        if min_idx == max_idx {
            out.push(PlotPoint {
                ts_ms: raw[min_idx].ts_ms,
                value: min_v,
            });
        } else if raw[min_idx].ts_ms <= raw[max_idx].ts_ms {
            out.push(PlotPoint {
                ts_ms: raw[min_idx].ts_ms,
                value: min_v,
            });
            out.push(PlotPoint {
                ts_ms: raw[max_idx].ts_ms,
                value: max_v,
            });
        } else {
            out.push(PlotPoint {
                ts_ms: raw[max_idx].ts_ms,
                value: max_v,
            });
            out.push(PlotPoint {
                ts_ms: raw[min_idx].ts_ms,
                value: min_v,
            });
        }
    }
    out
}

/// Splits sorted samples into contiguous available segments and explicit gap intervals.
/// Never connects across `available == false` (`rate: None`) samples or time discontinuities
/// larger than `max(3 * sample_interval_ms, 3500ms)`.
pub fn split_contiguous_segments(
    samples: &[LiveSample],
    sample_interval_ms: u32,
) -> (Vec<&[LiveSample]>, Vec<SampleGap>) {
    if samples.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let max_step_ms = ((sample_interval_ms as i64).max(250) * 3).max(3_500);
    let mut segments: Vec<&[LiveSample]> = Vec::new();
    let mut gaps: Vec<SampleGap> = Vec::new();

    let mut seg_start: Option<usize> = None;
    let mut gap_start_ms: Option<i64> = None;
    let mut gap_unavail_count: usize = 0;

    for (i, s) in samples.iter().enumerate() {
        if !s.available {
            if let Some(st) = seg_start.take() {
                segments.push(&samples[st..i]);
            }
            if gap_start_ms.is_none() {
                let anchor = if i > 0 { samples[i - 1].ts_ms } else { s.ts_ms };
                gap_start_ms = Some(anchor);
            }
            gap_unavail_count += 1;
            continue;
        }

        if let Some(gs) = gap_start_ms.take() {
            gaps.push(SampleGap {
                start_ms: gs,
                end_ms: s.ts_ms,
                unavailable_samples: gap_unavail_count,
            });
            gap_unavail_count = 0;
        }

        match seg_start {
            None => {
                seg_start = Some(i);
            }
            Some(st) => {
                let prev_ts = samples[i - 1].ts_ms;
                if s.ts_ms.saturating_sub(prev_ts) > max_step_ms {
                    segments.push(&samples[st..i]);
                    gaps.push(SampleGap {
                        start_ms: prev_ts,
                        end_ms: s.ts_ms,
                        unavailable_samples: 0,
                    });
                    seg_start = Some(i);
                }
            }
        }
    }

    if let Some(st) = seg_start {
        segments.push(&samples[st..]);
    }
    if let Some(gs) = gap_start_ms {
        let end_ms = samples.last().map(|s| s.ts_ms).unwrap_or(gs);
        gaps.push(SampleGap {
            start_ms: gs,
            end_ms,
            unavailable_samples: gap_unavail_count,
        });
    }

    (segments, gaps)
}

/// Splits sorted samples into contiguous proxy-available runs (never bridges missing proxy rates).
pub fn split_contiguous_proxy_segments(
    samples: &[LiveSample],
    sample_interval_ms: u32,
) -> Vec<&[LiveSample]> {
    if samples.is_empty() {
        return Vec::new();
    }
    let max_step_ms = ((sample_interval_ms as i64).max(250) * 3).max(3_500);
    let mut segments: Vec<&[LiveSample]> = Vec::new();
    let mut seg_start: Option<usize> = None;

    for (i, s) in samples.iter().enumerate() {
        if !s.proxy_available {
            if let Some(st) = seg_start.take() {
                segments.push(&samples[st..i]);
            }
            continue;
        }
        match seg_start {
            None => seg_start = Some(i),
            Some(st) => {
                let prev_ts = samples[i - 1].ts_ms;
                if s.ts_ms.saturating_sub(prev_ts) > max_step_ms {
                    segments.push(&samples[st..i]);
                    seg_start = Some(i);
                }
            }
        }
    }
    if let Some(st) = seg_start {
        segments.push(&samples[st..]);
    }
    segments
}

/// Computes exact peak and arithmetic mean directly from RAW available samples
/// (never from downsampled bucket maxima, and never diluting mean with unavailable gap markers).
pub fn raw_channel_stats<F>(raw: &[LiveSample], extract: F) -> ChannelStats
where
    F: Fn(&LiveSample) -> f64,
{
    raw_channel_stats_with_counts(raw, extract).0
}

/// Computes exact raw stats plus `(available_count, unavailable_count)` over `raw`.
pub fn raw_channel_stats_with_counts<F>(
    raw: &[LiveSample],
    extract: F,
) -> (ChannelStats, usize, usize)
where
    F: Fn(&LiveSample) -> f64,
{
    if raw.is_empty() {
        return (
            ChannelStats {
                peak: 0.0,
                mean: 0.0,
            },
            0,
            0,
        );
    }
    let mut peak = 0.0_f64;
    let mut sum = 0.0_f64;
    let mut avail = 0usize;
    let mut unavail = 0usize;
    for s in raw {
        if !s.available {
            unavail += 1;
            continue;
        }
        let v = extract(s);
        if v > peak {
            peak = v;
        }
        sum += v;
        avail += 1;
    }
    let stats = if avail == 0 {
        ChannelStats {
            peak: 0.0,
            mean: 0.0,
        }
    } else {
        ChannelStats {
            peak,
            mean: sum / avail as f64,
        }
    };
    (stats, avail, unavail)
}

/// Binary search on RAW sorted samples for exact hover crosshair lookup.
pub fn nearest_raw_sample(raw: &[LiveSample], target_ts_ms: i64) -> Option<LiveSample> {
    if raw.is_empty() {
        return None;
    }
    match raw.binary_search_by_key(&target_ts_ms, |s| s.ts_ms) {
        Ok(idx) => Some(raw[idx]),
        Err(0) => Some(raw[0]),
        Err(i) if i >= raw.len() => Some(raw[raw.len() - 1]),
        Err(i) => {
            let left = raw[i - 1];
            let right = raw[i];
            if (target_ts_ms - left.ts_ms).abs() <= (right.ts_ms - target_ts_ms).abs() {
                Some(left)
            } else {
                Some(right)
            }
        }
    }
}

/// Exact hover crosshair lookup that returns `None` when the pointer is inside an unrecorded
/// left region or sampling gap further than `max_dist_ms` from any real sample.
pub fn nearest_raw_sample_within(
    raw: &[LiveSample],
    target_ts_ms: i64,
    max_dist_ms: i64,
) -> Option<LiveSample> {
    let s = nearest_raw_sample(raw, target_ts_ms)?;
    if (s.ts_ms - target_ts_ms).abs() <= max_dist_ms.max(0) {
        Some(s)
    } else {
        None
    }
}

/// Minimum allowed brush duration in milliseconds combining:
/// 1) sampling-resolution floor (`max(3 * sample_interval_ms, 2000ms)`) so a brush never collapses
///    below real sampling resolution, and
/// 2) minimum interactive pixel width (`16px` converted to ms at the active viewport scale).
pub fn min_brush_span_ms(
    sample_interval_ms: u32,
    viewport_span_ms: i64,
    plot_width_px: f32,
) -> i64 {
    let vp_span = viewport_span_ms.max(1_000);
    let sample_floor = ((sample_interval_ms as i64).max(250) * 3).max(2_000);
    let px_floor = ((16.0_f64 * vp_span as f64) / f64::from(plot_width_px.max(1.0))).ceil() as i64;
    sample_floor.max(px_floor).min(vp_span)
}

/// Clamps and enforces `min_span_ms` on a user drag brush between `anchor_ms` and `current_ms`
/// inside `[vp_start_ms, vp_end_ms]`.
pub fn normalize_brush_range(
    anchor_ms: i64,
    current_ms: i64,
    vp_start_ms: i64,
    vp_end_ms: i64,
    min_span_ms: i64,
) -> LiveBrushSelection {
    let lo_bound = vp_start_ms.min(vp_end_ms);
    let hi_bound = vp_start_ms.max(vp_end_ms);
    let vp_span = (hi_bound - lo_bound).max(0);
    let min_span = min_span_ms.max(0).min(vp_span);

    let a = anchor_ms.clamp(lo_bound, hi_bound);
    let b = current_ms.clamp(lo_bound, hi_bound);
    let (mut start, mut end) = if a <= b { (a, b) } else { (b, a) };

    if end - start < min_span {
        if current_ms >= anchor_ms {
            end = (start + min_span).min(hi_bound);
            start = (end - min_span).max(lo_bound);
        } else {
            start = (end - min_span).max(lo_bound);
            end = (start + min_span).min(hi_bound);
        }
    }
    LiveBrushSelection {
        start_ms: start,
        end_ms: end,
    }
}

/// Resizes the left edge of an existing brush selection while honoring `vp_start_ms` and `min_span_ms`.
pub fn resize_brush_left(
    sel: LiveBrushSelection,
    new_start_ms: i64,
    vp_start_ms: i64,
    min_span_ms: i64,
) -> LiveBrushSelection {
    let max_start = sel.end_ms.saturating_sub(min_span_ms.max(0));
    let clamped = new_start_ms.clamp(vp_start_ms.min(max_start), max_start);
    LiveBrushSelection {
        start_ms: clamped,
        end_ms: sel.end_ms,
    }
}

/// Resizes the right edge of an existing brush selection while honoring `vp_end_ms` and `min_span_ms`.
pub fn resize_brush_right(
    sel: LiveBrushSelection,
    new_end_ms: i64,
    vp_end_ms: i64,
    min_span_ms: i64,
) -> LiveBrushSelection {
    let min_end = sel.start_ms.saturating_add(min_span_ms.max(0));
    let clamped = new_end_ms.clamp(min_end, vp_end_ms.max(min_end));
    LiveBrushSelection {
        start_ms: sel.start_ms,
        end_ms: clamped,
    }
}

/// Translates an existing brush selection by `delta_ms` while preserving exact width inside `[vp_start_ms, vp_end_ms]`.
pub fn move_brush_selection(
    sel: LiveBrushSelection,
    delta_ms: i64,
    vp_start_ms: i64,
    vp_end_ms: i64,
) -> LiveBrushSelection {
    let span = sel.span_ms();
    let max_start = vp_end_ms.saturating_sub(span).max(vp_start_ms);
    let start_ms = sel.start_ms.saturating_add(delta_ms).clamp(vp_start_ms, max_start);
    LiveBrushSelection {
        start_ms,
        end_ms: (start_ms.saturating_add(span)).min(vp_end_ms),
    }
}

/// Computes exact brush statistics directly over raw samples inside `[sel.start_ms, sel.end_ms]`.
/// Strictly ignores unavailable samples in peak/mean and integrates volume only across contiguous
/// available intervals (never extrapolates across sampling gaps).
pub fn compute_brush_stats(
    raw: &[LiveSample],
    sel: LiveBrushSelection,
    sample_interval_ms: u32,
) -> LiveBrushStats {
    let norm = LiveBrushSelection::normalized(sel.start_ms, sel.end_ms);
    let in_range: Vec<LiveSample> = raw
        .iter()
        .copied()
        .filter(|s| s.ts_ms >= norm.start_ms && s.ts_ms <= norm.end_ms)
        .collect();
    let (down_stats, avail_cnt, unavail_cnt) = raw_channel_stats_with_counts(&in_range, |s| s.down_bps);
    let (up_stats, _, _) = raw_channel_stats_with_counts(&in_range, |s| s.up_bps);

    let (segments, gaps) = split_contiguous_segments(&in_range, sample_interval_ms);
    let mut est_down = 0.0_f64;
    let mut est_up = 0.0_f64;
    let fallback_dt_secs = (sample_interval_ms.max(250) as f64) / 1000.0;
    for seg in &segments {
        if seg.len() == 1 {
            est_down += seg[0].down_bps * fallback_dt_secs;
            est_up += seg[0].up_bps * fallback_dt_secs;
        } else {
            for pair in seg.windows(2) {
                let dt_secs = ((pair[1].ts_ms - pair[0].ts_ms).max(0) as f64) / 1000.0;
                est_down += 0.5 * (pair[0].down_bps + pair[1].down_bps) * dt_secs;
                est_up += 0.5 * (pair[0].up_bps + pair[1].up_bps) * dt_secs;
            }
        }
    }

    LiveBrushStats {
        start_ms: norm.start_ms,
        end_ms: norm.end_ms,
        span_ms: norm.span_ms(),
        available_samples: avail_cnt,
        unavailable_samples: unavail_cnt,
        down_peak_bps: down_stats.peak,
        down_mean_bps: down_stats.mean,
        up_peak_bps: up_stats.peak,
        up_mean_bps: up_stats.mean,
        est_down_bytes: est_down.max(0.0).round() as u64,
        est_up_bytes: est_up.max(0.0).round() as u64,
        has_gaps: !gaps.is_empty() || unavail_cnt > 0,
    }
}

/// Advances the smooth visual right edge (`visual_end_ms`) for `LiveMode::Follow` at display
/// refresh cadence (60/144Hz) using real monotonic elapsed time `dt_ms` WITHOUT fabricating samples.
///
/// Real samples are always plotted at their true `ts_ms`. Between ETW/service flushes (including
/// 250ms burst batches or short-TCP out-of-order attribution up to ~1.25s), the viewport clock
/// glides smoothly forward up to `max_lead_ms = max(1250ms, 1.25 * sample_interval_ms)` past
/// `latest_sample_ts_ms`, then pauses cleanly until the next authentic sample arrives.
pub fn advance_smooth_visual_end_ms(
    prev_visual_end_ms: Option<f64>,
    latest_sample_ts_ms: i64,
    dt_ms: f64,
    sample_interval_ms: u32,
    smooth_enabled: bool,
) -> f64 {
    let latest = latest_sample_ts_ms as f64;
    if !smooth_enabled || !dt_ms.is_finite() {
        return latest;
    }
    let max_lead_ms = (sample_interval_ms as f64 * 1.25).max(1_250.0);
    let max_end = latest + max_lead_ms;
    let clamped_dt = dt_ms.clamp(0.0, 120.0);

    let Some(prev) = prev_visual_end_ms.filter(|v| v.is_finite()) else {
        return latest;
    };

    // Large discontinuity (reconnect, clock reset, or returning from Browse): snap immediately.
    if (latest - prev).abs() > (max_lead_ms * 3.0).max(4_000.0) {
        return latest;
    }

    let advanced = prev + clamped_dt;
    if advanced < latest {
        // Real samples arrived ahead of visual clock (e.g., burst flush): smooth rapid catch-up.
        let alpha = (1.0 - (-clamped_dt / 45.0).exp()).clamp(0.18, 1.0);
        let caught = advanced + (latest - advanced) * alpha;
        caught.min(max_end)
    } else {
        advanced.min(max_end)
    }
}

/// Computes human-friendly Y-axis rate ceiling and tick marks (`0.0..=1.0` normalized height).
pub fn compute_nice_rate_ticks(
    peak_bps: f64,
    mode: YAxisMode,
    tick_count: usize,
) -> (f64, Vec<RateYTick>) {
    let steps = tick_count.clamp(2, 6);
    let ceiling = match mode {
        YAxisMode::Fixed(limit) => limit.max(1024.0),
        YAxisMode::AutoLinear | YAxisMode::Log => nice_rate_ceiling(peak_bps),
    };

    let mut ticks = Vec::with_capacity(steps);
    match mode {
        YAxisMode::Log => {
            for i in 0..steps {
                let frac = i as f64 / (steps - 1) as f64;
                // Invert normalize_y's log mapping: norm = ln(1 + 3v) / ln(1 + 3c)
                let v = if i == 0 {
                    0.0
                } else if i == steps - 1 {
                    ceiling
                } else {
                    (((1.0 + ceiling * 3.0).powf(frac) - 1.0) / 3.0).max(0.0)
                };
                ticks.push(RateYTick {
                    value_bps: v,
                    norm_y: frac as f32,
                });
            }
        }
        YAxisMode::AutoLinear | YAxisMode::Fixed(_) => {
            for i in 0..steps {
                let frac = i as f64 / (steps - 1) as f64;
                ticks.push(RateYTick {
                    value_bps: ceiling * frac,
                    norm_y: frac as f32,
                });
            }
        }
    }
    (ceiling, ticks)
}

fn nice_rate_ceiling(peak_bps: f64) -> f64 {
    let raw = (peak_bps * 1.15).max(16.0 * 1024.0);
    // Snap cleanly in binary KiB/MiB/GiB units so axis ticks read naturally (e.g. 64 KB/s, 2 MB/s, 10 MB/s).
    let (unit, scaled) = if raw >= 1_073_741_824.0 {
        (1_073_741_824.0, raw / 1_073_741_824.0)
    } else if raw >= 1_048_576.0 {
        (1_048_576.0, raw / 1_048_576.0)
    } else if raw >= 1024.0 {
        (1024.0, raw / 1024.0)
    } else {
        (1.0, raw)
    };
    let mag = 10.0_f64.powf(scaled.log10().floor());
    let norm = scaled / mag;
    let nice_mult = if norm <= 1.0 {
        1.0
    } else if norm <= 1.25 {
        1.25
    } else if norm <= 1.5 {
        1.5
    } else if norm <= 2.0 {
        2.0
    } else if norm <= 2.5 {
        2.5
    } else if norm <= 4.0 {
        4.0
    } else if norm <= 5.0 {
        5.0
    } else if norm <= 8.0 {
        8.0
    } else {
        10.0
    };
    nice_mult * mag * unit
}

/// Maps rate value into `[0.0, 1.0]` normalized vertical fraction and reports whether fixed Y-axis overflowed.
pub fn normalize_y(value: f64, max_val: f64, mode: YAxisMode) -> (f64, bool) {
    let ceiling = match mode {
        YAxisMode::Fixed(limit) => limit.max(1.0),
        _ => max_val.max(1.0),
    };
    let overflow = matches!(mode, YAxisMode::Fixed(_)) && value > ceiling;
    let norm = match mode {
        YAxisMode::Log => (1.0 + value.max(0.0) * 3.0).ln() / (1.0 + ceiling * 3.0).ln(),
        _ => value.max(0.0) / ceiling,
    };
    (norm.clamp(0.0, 1.0), overflow)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pan_is_default_and_shift_only_inverts_the_current_drag() {
        let mut state = LiveChartViewState::new(60);
        assert_eq!(state.interaction_mode.for_drag(true), LiveInteractionMode::Brush);
        assert_eq!(state.interaction_mode.for_drag(false), LiveInteractionMode::Pan);
        state.interaction_mode = LiveInteractionMode::Brush;
        assert_eq!(state.interaction_mode.for_drag(true), LiveInteractionMode::Pan);
        assert_eq!(state.interaction_mode.for_drag(false), LiveInteractionMode::Brush);
        state.reset_view(60);
        assert_eq!(state.interaction_mode, LiveInteractionMode::Pan);
    }

    #[test]
    fn ui01_drag_away_and_snap_back_restores_live_follow() {
        let mut st = LiveChartViewState::new(120);
        let oldest = 1_000_000_i64;
        let latest = 1_600_000_i64; // 600s span
        assert_eq!(st.mode, LiveMode::Follow);
        st.apply_drag_at(latest, 45.0, oldest, latest);
        assert_eq!(st.mode, LiveMode::Browse);
        assert_eq!(st.anchor_end_ms, Some(latest - 45_000));
        assert!((st.pan_offset_secs - 45.0).abs() < 1e-6);

        // Dragging back near the right edge auto-snaps to Follow
        let cur_anchor = st.anchor_end_ms.unwrap();
        st.apply_drag_at(cur_anchor, -44.5, oldest, latest);
        assert_eq!(st.mode, LiveMode::Follow);
        assert_eq!(st.anchor_end_ms, None);
        assert_eq!(st.pan_offset_secs, 0.0);
    }

    #[test]
    fn ui02_pause_keeps_viewport_anchored_while_buffer_advances() {
        let mut st = LiveChartViewState::new(120);
        let pause_ts = 1_300_000_i64;
        st.enter_manual_pause_at(pause_ts);
        st.on_background_tick_at(pause_ts + 1_000);
        st.on_background_tick_at(pause_ts + 2_000);
        assert_eq!(st.mode, LiveMode::ManualPaused);
        assert_eq!(st.anchor_end_ms, Some(pause_ts));
        assert!((st.pan_offset_secs - 2.0).abs() < 1e-6);

        let vp = st.resolve_viewport(Some(1_000_000), pause_ts + 2_000, false);
        assert_eq!(vp.end_ms, pause_ts);
        assert_eq!(vp.start_ms, pause_ts - 120_000);
        assert_eq!(vp.evicted_left_secs, 0.0);
        assert!(!vp.fully_evicted);

        st.restore_follow();
        assert_eq!(st.mode, LiveMode::Follow);
        assert_eq!(st.anchor_end_ms, None);
        assert_eq!(st.pan_offset_secs, 0.0);
    }

    #[test]
    fn ui02_max_3600s_window_and_short_buffer_pause_never_scrolls_and_tracks_eviction() {
        // Case 1: Short buffer (300s) with 3600s window — must stay frozen at pause_ts without clamping pan to 0!
        let mut st = LiveChartViewState::new(3600);
        let pause_ts = 10_000_000_i64;
        st.enter_manual_pause_at(pause_ts);
        st.on_background_tick_at(pause_ts + 15_000);
        let vp_short = st.resolve_viewport(Some(pause_ts - 300_000), pause_ts + 15_000, false);
        assert_eq!(
            vp_short.end_ms, pause_ts,
            "paused viewport must NOT advance when buffer < window"
        );
        assert!((vp_short.lag_secs - 15.0).abs() < 1e-6);
        assert_eq!(vp_short.evicted_left_secs, 0.0, "no samples evicted yet");
        assert!(!vp_short.fully_evicted);

        // Case 2: Full 3600s ring buffer with 3600s window — eviction advances oldest_ts_ms past start_ms,
        // yet end_ms stays strictly pinned at pause_ts and reports evicted_left_secs explicitly!
        st.on_background_tick_at(pause_ts + 20_000);
        let oldest_after_evict = pause_ts + 20_000 - 3_600_000;
        let vp_evicted = st.resolve_viewport(Some(oldest_after_evict), pause_ts + 20_000, true);
        assert_eq!(
            vp_evicted.end_ms, pause_ts,
            "paused 3600s viewport must NOT scroll forward"
        );
        assert!((vp_evicted.evicted_left_secs - 20.0).abs() < 1e-6);
        assert!(!vp_evicted.fully_evicted);

        // Case 3: Paused longer than entire 3600s retention -> fully_evicted is explicitly reported.
        let far_future = pause_ts + 3_610_000;
        st.on_background_tick_at(far_future);
        let vp_gone = st.resolve_viewport(Some(far_future - 3_600_000), far_future, true);
        assert_eq!(vp_gone.end_ms, pause_ts);
        assert!(vp_gone.fully_evicted);
    }

    #[test]
    fn ui03_zoom_only_changes_temp_window() {
        let default_pref = 120;
        let mut st = LiveChartViewState::new(default_pref);
        st.zoom_step(true);
        assert_eq!(st.temp_window_secs, 300);
        assert_eq!(default_pref, 120);
    }

    #[test]
    fn independent_upload_spike_preserved_during_downsampling() {
        let mut raw = Vec::new();
        for i in 0..1000 {
            raw.push(LiveSample::complete(
                i * 1000,
                if i == 500 { 90_000_000.0 } else { 1_000_000.0 },
                // Isolated upload spike at a completely different sample than the download peak!
                if i == 503 { 40_000_000.0 } else { 50_000.0 },
                0.0,
            ));
        }
        let down_pts = downsample_min_max(&raw, 100, |s| s.down_bps);
        let up_pts = downsample_min_max(&raw, 100, |s| s.up_bps);

        assert!(down_pts.iter().any(|p| (p.value - 90_000_000.0).abs() < 1.0));
        assert!(up_pts.iter().any(|p| (p.value - 40_000_000.0).abs() < 1.0));
    }

    #[test]
    fn raw_stats_uses_exact_raw_mean_and_ignores_unavailable_gap_samples() {
        let raw = vec![
            LiveSample::complete(0, 100.0, 10.0, 0.0),
            LiveSample::gap(1000, 1),
            LiveSample::complete(2000, 0.0, 0.0, 0.0),
            LiveSample::complete(3000, 0.0, 0.0, 0.0),
            LiveSample::complete(4000, 0.0, 0.0, 0.0),
        ];
        let (stats, avail, unavail) = raw_channel_stats_with_counts(&raw, |s| s.down_bps);
        assert_eq!(avail, 4);
        assert_eq!(unavail, 1);
        assert_eq!(stats.peak, 100.0);
        assert!((stats.mean - 25.0).abs() < 1e-6);
    }

    #[test]
    fn split_contiguous_segments_breaks_on_unavailable_and_time_gaps() {
        let raw = vec![
            LiveSample::complete(10_000, 100.0, 10.0, 0.0),
            LiveSample::complete(11_000, 200.0, 20.0, 0.0),
            LiveSample::gap(12_000, 0),
            LiveSample::gap(13_000, 0),
            LiveSample::complete(14_000, 300.0, 30.0, 0.0),
            // 10s discontinuity with no intermediate samples
            LiveSample::complete(24_000, 400.0, 40.0, 0.0),
        ];
        let (segs, gaps) = split_contiguous_segments(&raw, 1000);
        assert_eq!(segs.len(), 3);
        assert_eq!(segs[0].len(), 2);
        assert_eq!(segs[1].len(), 1);
        assert_eq!(segs[2].len(), 1);
        assert_eq!(gaps.len(), 2);
        assert_eq!(gaps[0].unavailable_samples, 2);
        assert_eq!(gaps[1].start_ms, 14_000);
        assert_eq!(gaps[1].end_ms, 24_000);

        // Hover lookup inside the 10s gap must NOT falsely snap across the gap.
        assert!(nearest_raw_sample_within(&raw, 19_000, 2_000).is_none());
        assert_eq!(
            nearest_raw_sample_within(&raw, 14_200, 2_000).map(|s| s.ts_ms),
            Some(14_000)
        );
    }

    #[test]
    fn precision_brush_enforces_sampling_and_pixel_floor_and_resizes_cleanly() {
        let vp_start = 1_000_000_i64;
        let vp_end = 1_300_000_i64; // 300s (5m)
        // On a 600px plot, 16px = 8000ms (> 3 * 1000ms sampling floor)
        let floor = min_brush_span_ms(1000, vp_end - vp_start, 600.0);
        assert_eq!(floor, 8_000);

        // On a 30s window across 600px, 16px = 800ms, so sampling floor (3000ms) governs!
        let floor_short = min_brush_span_ms(1000, 30_000, 600.0);
        assert_eq!(floor_short, 3_000);

        // Tiny 200ms drag expands cleanly to floor
        let sel = normalize_brush_range(1_150_000, 1_150_200, vp_start, vp_end, floor);
        assert_eq!(sel.span_ms(), floor);
        assert_eq!(sel.start_ms, 1_150_000);
        assert_eq!(sel.end_ms, 1_158_000);

        // Left resize cannot shrink below floor
        let shrunk = resize_brush_left(sel, 1_157_500, vp_start, floor);
        assert_eq!(shrunk.span_ms(), floor);

        // Right resize expands cleanly
        let wider = resize_brush_right(sel, 1_190_000, vp_end, floor);
        assert_eq!(wider.span_ms(), 40_000);

        // Moving preserves exact width and clamps to bounds
        let moved = move_brush_selection(wider, 200_000, vp_start, vp_end);
        assert_eq!(moved.end_ms, vp_end);
        assert_eq!(moved.span_ms(), 40_000);
    }

    #[test]
    fn smooth_visual_end_glides_bounded_without_fabricating_samples() {
        let latest = 100_000_i64;
        let v0 = advance_smooth_visual_end_ms(None, latest, 16.6, 1000, true);
        assert_eq!(v0, 100_000.0);

        // Advance 10 frames @ 16ms (~160ms) between 1s ticks
        let mut v = v0;
        for _ in 0..10 {
            v = advance_smooth_visual_end_ms(Some(v), latest, 16.0, 1000, true);
        }
        assert!((v - 100_160.0).abs() < 0.01);

        // Even if stalled for 10 seconds with no new samples, visual end caps cleanly at max_lead
        for _ in 0..200 {
            v = advance_smooth_visual_end_ms(Some(v), latest, 50.0, 1000, true);
        }
        assert!(v <= latest as f64 + 1_250.01);

        // Smooth disabled returns exact latest timestamp
        assert_eq!(
            advance_smooth_visual_end_ms(Some(v), latest, 16.0, 1000, false),
            latest as f64
        );
    }

    #[test]
    fn nice_rate_ticks_and_zoom_to_brush_work_deterministically() {
        let (ceil, ticks) = compute_nice_rate_ticks(7.4 * 1_048_576.0, YAxisMode::AutoLinear, 5);
        assert!(ceil >= 7.4 * 1_048_576.0);
        assert_eq!(ticks.len(), 5);
        assert_eq!(ticks.first().unwrap().norm_y, 0.0);
        assert_eq!(ticks.last().unwrap().norm_y, 1.0);

        let mut st = LiveChartViewState::new(300);
        st.zoom_to_brush(LiveBrushSelection::normalized(100_000, 145_000), 200_000);
        assert_eq!(st.mode, LiveMode::Browse);
        assert_eq!(st.effective_window_ms(), 45_000);
        assert_eq!(st.anchor_end_ms, Some(145_000));
        assert!(st.brush.is_none());

        st.restore_follow();
        assert_eq!(st.mode, LiveMode::Follow);
        assert_eq!(st.effective_window_ms(), 300_000);
    }

    #[test]
    fn at_least_one_channel_stays_visible() {
        let mut st = LiveChartViewState::new(120);
        assert!(st.toggle_up());
        assert!(!st.show_up);
        assert!(!st.toggle_down());
        assert!(st.show_down);
    }
}
