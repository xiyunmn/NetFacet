//! Dedicated local GPUI Entity for the Overview App Breakdown Donut/Pie Chart.
//!
//! Architecture highlights:
//! - Isolates one-shot first-entry radial sweep & per-slice GPUI Kit `spring()` emphasis/selection
//!   animations inside a local Entity (`OverviewPiePanel`), avoiding full-page rebuild churn.
//! - Caches steady-state tessellated GPUI `Path`s (wedges + elbow leader lines) so idle 1Hz live
//!   telemetry ticks perform zero redundant polygon rebuilds.
//! - Implements responsive permanent outer callout labels & two-segment
//!   elbow leader lines using pure-Rust anti-collision layout (`compute_pie_callout_labels`),
//!   automatically adapting across `Compact` / `Standard` / `Wide` / `Expanded` card dimensions
//!   without ever altering underlying statistical totals, shares, `Other`, or `Unknown` buckets.
//! - Respects `cx.reduce_motion()` and cleanly drops with `NetFacetApp` under Low-Memory mode.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, hash_map::DefaultHasher},
    f64::consts::PI,
    hash::{Hash, Hasher},
    rc::Rc,
    time::Instant,
};

use gpui_kit::{
    App, Bounds, Context, ElementId, FontWeight, Hsla, MouseMoveEvent, Path, PathBuilder, Pixels,
    TestSupportExt as _, Window,
    base::motion::spring,
    component::{ActiveTheme as _, h_flex, v_flex},
    canvas, div, point, prelude::*, px,
};
use netfacet_protocol::Id;
use netfacet_view_logic::{
    format::SizeBase,
    overview_pie::{
        OverviewAppBreakdown, OverviewAppSlice, OverviewSliceKey, PieCalloutLabel, PieCalloutSide,
        PieLabelTier, PieRenderedSlice, PieRingGeometry, compute_pie_ring_geometry_scaled,
        compute_rendered_pie_slices, donut_wedge_polygon, hit_test_rendered_pie_slices,
        layout_pie_callouts, pie_display_name, pie_share_text, pie_size_text,
    },
};

use crate::theme::{Palette, mono_font, text_rem};

/// One-shot clockwise radial appear sweep duration on first Ready data entry.
const APPEAR_DURATION_SECS: f32 = 0.62;
/// Progress point during the radial sweep at which outer callout labels begin fading in.
const LABEL_APPEAR_START: f32 = 0.56;
/// Radial slide-out distance (px) for the selected slice.
const SELECT_OFFSET_PX: f32 = 6.5;
/// Outer radius lift (px) for the hovered slice.
const HOVER_LIFT_PX: f32 = 4.0;
/// Inner radius expansion (px) for the hovered slice.
const HOVER_INNER_SHIFT_PX: f32 = 1.8;

