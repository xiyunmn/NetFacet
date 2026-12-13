//! High-frequency decoupled GPUI Entity for the Live Traffic Waveform (`LiveWaveformPanel`).
//!
//! Architecture & Guarantees:
//! - Runs as an isolated local GPUI `Entity<LiveWaveformPanel>` completely decoupled from root
//!   `NetFacetApp` re-renders.
//! - Real sampling cadence (`250/500/1000/2000ms`, including ~1s ETW flush bursts) is strictly
//!   decoupled from display presentation cadence: visible `LiveMode::Follow` schedules
//!   `window.request_animation_frame()` locally (targeting native 60/144Hz smooth time-axis glide
//!   via monotonic elapsed time), while NEVER fabricating interpolated measurement samples.
//! - Suspends animation frames cleanly whenever hidden (`!active_visible`), paused, browsing, or
//!   under `cx.reduce_motion()`, keeping background GPU/CPU cost at zero while the service collects.
//! - Two-layer geometry cache:
//!   - Layer 1A (series/downsample/segment/stats cache) survives smooth time-axis glide & pointer moves.
//!   - Layer 1B (tessellated GPUI `Path` cache) survives hover crosshair & brush drags with ZERO path rebuilds.
//!   - Layer 2 paints lightweight hover crosshair, snapped authentic sample markers, and brush handles on top.
//! - Mouse wheel over the chart NEVER switches the time window (scrolls parent page naturally).
//! - Precision brush enforces `min_brush_span_ms` (sampling-resolution + 16px floor), supports edge
//!   resize, body move, exact raw-sample telemetry readout, clipboard copy, zoom-to-brush, and reset.
//! - Preserves `available == false` (`rate == None` / NoData) and timestamp discontinuities as honest
//!   gaps/line-breaks (never zero-fills or stretches left).

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Instant,
};

use gpui_kit::{
    Anchor, AnchoredPositionMode, Bounds, ClipboardItem, Context, FontWeight, Hsla, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Path, PathBuilder, Pixels, SharedString,
    TestSupportExt as _, TextAlign, TextRun, Window, anchored,
    assets::IconName,
    component::{
        Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex, v_flex,
    },
    canvas, deferred, div, fill, point, prelude::*, px, relative, size,
};
use netfacet_protocol::Availability;
use netfacet_view_logic::{
    format::{
        RateUnit, SizeBase, fmt_clock_hms, fmt_duration_compact, fmt_rate, fmt_size,
        fmt_size_compact,
    },
    live_chart::{
        ChannelStats, LiveBrushSelection, LiveChartViewState, LiveInteractionMode, LiveMode,
        LiveSample, PlotPoint, RateYTick, SampleGap, YAxisMode, advance_smooth_visual_end_ms,
        compute_brush_stats, compute_nice_rate_ticks, downsample_min_max, min_brush_span_ms,
        move_brush_selection, nearest_raw_sample_within, normalize_brush_range, normalize_y,
        raw_channel_stats_with_counts, resize_brush_left, resize_brush_right,
        split_contiguous_proxy_segments, split_contiguous_segments,
    },
};

use crate::{
    brand::ui_icon,
    state::CurveStyle,
    theme::{Palette, TypeToken, UiMetrics, mono_font, ui_font},
    views::{live_canvas::rate_axis, ui_kit::{card_title, segmented_bar}},
};

#[cfg(feature = "ui-tests")]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LiveChartPerfStats {
    pub path_rebuilds: u64,
    pub path_cache_hits: u64,
    pub animation_frames_scheduled: u64,
}

#[derive(Debug, Clone)]
pub struct LiveWaveConfig {
    pub pal: Palette,
    pub metrics: UiMetrics,
    pub rate_unit: RateUnit,
    pub size_base: SizeBase,
    pub curve_style: CurveStyle,
    pub area_fill: bool,
    pub y_axis_mode: YAxisMode,
    pub show_peak_mean_guides: bool,
    pub show_wave_legend: bool,
    pub overlay_proxy: bool,
    pub smooth_scroll: bool,
    pub sample_interval_ms: u32,
    pub tz_offset_min: i32,
    pub default_window_secs: u32,
    pub ring_has_evicted: bool,
    pub subscribed_window_secs: u32,
    pub is_connected: bool,
    pub live_error: Option<String>,
    pub availability: Option<Availability>,
    pub is_focus_mode: bool,
    pub active_visible: bool,
}

impl Default for LiveWaveConfig {
    fn default() -> Self {
        let pal = Palette::resolve(
            crate::theme::ThemeMode::Dark,
            crate::theme::AccentChoice::Blue,
        );
        Self {
            pal,
            metrics: UiMetrics::from_scale(crate::theme::UiScale::default()),
            rate_unit: RateUnit::BytesPerSec,
            size_base: SizeBase::Iec1024,
            curve_style: CurveStyle::Linear,
            area_fill: true,
            y_axis_mode: YAxisMode::AutoLinear,
            show_peak_mean_guides: false,
            show_wave_legend: true,
            overlay_proxy: false,
            smooth_scroll: true,
            sample_interval_ms: 1000,
            tz_offset_min: 480,
            default_window_secs: 120,
            ring_has_evicted: false,
            subscribed_window_secs: 300,
            is_connected: true,
            live_error: None,
            availability: Some(Availability::Complete),
            is_focus_mode: false,
            active_visible: true,
        }
    }
}

