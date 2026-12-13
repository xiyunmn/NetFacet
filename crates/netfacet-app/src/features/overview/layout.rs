//! Dashboard editing, drag previews and layout commits.
use crate::{
    NetFacetApp,
    state::{
        OverviewEditDrag, OverviewLayoutPrefs, OverviewResizeEdge, OverviewWidgetId,
        OverviewWidgetLayout,
    },
};
use gpui_kit::{Bounds, Context, Pixels, Window};
use netfacet_view_logic::overview_pie::scope_supports_app_breakdown;

impl NetFacetApp {
    pub(super) fn toggle_overview_edit_mode(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.vm.view.overview_edit_mode = !self.vm.view.overview_edit_mode;
        self.vm.view.overview_edit_drag = None;
        cx.notify();
    }

    pub(super) fn reset_overview_layout(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.vm.prefs.overview_widgets = OverviewLayoutPrefs::default();
        self.vm.prefs.overview_layout = crate::state::OverviewLayout::Auto;
        self.vm.view.overview_edit_drag = None;
        self.save_preferences();
        cx.notify();
    }

    pub(super) fn start_overview_reorder(
        &mut self,
        widget_id: OverviewWidgetId,
        x: f32,
        y: f32,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.vm.view.overview_edit_mode {
            return;
        }
        let orig = self.vm.prefs.overview_widgets.clone();
        self.vm.view.overview_edit_drag = Some(OverviewEditDrag::Reorder {
            widget_id,
            original_layout: orig.clone(),
            preview_layout: orig,
            start_x: x,
            start_y: y,
            cursor_x: x,
            cursor_y: y,
            has_moved: false,
            last_swapped: None,
        });
        cx.notify();
    }

    pub(super) fn start_overview_resize(
        &mut self,
        widget_id: OverviewWidgetId,
        edge: OverviewResizeEdge,
        x: f32,
        y: f32,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.vm.view.overview_edit_mode {
            return;
        }
        let orig = self.vm.prefs.overview_widgets.clone();
        let grid_w = f32::from(self.overview_edit_bounds.grid.get().size.width);
        let include_pie = scope_supports_app_breakdown(self.vm.query.overview_scope);
        if grid_w <= 0.
            || (edge.horizontal() && OverviewWidgetLayout::fixed_width(widget_id, include_pie))
        {
            return;
        }
        self.vm.view.overview_edit_drag = Some(OverviewEditDrag::Resize {
            widget_id,
            edge,
            original_layout: orig.clone(),
            preview_layout: orig,
            start_x: x,
            start_y: y,
            grid_width_px: grid_w,
            include_pie,
            live_width_delta: 0.,
            width_peer: None,
            snap_x: false,
            snap_y: false,
        });
        cx.notify();
    }

    pub(super) fn move_overview_edit_drag(
        &mut self,
        cur_x: f32,
        cur_y: f32,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = self.vm.view.overview_edit_drag.as_mut() else {
            return;
        };
        match drag {
            OverviewEditDrag::Reorder {
                widget_id,
                preview_layout,
                start_x,
                start_y,
                cursor_x,
                cursor_y,
                has_moved,
                last_swapped,
                ..
            } => {
                *cursor_x = cur_x;
                *cursor_y = cur_y;
                if !*has_moved && (cur_x - *start_x).hypot(cur_y - *start_y) >= 4.0 {
                    *has_moved = true;
                }
                if *has_moved {
                    let bounds_map = self.overview_edit_bounds.widgets.borrow();
                    let contains = |b: &Bounds<Pixels>| -> bool {
                        let x0 = f32::from(b.origin.x);
                        let y0 = f32::from(b.origin.y);
                        let x1 = x0 + f32::from(b.size.width);
                        let y1 = y0 + f32::from(b.size.height);
                        cur_x >= x0 && cur_x <= x1 && cur_y >= y0 && cur_y <= y1
                    };
                    let inside_self = bounds_map.get(widget_id).is_some_and(contains);
                    if !inside_self {
                        // Prefer exact containment inside another widget; otherwise nearest widget within 48px.
                        let target = bounds_map
                            .iter()
                            .find(|(id, b)| **id != *widget_id && contains(b))
                            .map(|(id, _)| *id)
                            .or_else(|| {
                                bounds_map
                                    .iter()
                                    .filter(|(id, _)| **id != *widget_id)
                                    .filter_map(|(id, b)| {
                                        let x0 = f32::from(b.origin.x);
                                        let y0 = f32::from(b.origin.y);
                                        let x1 = x0 + f32::from(b.size.width);
                                        let y1 = y0 + f32::from(b.size.height);
                                        let dx = (x0 - cur_x).max(0.0).max(cur_x - x1);
                                        let dy = (y0 - cur_y).max(0.0).max(cur_y - y1);
                                        let dist = dx.hypot(dy);
                                        (dist <= 48.0).then_some((*id, dist))
                                    })
                                    .min_by(|a, b| {
                                        a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal)
                                    })
                                    .map(|(id, _)| id)
                            });
                        if let Some(target_id) = target {
                            let blocked_by_hysteresis =
                                last_swapped.is_some_and(|(prev_id, sx, sy)| {
                                    prev_id == target_id && (cur_x - sx).hypot(cur_y - sy) < 28.0
                                });
                            if !blocked_by_hysteresis
                                && preview_layout.move_widget(*widget_id, target_id)
                            {
                                *last_swapped = Some((target_id, cur_x, cur_y));
                            }
                        }
                    }
                }
                cx.notify();
            }
            OverviewEditDrag::Resize { .. } => {
                drag.resize_to(cur_x, cur_y);
                cx.notify();
            }
        }
    }

    pub(super) fn end_overview_edit_drag(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(drag) = self.vm.view.overview_edit_drag.take() {
            let (orig, next) = match drag {
                OverviewEditDrag::Reorder {
                    original_layout,
                    preview_layout,
                    ..
                }
                | OverviewEditDrag::Resize {
                    original_layout,
                    preview_layout,
                    ..
                } => (original_layout, preview_layout),
            };
            if next != orig {
                self.vm.prefs.overview_widgets = next.normalized();
                self.save_preferences();
            }
            cx.notify();
        }
    }
}