#[inline]
fn ease_out_cubic(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

fn slice_short_callout_name(slice: &OverviewAppSlice, other_tail_count: usize) -> String {
    if slice.is_other {
        if other_tail_count > 0 {
            format!("其他 ({other_tail_count})")
        } else {
            "其他应用".to_string()
        }
    } else {
        pie_display_name(&slice.name).to_owned()
    }
}

/// Events emitted by `OverviewPiePanel` back to `NetFacetApp` for synchronized ranking & Detail panel.
#[derive(Debug, Clone)]
pub enum OverviewPieEvent {
    HoverChanged {
        slice_key: Option<OverviewSliceKey>,
        hover_pos: Option<(f32, f32)>,
    },
    SliceActivated {
        slice_key: OverviewSliceKey,
        app_id: Option<Id>,
        open_detail: bool,
    },
    ClearSelection,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SteadyPathKey {
    origin_x_tenths: i32,
    origin_y_tenths: i32,
    width_tenths: i32,
    height_tenths: i32,
    font_scale_hundredths: u16,
    slices_hash: u64,
    hovered_key: Option<OverviewSliceKey>,
    selected_key: Option<OverviewSliceKey>,
    palette_hash: u64,
}

struct CachedPiePaths {
    key: SteadyPathKey,
    paths: Vec<(Path, Hsla)>,
    rendered_slices: Vec<PieRenderedSlice>,
}

fn hash_slices(slices: &[OverviewAppSlice]) -> u64 {
    let mut h = DefaultHasher::new();
    slices.len().hash(&mut h);
    for s in slices {
        s.slice_key().hash(&mut h);
        s.total_bytes.hash(&mut h);
        s.color_index.hash(&mut h);
        s.start_angle_rad.to_bits().hash(&mut h);
        s.end_angle_rad.to_bits().hash(&mut h);
    }
    h.finish()
}

fn hash_palette(pal: Palette) -> u64 {
    let mut h = DefaultHasher::new();
    pal.bg_card.h.to_bits().hash(&mut h);
    pal.bg_card.l.to_bits().hash(&mut h);
    pal.accent.h.to_bits().hash(&mut h);
    pal.accent.l.to_bits().hash(&mut h);
    pal.text_1.l.to_bits().hash(&mut h);
    h.finish()
}

fn build_circle_path(cx: f32, cy: f32, r: f32) -> Option<Path> {
    if r <= 0.25 {
        return None;
    }
    const SEGMENTS: usize = 12;
    let mut pb = PathBuilder::fill();
    for i in 0..SEGMENTS {
        let a = (i as f64 / SEGMENTS as f64) * 2.0 * PI;
        let x = cx + r * (a.cos() as f32);
        let y = cy + r * (a.sin() as f32);
        if i == 0 {
            pb.move_to(point(px(x), px(y)));
        } else {
            pb.line_to(point(px(x), px(y)));
        }
    }
    pb.close();
    pb.build().ok()
}

#[allow(clippy::too_many_arguments)]
fn build_pie_and_leader_paths(
    bounds: Bounds<Pixels>,
    geom: PieRingGeometry,
    slices: &[OverviewAppSlice],
    rendered_slices: &[PieRenderedSlice],
    callouts: &[PieCalloutLabel],
    appear: f32,
    label_opacity: f32,
    focus_t: f32,
    pal: Palette,
) -> Vec<(Path, Hsla)> {
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);

    let mut out = Vec::with_capacity(rendered_slices.len() * 2 + callouts.len() * 3);

    // 1. Paint donut wedges directly from shared per-frame `PieRenderedSlice` geometry.
    // Paint resting wedges first and emphasized (selected/hovered) wedges + halo on top so painted
    // z-order matches `hit_test_rendered_pie_slices` identically.
    let mut emit_wedge = |rs: &PieRenderedSlice| {
        let Some(slice) = slices.get(rs.slice_idx) else {
            return;
        };
        let hov = rs.hover_lift;
        let sel = rs.select_lift;
        let emphasis = hov.max(sel);
        let cx_pt = ox + rs.center_x;
        let cy_pt = oy + rs.center_y;

        let base_color = pal.pie_slice_color(slice.color_index, slice.is_other, slice.is_unknown);
        let dim_alpha = 1.0 - 0.54 * focus_t * (1.0 - emphasis);

        // Soft outer glow halo arc on selected slice.
        if sel > 0.02 {
            let halo_pts = donut_wedge_polygon(
                cx_pt,
                cy_pt,
                rs.outer_r + 2.0,
                rs.outer_r + 5.2,
                rs.start_angle_rad,
                rs.end_angle_rad,
            );
            if halo_pts.len() >= 3 {
                let mut pb = PathBuilder::fill();
                pb.move_to(point(px(halo_pts[0].0), px(halo_pts[0].1)));
                for &(x, y) in &halo_pts[1..] {
                    pb.line_to(point(px(x), px(y)));
                }
                pb.close();
                if let Ok(path) = pb.build() {
                    let mut halo_col = base_color;
                    halo_col.a *= 0.34 * sel;
                    out.push((path, halo_col));
                }
            }
        }

        let pts = donut_wedge_polygon(
            cx_pt,
            cy_pt,
            rs.inner_r,
            rs.outer_r,
            rs.start_angle_rad,
            rs.end_angle_rad,
        );
        if pts.len() < 3 {
            return;
        }
        let mut pb = PathBuilder::fill();
        pb.move_to(point(px(pts[0].0), px(pts[0].1)));
        for &(x, y) in &pts[1..] {
            pb.line_to(point(px(x), px(y)));
        }
        pb.close();
        if let Ok(path) = pb.build() {
            let mut color = base_color;
            color.a *= dim_alpha;
            out.push((path, color));
        }
    };

    for rs in rendered_slices
        .iter()
        .filter(|r| r.select_lift <= 0.01 && r.hover_lift <= 0.01)
    {
        emit_wedge(rs);
    }
    for rs in rendered_slices
        .iter()
        .filter(|r| r.select_lift > 0.01 || r.hover_lift > 0.01)
    {
        emit_wedge(rs);
    }

    // 2. Paint two-segment elbow leader lines + anchor dots for permanent outer callout labels.
    if label_opacity > 0.01 {
        for callout in callouts {
            let Some(slice) = slices.get(callout.slice_idx) else {
                continue;
            };
            let rendered = rendered_slices
                .iter()
                .find(|slice| slice.slice_idx == callout.slice_idx);
            let (hov, sel) = rendered.map_or((1.0, 0.0), |slice| (slice.hover_lift, slice.select_lift));
            let emphasis = hov.max(sel);

            let base_color =
                pal.pie_slice_color(slice.color_index, slice.is_other, slice.is_unknown);
            let line_alpha =
                (0.56 + 0.44 * emphasis) * label_opacity * (1.0 - 0.46 * focus_t * (1.0 - emphasis));
            let mut line_col = base_color;
            line_col.a *= line_alpha;

            // Anchor p0 tracks the rendered wedge rim (clamped to radial_len once settled so the
            // leader never inverts on compact/standard rims when both selected and hovered).
            let (p0_x, p0_y) = if appear >= 0.999 {
                let sin_a = callout.mid_angle_rad.sin() as f32;
                let cos_a = -(callout.mid_angle_rad.cos() as f32);
                let rim_shift = (SELECT_OFFSET_PX * sel + HOVER_LIFT_PX * hov)
                    .min(geom.radial_len.max(4.0) - 1.0);
                (
                    ox + callout.anchor.0 + sin_a * rim_shift,
                    oy + callout.anchor.1 + cos_a * rim_shift,
                )
            } else if let Some(rs) = rendered {
                let sin_a = rs.mid_angle_rad.sin() as f32;
                let cos_a = -(rs.mid_angle_rad.cos() as f32);
                (
                    ox + rs.center_x + sin_a * rs.outer_r,
                    oy + rs.center_y + cos_a * rs.outer_r,
                )
            } else {
                continue;
            };
            let p1_x = ox + callout.elbow.0;
            let p1_y = oy + callout.elbow.1;
            let p2_x = ox + callout.tip.0;
            let p2_y = oy + callout.tip.1;

            let stroke_w = 1.2 + 0.65 * emphasis;
            let mut lb = PathBuilder::stroke(px(stroke_w));
            lb.move_to(point(px(p0_x), px(p0_y)));
            lb.line_to(point(px(p1_x), px(p1_y)));
            lb.line_to(point(px(p2_x), px(p2_y)));
            if let Ok(path) = lb.build() {
                out.push((path, line_col));
            }

            // Anchor micro-dot at ring rim.
            if let Some(dot) = build_circle_path(p0_x, p0_y, 2.3 + 0.8 * emphasis) {
                let mut dot_col = base_color;
                dot_col.a *= (0.85 + 0.15 * emphasis) * label_opacity * (1.0 - 0.45 * focus_t * (1.0 - emphasis));
                out.push((dot, dot_col));
            }

            // Crisp terminal dot at label tip when hovered or selected.
            if emphasis > 0.15 {
                if let Some(tip_dot) = build_circle_path(p2_x, p2_y, 1.8 * emphasis) {
                    let mut tip_col = base_color;
                    tip_col.a *= 0.9 * emphasis * label_opacity;
                    out.push((tip_dot, tip_col));
                }
            }
        }
    }

    out
}

/// Dedicated local GPUI Entity owning Overview Donut Pie chart rendering, outer callout labels,
/// one-shot first-entry radial sweep, per-slice hover/selection springs, and steady-state path cache.
pub struct OverviewPiePanel {
    slices: Rc<Vec<OverviewAppSlice>>,
    slices_hash: u64,
    total_bytes: u64,
    total_app_count: usize,
    other_tail_count: usize,
    hovered_key: Option<OverviewSliceKey>,
    hover_pos: Option<(f32, f32)>,
    pointer_pos: Option<(f32, f32)>,
    selected_key: Option<OverviewSliceKey>,
    size_base: SizeBase,
    font_scale: f32,
    pal: Palette,
    bounds_cell: Rc<Cell<Bounds<Pixels>>>,
    estimated_size: (f32, f32),
    appear_started_at: Option<Instant>,
    appear_finished: bool,
    last_appear: Rc<Cell<f32>>,
    last_label_opacity: Rc<Cell<f32>>,
    last_frame_size: Rc<Cell<(f32, f32)>>,
    last_frame_slices: Rc<RefCell<Vec<PieRenderedSlice>>>,
    last_hover_lifts: Vec<f32>,
    last_select_lifts: Vec<f32>,
    path_cache: RefCell<Option<CachedPiePaths>>,
    on_event: Rc<dyn Fn(OverviewPieEvent, &mut Window, &mut App)>,
}

impl OverviewPiePanel {
    pub fn new(
        bounds_cell: Rc<Cell<Bounds<Pixels>>>,
        pal: Palette,
        on_event: Rc<dyn Fn(OverviewPieEvent, &mut Window, &mut App)>,
    ) -> Self {
        Self {
            slices: Rc::default(),
            slices_hash: 0,
            total_bytes: 0,
            total_app_count: 0,
            other_tail_count: 0,
            hovered_key: None,
            hover_pos: None,
            pointer_pos: None,
            selected_key: None,
            size_base: SizeBase::Iec1024,
            font_scale: 1.0,
            pal,
            bounds_cell,
            estimated_size: (320.0, 236.0),
            appear_started_at: None,
            appear_finished: false,
            last_appear: Rc::new(Cell::new(0.0)),
            last_label_opacity: Rc::new(Cell::new(0.0)),
            last_frame_size: Rc::new(Cell::new((0.0, 0.0))),
            last_frame_slices: Rc::new(RefCell::new(Vec::new())),
            last_hover_lifts: Vec::new(),
            last_select_lifts: Vec::new(),
            path_cache: RefCell::new(None),
            on_event,
        }
    }

    /// Synchronizes data & interaction mirrors from `NetFacetApp` without resetting the one-shot
    /// first-entry appear animation on live 1Hz telemetry ticks.
    ///
    /// When `breakdown.slices` changes (e.g. slice reordering/refresh), returns `Some((key, pos))`
    /// if the hovered slice was reconciled by re-hit-testing a stationary pointer or dropping a
    /// vanished slice key.
    #[allow(clippy::too_many_arguments)]
    pub fn sync_from_overview(
        &mut self,
        breakdown: &OverviewAppBreakdown,
        hovered_key: Option<OverviewSliceKey>,
        hover_pos: Option<(f32, f32)>,
        selected_key: Option<OverviewSliceKey>,
        size_base: SizeBase,
        font_scale: f32,
        pal: Palette,
        estimated_size: (f32, f32),
        cx: &mut Context<Self>,
    ) -> Option<(Option<OverviewSliceKey>, Option<(f32, f32)>)> {
        let clamped_scale = font_scale.clamp(0.85, 1.35);
        let slices_changed = *self.slices != breakdown.slices;

        // If hover came from ranking list or callout chip (no canvas pointer_pos), clear stationary
        // canvas cursor tracking so we don't override ranking hover with an old canvas point.
        if hover_pos.is_none() && hovered_key.is_some() && hovered_key != self.hovered_key {
            self.pointer_pos = None;
        }
        let stationary_cursor = self.pointer_pos.or(hover_pos);

        self.estimated_size = (estimated_size.0.max(180.0), estimated_size.1.max(140.0));

        let mut next_hovered = hovered_key;
        let mut next_hover_pos = hover_pos;
        let mut reconciled_hover = None;

        if slices_changed {
            let prev_lifts: HashMap<OverviewSliceKey, (f32, f32)> = self
                .last_frame_slices
                .borrow()
                .iter()
                .map(|r| (r.slice_key, (r.hover_lift, r.select_lift)))
                .collect();
            let new_h_lifts: Vec<f32> = breakdown
                .slices
                .iter()
                .map(|s| prev_lifts.get(&s.slice_key()).map(|v| v.0).unwrap_or(0.0))
                .collect();
            let new_s_lifts: Vec<f32> = breakdown
                .slices
                .iter()
                .map(|s| prev_lifts.get(&s.slice_key()).map(|v| v.1).unwrap_or(0.0))
                .collect();
            let (eff_w, eff_h) = self.effective_canvas_size();
            let geom = compute_pie_ring_geometry_scaled(eff_w, eff_h, clamped_scale);
            let appear_for_hit = if self.appear_finished {
                1.0
            } else {
                self.last_appear.get()
            };
            let recomputed = compute_rendered_pie_slices(
                geom,
                &breakdown.slices,
                appear_for_hit,
                &new_h_lifts,
                &new_s_lifts,
                SELECT_OFFSET_PX,
                HOVER_LIFT_PX,
                HOVER_INNER_SHIFT_PX,
            );
            self.last_hover_lifts = new_h_lifts;
            self.last_select_lifts = new_s_lifts;
            self.last_frame_size.set((eff_w, eff_h));

            if let Some((rx, ry)) = stationary_cursor {
                let hit = hit_test_rendered_pie_slices(&recomputed, rx, ry).map(|r| r.slice_key);
                next_hovered = hit;
                next_hover_pos = hit.map(|_| (rx, ry));
            } else if let Some(k) = next_hovered {
                if !breakdown.slices.iter().any(|s| s.slice_key() == k) {
                    next_hovered = None;
                    next_hover_pos = None;
                }
            }
            if next_hovered != hovered_key || next_hover_pos != hover_pos {
                reconciled_hover = Some((next_hovered, next_hover_pos));
            }
            *self.last_frame_slices.borrow_mut() = recomputed;
            self.slices_hash = hash_slices(&breakdown.slices);
            self.slices = Rc::new(breakdown.slices.clone());
        }

        let changed = slices_changed
            || self.total_bytes != breakdown.total_bytes
            || self.total_app_count != breakdown.total_app_count
            || self.other_tail_count != breakdown.other_tail_count
            || self.hovered_key != next_hovered
            || self.hover_pos != next_hover_pos
            || self.selected_key != selected_key
            || self.size_base != size_base
            || (self.font_scale - clamped_scale).abs() > 0.001
            || hash_palette(self.pal) != hash_palette(pal);

        if !changed {
            return reconciled_hover;
        }

        self.total_bytes = breakdown.total_bytes;
        self.total_app_count = breakdown.total_app_count;
        self.other_tail_count = breakdown.other_tail_count;
        self.hovered_key = next_hovered;
        self.hover_pos = next_hover_pos;
        self.selected_key = selected_key;
        self.size_base = size_base;
        self.font_scale = clamped_scale;
        self.pal = pal;
        // NOTE: Intentionally do NOT reset `appear_started_at` or `appear_finished` here!
        // Live sampling refreshes keep the chart completely steady without replaying the sweep.
        cx.notify();
        reconciled_hover
    }

    /// Current one-shot appear sweep progress (`0.0..=1.0`), testable directly in unit/headless tests.
    pub fn appear_progress(&self, now: Instant, reduce_motion: bool) -> f32 {
        if self.appear_finished || reduce_motion {
            return 1.0;
        }
        let Some(started) = self.appear_started_at else {
            return 0.0;
        };
        let elapsed = now.saturating_duration_since(started).as_secs_f32();
        ease_out_cubic((elapsed / APPEAR_DURATION_SECS).clamp(0.0, 1.0))
    }

    /// Whether the one-shot first-entry radial sweep has already started in this window session.
    pub fn has_started_appear(&self) -> bool {
        self.appear_started_at.is_some()
    }

    /// Whether the one-shot first-entry radial sweep has settled at `1.0`.
    pub fn is_appear_finished(&self) -> bool {
        self.appear_finished
    }

    /// Snapshot of the exact per-frame rendered slice geometry from the latest render/paint pass.
    pub fn last_rendered_slices(&self) -> Vec<PieRenderedSlice> {
        self.last_frame_slices.borrow().clone()
    }

    /// Last frame's appear sweep progress (`0.0..=1.0`).
    pub fn last_appear_value(&self) -> f32 {
        self.last_appear.get()
    }

    /// Last frame's callout label opacity (`0.0..=1.0`).
    pub fn last_label_opacity(&self) -> f32 {
        self.last_label_opacity.get()
    }

    fn effective_canvas_size(&self) -> (f32, f32) {
        let b = self.bounds_cell.get();
        let bw = f32::from(b.size.width);
        let bh = f32::from(b.size.height);
        if bw > 24.0 && bh > 24.0 {
            (bw, bh)
        } else {
            self.estimated_size
        }
    }

    fn hovered_slice_index(&self) -> Option<usize> {
        let key = self.hovered_key?;
        self.slices.iter().position(|s| s.slice_key() == key)
    }

    fn selected_slice_index(&self) -> Option<usize> {
        let key = self.selected_key?;
        self.slices.iter().position(|s| s.slice_key() == key)
    }

    fn hit_test(&self, w: f32, h: f32, rel_x: f32, rel_y: f32) -> Option<PieRenderedSlice> {
        let (cw, ch) = self.last_frame_size.get();
        if (cw - w).abs() < 1.0 && (ch - h).abs() < 1.0 {
            let cached = self.last_frame_slices.borrow();
            if !cached.is_empty() || self.slices.is_empty() || self.last_appear.get() <= 0.001 {
                return hit_test_rendered_pie_slices(&cached, rel_x, rel_y).copied();
            }
        }
        let live_geom = compute_pie_ring_geometry_scaled(w, h, self.font_scale);
        let rendered = compute_rendered_pie_slices(
            live_geom,
            &self.slices,
            self.last_appear.get(),
            &self.last_hover_lifts,
            &self.last_select_lifts,
            SELECT_OFFSET_PX,
            HOVER_LIFT_PX,
            HOVER_INNER_SHIFT_PX,
        );
        hit_test_rendered_pie_slices(&rendered, rel_x, rel_y).copied()
    }
}

impl Render for OverviewPiePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = cx.background_executor().now();
        let reduce_motion = cx.reduce_motion();

        // Start one-shot first-entry appear sweep the FIRST time non-empty Ready slices render.
        if !self.slices.is_empty() && self.appear_started_at.is_none() {
            self.appear_started_at = Some(now);
            if reduce_motion {
                self.appear_finished = true;
            }
        }

        let appear = if self.appear_finished || reduce_motion {
            self.appear_finished = true;
            1.0
        } else if let Some(started) = self.appear_started_at {
            let raw = (now.saturating_duration_since(started).as_secs_f32() / APPEAR_DURATION_SECS)
                .clamp(0.0, 1.0);
            if raw >= 1.0 {
                self.appear_finished = true;
                1.0
            } else {
                // Schedule next frame for the smooth radial sweep (stops automatically once raw >= 1.0).
                window.request_animation_frame();
                ease_out_cubic(raw)
            }
        } else {
            1.0
        };

        let label_opacity = if appear >= 1.0 {
            1.0
        } else {
            ((appear - LABEL_APPEAR_START) / (1.0 - LABEL_APPEAR_START)).clamp(0.0, 1.0)
        };
        self.last_appear.set(appear);
        self.last_label_opacity.set(label_opacity);

        let selected_idx = self.selected_slice_index();
        let hovered_idx = self.hovered_slice_index();
        let hovered_key = hovered_idx
            .and_then(|i| self.slices.get(i))
            .map(|s| s.slice_key());
        let selected_key = selected_idx
            .and_then(|i| self.slices.get(i))
            .map(|s| s.slice_key());

        // Per-slice GPUI Kit spring channels (zero cost when settled, native reduce_motion support).
        let spring_policy = cx.theme().motion_tokens().spring_control;
        let mut hover_lifts = Vec::with_capacity(self.slices.len());
        let mut select_lifts = Vec::with_capacity(self.slices.len());
        let mut all_springs_settled = true;

        for (ix, slice) in self.slices.iter().enumerate() {
            let chan = slice.stable_channel_id() as usize;
            let h_target = if hovered_idx == Some(ix) { 1.0_f32 } else { 0.0_f32 };
            let s_target = if selected_idx == Some(ix) { 1.0_f32 } else { 0.0_f32 };
            let h_val = spring(
                ElementId::named_usize("ov-pie-hov", chan),
                h_target,
                spring_policy,
                window,
                cx,
            );
            let s_val = spring(
                ElementId::named_usize("ov-pie-sel", chan),
                s_target,
                spring_policy,
                window,
                cx,
            );
            if h_val != h_target || s_val != s_target {
                all_springs_settled = false;
            }
            hover_lifts.push(h_val);
            select_lifts.push(s_val);
        }

        let focus_target = if hovered_idx.is_some() || selected_idx.is_some() {
            1.0_f32
        } else {
            0.0_f32
        };
        let focus_t = spring("ov-pie-focus", focus_target, spring_policy, window, cx);
        if focus_t != focus_target {
            all_springs_settled = false;
        }

        let (eff_w, eff_h) = self.effective_canvas_size();
        let font_scale = self.font_scale;
        let (geom, callouts) =
            layout_pie_callouts(&self.slices, eff_w, eff_h, font_scale, hovered_key);
        self.last_hover_lifts.clone_from(&hover_lifts);
        self.last_select_lifts.clone_from(&select_lifts);

        let pal = self.pal;
        let size_base = self.size_base;
        let other_tail_count = self.other_tail_count;

        let emphasized_slice = hovered_idx
            .and_then(|i| self.slices.get(i))
            .or_else(|| selected_idx.and_then(|i| self.slices.get(i)));

        let total_text = pie_size_text(self.total_bytes, size_base);
        let (total_number, total_unit) = total_text.split_once(' ').unwrap_or((&total_text, ""));
        let center_top = emphasized_slice
            .map(|slice| pie_share_text(slice.share))
            .unwrap_or_else(|| total_number.to_string());
        let center_radius = geom.inner_r / font_scale;
        let center_sub = emphasized_slice
            .map(|slice| {
                if center_radius >= 37.0 {
                    slice_short_callout_name(slice, other_tail_count)
                } else {
                    pie_size_text(slice.total_bytes, size_base)
                }
            })
            .unwrap_or_else(|| total_unit.to_string());
        let center_extra: Option<String> = if center_radius >= 37.0 {
            emphasized_slice
                .map(|slice| pie_size_text(slice.total_bytes, size_base))
                .or_else(|| {
                    (self.total_app_count > 0).then(|| format!("{} 应用", self.total_app_count))
                })
        } else {
            None
        };

        let (center_top_sz, center_sub_sz) = if center_radius < 32.0 {
            (11.5_f32, 10.0_f32)
        } else if center_radius < 38.0 {
            (13.5_f32, 11.0_f32)
        } else if center_radius < 48.0 {
            (15.0_f32, 11.5_f32)
        } else {
            (16.5_f32, 12.0_f32)
        };
        let center_box_w = (geom.inner_r * 1.65).min(148.0);
        let fit_number = |text: &str, size: f32| {
            size.min(center_box_w / (0.62 * text.len() as f32 * font_scale))
        };
        let center_top_sz = fit_number(&center_top, center_top_sz);
        let compact_volume = emphasized_slice.is_some() && center_extra.is_none();
        let center_sub_sz = if compact_volume {
            fit_number(&center_sub, center_sub_sz)
        } else {
            center_sub_sz
        };

        // Build permanent outer callout label chips only once visible during appear sweep;
        // hidden or barely-faded labels never emit interactive hit targets.
        // Hover emphasizes slice + callout + center donut readout directly with ZERO floating popups,
        // and double-click never opens the Detail panel.
        let interactive_callouts = label_opacity >= 0.5;
        let compact_readout = hovered_idx
            .filter(|_| geom.tier == PieLabelTier::Compact && callouts.is_empty())
            .map(|index| {
                let slice = &self.slices[index];
                let color = pal.pie_slice_color(slice.color_index, slice.is_other, slice.is_unknown);
                let above_center = ((slice.start_angle_rad + slice.end_angle_rad) * 0.5).cos() > 0.0;
                h_flex()
                    .absolute()
                    .left(px(2.0))
                    .right(px(2.0))
                    .when(above_center, |row| row.bottom_0())
                    .when(!above_center, |row| row.top_0())
                    .min_h(text_rem(17.0))
                    .rounded(px(4.))
                    .bg(pal.bg_card)
                    .items_center()
                    .justify_center()
                    .gap(px(4.0))
                    .text_size(text_rem(10.0))
                    .whitespace_nowrap()
                    .opacity(label_opacity * (0.75 + 0.25 * hover_lifts[index].clamp(0.0, 1.0)))
                    .child(div().flex_none().size(px(6.0)).rounded_full().bg(color))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(pal.text_1)
                            .child(slice_short_callout_name(slice, other_tail_count)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font(mono_font(cx))
                            .text_color(pal.text_2)
                            .child(format!(
                                "{} · {}",
                                pie_share_text(slice.share),
                                pie_size_text(slice.total_bytes, size_base),
                            )),
                    )
            });
        let mut callout_elements = Vec::with_capacity(if label_opacity > 0.01 {
            callouts.len()
        } else {
            0
        });
        if label_opacity > 0.01 {
            for c in &callouts {
                let Some(slice) = self.slices.get(c.slice_idx) else {
                    continue;
                };
                let ix = c.slice_idx;
                let slice_key = c.slice_key;
                let app_id = slice.app_id;
                let is_hov = hovered_key == Some(slice_key);
                let is_sel = selected_key == Some(slice_key);
                let hover = hover_lifts[ix].clamp(0.0, 1.0);
                let selection = select_lifts[ix].clamp(0.0, 1.0);
                let emphasis = hover.max(selection);
                let slice_col =
                    pal.pie_slice_color(slice.color_index, slice.is_other, slice.is_unknown);
                let short_name = slice_short_callout_name(slice, other_tail_count);
                let percentage = pie_share_text(slice.share);
                let mut volume = pie_size_text(slice.total_bytes, size_base);
                let (name_lh, meta_lh) = c.tier.line_heights(font_scale);
                let (name_sz, meta_sz) = match c.tier {
                    PieLabelTier::Standard if geom.tier == PieLabelTier::Compact => (10.5, 9.0),
                    PieLabelTier::Compact | PieLabelTier::Standard => (11.0, 10.0),
                    PieLabelTier::Wide => (11.5, 10.0),
                    PieLabelTier::Expanded => (12.0, 11.0),
                };
                let metric_capacity = ((c.box_w - 6.0) / (meta_sz * font_scale * 0.61)) as usize;
                if volume.len() > metric_capacity {
                    volume.retain(|character| character != ' ');
                }
                let (detail_line, extra_line) = match c.tier {
                    PieLabelTier::Compact => continue,
                    PieLabelTier::Standard if percentage.len() + volume.len() + 3 <= metric_capacity => {
                        (format!("{percentage} · {volume}"), None)
                    }
                    PieLabelTier::Standard if percentage.len() + volume.len() <= metric_capacity => {
                        volume.retain(|character| character != ' ');
                        (format!("{percentage} {volume}"), None)
                    }
                    PieLabelTier::Standard => (percentage, Some(volume)),
                    PieLabelTier::Wide => (format!("{percentage} · {volume}"), None),
                    PieLabelTier::Expanded => (
                        format!("{percentage} · {volume}"),
                        Some(format!(
                            "↓{} ↑{}",
                            pie_size_text(slice.rx_bytes, size_base),
                            pie_size_text(slice.tx_bytes, size_base),
                        )),
                    ),
                };
                let full_name = if slice.is_other { &short_name } else { &slice.name };
                let aria_label = match &extra_line {
                    Some(extra) => format!("{full_name} {detail_line} {extra}"),
                    None => format!("{full_name} {detail_line}"),
                };
                let is_right = c.side == PieCalloutSide::Right;
                let stacked = c.tier == PieLabelTier::Standard && extra_line.is_some();
                let label_h = name_lh + meta_lh * if extra_line.is_some() { 2.0 } else { 1.0 } + 4.0;
                let opacity = label_opacity * (1.0 - 0.45 * focus_t * (1.0 - emphasis));
                let mut sel_border = slice_col;
                sel_border.a *= 0.55 * selection;
                let mut background = if selection > 0.0 { pal.bg_selected } else { pal.bg_hover };
                background.a *= emphasis;

                let label_el = v_flex()
                    .id(("ov-pie-callout", ix))
                    .test_support()
                    .aria_label(aria_label)
                    .absolute()
                    .left(px(c.box_x))
                    .top(px(c.box_y))
                    .w(px(c.box_w))
                    .h(px(label_h))
                    .px(px(2.0))
                    .justify_center()
                    .when(is_right, |el| el.items_start())
                    .when(!is_right, |el| el.items_end())
                    .rounded(px(5.))
                    .border_1()
                    .border_color(sel_border)
                    .when(emphasis > 0.0, |el| el.bg(background))
                    .opacity(opacity)
                    .when(interactive_callouts, |el| {
                        el.cursor_pointer()
                            .on_hover(cx.listener(move |this, entered: &bool, window, cx| {
                                let cb = this.on_event.clone();
                                if *entered {
                                    this.pointer_pos = None;
                                    this.hovered_key = Some(slice_key);
                                    this.hover_pos = None;
                                    cx.notify();
                                    cb(
                                        OverviewPieEvent::HoverChanged {
                                            slice_key: Some(slice_key),
                                            hover_pos: None,
                                        },
                                        window,
                                        cx,
                                    );
                                } else if this.hovered_key == Some(slice_key) {
                                    this.hovered_key = None;
                                    this.hover_pos = None;
                                    cx.notify();
                                    cb(
                                        OverviewPieEvent::HoverChanged {
                                            slice_key: None,
                                            hover_pos: None,
                                        },
                                        window,
                                        cx,
                                    );
                                }
                            }))
                            .on_mouse_move(cx.listener(|_, _: &MouseMoveEvent, _, cx| {
                                cx.stop_propagation();
                            }))
                            .on_click(cx.listener(
                                move |this, _ev: &gpui_kit::ClickEvent, window, cx| {
                                    cx.stop_propagation();
                                    let cb = this.on_event.clone();
                                    cb(
                                        OverviewPieEvent::SliceActivated {
                                            slice_key,
                                            app_id,
                                            open_detail: false,
                                        },
                                        window,
                                        cx,
                                    );
                                },
                            ))
                    })
                    .child(
                        div()
                            .max_w_full()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(text_rem(name_sz))
                            .line_height(px(name_lh))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.text_1)
                            .child(short_name),
                    )
                    .children(std::iter::once(detail_line).chain(extra_line).enumerate().map(|(row, line)| {
                        div()
                            .max_w_full()
                            .whitespace_nowrap()
                            .font(mono_font(cx))
                            .text_size(text_rem(meta_sz))
                            .line_height(px(meta_lh))
                            .font_weight(if is_sel || is_hov {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if is_sel || is_hov {
                                pal.accent_text
                            } else if stacked && row == 0 {
                                pal.text_1
                            } else if stacked {
                                pal.text_3
                            } else {
                                pal.text_2
                            })
                            .child(line)
                    }));
                callout_elements.push(label_el);
            }
        }

        // Prepare canvas paint closures + steady-state path cache.
        let bounds_paint = self.bounds_cell.clone();
        let bounds_move = self.bounds_cell.clone();
        let bounds_click = self.bounds_cell.clone();
        let last_slices_paint = self.last_frame_slices.clone();
        let last_size_paint = self.last_frame_size.clone();
        let paint_slices = Rc::clone(&self.slices);
        let slices_hash = self.slices_hash;
        let palette_hash = hash_palette(pal);
        let font_scale_hundredths = (font_scale * 100.0).round() as u16;
        let can_use_cache = appear >= 1.0 && all_springs_settled;
        let path_cache_ref = self.path_cache.borrow().as_ref().map(|c| c.key.clone());
        let entity_weak = cx.entity().downgrade();
        let entity_prepaint = cx.entity().downgrade();
        let prev_size = (eff_w, eff_h);

        let selected_aria = self
            .selected_key
            .map(|k| format!("{k:?}"))
            .unwrap_or_else(|| "none".into());
        let tier_aria = format!("{:?}", geom.tier);

        div()
            .id("ov-app-pie")
            .test_support()
            .aria_label(format!(
                "slices={} tier={} callouts={} selected={}",
                self.slices.len(),
                tier_aria,
                callout_elements.len(),
                selected_aria
            ))
            .relative()
            .size_full()
            .min_h(px(104.))
            .overflow_hidden()
            .cursor_pointer()
            .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, window, cx| {
                let b = bounds_move.get();
                let w = f32::from(b.size.width);
                let h = f32::from(b.size.height);
                if w <= 1.0 || h <= 1.0 {
                    return;
                }
                let rel_x = f32::from(ev.position.x) - f32::from(b.origin.x);
                let rel_y = f32::from(ev.position.y) - f32::from(b.origin.y);
                this.pointer_pos = Some((rel_x, rel_y));
                let hit = this.hit_test(w, h, rel_x, rel_y).map(|slice| slice.slice_key);
                if this.hovered_key != hit {
                    this.hovered_key = hit;
                    this.hover_pos = None;
                    cx.notify();
                    let cb = this.on_event.clone();
                    cb(
                        OverviewPieEvent::HoverChanged {
                            slice_key: hit,
                            hover_pos: None,
                        },
                        window,
                        cx,
                    );
                }
            }))
            .on_hover(cx.listener(move |this, entered: &bool, window, cx| {
                if !*entered {
                    this.pointer_pos = None;
                    if this.hovered_key.is_some() || this.hover_pos.is_some() {
                        this.hovered_key = None;
                        this.hover_pos = None;
                        cx.notify();
                        let cb = this.on_event.clone();
                        cb(
                            OverviewPieEvent::HoverChanged {
                                slice_key: None,
                                hover_pos: None,
                            },
                            window,
                            cx,
                        );
                    }
                }
            }))
            .on_click(cx.listener(move |this, ev: &gpui_kit::ClickEvent, window, cx| {
                let b = bounds_click.get();
                let w = f32::from(b.size.width);
                let h = f32::from(b.size.height);
                if w <= 1.0 || h <= 1.0 {
                    return;
                }
                let rel_x = f32::from(ev.position().x) - f32::from(b.origin.x);
                let rel_y = f32::from(ev.position().y) - f32::from(b.origin.y);
                let hit = this.hit_test(w, h, rel_x, rel_y);
                let cb = this.on_event.clone();
                if let Some(rs) = hit {
                    if let Some(s) = this.slices.get(rs.slice_idx) {
                        cb(
                            OverviewPieEvent::SliceActivated {
                                slice_key: rs.slice_key,
                                app_id: s.app_id,
                                open_detail: false,
                            },
                            window,
                            cx,
                        );
                    }
                } else if this.selected_key.is_some() {
                    cb(OverviewPieEvent::ClearSelection, window, cx);
                }
            }))
            .child(
                canvas(
                    move |bounds, _window, cx| {
                        let bw = f32::from(bounds.size.width);
                        let bh = f32::from(bounds.size.height);
                        bounds_paint.set(bounds);
                        // If measured card bounds changed materially (e.g. window resize or Edit Mode
                        // card resize), re-run OverviewPiePanel layout once for crisp callout positions.
                        if bw > 24.0
                            && bh > 24.0
                            && ((bw - prev_size.0).abs() > 2.0 || (bh - prev_size.1).abs() > 2.0)
                        {
                            let _ = entity_prepaint.update(cx, |_, cx| cx.notify());
                        }
                    },
                    move |bounds, _, window, cx| {
                        let w = f32::from(bounds.size.width).max(1.0);
                        let h = f32::from(bounds.size.height).max(1.0);
                        let cache_key = SteadyPathKey {
                            origin_x_tenths: (f32::from(bounds.origin.x) * 10.0).round() as i32,
                            origin_y_tenths: (f32::from(bounds.origin.y) * 10.0).round() as i32,
                            width_tenths: (w * 10.0).round() as i32,
                            height_tenths: (h * 10.0).round() as i32,
                            font_scale_hundredths,
                            slices_hash,
                            hovered_key,
                            selected_key,
                            palette_hash,
                        };

                        if can_use_cache && path_cache_ref.as_ref() == Some(&cache_key) {
                            if let Some(ent) = entity_weak.upgrade() {
                                let panel = ent.read(cx);
                                if let Some(cached) = panel.path_cache.borrow().as_ref() {
                                    if cached.key == cache_key {
                                        last_slices_paint.borrow_mut().clone_from(&cached.rendered_slices);
                                        last_size_paint.set((w, h));
                                        for (path, color) in &cached.paths {
                                            window.paint_path(path.clone(), *color);
                                        }
                                        return;
                                    }
                                }
                            }
                        }

                        let (live_geom, live_callouts) = if (w, h) == prev_size {
                            (geom, callouts)
                        } else {
                            layout_pie_callouts(&paint_slices, w, h, font_scale, hovered_key)
                        };
                        let live_rendered = compute_rendered_pie_slices(
                            live_geom,
                            &paint_slices,
                            appear,
                            &hover_lifts,
                            &select_lifts,
                            SELECT_OFFSET_PX,
                            HOVER_LIFT_PX,
                            HOVER_INNER_SHIFT_PX,
                        );
                        last_size_paint.set((w, h));

                        let paths = build_pie_and_leader_paths(
                            bounds,
                            live_geom,
                            &paint_slices,
                            &live_rendered,
                            &live_callouts,
                            appear,
                            label_opacity,
                            focus_t,
                            pal,
                        );
                        if can_use_cache && let Some(ent) = entity_weak.upgrade() {
                            last_slices_paint.borrow_mut().clone_from(&live_rendered);
                            for (path, color) in &paths {
                                window.paint_path(path.clone(), *color);
                            }
                            *ent.read(cx).path_cache.borrow_mut() = Some(CachedPiePaths {
                                key: cache_key,
                                paths,
                                rendered_slices: live_rendered,
                            });
                        } else {
                            *last_slices_paint.borrow_mut() = live_rendered;
                            for (path, color) in paths {
                                window.paint_path(path, color);
                            }
                        }
                    },
                )
                .size_full(),
            )
            // Centered donut metric readout (constrained strictly inside inner ring hole)
            .child(
                v_flex()
                    .absolute()
                    .inset_0()
                    .items_center()
                    .justify_center()
                    .child(
                        v_flex()
                            .w(px(center_box_w))
                            .items_center()
                            .justify_center()
                            .gap(px(1.0))
                            .child(
                                div()
                                    .max_w_full()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .font(mono_font(cx))
                                    .text_size(text_rem(center_top_sz))
                                    .line_height(text_rem(center_top_sz * 1.24))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(pal.text_1)
                                    .child(center_top),
                            )
                            .child(
                                div()
                                    .max_w_full()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .when(compact_volume, |element| element.font(mono_font(cx)))
                                    .text_size(text_rem(center_sub_sz))
                                    .line_height(text_rem(center_sub_sz * 1.25))
                                    .text_color(if emphasized_slice.is_some() {
                                        pal.accent_text
                                    } else {
                                        pal.text_3
                                    })
                                    .child(center_sub),
                            )
                            .when_some(center_extra, |el, extra| {
                                el.child(
                                    div()
                                        .max_w_full()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .font(mono_font(cx))
                                        .text_size(text_rem(10.0))
                                        .line_height(text_rem(13.0))
                                        .text_color(pal.text_3)
                                        .child(extra),
                                )
                            }),
                    ),
            )
            // Permanent outer callout labels (zero floating hover popups)
            .children(callout_elements)
            .children(compact_readout)
    }
}