/// Events emitted by `LiveWaveformPanel` back to `NetFacetApp` ONLY on user intent transitions
/// (never on every 60/144Hz animation frame or pointer hover tick).
#[derive(Debug, Clone)]
pub enum LiveWaveEvent {
    /// Synchronizes `NetFacetApp.vm.view.live_chart` after user button/drag/brush interaction.
    StateChanged {
        state: LiveChartViewState,
        /// True when `temp_window_secs` expanded past `subscribed_window_secs` and needs resubscribe.
        needs_resubscribe: bool,
    },
    /// User clicked the Focus Observation button from the Overview card.
    OpenFocus,
    /// User copied a brush/cursor readout string.
    CopiedReadout(String),
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct DragSession {
    op: DragOp,
    /// Rendered viewport `(start_ms, end_ms)` frozen at `MouseDown` so smooth Follow never jumps
    /// backward on pointer press and the entire brush/resize/pan uses one coordinate transform.
    frozen_vp: (i64, i64),
    started_in_follow: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum DragOp {
    BrushNew {
        anchor_ms: i64,
        start_x: f32,
        moved: bool,
    },
    BrushResizeLeft {
        orig: LiveBrushSelection,
    },
    BrushResizeRight {
        orig: LiveBrushSelection,
    },
    BrushMove {
        orig: LiveBrushSelection,
        anchor_ms: i64,
    },
    Pan {
        start_x: f32,
        start_anchor_ms: i64,
        moved: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DownsampleCacheKey {
    series_version: u64,
    slice_start_ms: i64,
    slice_end_ms: i64,
    width_bucket: u32,
    sample_interval_ms: u32,
    y_axis_bits: (u8, u64),
    tick_count: usize,
    overlay_proxy: bool,
}

#[derive(Debug)]
struct CachedDownsample {
    key: DownsampleCacheKey,
    down_segments: Vec<Vec<PlotPoint>>,
    up_segments: Vec<Vec<PlotPoint>>,
    proxy_segments: Vec<Vec<PlotPoint>>,
    gaps: Vec<SampleGap>,
    down_stats: ChannelStats,
    up_stats: ChannelStats,
    avail_count: usize,
    unavail_count: usize,
    ceiling_bps: f64,
    y_ticks: Vec<RateYTick>,
    fixed_overflow: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PathCacheKey {
    downsample_key: DownsampleCacheKey,
    vp_start_ms: i64,
    vp_end_ms: i64,
    ox_tenths: i32,
    oy_tenths: i32,
    w_tenths: i32,
    h_tenths: i32,
    show_down: bool,
    show_up: bool,
    overlay_proxy: bool,
    area_fill: bool,
    curve_style: u8,
    show_guides: bool,
    is_dark: bool,
}

struct CachedWavePaths {
    key: PathCacheKey,
    fills: Vec<(Path, Hsla)>,
    strokes: Vec<(Path, Hsla)>,
    guide_lines: Vec<(f32, Hsla)>,
}

fn y_axis_key_bits(mode: YAxisMode) -> (u8, u64) {
    match mode {
        YAxisMode::AutoLinear => (0, 0),
        YAxisMode::Log => (1, 0),
        YAxisMode::Fixed(v) => (2, v.to_bits()),
    }
}

fn curve_style_tag(style: CurveStyle) -> u8 {
    match style {
        CurveStyle::Linear => 0,
        CurveStyle::Smooth => 1,
        CurveStyle::Step => 2,
    }
}

fn append_curve_points(
    pb: &mut PathBuilder,
    pts: &[(f32, f32)],
    style: CurveStyle,
    started: bool,
) {
    if pts.is_empty() {
        return;
    }
    if !started {
        pb.move_to(point(px(pts[0].0), px(pts[0].1)));
    } else {
        pb.line_to(point(px(pts[0].0), px(pts[0].1)));
    }
    match style {
        CurveStyle::Step => {
            for w in pts.windows(2) {
                pb.line_to(point(px(w[1].0), px(w[0].1)));
                pb.line_to(point(px(w[1].0), px(w[1].1)));
            }
        }
        CurveStyle::Smooth if pts.len() >= 3 => {
            for i in 1..pts.len() {
                let p0 = pts[i - 1];
                let p1 = pts[i];
                let mid_x = (p0.0 + p1.0) * 0.5;
                pb.cubic_bezier_to(
                    point(px(p1.0), px(p1.1)),
                    point(px(mid_x), px(p0.1)),
                    point(px(mid_x), px(p1.1)),
                );
            }
        }
        _ => {
            for &(x, y) in &pts[1..] {
                pb.line_to(point(px(x), px(y)));
            }
        }
    }
}

fn build_stroke_path(pts: &[(f32, f32)], width_px: f32, style: CurveStyle) -> Option<Path> {
    if pts.len() < 2 {
        return None;
    }
    let mut pb = PathBuilder::stroke(px(width_px));
    append_curve_points(&mut pb, pts, style, false);
    pb.build().ok()
}

fn build_area_path(pts: &[(f32, f32)], baseline_y: f32, style: CurveStyle) -> Option<Path> {
    if pts.len() < 2 {
        return None;
    }
    let mut pb = PathBuilder::fill();
    pb.move_to(point(px(pts[0].0), px(baseline_y)));
    append_curve_points(&mut pb, pts, style, true);
    pb.line_to(point(px(pts[pts.len() - 1].0), px(baseline_y)));
    pb.close();
    pb.build().ok()
}

fn paint_dot(window: &mut Window, center_x: f32, center_y: f32, radius: f32, color: Hsla) {
    let diameter = px(2.0 * radius);
    let bounds = Bounds::new(
        point(px(center_x - radius), px(center_y - radius)),
        size(diameter, diameter),
    );
    window.paint_quad(fill(bounds, color).corner_radii(px(radius)));
}

pub struct LiveWaveformPanel {
    id_prefix: &'static str,
    samples: Vec<LiveSample>,
    series_version: u64,
    view_state: LiveChartViewState,
    config: LiveWaveConfig,
    on_event: Rc<dyn Fn(LiveWaveEvent, &mut Window, &mut Context<Self>)>,

    // High-frequency local visual & pointer state (never triggers root NetFacetApp render)
    visual_end_ms: Option<f64>,
    last_frame_at: Option<Instant>,
    hover_ratio: Option<f64>,
    hover_y_ratio: Option<f32>,
    drag_op: Option<DragSession>,
    plot_bounds: Rc<Cell<Bounds<Pixels>>>,
    last_rendered_vp: Rc<Cell<(i64, i64)>>,

    // Downsampled data and paths have separate cache keys.
    downsample_cache: Option<Rc<CachedDownsample>>,
    path_cache: RefCell<Option<CachedWavePaths>>,
    tick_labels: Rc<RefCell<Vec<(i64, gpui_kit::ShapedLine)>>>,
    #[cfg(feature = "ui-tests")]
    perf_stats: Rc<Cell<LiveChartPerfStats>>,
}

impl LiveWaveformPanel {
    pub fn new(
        id_prefix: &'static str,
        initial_state: LiveChartViewState,
        on_event: Rc<dyn Fn(LiveWaveEvent, &mut Window, &mut Context<Self>)>,
    ) -> Self {
        Self {
            id_prefix,
            samples: Vec::new(),
            series_version: 0,
            view_state: initial_state,
            config: LiveWaveConfig::default(),
            on_event,
            visual_end_ms: None,
            last_frame_at: None,
            hover_ratio: None,
            hover_y_ratio: None,
            drag_op: None,
            plot_bounds: Rc::new(Cell::new(Bounds::default())),
            last_rendered_vp: Rc::new(Cell::new((0, 0))),
            downsample_cache: None,
            path_cache: RefCell::new(None),
            tick_labels: Rc::default(),
            #[cfg(feature = "ui-tests")]
            perf_stats: Rc::new(Cell::new(LiveChartPerfStats::default())),
        }
    }

    #[cfg(feature = "ui-tests")]
    pub fn perf_stats(&self) -> LiveChartPerfStats {
        self.perf_stats.get()
    }

    pub fn view_state(&self) -> &LiveChartViewState {
        &self.view_state
    }

    pub fn active_visible(&self) -> bool {
        self.config.active_visible
    }

    /// Returns the exact `(start_ms, end_ms)` viewport painted on the most recent frame.
    pub fn rendered_viewport_ms(&self) -> (i64, i64) {
        self.last_rendered_vp.get()
    }

    /// Recomputes the exact cursor timestamp under the current rendered viewport using the
    /// normalized pointer ratio (used for hover readout consistency across window changes).
    pub fn hovered_timestamp_ms(&self) -> Option<i64> {
        let ratio = self.hover_ratio?;
        let (vp_start, vp_end) = self.last_rendered_vp.get();
        let span = (vp_end - vp_start).max(1) as f64;
        Some(vp_start + (ratio * span).round() as i64)
    }

    /// Synchronizes data & configuration from `NetFacetApp`. Only replaces the sample Vec when
    /// `series_version` actually advances, keeping pointer hover and animation state intact.
    pub fn sync_from_app<'a>(
        &mut self,
        series_version: u64,
        ring_iter: impl FnOnce() -> Vec<LiveSample>,
        view_state: &LiveChartViewState,
        config: LiveWaveConfig,
        cx: &mut Context<Self>,
    ) {
        let mut dirty = false;

        let vis_changed = self.config.active_visible != config.active_visible;
        if config.active_visible && (vis_changed || self.series_version != series_version) {
            self.samples = ring_iter();
            self.series_version = series_version;
            dirty = true;
        } else if vis_changed {
            self.samples = Vec::new();
            self.downsample_cache = None;
            self.path_cache.get_mut().take();
            self.visual_end_ms = None;
        }

        // Only overwrite local view_state when not mid-drag so local 60/144Hz brush/pan isn't jittered.
        if self.drag_op.is_none() && self.view_state != *view_state {
            let prev_mode = self.view_state.mode;
            self.view_state = view_state.clone();
            if prev_mode != LiveMode::Follow && self.view_state.mode == LiveMode::Follow {
                self.visual_end_ms = self.samples.last().map(|s| s.ts_ms as f64);
                self.last_frame_at = None;
            }
            dirty = true;
        }

        let cfg_changed = vis_changed
            || self.config.pal.is_dark != config.pal.is_dark
            || self.config.pal.accent != config.pal.accent
            || self.config.metrics.scale != config.metrics.scale
            || self.config.rate_unit != config.rate_unit
            || self.config.size_base != config.size_base
            || self.config.curve_style != config.curve_style
            || self.config.area_fill != config.area_fill
            || self.config.y_axis_mode != config.y_axis_mode
            || self.config.show_peak_mean_guides != config.show_peak_mean_guides
            || self.config.show_wave_legend != config.show_wave_legend
            || self.config.overlay_proxy != config.overlay_proxy
            || self.config.smooth_scroll != config.smooth_scroll
            || self.config.sample_interval_ms != config.sample_interval_ms
            || self.config.tz_offset_min != config.tz_offset_min
            || self.config.default_window_secs != config.default_window_secs
            || self.config.ring_has_evicted != config.ring_has_evicted
            || self.config.subscribed_window_secs != config.subscribed_window_secs
            || self.config.is_connected != config.is_connected
            || self.config.live_error != config.live_error
            || self.config.availability != config.availability
            || self.config.is_focus_mode != config.is_focus_mode;

        if cfg_changed {
            self.tick_labels.borrow_mut().clear();
            self.config = config;
            if !self.config.active_visible {
                self.last_frame_at = None;
                self.hover_ratio = None;
                self.hover_y_ratio = None;
                self.drag_op = None;
            }
            dirty = true;
        }

        if dirty && (vis_changed || self.config.active_visible) {
            cx.notify();
        }
    }

    pub fn set_active_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.config.active_visible != visible {
            self.config.active_visible = visible;
            if !visible {
                self.last_frame_at = None;
                self.hover_ratio = None;
                self.hover_y_ratio = None;
                self.drag_op = None;
            }
            cx.notify();
        }
    }

    fn emit_state(&self, needs_resubscribe: bool, window: &mut Window, cx: &mut Context<Self>) {
        (self.on_event)(
            LiveWaveEvent::StateChanged {
                state: self.view_state.clone(),
                needs_resubscribe,
            },
            window,
            cx,
        );
    }

    fn latest_ts_ms(&self) -> i64 {
        self.samples.last().map(|s| s.ts_ms).unwrap_or(0)
    }

    fn oldest_ts_ms(&self) -> Option<i64> {
        self.samples.first().map(|s| s.ts_ms)
    }

    /// Computes or retrieves Layer 1A downsampled segments + exact raw stats + Y ticks.
    fn get_or_build_downsample(
        &mut self,
        vp_start_ms: i64,
        vp_end_ms: i64,
        plot_w: f32,
    ) -> Rc<CachedDownsample> {
        let interval = self.config.sample_interval_ms.max(250);
        let tick_count = if self.config.is_focus_mode { 5 } else { 3 };
        // Quantize the slice lookup window by sample_interval_ms (with 1-interval padding on both sides)
        // so smooth sub-second visual scrolling gets ~100% Layer 1A cache hits between real ticks!
        let pad_ms = (interval as i64).max(1_000) * 2;
        let q_step = (interval as i64).max(500);
        let slice_start_ms = ((vp_start_ms - pad_ms) / q_step) * q_step;
        let slice_end_ms = ((vp_end_ms + pad_ms + q_step - 1) / q_step) * q_step;
        let width_bucket = ((plot_w.max(64.0) / 16.0).round() as u32).max(4);

        let key = DownsampleCacheKey {
            series_version: self.series_version,
            slice_start_ms,
            slice_end_ms,
            width_bucket,
            sample_interval_ms: interval,
            y_axis_bits: y_axis_key_bits(self.config.y_axis_mode),
            tick_count,
            overlay_proxy: self.config.overlay_proxy,
        };

        if let Some(cached) = &self.downsample_cache
            && cached.key == key
        {
            return Rc::clone(cached);
        }

        // Rebuild Layer 1A cache

        let start_idx = self
            .samples
            .partition_point(|s| s.ts_ms < slice_start_ms)
            .saturating_sub(1);
        let end_idx = self
            .samples
            .partition_point(|s| s.ts_ms <= slice_end_ms)
            .min(self.samples.len());
        let visible = if start_idx < end_idx {
            &self.samples[start_idx..end_idx]
        } else {
            &[]
        };

        // Stats strictly over samples inside the visible viewport `[vp_start_ms, vp_end_ms]`
        let stat_start = visible.partition_point(|s| s.ts_ms < vp_start_ms);
        let stat_end = visible.partition_point(|s| s.ts_ms <= vp_end_ms);
        let stat_slice = if stat_start < stat_end {
            &visible[stat_start..stat_end]
        } else {
            &[]
        };

        let (down_stats, avail_count, unavail_count) =
            raw_channel_stats_with_counts(stat_slice, |s| s.down_bps);
        let (up_stats, _, _) = raw_channel_stats_with_counts(stat_slice, |s| s.up_bps);

        let mut peak_bps = down_stats.peak.max(up_stats.peak);
        if self.config.overlay_proxy {
            let proxy_peak = stat_slice
                .iter()
                .filter(|s| s.proxy_available)
                .map(|s| s.proxy_bps)
                .fold(0.0_f64, f64::max);
            peak_bps = peak_bps.max(proxy_peak);
        }

        let (ceiling_bps, y_ticks) =
            compute_nice_rate_ticks(peak_bps, self.config.y_axis_mode, tick_count);
        let fixed_overflow = match self.config.y_axis_mode {
            YAxisMode::Fixed(lim) => peak_bps > lim.max(1.0),
            _ => false,
        };

        let (segments, gaps) = split_contiguous_segments(visible, interval);
        let max_buckets_total = ((plot_w.max(120.0) * 0.65).round() as usize).clamp(80, 900);
        let visible_len = visible.len().max(1);

        let mut down_segments = Vec::with_capacity(segments.len());
        let mut up_segments = Vec::with_capacity(segments.len());
        for seg in segments {
            let seg_buckets = ((seg.len() * max_buckets_total) / visible_len).max(4);
            down_segments.push(downsample_min_max(seg, seg_buckets, |s| s.down_bps));
            up_segments.push(downsample_min_max(seg, seg_buckets, |s| s.up_bps));
        }

        let mut proxy_segments = Vec::new();
        if self.config.overlay_proxy {
            for seg in split_contiguous_proxy_segments(visible, interval) {
                let seg_buckets = ((seg.len() * max_buckets_total) / visible_len).max(4);
                proxy_segments.push(downsample_min_max(seg, seg_buckets, |s| s.proxy_bps));
            }
        }

        let built = Rc::new(CachedDownsample {
            key,
            down_segments,
            up_segments,
            proxy_segments,
            gaps,
            down_stats,
            up_stats,
            avail_count,
            unavail_count,
            ceiling_bps,
            y_ticks,
            fixed_overflow,
        });
        self.downsample_cache = Some(Rc::clone(&built));
        built
    }

    fn current_rendered_vp(&self) -> (i64, i64) {
        let (vp_start, vp_end) = self.last_rendered_vp.get();
        if vp_end > vp_start {
            (vp_start, vp_end)
        } else {
            let base = self.view_state.resolve_viewport(
                self.oldest_ts_ms(),
                self.latest_ts_ms(),
                self.config.ring_has_evicted,
            );
            (base.start_ms, base.end_ms)
        }
    }

    fn x_to_ts_ms_in_vp(rel_x: f32, plot_w: f32, vp: (i64, i64)) -> i64 {
        let span = (vp.1 - vp.0).max(1) as f64;
        let ratio = (f64::from(rel_x) / f64::from(plot_w.max(1.0))).clamp(0.0, 1.0);
        vp.0 + (ratio * span).round() as i64
    }

    fn ts_ms_to_x_in_vp(ts_ms: i64, plot_w: f32, vp: (i64, i64)) -> f32 {
        let span = (vp.1 - vp.0).max(1) as f64;
        (((ts_ms - vp.0) as f64 / span) as f32 * plot_w).clamp(0.0, plot_w)
    }

    fn handle_mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if ev.button != MouseButton::Left || self.samples.is_empty() {
            return;
        }
        let b = self.plot_bounds.get();
        let w = f32::from(b.size.width);
        if w <= 1.0 {
            return;
        }
        let frozen_vp = self.current_rendered_vp();
        let started_in_follow = self.view_state.mode == LiveMode::Follow;
        let rel_x = (f32::from(ev.position.x) - f32::from(b.origin.x)).clamp(0.0, w);
        let ts_ms = Self::x_to_ts_ms_in_vp(rel_x, w, frozen_vp);

        // Double-click toggles Pause / Live Follow cleanly
        if ev.click_count >= 2 {
            let latest = self.latest_ts_ms();
            if self.view_state.mode == LiveMode::Follow {
                self.view_state.enter_manual_pause_at(frozen_vp.1);
                self.visual_end_ms = Some(frozen_vp.1 as f64);
                self.last_frame_at = None;
            } else {
                self.view_state.restore_follow();
                self.visual_end_ms = Some(latest as f64);
                self.last_frame_at = None;
            }
            self.drag_op = None;
            self.emit_state(false, window, cx);
            cx.notify();
            return;
        }

        let hit_handle = self.view_state.brush.is_some_and(|brush| {
            [brush.start_ms, brush.end_ms].into_iter()
                .any(|t| (rel_x - Self::ts_ms_to_x_in_vp(t,w,frozen_vp)).abs() <= 7.)
        });
        if !hit_handle && self.view_state.interaction_mode.for_drag(ev.modifiers.shift) == LiveInteractionMode::Pan {
            self.drag_op = Some(DragSession {
                op: DragOp::Pan {
                    start_x: f32::from(ev.position.x),
                    start_anchor_ms: self.view_state.anchor_end_ms.unwrap_or(frozen_vp.1),
                    moved: false,
                },
                frozen_vp,
                started_in_follow,
            });
            cx.notify();
            return;
        }

        if let Some(brush) = self.view_state.brush {
            let bx0 = Self::ts_ms_to_x_in_vp(brush.start_ms, w, frozen_vp);
            let bx1 = Self::ts_ms_to_x_in_vp(brush.end_ms, w, frozen_vp);
            const HANDLE_HIT_PX: f32 = 7.0;
            if (rel_x - bx0).abs() <= HANDLE_HIT_PX {
                self.drag_op = Some(DragSession {
                    op: DragOp::BrushResizeLeft { orig: brush },
                    frozen_vp,
                    started_in_follow,
                });
                cx.notify();
                return;
            }
            if (rel_x - bx1).abs() <= HANDLE_HIT_PX {
                self.drag_op = Some(DragSession {
                    op: DragOp::BrushResizeRight { orig: brush },
                    frozen_vp,
                    started_in_follow,
                });
                cx.notify();
                return;
            }
            if rel_x > bx0 && rel_x < bx1 {
                self.drag_op = Some(DragSession {
                    op: DragOp::BrushMove {
                        orig: brush,
                        anchor_ms: ts_ms,
                    },
                    frozen_vp,
                    started_in_follow,
                });
                cx.notify();
                return;
            }
        }

        self.drag_op = Some(DragSession {
            op: DragOp::BrushNew {
                anchor_ms: ts_ms,
                start_x: rel_x,
                moved: false,
            },
            frozen_vp,
            started_in_follow,
        });
        cx.notify();
    }

    fn handle_mouse_move(&mut self, ev: &MouseMoveEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let b = self.plot_bounds.get();
        let w = f32::from(b.size.width);
        let h = f32::from(b.size.height);
        if w <= 1.0 {
            return;
        }
        let previous_hover = (self.hover_ratio, self.hover_y_ratio);
        let rel_x = (f32::from(ev.position.x) - f32::from(b.origin.x)).clamp(0.0, w);
        self.hover_ratio = Some((f64::from(rel_x) / f64::from(w)).clamp(0.0, 1.0));
        if h > 1.0 {
            let rel_y = (f32::from(ev.position.y) - f32::from(b.origin.y)).clamp(0.0, h);
            self.hover_y_ratio = Some((rel_y / h).clamp(0.0, 1.0));
        }

        let Some(session) = self.drag_op else {
            // Pure hover update: local notify ONLY (zero root re-render, zero path rebuild when steady)
            if previous_hover != (self.hover_ratio, self.hover_y_ratio) {
                cx.notify();
            }
            return;
        };

        // Use the single mouse-down frozen viewport for ALL coordinate conversions in this drag.
        let (vp_start, vp_end) = session.frozen_vp;
        let vp_span = (vp_end - vp_start).max(1_000);
        let floor_ms = min_brush_span_ms(self.config.sample_interval_ms, vp_span, w);
        let cur_ms = Self::x_to_ts_ms_in_vp(rel_x, w, session.frozen_vp);

        match session.op {
            DragOp::BrushNew {
                anchor_ms,
                start_x,
                moved,
            } => {
                if moved || (rel_x - start_x).abs() >= 4.0 {
                    // Freeze live scrolling at the exact frozen viewport right edge so the brushed
                    // window stays pixel-locked under the cursor with zero snap on drag or release.
                    if self.view_state.mode == LiveMode::Follow {
                        self.view_state.enter_manual_pause_at(vp_end);
                    }
                    self.view_state.brush = Some(normalize_brush_range(
                        anchor_ms, cur_ms, vp_start, vp_end, floor_ms,
                    ));
                    self.drag_op = Some(DragSession {
                        op: DragOp::BrushNew {
                            anchor_ms,
                            start_x,
                            moved: true,
                        },
                        ..session
                    });
                }
            }
            DragOp::BrushResizeLeft { orig } => {
                if self.view_state.mode == LiveMode::Follow {
                    self.view_state.enter_manual_pause_at(vp_end);
                }
                self.view_state.brush = Some(resize_brush_left(orig, cur_ms, vp_start, floor_ms));
            }
            DragOp::BrushResizeRight { orig } => {
                if self.view_state.mode == LiveMode::Follow {
                    self.view_state.enter_manual_pause_at(vp_end);
                }
                self.view_state.brush = Some(resize_brush_right(orig, cur_ms, vp_end, floor_ms));
            }
            DragOp::BrushMove { orig, anchor_ms } => {
                if self.view_state.mode == LiveMode::Follow {
                    self.view_state.enter_manual_pause_at(vp_end);
                }
                let delta_ms = cur_ms - anchor_ms;
                self.view_state.brush = Some(move_brush_selection(orig, delta_ms, vp_start, vp_end));
            }
            DragOp::Pan {
                start_x,
                start_anchor_ms,
                moved,
            } => {
                let dx_px = f32::from(ev.position.x) - start_x;
                if moved || dx_px.abs() >= 2.0 {
                    let delta_ms = ((f64::from(dx_px) / f64::from(w)) * vp_span as f64).round() as i64;
                    let latest = self.latest_ts_ms();
                    let oldest = self.oldest_ts_ms().unwrap_or(vp_end);
                    let max_anchor = vp_end.max(latest);
                    let min_anchor = oldest.saturating_add(vp_span).min(max_anchor);
                    let desired = start_anchor_ms
                        .saturating_sub(delta_ms)
                        .clamp(min_anchor, max_anchor);
                    self.view_state.mode = LiveMode::Browse;
                    self.view_state.anchor_end_ms = Some(desired);
                    self.view_state.pan_offset_secs = ((latest - desired).max(0) as f64) / 1000.0;
                    self.drag_op = Some(DragSession {
                        op: DragOp::Pan {
                            start_x,
                            start_anchor_ms,
                            moved: true,
                        },
                        ..session
                    });
                }
            }
        }
        cx.notify();
    }

    fn finish_drag_session(
        &mut self,
        session: DragSession,
        allow_click_clear_brush: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match session.op {
            DragOp::BrushNew { moved: false, .. } => {
                // Simple click without drag clears any active brush cleanly, or seamlessly resumes
                // smooth Follow from the frozen viewport without jumping backward.
                if allow_click_clear_brush && self.view_state.brush.is_some() {
                    self.view_state.clear_brush();
                    self.emit_state(false, window, cx);
                } else if session.started_in_follow && self.view_state.mode == LiveMode::Follow {
                    self.visual_end_ms = Some(session.frozen_vp.1 as f64);
                    self.last_frame_at = Some(cx.background_executor().now());
                }
            }
            DragOp::Pan { moved: false, .. } => {
                if allow_click_clear_brush && self.view_state.brush.is_some() {
                    self.view_state.clear_brush();
                    self.emit_state(false, window, cx);
                }
                if session.started_in_follow && self.view_state.mode == LiveMode::Follow {
                    self.visual_end_ms = Some(session.frozen_vp.1 as f64);
                    self.last_frame_at = Some(cx.background_executor().now());
                }
            }
            DragOp::Pan { moved: true, .. } => {
                let latest = self.latest_ts_ms();
                let anchor = self.view_state.anchor_end_ms.unwrap_or(session.frozen_vp.1);
                let lag_secs = ((latest - anchor).max(0) as f64) / 1000.0;
                let eff_secs = (self.view_state.effective_window_ms() as f64) / 1000.0;
                let snap_threshold = (eff_secs * 0.01).clamp(1.0, 3.0);
                if self.view_state.custom_span_ms.is_none()
                    && self.view_state.brush.is_none()
                    && lag_secs <= snap_threshold
                {
                    self.view_state.restore_follow();
                    self.visual_end_ms = Some(anchor.max(latest) as f64);
                    self.last_frame_at = Some(cx.background_executor().now());
                } else {
                    self.visual_end_ms = Some(anchor as f64);
                    self.last_frame_at = None;
                }
                self.emit_state(false, window, cx);
            }
            DragOp::BrushNew { moved: true, .. }
            | DragOp::BrushResizeLeft { .. }
            | DragOp::BrushResizeRight { .. }
            | DragOp::BrushMove { .. } => {
                self.visual_end_ms = Some(session.frozen_vp.1 as f64);
                self.last_frame_at = None;
                self.emit_state(false, window, cx);
            }
        }
    }

    fn handle_mouse_up(&mut self, _ev: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.drag_op.take() else {
            return;
        };
        self.finish_drag_session(session, true, window, cx);
        cx.notify();
    }
}

impl Render for LiveWaveformPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {

        let now = cx.background_executor().now();
        let reduce_motion = cx.reduce_motion();
        let latest_ts = self.latest_ts_ms();
        let oldest_ts = self.oldest_ts_ms();

        // Compute display viewport `[vp_start_ms, vp_end_ms]`
        let should_animate = self.config.active_visible
            && self.config.is_connected
            && self.config.live_error.is_none()
            && !matches!(self.config.availability, Some(Availability::Disabled | Availability::NotApplicable))
            && self.view_state.mode == LiveMode::Follow
            && self.config.smooth_scroll
            && !self.samples.is_empty()
            && self.drag_op.is_none()
            && !reduce_motion;

        let mut continue_scroll = false;
        let (vp_start_ms, vp_end_ms, vp_info) = {
            let base_vp = self.view_state.resolve_viewport(
                oldest_ts,
                latest_ts,
                self.config.ring_has_evicted,
            );
            if let Some(session) = self.drag_op {
                // Keep the exact pointer-down rendered viewport frozen across the entire drag
                // (or track the pan anchor derived from that frozen viewport during an active Pan).
                let (drag_start, drag_end) = match session.op {
                    DragOp::Pan { moved: true, .. } => {
                        let end_i = self.view_state.anchor_end_ms.unwrap_or(session.frozen_vp.1);
                        let span = (session.frozen_vp.1 - session.frozen_vp.0).max(2_000);
                        (end_i.saturating_sub(span), end_i)
                    }
                    _ => session.frozen_vp,
                };
                self.visual_end_ms = Some(drag_end as f64);
                self.last_frame_at = None;
                (drag_start, drag_end, base_vp)
            } else if should_animate {
                let dt_ms = self
                    .last_frame_at
                    .map(|prev| now.saturating_duration_since(prev).as_secs_f64() * 1000.0)
                    .unwrap_or(0.0);
                let smooth_end = advance_smooth_visual_end_ms(
                    self.visual_end_ms,
                    latest_ts,
                    dt_ms,
                    self.config.sample_interval_ms,
                    true,
                );
                let max_lead_ms = (self.config.sample_interval_ms as f64 * 1.25).max(1_250.0);
                let max_end = latest_ts as f64 + max_lead_ms;
                self.visual_end_ms = Some(smooth_end);
                self.last_frame_at = Some(now);
                // Keep driving native display-refresh frames while the honest visual clock still
                // has headroom before `max_end`; once capped without new samples, stop requesting
                // frames cleanly until the next authentic sample arrives.
                continue_scroll = smooth_end < max_end - 0.5;

                let end_i = smooth_end.round() as i64;
                let start_i = end_i.saturating_sub(self.view_state.effective_window_ms());
                (start_i, end_i, base_vp)
            } else {
                if self.view_state.mode == LiveMode::Follow {
                    self.visual_end_ms = Some(latest_ts as f64);
                }
                self.last_frame_at = None;
                (base_vp.start_ms, base_vp.end_ms, base_vp)
            }
        };
        self.last_rendered_vp.set((vp_start_ms, vp_end_ms));

        let pal = self.config.pal;
        let metrics = self.config.metrics;
        let rate_unit = self.config.rate_unit;
        let size_base = self.config.size_base;
        let tz_off_secs = self.config.tz_offset_min * 60;
        let interval_ms = self.config.sample_interval_ms.max(250);
        let sub_ms_clock = interval_ms < 1000;
        let fmt_ts = |ms: i64| -> String { fmt_clock_hms(ms, tz_off_secs, sub_ms_clock) };

        let est_plot_w = f32::from(self.plot_bounds.get().size.width);
        let ds = self.get_or_build_downsample(vp_start_ms, vp_end_ms, est_plot_w);

        let window_steps: &[u32] = if self.config.is_focus_mode {
            &[30, 60, 120, 300, 900, 1800, 3600]
        } else {
            &[30, 60, 120, 300]
        };

        let (mode_label, mode_fg, mode_bg) = match (self.view_state.mode, self.view_state.brush) {
            (_, Some(_)) => ("选区分析", pal.accent_text, pal.accent_soft),
            (LiveMode::Follow, None) => ("实时跟随", pal.ok, pal.ok_soft),
            (LiveMode::ManualPaused, None) => ("已暂停", pal.up, pal.up_fill),
            (LiveMode::Browse, None) => ("历史回看", pal.accent_text, pal.accent_soft),
        };

        let sample_badge = if interval_ms < 1000 {
            format!("{interval_ms}ms 采样")
        } else {
            format!("{}s 采样", interval_ms / 1000)
        };

        // Header bar (single crisp row: Title + mode badge + sample resolution + window buttons + controls)
        let header = h_flex()
            .justify_between()
            .items_center()
            .flex_wrap()
            .gap_1p5()
            .child(
                h_flex()
                    .items_center()
                    .flex_wrap()
                    .min_w_0()
                    .gap_1p5()
                    .child(card_title("实时流量", pal).whitespace_nowrap().flex_shrink_0())
                    .child(
                        h_flex()
                            .id(SharedString::from(format!("{}-mode-badge", self.id_prefix)))
                            .test_support()
                            .aria_label(mode_label)
                            .flex_shrink_0()
                            .px_1p5()
                            .py(px(1.))
                            .rounded_full()
                            .bg(mode_bg)
                            .items_center()
                            .gap_1()
                            .child(div().w(px(5.)).h(px(5.)).rounded_full().bg(mode_fg))
                            .child(
                                div()
                                    .text_size(TypeToken::Micro.rem())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(mode_fg)
                                    .whitespace_nowrap()
                                    .child(mode_label),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_1p5()
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(pal.bg_subtle)
                            .border_1()
                            .border_color(pal.border)
                            .font(mono_font(cx))
                            .text_size(TypeToken::Micro.rem())
                            .text_color(pal.text_3)
                            .whitespace_nowrap()
                            .child(sample_badge),
                    )
                    .when(self.view_state.custom_span_ms.is_some(), |el| {
                        let span_txt = fmt_duration_compact(
                            self.view_state.effective_window_ms() as f64 / 1000.0,
                        );
                        el.child(
                            div()
                                .flex_shrink_0()
                                .px_1p5()
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(pal.accent_soft)
                                .font(mono_font(cx))
                                .text_size(TypeToken::Micro.rem())
                                .text_color(pal.accent_text)
                                .whitespace_nowrap()
                                .child(format!("缩放 {span_txt}")),
                        )
                    }),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap_1p5()
                    .flex_wrap()
                    // Explicit time-window buttons (wheel NEVER changes time range)
                    .child(
                        segmented_bar(pal).flex_shrink_0().children(window_steps.iter().copied().map(|secs| {
                            let active = self.view_state.custom_span_ms.is_none()
                                && self.view_state.temp_window_secs == secs;
                            let lbl = if secs < 60 {
                                format!("{secs}s")
                            } else if secs < 3600 {
                                format!("{}m", secs / 60)
                            } else {
                                "1h".to_string()
                            };
                            let id_pref = self.id_prefix;
                            Button::new(SharedString::from(format!("{id_pref}-win-{secs}")))
                                .xsmall()
                                .ghost()
                                .label(lbl)
                                .when(active, |b| b.primary())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.view_state.set_window_secs(secs);
                                    let needs_resub = secs > this.config.subscribed_window_secs;
                                    this.emit_state(needs_resub, window, cx);
                                    cx.notify();
                                }))
                        })),
                    )
                    .child(
                        segmented_bar(pal)
                            .flex_shrink_0()
                            .children([
                                (LiveInteractionMode::Pan, "pan", "平移", "默认模式：左键拖拽平移历史（按住 Shift 临时框选）"),
                                (LiveInteractionMode::Brush, "brush", "框选", "左键拖拽框选区间分析（按住 Shift 临时平移）"),
                            ].into_iter().map(|(mode, id, label, tooltip)| {
                                Button::new(SharedString::from(format!("{}-mode-{id}", self.id_prefix)))
                                    .xsmall()
                                    .ghost()
                                    .label(label)
                                    .tooltip(tooltip)
                                    .when(self.view_state.interaction_mode == mode, |button| button.primary())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.view_state.interaction_mode = mode;
                                        this.emit_state(false, window, cx);
                                        cx.notify();
                                    }))
                            })),
                    )
                    // Pause / Return to Live button
                    .child(if self.view_state.mode == LiveMode::Follow {
                        Button::new(SharedString::from(format!("{}-pause-btn", self.id_prefix)))
                            .xsmall()
                            .ghost()
                            .border_1()
                            .border_color(pal.border)
                            .icon(IconName::Pause)
                            .label("暂停")
                            .tooltip("暂停波形刷新（后台继续采集）")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let latest = this.latest_ts_ms();
                                this.view_state.enter_manual_pause_at(latest);
                                this.emit_state(false, window, cx);
                                cx.notify();
                            }))
                    } else {
                        Button::new(SharedString::from(format!("{}-follow-btn", self.id_prefix)))
                            .xsmall()
                            .primary()
                            .icon(IconName::Play)
                            .label("返回实时")
                            .tooltip("恢复实时跟随")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let latest = this.latest_ts_ms();
                                this.view_state.interaction_mode = LiveInteractionMode::Pan;
                                this.view_state.restore_follow();
                                this.visual_end_ms = Some(latest as f64);
                                this.last_frame_at = None;
                                this.emit_state(false, window, cx);
                                cx.notify();
                            }))
                    })
                    // Reset button when zoomed / brushed / paused / custom window
                    .when(
                        self.view_state.mode != LiveMode::Follow
                            || self.view_state.brush.is_some()
                            || self.view_state.custom_span_ms.is_some(),
                        |el| {
                            el.child(
                                Button::new(SharedString::from(format!(
                                    "{}-reset-btn",
                                    self.id_prefix
                                )))
                                .xsmall()
                                .ghost()
                                .icon(IconName::RefreshCw)
                                .label("复位")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let def_win = this.config.default_window_secs;
                                    let latest = this.latest_ts_ms();
                                    this.view_state.reset_view(def_win);
                                    this.visual_end_ms = Some(latest as f64);
                                    this.last_frame_at = None;
                                    this.emit_state(false, window, cx);
                                    cx.notify();
                                })),
                            )
                        },
                    )
                    // Focus observation button (only when rendered inside Overview card)
                    .when(!self.config.is_focus_mode, |el| {
                        el.child(
                            Button::new("live-focus-btn")
                                .xsmall()
                                .ghost()
                                .compact()
                                .child(ui_icon(IconName::Maximize, 12.5, pal.text_2))
                                .tooltip("放大观察")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.config.active_visible = false;
                                    this.last_frame_at = None;
                                    (this.on_event)(LiveWaveEvent::OpenFocus, window, cx);
                                })),
                        )
                    }),
            );

        // Telemetry readout strip (Brush stats > Hover exact raw sample > Idle summary + channel toggles)
        let hover_target_ts = self.hover_ratio.map(|r| {
            let span = (vp_end_ms - vp_start_ms).max(1) as f64;
            vp_start_ms + (r * span).round() as i64
        });
        let hovered_sample = hover_target_ts.and_then(|ts| {
            let start = self.samples.partition_point(|sample| sample.ts_ms < vp_start_ms);
            let end = self.samples.partition_point(|sample| sample.ts_ms <= vp_end_ms);
            nearest_raw_sample_within(&self.samples[start..end], ts, i64::from(interval_ms))
        });

        let hover_card = self
            .hover_ratio
            .zip(hover_target_ts)
            .filter(|_| self.drag_op.is_none())
            .map(|(ratio, ts)| {
                let b = self.plot_bounds.get();
                let plot_w = f32::from(b.size.width).max(1.0);
                let min_w = (168.0 * metrics.factor).round();
                let x_px = (ratio as f32) * plot_w;
                let prefer_right = if plot_w > min_w + 28.0 {
                    x_px + 14.0 + min_w <= plot_w - 4.0
                } else {
                    ratio < 0.5
                };
                let y_ratio = self.hover_y_ratio.unwrap_or(0.24).clamp(0.06, 0.90);
                let prefer_above = y_ratio > 0.62;
                let (anchor, offset) = match (prefer_right, prefer_above) {
                    (true, false) => (Anchor::TopLeft, point(px(14.), px(-6.))),
                    (false, false) => (Anchor::TopRight, point(px(-14.), px(-6.))),
                    (true, true) => (Anchor::BottomLeft, point(px(14.), px(6.))),
                    (false, true) => (Anchor::BottomRight, point(px(-14.), px(6.))),
                };

                let mut card = v_flex()
                    .id(SharedString::from(format!("{}-hover-card", self.id_prefix)))
                    .test_support()
                    .font(ui_font(cx))
                    .min_w(px(min_w))
                    .px_2p5()
                    .py_2()
                    .gap_1()
                    .rounded(px(8.))
                    .bg(pal.bg_popover)
                    .border_1()
                    .border_color(pal.border_strong)
                    .shadow_lg()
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
                            .child(fmt_ts(hovered_sample.map_or(ts, |s| s.ts_ms))),
                    );

                if let Some(s) = hovered_sample.filter(|s| s.available) {
                    for (enabled, arrow, label, color, value) in [
                        (self.view_state.show_up, "↑", "上传", pal.up, s.up_bps),
                        (self.view_state.show_down, "↓", "下载", pal.down, s.down_bps),
                        (
                            self.config.overlay_proxy && s.proxy_available,
                            "●",
                            "代理",
                            pal.proxy,
                            s.proxy_bps,
                        ),
                    ] {
                        if enabled {
                            card = card.child(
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
                                                    .text_color(color)
                                                    .child(arrow),
                                            )
                                            .child(div().text_color(pal.text_2).child(label)),
                                    )
                                    .child(
                                        div()
                                            .font(mono_font(cx))
                                            .text_size(TypeToken::BodyCompact.rem())
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(pal.text_1)
                                            .child(fmt_rate(value, rate_unit)),
                                    ),
                            );
                        }
                    }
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
                    .left(relative(ratio as f32))
                    .top(relative(y_ratio))
                    .child(
                        deferred(
                            anchored()
                                .position_mode(AnchoredPositionMode::Local)
                                .anchor(anchor)
                                .offset(offset)
                                .child(card),
                        )
                        .with_priority(10),
                    )
            });
        let telemetry_strip = if let Some(brush) = self.view_state.brush {
            let bs = compute_brush_stats(&self.samples, brush, interval_ms);
            let range_str = format!(
                "{} ~ {} ({})",
                fmt_ts(bs.start_ms),
                fmt_ts(bs.end_ms),
                fmt_duration_compact(bs.span_ms as f64 / 1000.0)
            );
            let copy_payload = format!(
                "时间段: {} | 采样点数: {}{} | 上传 均值 {} / 峰值 {} (估算 {}) | 下载 均值 {} / 峰值 {} (估算 {})",
                range_str,
                bs.available_samples,
                if bs.has_gaps { " (含缺失)" } else { "" },
                fmt_rate(bs.up_mean_bps, rate_unit),
                fmt_rate(bs.up_peak_bps, rate_unit),
                fmt_size(bs.est_up_bytes, size_base),
                fmt_rate(bs.down_mean_bps, rate_unit),
                fmt_rate(bs.down_peak_bps, rate_unit),
                fmt_size(bs.est_down_bytes, size_base),
            );
            let copy_payload_btn = copy_payload.clone();

            h_flex()
                .id(SharedString::from(format!("{}-brush-bar", self.id_prefix)))
                .test_support()
                .aria_label(copy_payload)
                .px_2()
                .py(px(3.))
                .rounded(px(5.))
                .bg(pal.accent_soft)
                .border_1()
                .border_color(pal.accent)
                .justify_between()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(
                    h_flex()
                        .min_w_0()
                        .items_center()
                        .gap_x_2()
                        .gap_y_0p5()
                        .flex_wrap()
                        .child(
                            div()
                                .font(mono_font(cx))
                                .text_size(TypeToken::Meta.rem())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.text_1)
                                .whitespace_nowrap()
                                .child(range_str),
                        )
                        .child(
                            div()
                                .font(mono_font(cx))
                                .text_size(TypeToken::Meta.rem())
                                .text_color(pal.up)
                                .whitespace_nowrap()
                                .child(format!(
                                    "↑ 均 {} · 峰 {} · ≈{}",
                                    fmt_rate(bs.up_mean_bps, rate_unit),
                                    fmt_rate(bs.up_peak_bps, rate_unit),
                                    fmt_size_compact(bs.est_up_bytes, size_base),
                                )),
                        )
                        .child(
                            div()
                                .font(mono_font(cx))
                                .text_size(TypeToken::Meta.rem())
                                .text_color(pal.down)
                                .whitespace_nowrap()
                                .child(format!(
                                    "↓ 均 {} · 峰 {} · ≈{}",
                                    fmt_rate(bs.down_mean_bps, rate_unit),
                                    fmt_rate(bs.down_peak_bps, rate_unit),
                                    fmt_size_compact(bs.est_down_bytes, size_base),
                                )),
                        )
                        .when(bs.has_gaps, |el| {
                            el.child(
                                div()
                                    .text_size(TypeToken::Micro.rem())
                                    .text_color(pal.up)
                                    .whitespace_nowrap()
                                    .child("含无数据段"),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .child(
                            Button::new(SharedString::from(format!(
                                "{}-brush-zoom",
                                self.id_prefix
                            )))
                            .xsmall()
                            .primary()
                            .label("放大到选区")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let latest = this.latest_ts_ms();
                                this.view_state.zoom_to_brush(brush, latest);
                                this.emit_state(false, window, cx);
                                cx.notify();
                            })),
                        )
                        .child(
                            Button::new(SharedString::from(format!(
                                "{}-brush-copy",
                                self.id_prefix
                            )))
                            .xsmall()
                            .ghost()
                            .compact()
                            .child(ui_icon(IconName::Copy, 11.5, pal.text_2))
                            .tooltip("复制选区统计读数")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    copy_payload_btn.clone(),
                                ));
                                (this.on_event)(
                                    LiveWaveEvent::CopiedReadout("已复制选区统计读数".into()),
                                    window,
                                    cx,
                                );
                            })),
                        )
                        .child(
                            Button::new(SharedString::from(format!(
                                "{}-brush-clear",
                                self.id_prefix
                            )))
                            .xsmall()
                            .ghost()
                            .icon(IconName::X)
                            .label("清除")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.view_state.clear_brush();
                                this.emit_state(false, window, cx);
                                cx.notify();
                            })),
                        ),
                )
                .into_any_element()
        } else {
            let latest_avail = self.samples.iter().rev().find(|s| s.available);
            let show_mean_in_strip = est_plot_w >= 520.0 * metrics.factor;
            let show_stats_in_strip = est_plot_w >= 260.0 * metrics.factor;
            h_flex()
                .justify_between()
                .items_center()
                .flex_wrap()
                .gap_x_2()
                .gap_y_1()
                .px_0p5()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .flex_wrap()
                        .min_w_0()
                        .when(self.config.show_wave_legend, |el| {
                            el.child(
                                Button::new(SharedString::from(format!(
                                    "{}-toggle-up",
                                    self.id_prefix
                                )))
                                .xsmall()
                                .ghost()
                                .compact()
                                .opacity(if self.view_state.show_up { 1.0 } else { 0.45 })
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1()
                                        .whitespace_nowrap()
                                        .child(
                                            div()
                                                .w(px(7.))
                                                .h(px(7.))
                                                .rounded_full()
                                                .bg(pal.up),
                                        )
                                        .child(
                                            div()
                                                .font(mono_font(cx))
                                                .text_size(TypeToken::Meta.rem())
                                                .text_color(pal.text_1)
                                                .child(format!(
                                                    "↑ {}",
                                                    latest_avail
                                                        .map(|s| fmt_rate(s.up_bps, rate_unit))
                                                        .unwrap_or_else(|| "—".into())
                                                )),
                                        ),
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if this.view_state.toggle_up() {
                                        this.emit_state(false, window, cx);
                                        cx.notify();
                                    }
                                })),
                            )
                            .child(
                                Button::new(SharedString::from(format!(
                                    "{}-toggle-down",
                                    self.id_prefix
                                )))
                                .xsmall()
                                .ghost()
                                .compact()
                                .opacity(if self.view_state.show_down { 1.0 } else { 0.45 })
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1()
                                        .whitespace_nowrap()
                                        .child(
                                            div().w(px(7.)).h(px(7.)).rounded_full().bg(pal.down),
                                        )
                                        .child(
                                            div()
                                                .font(mono_font(cx))
                                                .text_size(TypeToken::Meta.rem())
                                                .text_color(pal.text_1)
                                                .child(format!(
                                                    "↓ {}",
                                                    latest_avail
                                                        .map(|s| fmt_rate(s.down_bps, rate_unit))
                                                        .unwrap_or_else(|| "—".into())
                                                )),
                                        ),
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if this.view_state.toggle_down() {
                                        this.emit_state(false, window, cx);
                                        cx.notify();
                                    }
                                })),
                            )
                        })
                        .when(self.config.overlay_proxy, |el| {
                            el.child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .whitespace_nowrap()
                                    .child(div().w(px(7.)).h(px(2.)).bg(pal.proxy))
                                    .child(
                                        div()
                                            .text_size(TypeToken::Micro.rem())
                                            .text_color(pal.proxy)
                                            .child("代理"),
                                    ),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .font(mono_font(cx))
                        .text_size(TypeToken::Micro.rem())
                        .text_color(pal.text_3)
                        .when(show_stats_in_strip && ds.avail_count > 0, |el| {
                            let stats_txt = if show_mean_in_strip {
                                format!(
                                    "峰值 ↑{} ↓{} · 均值 ↑{} ↓{}",
                                    fmt_rate(ds.up_stats.peak, rate_unit),
                                    fmt_rate(ds.down_stats.peak, rate_unit),
                                    fmt_rate(ds.up_stats.mean, rate_unit),
                                    fmt_rate(ds.down_stats.mean, rate_unit),
                                )
                            } else {
                                format!(
                                    "峰值 ↑{} ↓{}",
                                    fmt_rate(ds.up_stats.peak, rate_unit),
                                    fmt_rate(ds.down_stats.peak, rate_unit),
                                )
                            };
                            el.child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(stats_txt),
                            )
                        })
                        .when(ds.unavail_count > 0 || !ds.gaps.is_empty(), |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_color(pal.up)
                                    .child(format!(
                                        "无数据 {} 处",
                                        ds.gaps.len().max(usize::from(ds.unavail_count > 0))
                                    )),
                            )
                        })
                        .when(ds.fixed_overflow, |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_color(pal.err)
                                    .child("超出固定量程"),
                            )
                        })
                        .when(vp_info.fully_evicted, |el| {
                            el.child(
                                div()
                                    .id(SharedString::from(format!(
                                        "{}-eviction-notice",
                                        self.id_prefix
                                    )))
                                    .test_support()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_color(pal.up)
                                    .child("已超出缓存保留时长"),
                            )
                        })
                        .when(!vp_info.fully_evicted && vp_info.evicted_left_secs > 1.0, |el| {
                            el.child(
                                div()
                                    .id(SharedString::from(format!(
                                        "{}-eviction-notice",
                                        self.id_prefix
                                    )))
                                    .test_support()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_color(pal.up)
                                    .child(format!("早于缓存 {:.0}s", vp_info.evicted_left_secs)),
                            )
                        }),
                )
                .into_any_element()
        };

        // Main plot area (or honest empty/disconnected state)
        let plot_body = if let Some(err) = self.config.live_error.as_ref() {
            h_flex()
                .flex_1()
                .min_h(px(if self.config.is_focus_mode { 280.0 } else { 112.0 }))
                .items_center()
                .justify_center()
                .text_size(TypeToken::BodyCompact.rem())
                .text_color(pal.err)
                .child(format!("实时数据异常：{err}"))
                .into_any_element()
        } else if !self.config.is_connected && self.samples.is_empty() {
            h_flex()
                .flex_1()
                .min_h(px(if self.config.is_focus_mode { 280.0 } else { 112.0 }))
                .items_center()
                .justify_center()
                .text_size(TypeToken::BodyCompact.rem())
                .text_color(pal.text_3)
                .child("未连接服务，等待实时数据…")
                .into_any_element()
        } else if self.samples.is_empty() {
            let msg = match self.config.availability {
                Some(Availability::Disabled) => "当前口径采集已关闭",
                Some(Availability::NotApplicable) => "当前口径无实时速率流",
                _ => "正在接收实时采样数据…",
            };
            h_flex()
                .flex_1()
                .min_h(px(if self.config.is_focus_mode { 280.0 } else { 112.0 }))
                .items_center()
                .justify_center()
                .text_size(TypeToken::BodyCompact.rem())
                .text_color(pal.text_3)
                .child(msg)
                .into_any_element()
        } else {
            let tick_h = f32::from(window.rem_size()) * TypeToken::Micro.base_line_height_px() / 16.0;
            let footer_h = px(tick_h + 4.0);
            let max_x_ticks: usize = if self.config.is_focus_mode { 7 } else { 5 };
            let span_ms = (vp_end_ms - vp_start_ms).max(1);
            let tick_labels = Rc::clone(&self.tick_labels);
            let time_axis = canvas(
                |_, _, _| (),
                move |bounds, (), window, cx| {
                    let width = f32::from(bounds.size.width);
                    let font_size = window.rem_size() * (TypeToken::Micro.base_px() / 16.0);
                    let run = TextRun {
                        len: 8,
                        font: mono_font(cx),
                        color: pal.text_3,
                        ..Default::default()
                    };
                    let mut cache = tick_labels.borrow_mut();
                    let mut paint_tick = |slot: usize, ts: i64, x: f32, window: &mut Window| {
                        let second = ts.div_euclid(1000);
                        if cache.get(slot).is_none_or(|(key, _)| *key != second) {
                            let line = window.text_system().shape_line(
                            fmt_clock_hms(ts, tz_off_secs, false).into(),
                            font_size,
                            std::slice::from_ref(&run),
                            None,
                            );
                            if slot == cache.len() {
                                cache.push((second, line));
                            } else {
                                cache[slot] = (second, line);
                            }
                        }
                        let line = &cache[slot].1;
                        let label_w = f32::from(line.width);
                        if label_w <= width {
                            let left = (x - label_w * 0.5).clamp(0., width - label_w);
                            let origin = bounds.origin + point(px(left), px(4.));
                            let _ = line.paint(origin, px(tick_h), TextAlign::Left, None, window, cx);
                        }
                        label_w
                    };
                    let label_w = paint_tick(0, vp_end_ms, width, window);
                    if width < 2.0 * label_w + 8.0 {
                        return;
                    }
                    let intervals = (width / (1.5 * label_w + 8.0)).floor() as usize;
                    let intervals = intervals.min(max_x_ticks - 1).min((span_ms / 1000) as usize);
                    for index in 0..intervals {
                        let fraction = index as f64 / intervals as f64;
                        let ts = vp_start_ms + (fraction * span_ms as f64).round() as i64;
                        paint_tick(index + 1, ts, fraction as f32 * width, window);
                    }
                },
            ).w_full().h(footer_h).flex_shrink_0();

            // Clone lightweight data for paint closure
            let bounds_prepaint = self.plot_bounds.clone();
            #[cfg(feature = "ui-tests")]
            let perf_paint = self.perf_stats.clone();
            let entity_weak = cx.entity().downgrade();
            let ds_paint = Rc::clone(&ds);
            let show_down = self.view_state.show_down;
            let show_up = self.view_state.show_up;
            let overlay_proxy = self.config.overlay_proxy;
            let area_fill = self.config.area_fill;
            let curve_style = self.config.curve_style;
            let y_axis_mode = self.config.y_axis_mode;
            let show_guides = self.config.show_peak_mean_guides;
            let hover_ratio = self.hover_ratio;
            let hovered_sample_paint = hovered_sample;
            let active_brush = self.view_state.brush;
            let pan_cursor = match self.drag_op {
                Some(session) => matches!(session.op, DragOp::Pan { .. }),
                None => self.view_state.interaction_mode.for_drag(window.modifiers().shift)
                    == LiveInteractionMode::Pan,
            };
            let oldest_recorded_ms = oldest_ts;
            let latest_avail_sample = self.samples.iter().rev().find(|s| s.available).copied();
            let is_follow = self.view_state.mode == LiveMode::Follow;

            h_flex()
                .flex_1()
                .min_h_0()
                .items_stretch()
                .gap_1p5()
                .child(rate_axis(
                    ds.ceiling_bps,
                    rate_unit,
                    ds.y_ticks.iter().rev().map(|tick| tick.value_bps),
                    footer_h,
                    pal.text_3,
                    cx,
                ))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            // High-frequency plot canvas — DELIBERATELY NO .on_scroll_wheel()!
                            div()
                                .id(SharedString::from(format!("{}-canvas", self.id_prefix)))
                                .test_support()
                                .aria_label(format!(
                                    "mode={:?} win={}s samples={} brush={}",
                                    self.view_state.mode,
                                    self.view_state.temp_window_secs,
                                    self.samples.len(),
                                    self.view_state.brush.is_some()
                                ))
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .relative()
                                .overflow_hidden()
                                .rounded(px(4.))
                                .bg(pal.bg_subtle)
                                .border_1()
                                .border_color(pal.border)
                                .when(pan_cursor, |plot| plot.cursor_grab())
                                .when(!pan_cursor, |plot| plot.cursor_crosshair())
                                .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_mouse_down))
                                .on_mouse_move(cx.listener(Self::handle_mouse_move))
                                .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_mouse_up))
                                .on_hover(cx.listener(|this, entered: &bool, window, cx| {
                                    if !*entered {
                                        this.hover_ratio = None;
                                        this.hover_y_ratio = None;
                                        if let Some(session) = this.drag_op.take() {
                                            this.finish_drag_session(session, false, window, cx);
                                        }
                                        cx.notify();
                                    }
                                }))
                                .child(
                                    canvas(
                                        move |bounds, _, _| {
                                            bounds_prepaint.set(bounds);
                                        },
                                        move |bounds, _, window, cx| {
                                            if !bounds.intersects(&window.content_mask().bounds) {
                                                return;
                                            }
                                            let ox = f32::from(bounds.origin.x);
                                            let oy = f32::from(bounds.origin.y);
                                            let w = f32::from(bounds.size.width).max(1.0);
                                            let h = f32::from(bounds.size.height).max(1.0);
                                            let pad_top = tick_h * 0.5 - 1.0;
                                            let pad_bot = pad_top;
                                            let plot_h = (h - pad_top - pad_bot).max(1.0);
                                            let baseline_y = oy + pad_top + plot_h;
                                            let span_f = (vp_end_ms - vp_start_ms).max(1) as f64;

                                            let ts_to_px = |ts: i64| -> f32 {
                                                ox + (((ts - vp_start_ms) as f64 / span_f) as f32 * w)
                                            };
                                            let val_to_py = |val: f64| -> f32 {
                                                let (norm, _) = normalize_y(val, ds_paint.ceiling_bps, y_axis_mode);
                                                baseline_y - (norm as f32) * plot_h
                                            };

                                            // 1. Horizontal gridlines
                                            for tick in &ds_paint.y_ticks {
                                                let gy = baseline_y - tick.norm_y * plot_h;
                                                window.paint_quad(fill(
                                                    Bounds::new(point(px(ox), px(gy)), size(px(w), px(1.0))),
                                                    pal.grid_line,
                                                ));
                                            }

                                            // 2. Unrecorded left region subtle tint (honest, never stretches)
                                            if let Some(oldest_ms) = oldest_recorded_ms {
                                                if oldest_ms > vp_start_ms {
                                                    let x_end = ts_to_px(oldest_ms).clamp(ox, ox + w);
                                                    let unrec_w = (x_end - ox).max(0.0);
                                                    if unrec_w >= 1.0 {
                                                        window.paint_quad(fill(
                                                            Bounds::new(
                                                                point(px(ox), px(oy)),
                                                                size(px(unrec_w), px(h)),
                                                            ),
                                                            Hsla { a: 0.04, ..pal.text_3 },
                                                        ));
                                                        window.paint_quad(fill(
                                                            Bounds::new(
                                                                point(px(x_end), px(oy)),
                                                                size(px(1.0), px(h)),
                                                            ),
                                                            pal.border_strong,
                                                        ));
                                                    }
                                                }
                                            }

                                            // 3. Explicit sampling gaps (rate=None or >3x interval discontinuity)
                                            for gap in &ds_paint.gaps {
                                                if gap.end_ms < vp_start_ms || gap.start_ms > vp_end_ms {
                                                    continue;
                                                }
                                                let x0 = ts_to_px(gap.start_ms).clamp(ox, ox + w);
                                                let x1 = ts_to_px(gap.end_ms).clamp(ox, ox + w);
                                                let gw = (x1 - x0).max(2.0);
                                                window.paint_quad(fill(
                                                    Bounds::new(point(px(x0), px(oy)), size(px(gw), px(h))),
                                                    Hsla { a: 0.08, ..pal.up },
                                                ));
                                            }

                                            // 4. Layer 1B cached waveform paths (ZERO rebuild on hover/brush drag!)
                                            let path_key = PathCacheKey {
                                                downsample_key: ds_paint.key.clone(),
                                                vp_start_ms,
                                                vp_end_ms,
                                                ox_tenths: (ox * 10.0).round() as i32,
                                                oy_tenths: (oy * 10.0).round() as i32,
                                                w_tenths: (w * 10.0).round() as i32,
                                                h_tenths: (h * 10.0).round() as i32,
                                                show_down,
                                                show_up,
                                                overlay_proxy,
                                                area_fill,
                                                curve_style: curve_style_tag(curve_style),
                                                show_guides,
                                                is_dark: pal.is_dark,
                                            };

                                            let mut cache_hit = false;
                                            if let Some(ent) = entity_weak.upgrade() {
                                                let panel = ent.read(cx);
                                                if let Some(cached) = panel.path_cache.borrow().as_ref() {
                                                    if cached.key == path_key {
                                                        for (p, col) in &cached.fills {
                                                            window.paint_path(p.clone(), *col);
                                                        }
                                                        for &(gy, col) in &cached.guide_lines {
                                                            window.paint_quad(fill(
                                                                Bounds::new(
                                                                    point(px(ox), px(gy)),
                                                                    size(px(w), px(1.0)),
                                                                ),
                                                                col,
                                                            ));
                                                        }
                                                        for (p, col) in &cached.strokes {
                                                            window.paint_path(p.clone(), *col);
                                                        }
                                                        cache_hit = true;
                                                    }
                                                }
                                            }

                                            if !cache_hit {
                                                let mut fills: Vec<(Path, Hsla)> = Vec::new();
                                                let mut strokes: Vec<(Path, Hsla)> = Vec::new();
                                                let mut guide_lines: Vec<(f32, Hsla)> = Vec::new();

                                                let mut points: Vec<(f32, f32)> = Vec::new();
                                                for (shown, segments, width, color, area) in [
                                                    (show_down, &ds_paint.down_segments, 1.75, pal.down, area_fill.then_some(pal.down_fill)),
                                                    (show_up, &ds_paint.up_segments, 1.5, pal.up, area_fill.then_some(pal.up_fill)),
                                                    (overlay_proxy, &ds_paint.proxy_segments, 1.35, pal.proxy, None),
                                                ] {
                                                    if !shown {
                                                        continue;
                                                    }
                                                    for segment in segments {
                                                        if segment.len() < 2 {
                                                            continue;
                                                        }
                                                        points.clear();
                                                        points.reserve(segment.len());
                                                        for sample in segment {
                                                            let position = (ts_to_px(sample.ts_ms), val_to_py(sample.value));
                                                            if let [.., previous, last] = points.as_mut_slice()
                                                                && previous.1 == last.1 && last.1 == position.1
                                                            {
                                                                *last = position;
                                                            } else {
                                                                points.push(position);
                                                            }
                                                        }
                                                        if let Some(tint) = area
                                                            && let Some(path) = build_area_path(&points, baseline_y, curve_style)
                                                        {
                                                            fills.push((path, tint));
                                                        }
                                                        if let Some(path) = build_stroke_path(&points, width, curve_style) {
                                                            strokes.push((path, color));
                                                        }
                                                    }
                                                }

                                                if show_guides && ds_paint.avail_count > 0 {
                                                    if show_down && ds_paint.down_stats.mean > 0.0 {
                                                        guide_lines.push((
                                                            val_to_py(ds_paint.down_stats.mean),
                                                            Hsla { a: 0.45, ..pal.down },
                                                        ));
                                                    }
                                                    if show_up && ds_paint.up_stats.mean > 0.0 {
                                                        guide_lines.push((
                                                            val_to_py(ds_paint.up_stats.mean),
                                                            Hsla { a: 0.45, ..pal.up },
                                                        ));
                                                    }
                                                }

                                                for (p, col) in &fills {
                                                    window.paint_path(p.clone(), *col);
                                                }
                                                for &(gy, col) in &guide_lines {
                                                    window.paint_quad(fill(
                                                        Bounds::new(
                                                            point(px(ox), px(gy)),
                                                            size(px(w), px(1.0)),
                                                        ),
                                                        col,
                                                    ));
                                                }
                                                for (p, col) in &strokes {
                                                    window.paint_path(p.clone(), *col);
                                                }

                                                if let Some(ent) = entity_weak.upgrade() {
                                                    *ent.read(cx).path_cache.borrow_mut() = Some(CachedWavePaths {
                                                        key: path_key,
                                                        fills,
                                                        strokes,
                                                        guide_lines,
                                                    });
                                                }
                                            }

                                            // 5. Layer 2 dynamic overlay: live head marker, brush selection, hover crosshair
                                            if is_follow {
                                                if let Some(head) = latest_avail_sample {
                                                    let hx = ts_to_px(head.ts_ms);
                                                    if hx >= ox && hx <= ox + w {
                                                        let hx = hx.min(ox + w - 3.).max(ox);
                                                        if show_down {
                                                            paint_dot(window, hx, val_to_py(head.down_bps), 3.0, pal.down);
                                                        }
                                                        if show_up {
                                                            paint_dot(window, hx, val_to_py(head.up_bps), 2.5, pal.up);
                                                        }
                                                    }
                                                }
                                            }

                                            // Precision brush overlay with left/right resize handles
                                            if let Some(brush) = active_brush {
                                                let bx0 = ts_to_px(brush.start_ms).clamp(ox, ox + w);
                                                let bx1 = ts_to_px(brush.end_ms).clamp(ox, ox + w);
                                                let bw = (bx1 - bx0).max(2.0);
                                                // Subtle shade outside brush
                                                if bx0 > ox {
                                                    window.paint_quad(fill(
                                                        Bounds::new(point(px(ox), px(oy)), size(px(bx0 - ox), px(h))),
                                                        Hsla { a: 0.22, ..pal.bg_canvas },
                                                    ));
                                                }
                                                if bx1 < ox + w {
                                                    window.paint_quad(fill(
                                                        Bounds::new(point(px(bx1), px(oy)), size(px(ox + w - bx1), px(h))),
                                                        Hsla { a: 0.22, ..pal.bg_canvas },
                                                    ));
                                                }
                                                // Selection fill + crisp edges + grab handles
                                                window.paint_quad(fill(
                                                    Bounds::new(point(px(bx0), px(oy)), size(px(bw), px(h))),
                                                    Hsla { a: 0.16, ..pal.accent },
                                                ));
                                                window.paint_quad(fill(
                                                    Bounds::new(point(px(bx0), px(oy)), size(px(2.0), px(h))),
                                                    pal.accent,
                                                ));
                                                window.paint_quad(fill(
                                                    Bounds::new(point(px((bx1 - 2.0).max(bx0)), px(oy)), size(px(2.0), px(h))),
                                                    pal.accent,
                                                ));
                                                let handle_h = (h * 0.28).clamp(14.0, 28.0);
                                                let handle_y = oy + (h - handle_h) * 0.5;
                                                window.paint_quad(fill(
                                                    Bounds::new(point(px(bx0 - 2.0), px(handle_y)), size(px(5.0), px(handle_h))),
                                                    pal.accent,
                                                ));
                                                window.paint_quad(fill(
                                                    Bounds::new(point(px(bx1 - 3.0), px(handle_y)), size(px(5.0), px(handle_h))),
                                                    pal.accent,
                                                ));
                                            }

                                            // High-frequency hover crosshair + authentic sample dots
                                            if let Some(ratio) = hover_ratio {
                                                let cx_px = hovered_sample_paint
                                                    .map(|sample| ts_to_px(sample.ts_ms))
                                                    .unwrap_or(ox + (ratio as f32) * w);
                                                window.paint_quad(fill(
                                                    Bounds::new(point(px(cx_px), px(oy)), size(px(1.0), px(h))),
                                                    Hsla { a: 0.55, ..pal.text_2 },
                                                ));
                                                if let Some(s) = hovered_sample_paint {
                                                    if s.available {
                                                        let sx = ts_to_px(s.ts_ms).clamp(ox, ox + w);
                                                        if show_down {
                                                            paint_dot(window, sx, val_to_py(s.down_bps), 3.6, pal.down);
                                                        }
                                                        if show_up {
                                                            paint_dot(window, sx, val_to_py(s.up_bps), 3.2, pal.up);
                                                        }
                                                    }
                                                }
                                            }

                                            if continue_scroll {
                                                window.request_animation_frame();
                                            }
                                            #[cfg(feature = "ui-tests")]
                                            {
                                                let mut stats = perf_paint.get();
                                                stats.animation_frames_scheduled += u64::from(continue_scroll);
                                                stats.path_cache_hits += u64::from(cache_hit);
                                                stats.path_rebuilds += u64::from(!cache_hit);
                                                perf_paint.set(stats);
                                            }
                                        },
                                    )
                                    .size_full(),
                                )
                                .children(hover_card),
                        )
                        .child(time_axis),
                )
                .into_any_element()
        };

        v_flex()
            .id(SharedString::from(format!("{}-panel", self.id_prefix)))
            .test_support()
            .size_full()
            .bg(pal.bg_card)
            .border_1()
            .border_color(pal.border)
            .rounded(px(metrics.radius_lg))
            .px(px(metrics.card_pad_x))
            .py(px(metrics.card_pad_y))
            .gap(px(metrics.item_gap))
            .child(header)
            .child(telemetry_strip)
            .child(plot_body)
    }
}
