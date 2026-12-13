//! Single-source-of-truth Overview App Ranking & Donut/Pie Chart data model and hit-testing geometry.
//!
//! Guarantees:
//! - Both the Overview App Ranking list and the right-side App Pie Chart derive from the exact same
//!   complete, unpaginated breakdown dataset (`scope` + `time_range` + `networks`).
//! - Identical deterministic `color_index` / `is_other` color mapping between ranking rows and pie slices.
//! - Zero fabricated data: `NoData`, `Disabled`, `NotApplicable`, or `0 B` produce empty slices and an
//!   explicit state.
//! - Scopes without application attribution (`Physical`, `Virtual`, `Unattributed`) explicitly report
//!   `OverviewPieState::UnsupportedScope` and NEVER render a fake app pie chart.

use std::f64::consts::PI;

use netfacet_protocol::{Availability, GroupKey, HistoryResult, Id, Scope};

use crate::{format::SizeBase, history_nav::HistoryDataset};

pub const DEFAULT_MAX_NAMED_SLICES: usize = 7;
/// Maximum named applications displayed in the Overview ranking list and donut pie before
/// explicitly aggregating the tail into "其他应用" (while preserving the complete grand total).
pub const OVERVIEW_MAX_NAMED_APPS: usize = 20;

/// Returns true ONLY for scopes whose traffic can be truthfully attributed to applications.
pub fn scope_supports_app_breakdown(scope: Scope) -> bool {
    matches!(scope, Scope::App | Scope::Proxy | Scope::Lan)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewAppInput {
    pub app_id: Option<Id>,
    pub name: String,
    pub exe_path: Option<String>,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub availability: Availability,
    pub is_other: bool,
    pub is_unknown: bool,
}

impl OverviewAppInput {
    pub fn total_bytes(&self) -> u64 {
        self.rx_bytes.saturating_add(self.tx_bytes)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverviewPieState {
    /// Scope has no per-app attribution (`Physical` / `Virtual` / `Unattributed`).
    UnsupportedScope,
    /// Disconnected, loading, or backend query failed.
    Unavailable(String),
    /// Capture is disabled for the selected scope/time range.
    Disabled,
    /// Valid response, but no recorded app bytes (`NoData` or total == 0).
    NoData,
    /// Positive app bytes ready for synchronized ranking + pie visualization.
    Ready,
}

/// One slice shared identically between Overview App Ranking and Overview App Pie Chart.
#[derive(Debug, Clone, PartialEq)]
pub struct OverviewAppSlice {
    pub app_id: Option<Id>,
    pub name: String,
    pub exe_path: Option<String>,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub total_bytes: u64,
    /// Exact fraction in `0.0..=1.0` relative to `OverviewAppBreakdown::total_bytes`.
    pub share: f64,
    /// Clockwise start angle in radians measured from 12 o'clock (`0.0..=2*PI`).
    pub start_angle_rad: f64,
    /// Clockwise end angle in radians measured from 12 o'clock (`0.0..=2*PI`).
    pub end_angle_rad: f64,
    /// Stable categorical color index shared identically by ranking badge/bar and pie wedge.
    pub color_index: usize,
    /// True for the aggregated tail / hidden-apps bucket ("其他应用" / backend `GroupKey::Other`).
    pub is_other: bool,
    /// True for traffic with unknown application attribution (backend `GroupKey::Unknown`), kept
    /// strictly separate from "其他应用".
    pub is_unknown: bool,
}

/// Stable identity of an Overview donut slice so selection & spring animation channels
/// survive live sampling refreshes even if slice order or indices shift.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OverviewSliceKey {
    App(Id),
    Other,
    Unknown,
}

impl OverviewAppSlice {
    /// Returns the stable identity of this slice across refreshes.
    pub fn slice_key(&self) -> OverviewSliceKey {
        if self.is_unknown {
            OverviewSliceKey::Unknown
        } else if self.is_other {
            OverviewSliceKey::Other
        } else if let Some(id) = self.app_id {
            OverviewSliceKey::App(id)
        } else {
            OverviewSliceKey::Other
        }
    }

    /// Stable numeric key suitable for GPUI `ElementId` / spring channels.
    pub fn stable_channel_id(&self) -> u64 {
        match self.slice_key() {
            OverviewSliceKey::App(id) => (id as u64).wrapping_add(16),
            OverviewSliceKey::Other => 1,
            OverviewSliceKey::Unknown => 2,
        }
    }
}

/// Responsive information-density tier for permanent outer callout labels, derived strictly
/// from measured chart canvas bounds `(width, height)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PieLabelTier {
    /// No room for side labels; use the center readout.
    Compact,
    /// Stack name, percentage and volume on separate lines.
    Standard,
    /// Percentage and volume fit alongside one another.
    Wide,
    /// Also show the download/upload split.
    Expanded,
}

impl PieLabelTier {
    pub fn line_heights(self, scale: f32) -> (f32, f32) {
        let (name, metric) = match self {
            Self::Compact | Self::Standard => (14.5, 13.0),
            Self::Wide => (15.0, 14.0),
            Self::Expanded => (16.0, 14.5),
        };
        ((name * scale).ceil(), (metric * scale).ceil())
    }
}

pub fn pie_display_name(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() && extension.eq_ignore_ascii_case("exe") => stem,
        _ => name,
    }
}

pub fn pie_share_text(share: f64) -> String {
    if share > 0.0 && share < 0.001 {
        "<0.1%".into()
    } else {
        format!("{:.1}%", share * 100.0)
    }
}

pub fn pie_size_text(bytes: u64, base: SizeBase) -> String {
    let (step, units) = match base {
        SizeBase::Iec1024 => (1024.0, ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"]),
        SizeBase::Si1000 => (1000.0, ["KB", "MB", "GB", "TB", "PB", "EB"]),
    };
    let mut value = bytes as f64;
    if value < step {
        return format!("{bytes} B");
    }
    let mut unit = units[0];
    for next_unit in units {
        if (value * 10.0).round() < step * 10.0 {
            break;
        }
        unit = next_unit;
        value /= step;
    }
    format!("{value:.1} {unit}")
}

/// Resolved donut ring geometry & outer label metrics for a measured `(width, height)` canvas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PieRingGeometry {
    pub center_x: f32,
    pub center_y: f32,
    pub outer_r: f32,
    pub inner_r: f32,
    pub tier: PieLabelTier,
    pub radial_len: f32,
    pub horiz_len: f32,
    pub text_gap: f32,
    pub edge_pad: f32,
    pub side_text_max_w: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PieCalloutSide {
    Left,
    Right,
}

/// One resolved permanent outer callout label + two-segment elbow leader line in canvas-local
/// coordinates (`0..width`, `0..height`), guaranteed non-overlapping and clamped inside bounds.
#[derive(Debug, Clone, PartialEq)]
pub struct PieCalloutLabel {
    pub slice_idx: usize,
    pub slice_key: OverviewSliceKey,
    pub side: PieCalloutSide,
    /// Clockwise mid-angle from 12 o'clock in radians.
    pub mid_angle_rad: f64,
    /// Resting anchor on the outer ring edge.
    pub anchor: (f32, f32),
    /// Elbow bend point (end of radial segment 1).
    pub elbow: (f32, f32),
    /// Horizontal tip point (end of horizontal segment 2).
    pub tip: (f32, f32),
    /// Top-left `(box_x, box_y)` and size `(box_w, box_h)` of the label container in canvas pixels.
    pub box_x: f32,
    pub box_y: f32,
    pub box_w: f32,
    pub box_h: f32,
    pub tier: PieLabelTier,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OverviewAppBreakdown {
    pub scope: Scope,
    pub state: OverviewPieState,
    pub total_bytes: u64,
    /// Complete count of distinct non-zero apps represented before tail grouping.
    pub total_app_count: usize,
    /// Number of real named applications beyond `max_named_slices` merged into the "其他应用" tail.
    pub other_tail_count: usize,
    /// Bytes from `GroupKey::Unknown` (e.g., LAN traffic with `app_id = None`), tracked separately
    /// even when attributed app traffic is empty and the breakdown enters `NoData`.
    pub unknown_rx_bytes: u64,
    pub unknown_tx_bytes: u64,
    /// Slices rendered identically in the ranking list and pie chart (sorted descending, optional
    /// "其他应用" and "未知归属" last).
    pub slices: Vec<OverviewAppSlice>,
}

impl OverviewAppBreakdown {
    pub fn unknown_total_bytes(&self) -> u64 {
        self.unknown_rx_bytes.saturating_add(self.unknown_tx_bytes)
    }

    pub fn unsupported_scope(scope: Scope) -> Self {
        Self {
            scope,
            state: OverviewPieState::UnsupportedScope,
            total_bytes: 0,
            total_app_count: 0,
            other_tail_count: 0,
            unknown_rx_bytes: 0,
            unknown_tx_bytes: 0,
            slices: Vec::new(),
        }
    }

    pub fn unavailable(scope: Scope, message: impl Into<String>) -> Self {
        Self {
            scope,
            state: OverviewPieState::Unavailable(message.into()),
            total_bytes: 0,
            total_app_count: 0,
            other_tail_count: 0,
            unknown_rx_bytes: 0,
            unknown_tx_bytes: 0,
            slices: Vec::new(),
        }
    }

    pub fn disabled(scope: Scope) -> Self {
        Self {
            scope,
            state: OverviewPieState::Disabled,
            total_bytes: 0,
            total_app_count: 0,
            other_tail_count: 0,
            unknown_rx_bytes: 0,
            unknown_tx_bytes: 0,
            slices: Vec::new(),
        }
    }

    pub fn no_data(scope: Scope) -> Self {
        Self {
            scope,
            state: OverviewPieState::NoData,
            total_bytes: 0,
            total_app_count: 0,
            other_tail_count: 0,
            unknown_rx_bytes: 0,
            unknown_tx_bytes: 0,
            slices: Vec::new(),
        }
    }

    /// Builds a synchronized ranking + pie breakdown from complete protocol `HistoryResult`
    /// (`HistoryView::Composition`, `group_by = GroupBy::App`, all pages drained, `top_n = None`).
    pub fn from_protocol_composition<F>(
        scope: Scope,
        composition: &HistoryResult,
        exe_path_lookup: F,
        max_named_slices: usize,
    ) -> Self
    where
        F: Fn(Id) -> Option<String>,
    {
        if !scope_supports_app_breakdown(scope) {
            return Self::unsupported_scope(scope);
        }

        match composition.summary.net.availability {
            Availability::Disabled => return Self::disabled(scope),
            Availability::NotApplicable => return Self::unsupported_scope(scope),
            Availability::NoData if composition.page.rows.is_empty() => {
                return Self::no_data(scope);
            }
            _ => {}
        }

        let inputs: Vec<OverviewAppInput> = composition
            .page
            .rows
            .iter()
            .filter_map(|row| {
                let (app_id, is_other, is_unknown, fallback_name) = match &row.key {
                    Some(GroupKey::App(id)) => (Some(*id), false, false, format!("应用 #{id}")),
                    Some(GroupKey::Other) => (None, true, false, "其他应用".to_string()),
                    Some(GroupKey::Unknown) => (None, false, true, "未知归属".to_string()),
                    Some(GroupKey::Interface(_)) | Some(GroupKey::Host(_)) | None => return None,
                };
                let name = if is_other {
                    "其他应用".to_string()
                } else if is_unknown {
                    "未知归属".to_string()
                } else {
                    row.label
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .unwrap_or(fallback_name)
                };
                Some(OverviewAppInput {
                    app_id,
                    name,
                    exe_path: app_id.and_then(&exe_path_lookup),
                    rx_bytes: row.amount.bytes.rx,
                    tx_bytes: row.amount.bytes.tx,
                    availability: row.amount.availability,
                    is_other,
                    is_unknown,
                })
            })
            .collect();

        Self::from_inputs(scope, inputs, max_named_slices)
    }

    /// Builds a synchronized ranking + pie breakdown from a `HistoryDataset` (Demo mode,
    /// guaranteed to reflect the exact Overview date range, scope, and network selection).
    pub fn from_history_dataset<F>(
        scope: Scope,
        dataset: &HistoryDataset,
        exe_path_lookup: F,
        max_named_slices: usize,
    ) -> Self
    where
        F: Fn(Id) -> Option<String>,
    {
        if !scope_supports_app_breakdown(scope) {
            return Self::unsupported_scope(scope);
        }

        let inputs: Vec<OverviewAppInput> = dataset
            .items
            .iter()
            .filter(|item| !item.is_interface)
            .map(|item| {
                let app_id = (!item.is_other && item.entity_id > 0).then_some(item.entity_id);
                OverviewAppInput {
                    app_id,
                    name: item.label.clone(),
                    exe_path: app_id.and_then(&exe_path_lookup),
                    rx_bytes: item.rx,
                    tx_bytes: item.tx,
                    availability: Availability::Complete,
                    is_other: item.is_other || app_id.is_none(),
                    is_unknown: false,
                }
            })
            .collect();

        Self::from_inputs(scope, inputs, max_named_slices)
    }

    /// Core deterministic builder shared by both Live protocol and Demo dataset inputs.
    pub fn from_inputs(
        scope: Scope,
        inputs: Vec<OverviewAppInput>,
        max_named_slices: usize,
    ) -> Self {
        if !scope_supports_app_breakdown(scope) {
            return Self::unsupported_scope(scope);
        }
        if inputs.is_empty() {
            return Self::no_data(scope);
        }
        if inputs
            .iter()
            .all(|i| i.availability == Availability::Disabled)
        {
            return Self::disabled(scope);
        }
        if inputs
            .iter()
            .all(|i| i.availability == Availability::NotApplicable)
        {
            return Self::unsupported_scope(scope);
        }

        let mut named: Vec<OverviewAppInput> = Vec::new();
        let mut other_rx = 0u64;
        let mut other_tx = 0u64;
        let mut unknown_rx = 0u64;
        let mut unknown_tx = 0u64;

        for item in inputs {
            let valid_avail = matches!(
                item.availability,
                Availability::Complete | Availability::Partial
            );
            if !valid_avail || item.total_bytes() == 0 {
                continue;
            }
            if item.is_unknown {
                unknown_rx = unknown_rx.saturating_add(item.rx_bytes);
                unknown_tx = unknown_tx.saturating_add(item.tx_bytes);
            } else if item.is_other || item.app_id.is_none() {
                other_rx = other_rx.saturating_add(item.rx_bytes);
                other_tx = other_tx.saturating_add(item.tx_bytes);
            } else {
                named.push(item);
            }
        }

        // Deterministic sort: highest total bytes first, tie-break by name then app_id.
        named.sort_by(|a, b| {
            b.total_bytes()
                .cmp(&a.total_bytes())
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
                .then_with(|| a.app_id.cmp(&b.app_id))
        });

        let total_app_count = named.len();
        let cap = max_named_slices.max(1);
        let mut other_tail_count = 0usize;
        if named.len() > cap {
            for tail in named.drain(cap..) {
                other_tail_count += 1;
                other_rx = other_rx.saturating_add(tail.rx_bytes);
                other_tx = other_tx.saturating_add(tail.tx_bytes);
            }
        }

        let named_total: u64 = named.iter().map(OverviewAppInput::total_bytes).sum();
        let other_total = other_rx.saturating_add(other_tx);
        let attributed_total = named_total.saturating_add(other_total);
        let unknown_total = unknown_rx.saturating_add(unknown_tx);

        // When there is no attributed app traffic (e.g., LAN traffic with app_id=None only),
        // enter explicit empty state instead of fabricating "0 个有流量应用、其他应用 100%".
        if attributed_total == 0 {
            return Self {
                scope,
                state: OverviewPieState::NoData,
                total_bytes: 0,
                total_app_count: 0,
                other_tail_count: 0,
                unknown_rx_bytes: unknown_rx,
                unknown_tx_bytes: unknown_tx,
                slices: Vec::new(),
            };
        }

        let grand_total = attributed_total.saturating_add(unknown_total);

        let two_pi = 2.0 * PI;
        let mut slices = Vec::with_capacity(
            named.len() + usize::from(other_total > 0) + usize::from(unknown_total > 0),
        );
        let mut cursor_angle = 0.0_f64;

        for (ix, item) in named.into_iter().enumerate() {
            let tot = item.total_bytes();
            let share = tot as f64 / grand_total as f64;
            let next_angle = (cursor_angle + share * two_pi).min(two_pi);
            slices.push(OverviewAppSlice {
                app_id: item.app_id,
                name: item.name,
                exe_path: item.exe_path,
                rx_bytes: item.rx_bytes,
                tx_bytes: item.tx_bytes,
                total_bytes: tot,
                share,
                start_angle_rad: cursor_angle,
                end_angle_rad: next_angle,
                color_index: ix,
                is_other: false,
                is_unknown: false,
            });
            cursor_angle = next_angle;
        }

        if other_total > 0 {
            let share = other_total as f64 / grand_total as f64;
            let next_angle = if unknown_total > 0 {
                (cursor_angle + share * two_pi).min(two_pi)
            } else {
                two_pi
            };
            slices.push(OverviewAppSlice {
                app_id: None,
                name: "其他应用".to_string(),
                exe_path: None,
                rx_bytes: other_rx,
                tx_bytes: other_tx,
                total_bytes: other_total,
                share,
                start_angle_rad: cursor_angle,
                end_angle_rad: next_angle,
                color_index: slices.len(),
                is_other: true,
                is_unknown: false,
            });
            cursor_angle = next_angle;
        }

        if unknown_total > 0 {
            let share = unknown_total as f64 / grand_total as f64;
            slices.push(OverviewAppSlice {
                app_id: None,
                name: "未知归属".to_string(),
                exe_path: None,
                rx_bytes: unknown_rx,
                tx_bytes: unknown_tx,
                total_bytes: unknown_total,
                share,
                start_angle_rad: cursor_angle,
                end_angle_rad: two_pi,
                color_index: slices.len(),
                is_other: false,
                is_unknown: true,
            });
        } else if let Some(last) = slices.last_mut() {
            // Eliminate floating-point seam on final wedge.
            last.end_angle_rad = two_pi;
        }

        Self {
            scope,
            state: OverviewPieState::Ready,
            total_bytes: grand_total,
            total_app_count,
            other_tail_count,
            unknown_rx_bytes: unknown_rx,
            unknown_tx_bytes: unknown_tx,
            slices,
        }
    }
}

/// Computes the exact visual angular bounds `(start_rad, end_rad)` shared identically by both
/// donut wedge painting and pointer hover hit-testing.
///
/// The inter-slice gap shrinks proportionally for thin slices so `start <= a0 < a1 <= end`
/// always holds and tiny slices (<0.19%) never spill into a neighboring slice's angular region.
pub fn donut_slice_visual_arc(slice: &OverviewAppSlice, slice_count: usize) -> (f64, f64) {
    if slice_count <= 1 {
        return (slice.start_angle_rad, slice.end_angle_rad);
    }
    let span = (slice.end_angle_rad - slice.start_angle_rad).max(0.0);
    let gap = 0.012_f64.min(span * 0.25);
    (slice.start_angle_rad + gap, slice.end_angle_rad - gap)
}

/// Exact per-slice painted geometry for one animation frame in canvas-local coordinates.
/// Shared identically by canvas wedge/leader tessellation, hover hit-testing, and click hit-testing
/// so mid-appear sweeps, hover lifts, and selection slide-outs always hit-test what is actually drawn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PieRenderedSlice {
    pub slice_idx: usize,
    pub slice_key: OverviewSliceKey,
    pub center_x: f32,
    pub center_y: f32,
    pub inner_r: f32,
    pub outer_r: f32,
    pub start_angle_rad: f64,
    pub end_angle_rad: f64,
    pub mid_angle_rad: f64,
    pub hover_lift: f32,
    pub select_lift: f32,
}

/// Computes the exact per-frame rendered wedge geometry for every visible slice, applying radial
/// appear sweep, bloom scale, hover lift, and selection radial slide-out in one shared source of truth.
#[allow(clippy::too_many_arguments)]
pub fn compute_rendered_pie_slices(
    geom: PieRingGeometry,
    slices: &[OverviewAppSlice],
    appear: f32,
    hover_lifts: &[f32],
    select_lifts: &[f32],
    select_offset_px: f32,
    hover_lift_px: f32,
    hover_inner_shift_px: f32,
) -> Vec<PieRenderedSlice> {
    let clamped_appear = appear.clamp(0.0, 1.0);
    if slices.is_empty() || clamped_appear <= 0.001 {
        return Vec::new();
    }
    let bloom = 0.92 + 0.08 * clamped_appear;
    let base_outer_r = geom.outer_r * bloom;
    let base_inner_r = geom.inner_r * bloom;
    let sweep = f64::from(clamped_appear.max(0.06));
    let slice_count = slices.len();
    let mut out = Vec::with_capacity(slice_count);

    for (ix, slice) in slices.iter().enumerate() {
        let hov = hover_lifts.get(ix).copied().unwrap_or(0.0).clamp(0.0, 1.0);
        let sel = select_lifts.get(ix).copied().unwrap_or(0.0).clamp(0.0, 1.0);
        let (raw_a0, raw_a1) = donut_slice_visual_arc(slice, slice_count);
        let a0 = raw_a0 * sweep;
        let a1 = raw_a1 * sweep;
        if a1 <= a0 + 1e-6 {
            continue;
        }
        let mid = (a0 + a1) * 0.5;
        let slide = select_offset_px * sel;
        let center_x = geom.center_x + (mid.sin() as f32) * slide;
        let center_y = geom.center_y - (mid.cos() as f32) * slide;
        let outer_r = base_outer_r + hover_lift_px * hov;
        let inner_r = (base_inner_r - hover_inner_shift_px * hov).max(10.0);
        out.push(PieRenderedSlice {
            slice_idx: ix,
            slice_key: slice.slice_key(),
            center_x,
            center_y,
            inner_r,
            outer_r,
            start_angle_rad: a0,
            end_angle_rad: a1,
            mid_angle_rad: mid,
            hover_lift: hov,
            select_lift: sel,
        });
    }
    out
}

/// Hit-tests canvas-local `(rel_x, rel_y)` strictly against the exact per-frame rendered wedge
/// geometry (including partial appear sweep, shifted popped-out centers, and exact radii).
/// Emphasized (selected/hovered) wedges are tested first to match front-most visual z-order.
pub fn hit_test_rendered_pie_slices(
    rendered: &[PieRenderedSlice],
    rel_x: f32,
    rel_y: f32,
) -> Option<&PieRenderedSlice> {
    if rendered.is_empty() {
        return None;
    }
    let test_one = |rs: &PieRenderedSlice| -> bool {
        if rs.outer_r <= rs.inner_r || rs.end_angle_rad <= rs.start_angle_rad {
            return false;
        }
        let dx = rel_x - rs.center_x;
        let dy = rel_y - rs.center_y;
        let dist = dx.hypot(dy);
        if dist < rs.inner_r || dist > rs.outer_r {
            return false;
        }
        let raw = f64::from(dy).atan2(f64::from(dx)) + PI / 2.0;
        let angle = raw.rem_euclid(2.0 * PI);
        angle >= rs.start_angle_rad && angle <= rs.end_angle_rad
    };

    // Check popped-out / lifted slices first so overlapping rims match painted z-order.
    for rs in rendered.iter().filter(|r| r.select_lift > 0.01 || r.hover_lift > 0.01) {
        if test_one(rs) {
            return Some(rs);
        }
    }
    for rs in rendered.iter().filter(|r| r.select_lift <= 0.01 && r.hover_lift <= 0.01) {
        if test_one(rs) {
            return Some(rs);
        }
    }
    None
}

/// Hit-tests pointer coordinates `(dx, dy)` relative to donut center (`+x` right, `+y` down)
/// against `slices` using the exact same visual angular boundaries as `donut_slice_visual_arc`.
pub fn hit_test_donut_slice(
    slices: &[OverviewAppSlice],
    dx: f32,
    dy: f32,
    inner_radius: f32,
    outer_radius: f32,
) -> Option<usize> {
    if slices.is_empty() || outer_radius <= inner_radius || outer_radius <= 0.0 {
        return None;
    }
    let dist = dx.hypot(dy);
    if dist < inner_radius || dist > outer_radius {
        return None;
    }
    // Convert screen coordinates (+x right, +y down) to clockwise angle from 12 o'clock (0..2*PI).
    let raw = f64::from(dy).atan2(f64::from(dx)) + PI / 2.0;
    let two_pi = 2.0 * PI;
    let angle = raw.rem_euclid(two_pi);

    let count = slices.len();
    for (ix, s) in slices.iter().enumerate() {
        let (a0, a1) = donut_slice_visual_arc(s, count);
        if a1 > a0 && angle >= a0 && angle <= a1 {
            return Some(ix);
        }
    }
    None
}

/// Generates closed polygon vertices `(x, y)` in screen space (`+x` right, `+y` down)
/// for an annular (donut) wedge spanning `[start_angle_rad, end_angle_rad]` clockwise from 12 o'clock.
pub fn donut_wedge_polygon(
    cx: f32,
    cy: f32,
    inner_radius: f32,
    outer_radius: f32,
    start_angle_rad: f64,
    end_angle_rad: f64,
) -> Vec<(f32, f32)> {
    let span = (end_angle_rad - start_angle_rad).max(0.0);
    if span <= 1e-9 || outer_radius <= 0.0 {
        return Vec::new();
    }
    // ~3.5 degrees per segment gives smooth curves even on large 220px rings while keeping vertices lean.
    let steps = ((span / 0.06).ceil() as usize).clamp(4, 128);
    let mut pts = Vec::with_capacity((steps + 1) * 2);

    for i in 0..=steps {
        let t = i as f64 / steps as f64;
        let a = start_angle_rad + span * t - PI / 2.0;
        let x = cx + outer_radius * (a.cos() as f32);
        let y = cy + outer_radius * (a.sin() as f32);
        pts.push((x, y));
    }
    if inner_radius > 0.5 {
        for i in (0..=steps).rev() {
            let t = i as f64 / steps as f64;
            let a = start_angle_rad + span * t - PI / 2.0;
            let x = cx + inner_radius * (a.cos() as f32);
            let y = cy + inner_radius * (a.sin() as f32);
            pts.push((x, y));
        }
    } else {
        pts.push((cx, cy));
    }
    pts
}

pub const EXPANDED_MIN_LABEL_WIDTH_1X: f32 = 180.0;

/// Computes the responsive donut ring geometry and outer callout tier from measured canvas bounds
/// at default `font_scale = 1.0`.
pub fn compute_pie_ring_geometry(width: f32, height: f32) -> PieRingGeometry {
    compute_pie_ring_geometry_scaled(width, height, 1.0)
}

/// Computes the responsive donut ring geometry and outer callout tier from measured canvas bounds
/// and active UI `font_scale`, ensuring every tier's actual side label width and height physically
/// accommodate its declared content density without false tier upgrades or text clipping.
pub fn compute_pie_ring_geometry_scaled(
    width: f32,
    height: f32,
    font_scale: f32,
) -> PieRingGeometry {
    let w = width.max(1.0);
    let h = height.max(1.0);
    let scale = font_scale.clamp(0.85, 1.35);
    let center_x = w * 0.5;
    let center_y = h * 0.5;

    let radial_len = 12.0;
    let horiz_len = 4.0;
    let text_gap = 2.0;
    let edge_pad = 1.0;
    let overhead = radial_len + horiz_len + text_gap + edge_pad;
    let min_label_width = (55.0 * scale).ceil() + 6.0;
    let available_radius = (center_x.min(center_y) - 18.0).max(1.0);
    let outer_r = available_radius.min(w * 0.25).min(center_x - overhead - min_label_width);
    let side_text_max_w = center_x - outer_r - overhead;
    let tier = if w < 280.0 || outer_r < 48.0 * scale || h < 148.0 * scale {
        PieLabelTier::Compact
    } else if side_text_max_w >= EXPANDED_MIN_LABEL_WIDTH_1X * scale && h >= 210.0 * scale {
        PieLabelTier::Expanded
    } else if side_text_max_w >= 112.0 * scale + 6.0 {
        PieLabelTier::Wide
    } else {
        PieLabelTier::Standard
    };
    let compact = tier == PieLabelTier::Compact;
    let outer_r = if compact { available_radius } else { outer_r };
    PieRingGeometry {
        center_x,
        center_y,
        outer_r,
        inner_r: outer_r * 0.58,
        tier,
        radial_len,
        horiz_len,
        text_gap,
        edge_pad,
        side_text_max_w: if compact { 0.0 } else { side_text_max_w },
    }
}

/// Computes non-overlapping permanent outer callout labels and
/// two-segment elbow leader lines for major slices at default `font_scale = 1.0`.
pub fn compute_pie_callout_labels(
    slices: &[OverviewAppSlice],
    width: f32,
    height: f32,
) -> (PieRingGeometry, Vec<PieCalloutLabel>) {
    compute_pie_callout_labels_scaled(slices, width, height, 1.0)
}

/// Computes non-overlapping permanent outer callout labels and two-segment elbow leader lines
/// scaled cleanly to the active UI `font_scale`.
pub fn compute_pie_callout_labels_scaled(
    slices: &[OverviewAppSlice],
    width: f32,
    height: f32,
    font_scale: f32,
) -> (PieRingGeometry, Vec<PieCalloutLabel>) {
    layout_pie_callouts(slices, width, height, font_scale, None)
}

pub fn layout_pie_callouts(
    slices: &[OverviewAppSlice],
    width: f32,
    height: f32,
    font_scale: f32,
    hovered: Option<OverviewSliceKey>,
) -> (PieRingGeometry, Vec<PieCalloutLabel>) {
    let scale = font_scale.clamp(0.85, 1.35);
    let geom = compute_pie_ring_geometry_scaled(width, height, scale);
    if slices.is_empty() || (geom.tier == PieLabelTier::Compact && hovered.is_none()) {
        return (geom, Vec::new());
    }

    let (min_share, tier_side_cap, metric_rows, base_row_gap) = match geom.tier {
        PieLabelTier::Compact => (0.0, 0, 2.0, 4.0),
        PieLabelTier::Standard => (0.040, 4, 2.0, 4.0),
        PieLabelTier::Wide => (0.030, 4, 1.0, 5.0),
        PieLabelTier::Expanded => (0.020, 5, 2.0, 6.0),
    };
    let (name_h, metric_h) = geom.tier.line_heights(scale);
    let box_h = name_h + metric_rows * metric_h + 4.0;
    let title_offset = 2.0 + name_h * 0.5;
    let row_gap = (base_row_gap * scale).round().max(3.0);
    let stride = box_h + row_gap;
    let usable_h = (height - 2.0 * geom.edge_pad).max(0.0);
    let max_fit_per_side = ((usable_h + row_gap) / stride).floor().max(0.0) as usize;
    let per_side_cap = max_fit_per_side.min(tier_side_cap);
    if max_fit_per_side == 0 {
        return (geom, Vec::new());
    }

    #[derive(Clone, Copy)]
    struct RawCandidate {
        slice_idx: usize,
        slice_key: OverviewSliceKey,
        total_bytes: u64,
        mid_angle: f64,
        sin_a: f32,
        cos_a: f32,
        natural_y: f32,
        relaxed_y: f32,
    }

    let mut right: Vec<RawCandidate> = Vec::new();
    let mut left: Vec<RawCandidate> = Vec::new();
    let mut highlighted = None;
    let allow_small = slices.len() <= 3;

    for (ix, s) in slices.iter().enumerate() {
        let span = (s.end_angle_rad - s.start_angle_rad).max(0.0);
        let is_hovered = hovered == Some(s.slice_key());
        let permanent = per_side_cap > 0
            && span * f64::from(geom.outer_r) >= 5.0
            && (allow_small || s.share >= min_share);
        if !permanent && !is_hovered {
            continue;
        }
        let mid_angle = (s.start_angle_rad + s.end_angle_rad) * 0.5;
        // Clockwise from 12 o'clock: screen_dx = sin(mid), screen_dy = -cos(mid).
        let sin_a = mid_angle.sin() as f32;
        let cos_a = -(mid_angle.cos() as f32);
        let natural_y = geom.center_y + cos_a * (geom.outer_r + geom.radial_len)
            + box_h * 0.5 - title_offset;
        let candidate = RawCandidate {
            slice_idx: ix,
            slice_key: s.slice_key(),
            total_bytes: s.total_bytes,
            mid_angle,
            sin_a,
            cos_a,
            natural_y,
            relaxed_y: natural_y,
        };
        if is_hovered {
            highlighted = Some(candidate);
        }
        if permanent {
            if mid_angle < PI {
                right.push(candidate);
            } else {
                left.push(candidate);
            }
        }
    }

    let top_center = geom.edge_pad + box_h * 0.5;
    let bottom_center = (height - geom.edge_pad - box_h * 0.5).max(top_center);

    let relax_side = |items: &mut Vec<RawCandidate>| {
        if items.len() > per_side_cap {
            // Keep major slices by total_bytes (tie-break by slice_idx) before vertical ordering.
            items.sort_by(|a, b| {
                b.total_bytes
                    .cmp(&a.total_bytes)
                    .then_with(|| a.slice_idx.cmp(&b.slice_idx))
            });
            items.truncate(per_side_cap);
        }
        // Order top-to-bottom by natural vertical anchor so leader lines never cross.
        items.sort_by(|a, b| {
            a.natural_y
                .total_cmp(&b.natural_y)
                .then_with(|| a.slice_idx.cmp(&b.slice_idx))
        });
        let n = items.len();
        if n == 0 {
            return;
        }
        for item in items.iter_mut() {
            item.relaxed_y = item.natural_y.clamp(top_center, bottom_center);
        }
        // Pass 1 (top-down): push crowded labels downward.
        for i in 1..n {
            let min_y = items[i - 1].relaxed_y + stride;
            if items[i].relaxed_y < min_y {
                items[i].relaxed_y = min_y;
            }
        }
        // Pass 2 (bottom-up): clamp bottom and pull overflowing stack upward.
        if items[n - 1].relaxed_y > bottom_center {
            items[n - 1].relaxed_y = bottom_center;
        }
        for i in (0..n - 1).rev() {
            let max_y = items[i + 1].relaxed_y - stride;
            if items[i].relaxed_y > max_y {
                items[i].relaxed_y = max_y;
            }
        }
        if items[0].relaxed_y < top_center {
            items[0].relaxed_y = top_center;
        }
    };

    relax_side(&mut right);
    relax_side(&mut left);

    if let Some(mut active) = highlighted {
        let side = if active.mid_angle < PI {
            &mut right
        } else {
            &mut left
        };
        if !side.iter().any(|item| item.slice_key == active.slice_key) {
            let mut low = top_center;
            let mut high = bottom_center;
            for item in side.iter() {
                if item.natural_y < active.natural_y {
                    low = low.max(item.relaxed_y + stride);
                } else {
                    high = high.min(item.relaxed_y - stride);
                }
            }
            active.relaxed_y = if low <= high {
                active.natural_y.clamp(low, high)
            } else {
                active.natural_y.clamp(top_center, bottom_center)
            };
            side.retain(|item| {
                if item.natural_y < active.natural_y {
                    item.relaxed_y + stride <= active.relaxed_y
                } else {
                    active.relaxed_y + stride <= item.relaxed_y
                }
            });
            side.push(active);
        }
    }

    let mut out = Vec::with_capacity(right.len() + left.len());
    for (side, items) in [(PieCalloutSide::Right, right), (PieCalloutSide::Left, left)] {
        let sign = match side {
            PieCalloutSide::Right => 1.0_f32,
            PieCalloutSide::Left => -1.0_f32,
        };
        for item in items {
            let anchor_x = geom.center_x + item.sin_a * geom.outer_r;
            let anchor_y = geom.center_y + item.cos_a * geom.outer_r;
            let box_y = item.relaxed_y - box_h * 0.5;
            let elbow_y = box_y + title_offset;
            let elbow_radius = geom.outer_r + geom.radial_len;
            let rim_x = (elbow_radius.powi(2) - (elbow_y - geom.center_y).powi(2)).max(0.0).sqrt();
            let elbow_offset = rim_x
                .max(item.sin_a.abs() * elbow_radius)
                .max(item.sin_a.abs() * geom.outer_r + 6.0);
            let elbow_x = geom.center_x + sign * elbow_offset;
            let nearest_y = ((item.relaxed_y - geom.center_y).abs() - box_h * 0.5).max(0.0);
            let clear_radius = elbow_radius + geom.horiz_len + geom.text_gap;
            let clear_x = (clear_radius.powi(2) - nearest_y.powi(2)).max(0.0).sqrt();
            let column_min = match geom.tier {
                PieLabelTier::Compact => 50.0 * scale + 6.0,
                PieLabelTier::Standard => 55.0 * scale + 6.0,
                PieLabelTier::Wide => 112.0 * scale + 6.0,
                PieLabelTier::Expanded => EXPANDED_MIN_LABEL_WIDTH_1X * scale,
            };
            let preferred_offset = (elbow_offset + 12.0 + geom.text_gap)
                .min(geom.center_x - geom.edge_pad - column_min);
            let text_offset = clear_x
                .max(elbow_offset + geom.horiz_len + geom.text_gap)
                .max(preferred_offset)
                .max(clear_radius * 0.6);
            let tip_x = geom.center_x + sign * (text_offset - geom.text_gap);
            let box_w = geom.center_x - text_offset - geom.edge_pad;
            if geom.tier == PieLabelTier::Compact && box_w < column_min {
                continue;
            }
            let box_x = match side {
                PieCalloutSide::Right => tip_x + geom.text_gap,
                PieCalloutSide::Left => geom.edge_pad,
            };
            out.push(PieCalloutLabel {
                slice_idx: item.slice_idx,
                slice_key: item.slice_key,
                side,
                mid_angle_rad: item.mid_angle,
                anchor: (anchor_x, anchor_y),
                elbow: (elbow_x, elbow_y),
                tip: (tip_x, elbow_y),
                box_x,
                box_y,
                box_w,
                box_h,
                tier: if geom.tier == PieLabelTier::Compact {
                    PieLabelTier::Standard
                } else {
                    geom.tier
                },
            });
        }
    }

    (geom, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use netfacet_protocol::{
        Amount, Bytes, Grain, HistoryRow, HistorySummary, Page, TimeRange,
    };

    fn make_amount(rx: u64, tx: u64, availability: Availability) -> Amount {
        Amount {
            bytes: Bytes { rx, tx },
            availability,
            quality_flags: 0,
        }
    }

    fn make_comp_result(
        summary_avail: Availability,
        rows: Vec<HistoryRow>,
    ) -> HistoryResult {
        let rx: u64 = rows.iter().map(|r| r.amount.bytes.rx).sum();
        let tx: u64 = rows.iter().map(|r| r.amount.bytes.tx).sum();
        let zero = make_amount(0, 0, summary_avail);
        HistoryResult {
            query_id: "q-ov-1".into(),
            rule_revision: 1,
            time_zone: "China Standard Time".into(),
            effective_windows: vec![TimeRange {
                start_ms: 0,
                end_ms: 86_400_000,
            }],
            resolved_grain: Grain::Day,
            summary: HistorySummary {
                net: make_amount(rx, tx, summary_avail),
                captured: make_amount(rx, tx, summary_avail),
                srum: zero,
                excluded_bytes: Bytes::default(),
                hidden_bytes: Bytes::default(),
                covered_ms: 86_400_000,
                requested_ms: 86_400_000,
            },
            page: Page {
                snapshot_id: "snap-1".into(),
                as_of_ms: 86_400_000,
                rows,
                next_cursor: None,
            },
        }
    }

    fn app_row(id: Id, name: &str, rx: u64, tx: u64) -> HistoryRow {
        HistoryRow {
            interval: TimeRange {
                start_ms: 0,
                end_ms: 86_400_000,
            },
            local_label: String::new(),
            utc_offset_minutes: 480,
            key: Some(GroupKey::App(id)),
            label: Some(name.to_string()),
            amount: make_amount(rx, tx, Availability::Complete),
        }
    }

    #[test]
    fn non_app_scopes_never_produce_fake_app_pie() {
        let comp = make_comp_result(Availability::Complete, vec![app_row(1, "Edge", 500, 100)]);
        for scope in [Scope::Physical, Scope::Virtual, Scope::Unattributed] {
            let bd = OverviewAppBreakdown::from_protocol_composition(
                scope,
                &comp,
                |_| None,
                DEFAULT_MAX_NAMED_SLICES,
            );
            assert_eq!(bd.state, OverviewPieState::UnsupportedScope);
            assert!(bd.slices.is_empty());
            assert_eq!(bd.total_bytes, 0);
        }
    }

    #[test]
    fn nodata_disabled_and_zero_traffic_never_fabricate_slices() {
        let nodata = make_comp_result(Availability::NoData, vec![]);
        let bd_nd = OverviewAppBreakdown::from_protocol_composition(
            Scope::App,
            &nodata,
            |_| None,
            DEFAULT_MAX_NAMED_SLICES,
        );
        assert_eq!(bd_nd.state, OverviewPieState::NoData);
        assert!(bd_nd.slices.is_empty());

        let disabled = make_comp_result(Availability::Disabled, vec![]);
        let bd_dis = OverviewAppBreakdown::from_protocol_composition(
            Scope::App,
            &disabled,
            |_| None,
            DEFAULT_MAX_NAMED_SLICES,
        );
        assert_eq!(bd_dis.state, OverviewPieState::Disabled);
        assert!(bd_dis.slices.is_empty());

        let zero_rows = make_comp_result(
            Availability::Complete,
            vec![app_row(1, "IdleApp", 0, 0)],
        );
        let bd_zero = OverviewAppBreakdown::from_protocol_composition(
            Scope::App,
            &zero_rows,
            |_| None,
            DEFAULT_MAX_NAMED_SLICES,
        );
        assert_eq!(bd_zero.state, OverviewPieState::NoData);
        assert!(bd_zero.slices.is_empty());
    }

    #[test]
    fn breakdown_aggregates_tail_preserves_totals_and_matches_hit_testing() {
        let rows = vec![
            app_row(1, "Edge", 400, 100),   // 500 (50%)
            app_row(2, "Steam", 200, 50),   // 250 (25%)
            app_row(3, "Code", 100, 50),    // 150 (15%)
            app_row(4, "Mail", 50, 10),     // 60  (tail)
            app_row(5, "Music", 30, 10),    // 40  (tail)
        ];
        let comp = make_comp_result(Availability::Complete, rows);
        let bd = OverviewAppBreakdown::from_protocol_composition(
            Scope::App,
            &comp,
            |id| Some(format!(r"C:\Apps\app_{id}.exe")),
            3,
        );
        assert_eq!(bd.state, OverviewPieState::Ready);
        assert_eq!(bd.total_bytes, 1000);
        assert_eq!(bd.total_app_count, 5);
        assert_eq!(bd.slices.len(), 4); // Top 3 + "其他应用"
        assert_eq!(bd.slices[0].name, "Edge");
        assert_eq!(bd.slices[0].color_index, 0);
        assert!(!bd.slices[0].is_other);
        assert!((bd.slices[0].share - 0.50).abs() < 1e-9);
        assert_eq!(bd.slices[3].name, "其他应用");
        assert!(bd.slices[3].is_other);
        assert_eq!(bd.slices[3].total_bytes, 100);
        assert_eq!(bd.slices[3].rx_bytes, 80);
        assert_eq!(bd.slices[3].tx_bytes, 20);

        let sum_bytes: u64 = bd.slices.iter().map(|s| s.total_bytes).sum();
        assert_eq!(sum_bytes, bd.total_bytes);
        let sum_share: f64 = bd.slices.iter().map(|s| s.share).sum();
        assert!((sum_share - 1.0).abs() < 1e-9);

        // Hit-testing:
        // 3 o'clock (dx=+60, dy=0) -> 90 deg clockwise from 12 o'clock -> inside Edge (0..180 deg)
        assert_eq!(hit_test_donut_slice(&bd.slices, 60.0, 0.0, 36.0, 80.0), Some(0));
        // 9 o'clock (dx=-60, dy=0) -> 270 deg -> inside Steam (180..270 deg) or Code (270..324 deg)
        assert_eq!(hit_test_donut_slice(&bd.slices, -50.0, 30.0, 36.0, 80.0), Some(1));
        // Inside center hole -> None
        assert_eq!(hit_test_donut_slice(&bd.slices, 10.0, 10.0, 36.0, 80.0), None);
        // Outside outer radius -> None
        assert_eq!(hit_test_donut_slice(&bd.slices, 95.0, 0.0, 36.0, 80.0), None);

        // Wedge polygon produces non-empty closed ring vertices
        let poly = donut_wedge_polygon(100.0, 100.0, 40.0, 80.0, 0.0, PI);
        assert!(poly.len() >= 10);
    }

    #[test]
    fn unknown_attribution_stays_separate_and_enters_empty_state_when_alone() {
        let unknown_row = HistoryRow {
            interval: TimeRange {
                start_ms: 0,
                end_ms: 86_400_000,
            },
            local_label: String::new(),
            utc_offset_minutes: 480,
            key: Some(GroupKey::Unknown),
            label: Some("未知归属".into()),
            amount: make_amount(700, 300, Availability::Complete),
        };
        let other_hidden_row = HistoryRow {
            interval: TimeRange {
                start_ms: 0,
                end_ms: 86_400_000,
            },
            local_label: String::new(),
            utc_offset_minutes: 480,
            key: Some(GroupKey::Other),
            label: Some("其他应用".into()),
            amount: make_amount(150, 50, Availability::Complete),
        };

        // 1) Unknown-only LAN traffic MUST enter NoData (never "0 个有流量应用、其他应用 100%").
        let only_unknown = make_comp_result(Availability::Complete, vec![unknown_row.clone()]);
        let bd_empty = OverviewAppBreakdown::from_protocol_composition(
            Scope::Lan,
            &only_unknown,
            |_| None,
            DEFAULT_MAX_NAMED_SLICES,
        );
        assert_eq!(bd_empty.state, OverviewPieState::NoData);
        assert!(bd_empty.slices.is_empty());
        assert_eq!(bd_empty.total_bytes, 0);
        assert_eq!(bd_empty.total_app_count, 0);
        assert_eq!(bd_empty.unknown_total_bytes(), 1000);

        // 2) Mixed attributed app + hidden Other + Unknown keeps "其他应用" and "未知归属" distinct.
        let mixed = make_comp_result(
            Availability::Complete,
            vec![app_row(1, "Edge", 600, 200), other_hidden_row, unknown_row],
        );
        let bd_mix = OverviewAppBreakdown::from_protocol_composition(
            Scope::Lan,
            &mixed,
            |_| None,
            DEFAULT_MAX_NAMED_SLICES,
        );
        assert_eq!(bd_mix.state, OverviewPieState::Ready);
        assert_eq!(bd_mix.total_app_count, 1);
        assert_eq!(bd_mix.total_bytes, 2000);
        assert_eq!(bd_mix.slices.len(), 3);
        assert_eq!(bd_mix.slices[0].name, "Edge");
        assert!(!bd_mix.slices[0].is_other && !bd_mix.slices[0].is_unknown);
        assert_eq!(bd_mix.slices[1].name, "其他应用");
        assert!(bd_mix.slices[1].is_other && !bd_mix.slices[1].is_unknown);
        assert_eq!(bd_mix.slices[1].total_bytes, 200);
        assert_eq!(bd_mix.slices[2].name, "未知归属");
        assert!(!bd_mix.slices[2].is_other && bd_mix.slices[2].is_unknown);
        assert_eq!(bd_mix.slices[2].total_bytes, 1000);
    }

    #[test]
    fn tiny_slice_visual_arc_and_hit_testing_share_non_overlapping_bounds() {
        // Slice 1 is ~0.099% (<0.19%), which previously spilled past its own end_angle_rad.
        let rows = vec![
            app_row(1, "HeavyApp", 998_000, 0),
            app_row(2, "TinyApp", 1_000, 0),
            app_row(3, "TailApp", 1_000, 0),
        ];
        let comp = make_comp_result(Availability::Complete, rows);
        let bd = OverviewAppBreakdown::from_protocol_composition(
            Scope::App,
            &comp,
            |_| None,
            DEFAULT_MAX_NAMED_SLICES,
        );
        assert_eq!(bd.slices.len(), 3);
        let mut prev_end = 0.0_f64;
        for (ix, s) in bd.slices.iter().enumerate() {
            let (a0, a1) = donut_slice_visual_arc(s, bd.slices.len());
            assert!(a0 >= s.start_angle_rad, "slice {ix} visual start < data start");
            assert!(a1 <= s.end_angle_rad, "slice {ix} visual end > data end");
            assert!(a1 > a0, "slice {ix} visual arc collapsed");
            assert!(a0 >= prev_end, "slice {ix} overlapped previous visual arc");
            prev_end = a1;

            // Point at the midpoint of the visual arc MUST hit THIS exact slice.
            let mid = (a0 + a1) * 0.5;
            let r = 64.0_f64;
            let dx = (r * (mid - PI / 2.0).cos()) as f32;
            let dy = (r * (mid - PI / 2.0).sin()) as f32;
            assert_eq!(
                hit_test_donut_slice(&bd.slices, dx, dy, 40.0, 88.0),
                Some(ix),
                "midpoint of tiny slice {ix} hit wrong slice"
            );
        }
    }

    #[test]
    fn pie_metrics_show_fixed_precision_and_honor_the_selected_base() {
        assert_eq!(pie_share_text(0.712), "71.2%");
        assert_eq!(pie_share_text(0.0001), "<0.1%");
        assert_eq!(pie_size_text(998, SizeBase::Si1000), "998 B");
        assert_eq!(pie_size_text(1_000_000, SizeBase::Si1000), "1.0 MB");
        assert_eq!(pie_size_text(1_000_000, SizeBase::Iec1024), "976.6 KiB");
        assert_eq!(pie_size_text(1_048_575, SizeBase::Iec1024), "1.0 MiB");
        assert_eq!(pie_size_text(u64::MAX, SizeBase::Iec1024), "16.0 EiB");
    }

    #[test]
    fn enlarged_ring_and_stacked_metrics_fit_the_overview_card() {
        let rows = [7120, 1360, 680, 350, 250, 239, 1]
            .into_iter()
            .enumerate()
            .map(|(index, bytes)| app_row(index as Id + 1, "App", bytes, 0))
            .collect();
        let data = OverviewAppBreakdown::from_protocol_composition(
            Scope::App,
            &make_comp_result(Availability::Complete, rows),
            |_| None,
            OVERVIEW_MAX_NAMED_APPS,
        );
        for width in [328.0, 350.0] {
            for scale in [0.935, 1.1, 1.265] {
                let (ring, labels) = compute_pie_callout_labels_scaled(&data.slices, width, 230.0, scale);
                assert_eq!(ring.tier, PieLabelTier::Standard);
                if scale == 1.1 {
                    assert!((156.0..=176.0).contains(&(ring.outer_r * 2.0)));
                }
                assert!(ring.outer_r + 15.7 < ring.center_y);
                assert_eq!(labels.len(), 3);
                for label in &labels {
                    assert!(label.slice_idx < 3);
                    assert!(label.box_w >= 55.0 * scale + 6.0);
                    let (name, metric) = label.tier.line_heights(scale);
                    assert!(label.box_h >= name + 2.0 * metric + 2.0);
                    assert!(label.box_y >= 0.0 && label.box_y + label.box_h <= 230.0);
                    assert!(label.box_x >= 0.0 && label.box_x + label.box_w <= width);
                    let nearest_x = ring.center_x.clamp(label.box_x, label.box_x + label.box_w);
                    let nearest_y = ring.center_y.clamp(label.box_y, label.box_y + label.box_h);
                    assert!((nearest_x - ring.center_x).hypot(nearest_y - ring.center_y) > ring.outer_r + 15.7);
                }
            }
        }
    }

    #[test]
    fn callout_names_strip_only_the_executable_suffix() {
        assert_eq!(pie_display_name("svchost.exe"), "svchost");
        assert_eq!(pie_display_name("应用.Test.EXE"), "应用.Test");
        for name in [".exe", "应用", "Test.exe.config", "未知归属"] {
            assert_eq!(pie_display_name(name), name);
        }
    }

    #[test]
    fn title_leaders_point_outward_and_compact_hover_uses_the_free_corner() {
        let rows = [7700, 910, 590, 300, 270, 229, 1]
            .into_iter()
            .enumerate()
            .map(|(index, bytes)| app_row(index as Id + 1, "svchost.exe", bytes, 0))
            .collect();
        let data = OverviewAppBreakdown::from_protocol_composition(
            Scope::App,
            &make_comp_result(Availability::Complete, rows),
            |_| None,
            OVERVIEW_MAX_NAMED_APPS,
        );
        let (ring, labels) = layout_pie_callouts(&data.slices, 328.0, 248.0, 1.1, None);
        assert_eq!(labels.len(), 3);
        for label in labels {
            let sign = if label.side == PieCalloutSide::Right { 1.0 } else { -1.0 };
            assert!((label.elbow.0 - label.anchor.0) * sign >= 5.99);
            assert!((label.tip.0 - label.elbow.0) * sign >= ring.horiz_len - 0.01);
            assert_eq!(label.tip.1, label.elbow.1);
            let title_center = label.box_y + 2.0 + label.tier.line_heights(1.1).0 * 0.5;
            assert!((label.tip.1 - title_center).abs() < 0.01);
        }
        let tiny = data.slices.last().unwrap().slice_key();
        let (compact, labels) = layout_pie_callouts(&data.slices, 260.0, 160.0, 1.0, Some(tiny));
        assert_eq!(compact.tier, PieLabelTier::Compact);
        assert_eq!(labels.len(), 1);
        assert_eq!(labels[0].slice_key, tiny);
        assert!(labels[0].box_w >= 56.0);
    }

    #[test]
    fn hover_restores_tiny_and_over_capacity_labels_without_changing_ring_or_other_side() {
        for bytes in [vec![7700, 910, 590, 300, 270, 229, 1], vec![100; 20]] {
            let rows = bytes.into_iter().enumerate()
                .map(|(index, bytes)| app_row(index as Id + 1, "App.exe", bytes, 0))
                .collect();
            let data = OverviewAppBreakdown::from_protocol_composition(
                Scope::App,
                &make_comp_result(Availability::Complete, rows),
                |_| None,
                OVERVIEW_MAX_NAMED_APPS,
            );
            for (width, height) in [(328.0, 230.0), (500.0, 248.0), (680.0, 290.0)] {
                for scale in [0.935, 1.1, 1.265] {
                    let layout = |hovered| layout_pie_callouts(&data.slices, width, height, scale, hovered);
                    let (ring, normal) = layout(None);
                    assert!(normal.len() < data.slices.len());
                    for slice in &data.slices {
                        let key = slice.slice_key();
                        let (focused_ring, focused) = layout(Some(key));
                        assert_eq!(ring, focused_ring);
                        let active = focused.iter().find(|item| item.slice_key == key).unwrap();
                        if normal.iter().any(|item| item.slice_key == key) {
                            assert_eq!(normal, focused);
                        }
                        for other in normal.iter().filter(|item| item.side != active.side) {
                            assert!(focused.contains(other));
                        }
                        assert!(active.box_x >= 0.0 && active.box_x + active.box_w <= width);
                        assert!(active.box_y >= 0.0 && active.box_y + active.box_h <= height);
                        for other in focused.iter().filter(|item| item.side == active.side && item.slice_key != key) {
                            assert!(other.box_y + other.box_h <= active.box_y || active.box_y + active.box_h <= other.box_y);
                        }
                    }
                    assert_eq!(layout(None), (ring, normal));
                }
            }
        }
    }

    #[test]
    fn pie_callout_labels_adapt_across_tiers_with_zero_overlap_or_clip() {
        let rows: Vec<HistoryRow> = (1..=14_i64)
            .map(|id| {
                let bytes = match id {
                    1 => 4200,
                    2 => 2600,
                    3 => 1600,
                    4 => 1100,
                    5 => 750,
                    6 => 520,
                    7 => 420,
                    8 => 310,
                    _ => 90,
                };
                app_row(
                    id,
                    &format!("AppLongName-{id:02}"),
                    bytes,
                    bytes / 4,
                )
            })
            .collect();
        let comp = make_comp_result(Availability::Complete, rows);
        let bd = OverviewAppBreakdown::from_protocol_composition(
            Scope::App,
            &comp,
            |_| None,
            OVERVIEW_MAX_NAMED_APPS,
        );
        assert_eq!(bd.slices.len(), 14);

        // 1. Compact card hides permanent outer callouts cleanly.
        let (g_compact, l_compact) = compute_pie_callout_labels(&bd.slices, 240.0, 160.0);
        assert_eq!(g_compact.tier, PieLabelTier::Compact);
        assert!(l_compact.is_empty());

        // 2. Standard / Wide / Expanded cards progressively expand label count & column width,
        //    with strictly zero vertical overlap and zero out-of-bounds clipping on either side.
        for (w, h, expected_tier) in [
            (310.0_f32, 238.0_f32, PieLabelTier::Standard),
            (500.0_f32, 248.0_f32, PieLabelTier::Wide),
            (680.0_f32, 290.0_f32, PieLabelTier::Expanded),
        ] {
            let (geom, labels) = compute_pie_callout_labels(&bd.slices, w, h);
            assert_eq!(geom.tier, expected_tier);
            assert!(!labels.is_empty(), "tier {expected_tier:?} should render major callouts");

            for side in [PieCalloutSide::Left, PieCalloutSide::Right] {
                let mut side_items: Vec<&PieCalloutLabel> =
                    labels.iter().filter(|l| l.side == side).collect();
                side_items.sort_by(|a, b| a.box_y.total_cmp(&b.box_y));
                for item in &side_items {
                    assert!(item.box_x >= 0.0 && item.box_x + item.box_w <= w + 0.5);
                    assert!(item.box_y >= 0.0 && item.box_y + item.box_h <= h + 0.5);
                    assert!(item.box_w >= 40.0);
                }
                for pair in side_items.windows(2) {
                    assert!(
                        pair[0].box_y + pair[0].box_h <= pair[1].box_y + 0.01,
                        "labels overlapped on {side:?} in {expected_tier:?}: {:?} vs {:?}",
                        pair[0],
                        pair[1]
                    );
                }
            }
        }
    }

    #[test]
    fn p2_8_rendered_pie_slices_match_appear_progress_and_popped_out_center() {
        let comp = make_comp_result(
            Availability::Complete,
            vec![
                app_row(1, "Alpha", 600, 0),
                app_row(2, "Beta", 400, 0),
            ],
        );
        let bd = OverviewAppBreakdown::from_protocol_composition(
            Scope::App,
            &comp,
            |_| None,
            OVERVIEW_MAX_NAMED_APPS,
        );
        let geom = compute_pie_ring_geometry(500.0, 240.0);

        // At 20% appear sweep, only angles inside [0, 0.20 * 2*PI] exist; 9 o'clock blank canvas
        // must never hit any slice.
        let rendered_20 = compute_rendered_pie_slices(
            geom,
            &bd.slices,
            0.20,
            &[0.0, 0.0],
            &[0.0, 0.0],
            8.5,
            5.0,
            1.8,
        );
        let mid_r = (geom.inner_r + geom.outer_r) * 0.5;
        let blank_9_oclock = hit_test_rendered_pie_slices(
            &rendered_20,
            geom.center_x - mid_r,
            geom.center_y,
        );
        assert!(
            blank_9_oclock.is_none(),
            "unswept 80% blank canvas at appear=20% must not hit any slice"
        );
        // Point inside the swept first slice (~25 degrees clockwise from 12 o'clock) must hit Alpha.
        let swept_angle = 0.4_f32;
        let hit_swept = hit_test_rendered_pie_slices(
            &rendered_20,
            geom.center_x + swept_angle.sin() * mid_r,
            geom.center_y - swept_angle.cos() * mid_r,
        );
        assert_eq!(
            hit_swept.map(|r| r.slice_key),
            Some(OverviewSliceKey::App(1))
        );

        // At settled appear=1.0 with slice 0 selected (select_lift=1.0, slide=8.5px), the popped-out
        // outer rim beyond resting `geom.outer_r` must hit slice 0, while the vacated inner gap
        // near resting `geom.inner_r` must miss.
        let rendered_sel = compute_rendered_pie_slices(
            geom,
            &bd.slices,
            1.0,
            &[0.0, 0.0],
            &[1.0, 0.0],
            8.5,
            5.0,
            1.8,
        );
        let s0 = &rendered_sel[0];
        let dir_x = s0.mid_angle_rad.sin() as f32;
        let dir_y = -(s0.mid_angle_rad.cos() as f32);
        let popped_outer_x = geom.center_x + dir_x * (geom.outer_r + 6.0);
        let popped_outer_y = geom.center_y + dir_y * (geom.outer_r + 6.0);
        assert_eq!(
            hit_test_rendered_pie_slices(&rendered_sel, popped_outer_x, popped_outer_y)
                .map(|r| r.slice_key),
            Some(OverviewSliceKey::App(1)),
            "popped-out outer rim must hit selected slice using shifted center"
        );
        let vacated_inner_x = geom.center_x + dir_x * (geom.inner_r + 1.5);
        let vacated_inner_y = geom.center_y + dir_y * (geom.inner_r + 1.5);
        assert!(
            hit_test_rendered_pie_slices(&rendered_sel, vacated_inner_x, vacated_inner_y).is_none(),
            "vacated inner rim gap of popped-out slice must not falsely hit"
        );
    }

    #[test]
    fn p2_8_responsive_pie_tier_honors_physical_label_width_and_font_scale() {
        let comp = make_comp_result(
            Availability::Complete,
            vec![
                app_row(1, "Alpha", 500, 100),
                app_row(2, "Beta", 300, 80),
                app_row(3, "Gamma", 200, 50),
            ],
        );
        let bd = OverviewAppBreakdown::from_protocol_composition(
            Scope::App,
            &comp,
            |_| None,
            OVERVIEW_MAX_NAMED_APPS,
        );

        let (g_560, l_560) = compute_pie_callout_labels_scaled(&bd.slices, 560.0, 210.0, 1.0);
        assert_eq!(g_560.tier, PieLabelTier::Wide);
        assert!(!l_560.is_empty());

        // 620x210 @ 1.0x fits Expanded with every callout box_w >= EXPANDED_MIN_LABEL_WIDTH_1X.
        let (g_620, l_620) = compute_pie_callout_labels_scaled(&bd.slices, 620.0, 210.0, 1.0);
        assert_eq!(g_620.tier, PieLabelTier::Expanded);
        assert!(!l_620.is_empty());
        for c in &l_620 {
            assert!(
                c.box_w >= EXPANDED_MIN_LABEL_WIDTH_1X,
                "Expanded label box_w {} must meet >= {}",
                c.box_w,
                EXPANDED_MIN_LABEL_WIDTH_1X
            );
        }

        // Same 620x210 at larger font_scale (1.15x) honestly downgrades from Expanded to Wide.
        let (g_620_large, _) = compute_pie_callout_labels_scaled(&bd.slices, 620.0, 210.0, 1.15);
        assert_ne!(g_620_large.tier, PieLabelTier::Expanded);
    }
}
