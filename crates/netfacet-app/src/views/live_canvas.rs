//! Waveform drawing and pointer interaction. Sample values stay independent of display downsampling.

use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    Anchor, AnchoredPositionMode, App, Bounds, Context, FontWeight, Hsla, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, Point, ScrollEvent, TestSupportExt as _,
    Window, anchored, canvas,
    component::{
        Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex, v_flex,
    },
    deferred, div, point, prelude::*, px, relative,
};
use netfacet_view_logic::{
    format::{RateUnit, fmt_clock_hms, fmt_rate},
    live_chart::{
        LiveMode, LiveSample, PlotPoint, YAxisMode, downsample_min_max, nearest_raw_sample,
        normalize_y, raw_channel_stats,
    },
};

use crate::{
    state::{CurveStyle, NetFacetViewModel},
    theme::{Palette, TypeToken, mono_font, text_rem, ui_font},
};

pub(super) fn rate_axis(
    ceiling: f64,
    unit: RateUnit,
    ticks: impl Iterator<Item = f64>,
    footer_height: Pixels,
    color: Hsla,
    cx: &App,
) -> gpui_kit::Div {
    let (base, multiplier, units) = match unit {
        RateUnit::BytesPerSec => (1024.0, 1.0, ["B/s", "KB/s", "MB/s", "GB/s"]),
        RateUnit::BitsPerSec => (1000.0, 8.0, ["bps", "Kbps", "Mbps", "Gbps"]),
    };
    let mut scale = multiplier;
    let mut suffix = units[0];
    for &next in &units[1..] {
        if ceiling * scale < base {
            break;
        }
        scale /= base;
        suffix = next;
    }
    let labels = ticks.map(|value| {
        let scaled = value * scale;
        let label = if scaled == 0.0 {
            "0".to_string()
        } else if scaled < 0.001 {
            fmt_rate(value, unit).replace(' ', "")
        } else {
            let precision = if scaled >= 100.0 { 1 } else if scaled >= 1.0 { 2 } else { 3 };
            format!("{scaled:.precision$}").trim_end_matches('0').trim_end_matches('.').to_owned()
        };
        div().child(label)
    });
    v_flex()
        .h_full()
        .min_w(text_rem(36.))
        .flex_shrink_0()
        .font(mono_font(cx))
        .text_size(TypeToken::Micro.rem())
        .line_height(TypeToken::Micro.line_height_rem())
        .text_color(color)
        .whitespace_nowrap()
        .child(v_flex().flex_1().justify_between().items_end().children(labels))
        .child(h_flex().h(footer_height).justify_end().items_end().child(suffix))
}

#[derive(Clone)]
pub struct WaveformRenderInput {
    pub raw_slice: Vec<LiveSample>,
    pub start_ms: i64,
    pub end_ms: i64,
    pub evicted_left_secs: f64,
    pub fully_evicted: bool,
    pub show_down: bool,
    pub show_up: bool,
    pub overlay_proxy: bool,
    pub area_fill: bool,
    pub curve_style: CurveStyle,
    pub y_axis_mode: YAxisMode,
    pub show_guides: bool,
    pub show_legend: bool,
    pub smooth_scroll: bool,
    pub rate_unit: RateUnit,
    pub sample_ms: u32,
    pub tz_offset_secs: i32,
    pub mode: LiveMode,
    pub hover_ts_ms: Option<i64>,
    pub palette: Palette,
}

impl WaveformRenderInput {
    pub fn build_from(vm: &NetFacetViewModel, palette: Palette) -> Self {
        let viewport = vm.view.live_chart.resolve_viewport(
            vm.data.oldest_live_ts_ms(),
            vm.data.latest_live_ts_ms(),
            vm.data.ring_has_evicted,
        );
        let raw_slice: Vec<LiveSample> = vm
            .data
            .live_ring
            .iter()
            .copied()
            .filter(|s| s.ts_ms >= viewport.start_ms && s.ts_ms <= viewport.end_ms)
            .collect();
        let tz_offset_secs = vm
            .data
            .history_timezone
            .as_ref()
            .and_then(|tz| tz.offset_minutes(viewport.end_ms).ok())
            .map(|m| m * 60)
            .unwrap_or(8 * 3600);

        let hover_ts_ms = if vm.view.dragging_live_chart {
            None
        } else if let Some(ratio) = vm.view.live_hover_ratio {
            let span_ms = (viewport.end_ms - viewport.start_ms).max(1) as f64;
            Some(viewport.start_ms + (ratio.clamp(0.0, 1.0) * span_ms).round() as i64)
        } else {
            vm.view.live_hover_ts_ms
        };

        Self {
            raw_slice,
            start_ms: viewport.start_ms,
            end_ms: viewport.end_ms,
            evicted_left_secs: viewport.evicted_left_secs,
            fully_evicted: viewport.fully_evicted,
            show_down: vm.view.live_chart.show_down,
            show_up: vm.view.live_chart.show_up,
            overlay_proxy: vm.prefs.overlay_proxy,
            area_fill: vm.prefs.area_fill,
            curve_style: vm.prefs.curve_style,
            y_axis_mode: vm.prefs.y_axis_mode,
            show_guides: vm.prefs.show_peak_mean_guides,
            show_legend: vm.prefs.show_wave_legend,
            smooth_scroll: vm.prefs.smooth_scroll,
            rate_unit: vm.prefs.rate_unit,
            sample_ms: vm.prefs.sample_interval_ms,
            tz_offset_secs,
            mode: vm.view.live_chart.mode,
            hover_ts_ms,
            palette,
        }
    }
}

pub struct WaveformHandlers<V: 'static> {
    pub canvas_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub on_drag_start: Box<dyn Fn(&mut V, f32, bool, &mut Context<V>)>,
    pub on_drag_move: Box<dyn Fn(&mut V, f32, f32, &mut Context<V>)>,
    pub on_drag_end: Box<dyn Fn(&mut V, &mut Context<V>)>,
    pub on_hover_ratio: Box<dyn Fn(&mut V, Option<f64>, &mut Context<V>)>,
    pub on_wheel_zoom: Box<dyn Fn(&mut V, bool, Option<f64>, &mut Context<V>)>,
    pub on_toggle_down: Box<dyn Fn(&mut V, &mut Context<V>)>,
    pub on_toggle_up: Box<dyn Fn(&mut V, &mut Context<V>)>,
}

pub fn render_live_waveform<V: 'static>(
    input: WaveformRenderInput,
    handlers: WaveformHandlers<V>,
    cx: &mut Context<V>,
) -> impl IntoElement {
    let pal = input.palette;
    let down_stats = raw_channel_stats(&input.raw_slice, |s| s.down_bps);
    let up_stats = raw_channel_stats(&input.raw_slice, |s| s.up_bps);
    let proxy_stats = raw_channel_stats(&input.raw_slice, |s| s.proxy_bps);

    let mut auto_max = 1024.0_f64;
    if input.show_down {
        auto_max = auto_max.max(down_stats.peak);
    }
    if input.show_up {
        auto_max = auto_max.max(up_stats.peak);
    }
    if input.overlay_proxy {
        auto_max = auto_max.max(proxy_stats.peak);
    }
    let y_ceiling = match input.y_axis_mode {
        YAxisMode::Fixed(v) => v.max(1024.0),
        _ => auto_max * 1.15,
    };
    let overflow = matches!(input.y_axis_mode, YAxisMode::Fixed(_)) && auto_max > y_ceiling;

    let hover_sample = input
        .hover_ts_ms
        .and_then(|ts| nearest_raw_sample(&input.raw_slice, ts));

    let midpoint = match input.y_axis_mode {
        YAxisMode::Log => ((1.0 + 3.0 * y_ceiling).sqrt() - 1.0) / 3.0,
        _ => y_ceiling * 0.5,
    };
    let left_ts = fmt_clock_hms(input.start_ms, input.tz_offset_secs, false);
    let right_ts = match input.mode {
        LiveMode::Follow => "实时".to_string(),
        LiveMode::ManualPaused => format!(
            "{} (已暂停)",
            fmt_clock_hms(input.end_ms, input.tz_offset_secs, false)
        ),
        LiveMode::Browse => format!(
            "{} (历史)",
            fmt_clock_hms(input.end_ms, input.tz_offset_secs, false)
        ),
    };

    let eviction_notice = if input.fully_evicted {
        Some("已超出缓存保留时长，点击「回到实时」恢复".to_string())
    } else if input.evicted_left_secs >= 1.0 {
        Some(format!("已暂停 · 早于缓存 {:.0}s", input.evicted_left_secs))
    } else {
        None
    };

    let paint_input = input.clone();
    let bounds_paint = handlers.canvas_bounds.clone();
    let bounds_move = handlers.canvas_bounds.clone();
    let bounds_scroll = handlers.canvas_bounds.clone();

    let on_drag_start = Rc::new(handlers.on_drag_start);
    let on_drag_move = Rc::new(handlers.on_drag_move);
    let on_drag_end = Rc::new(handlers.on_drag_end);
    let on_drag_end_out = on_drag_end.clone();
    let on_hover_ratio = Rc::new(handlers.on_hover_ratio);
    let on_hover_leave = on_hover_ratio.clone();
    let on_wheel_zoom = Rc::new(handlers.on_wheel_zoom);
    let on_toggle_down = Rc::new(handlers.on_toggle_down);
    let on_toggle_up = Rc::new(handlers.on_toggle_up);

    let chart = div()
        .relative()
        .min_w_0()
        .flex_1()
        .min_h(px(96.))
        .flex()
        .flex_col()
        .child(
            div()
                .id("live-waveform")
                .test_support()
                .flex_1()
                .relative()
                .cursor_grab()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        on_drag_start(this, f32::from(ev.position.x), ev.click_count >= 2, cx);
                    }),
                )
                .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
                    let b = bounds_move.get();
                    let w = f32::from(b.size.width).max(1.0);
                    if ev.pressed_button == Some(MouseButton::Left) {
                        on_drag_move(this, f32::from(ev.position.x), w, cx);
                    } else {
                        let rel_x = ((f32::from(ev.position.x) - f32::from(b.origin.x)) / w)
                            .clamp(0.0, 1.0) as f64;
                        on_hover_ratio(this, Some(rel_x), cx);
                    }
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseUpEvent, _, cx| {
                        on_drag_end(this, cx);
                    }),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseUpEvent, _, cx| {
                        on_drag_end_out(this, cx);
                    }),
                )
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    if !*hovered {
                        on_hover_leave(this, None, cx);
                    }
                }))
                .on_scroll(cx.listener(move |this, ev: &ScrollEvent, _, cx| {
                    let delta = ev.delta.pixel_delta(px(20.));
                    let dx = f32::from(delta.x);
                    let dy = f32::from(delta.y);
                    // Only vertical-dominant non-zero input zooms the live waveform.
                    // Pure X or zero delta is ignored; recognized Y input is owned by the chart
                    // (even at zoom clamp or during drag) and never leaks to scroll the Overview page.
                    if dy.abs() > 0.01 && dy.abs() >= dx.abs() {
                        let b = bounds_scroll.get();
                        let w = f32::from(b.size.width);
                        let pointer_ratio = if w > 1.0 {
                            Some(
                                ((f32::from(ev.position.x) - f32::from(b.origin.x)) / w)
                                    .clamp(0.0, 1.0) as f64,
                            )
                        } else {
                            None
                        };
                        on_wheel_zoom(this, dy < 0.0, pointer_ratio, cx);
                        cx.stop_propagation();
                    }
                }))
                .child(
                    canvas(
                        move |bounds, _window, _cx| {
                            bounds_paint.set(bounds);
                        },
                        move |bounds, (), window, _cx| {
                            paint_waveform_paths(bounds, &paint_input, y_ceiling, window);
                        },
                    )
                    .size_full(),
                )
                .when_some(eviction_notice, |this, notice| {
                    this.child(
                        div()
                            .id("wave-eviction-notice")
                            .test_support()
                            .aria_label(notice.clone())
                            .absolute()
                            .left_1()
                            .top_1()
                            .px_2p5()
                            .py_0p5()
                            .rounded(px(6.))
                            .bg(pal.bg_popover)
                            .border_1()
                            .border_color(pal.border_strong)
                            .text_size(text_rem(12.5))
                            .text_color(pal.up)
                            .child(notice),
                    )
                })
                .when(overflow, |this| {
                    this.child(
                        div()
                            .id("wave-fixed-overflow")
                            .test_support()
                            .absolute()
                            .right_2()
                            .top_1()
                            .text_size(text_rem(12.5))
                            .text_color(pal.err)
                            .child(format!(
                                "▲ 超出固定量程（峰值 {}）",
                                fmt_rate(auto_max, input.rate_unit)
                            )),
                    )
                })
                .when(!overflow && input.show_guides, |this| {
                    let (lbl, stats) = if input.show_up {
                        ("上传", up_stats)
                    } else {
                        ("下载", down_stats)
                    };
                    this.child(
                        div()
                            .absolute()
                            .right_2()
                            .top_1()
                            .text_size(text_rem(12.5))
                            .text_color(pal.text_2)
                            .child(format!(
                                "{lbl}峰值 {} · 均值 {}",
                                fmt_rate(stats.peak, input.rate_unit),
                                fmt_rate(stats.mean, input.rate_unit)
                            )),
                    )
                })
                .when_some(hover_sample, |this, s| {
                    let span_ms = (input.end_ms - input.start_ms).max(1) as f64;
                    let frac_x = ((s.ts_ms - input.start_ms) as f64 / span_ms).clamp(0.0, 1.0) as f32;
                    let prefer_right = frac_x < 0.56;
                    let (anchor, offset) = if prefer_right {
                        (Anchor::TopLeft, point(px(14.), px(8.)))
                    } else {
                        (Anchor::TopRight, point(px(-14.), px(8.)))
                    };
                    let mut card = v_flex()
                        .id("wave-hover-card")
                        .test_support()
                        .font(ui_font(cx))
                        .min_w(px(164.))
                        .px_2p5()
                        .py_2()
                        .rounded(px(8.))
                        .bg(pal.bg_popover)
                        .border_1()
                        .border_color(pal.border_strong)
                        .shadow_lg()
                        .gap_1()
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
                                .child(fmt_clock_hms(
                                    s.ts_ms,
                                    input.tz_offset_secs,
                                    input.sample_ms < 1000,
                                )),
                        );
                    if s.available {
                        for (enabled, arrow, label, color, value) in [
                            (input.show_up, "↑", "上传", pal.up, s.up_bps),
                            (input.show_down, "↓", "下载", pal.down, s.down_bps),
                            (
                                input.overlay_proxy && s.proxy_available,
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
                                                .child(fmt_rate(value, input.rate_unit)),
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
                    this.child(
                        div()
                            .absolute()
                            .left(relative(frac_x))
                            .top_0()
                            .child(
                                deferred(
                                    anchored()
                                        .position_mode(AnchoredPositionMode::Local)
                                        .anchor(anchor)
                                        .offset(offset)
                                        .child(card),
                                )
                                .with_priority(10),
                            ),
                    )
                }),
        )
        // Bottom time axis + optional interactive legend toggles
        .child(
            h_flex()
                .h(px(28.))
                .items_center()
                .justify_between()
                .text_size(text_rem(12.5))
                .child(div().text_color(pal.text_3).child(left_ts))
                .when(input.show_legend, |el| {
                    let td = on_toggle_down.clone();
                    let tu = on_toggle_up.clone();
                    el.child(
                        h_flex()
                            .id("wave-legend-bar")
                            .test_support()
                            .gap_2()
                            .items_center()
                            .child(
                                Button::new("wave-legend-up")
                                    .small()
                                    .ghost()
                                    .label(if input.show_up { "● ↑ 上传" } else { "○ ↑ 上传" })
                                    .on_click(cx.listener(move |this, _, _, cx| tu(this, cx))),
                            )
                            .child(
                                Button::new("wave-legend-down")
                                    .small()
                                    .ghost()
                                    .label(if input.show_down { "● ↓ 下载" } else { "○ ↓ 下载" })
                                    .on_click(cx.listener(move |this, _, _, cx| td(this, cx))),
                            )
                            .when(input.overlay_proxy, |e| {
                                e.child(div().text_color(pal.proxy).child("● 代理叠层"))
                            }),
                    )
                })
                .child(
                    div()
                        .id("wave-right-ts")
                        .test_support()
                        .aria_label(right_ts.clone())
                        .text_color(if input.mode == LiveMode::Follow {
                            pal.text_3
                        } else {
                            pal.accent
                        })
                        .child(right_ts),
                ),
        );
    h_flex()
        .w_full()
        .flex_1()
        .items_stretch()
        .gap_1p5()
        .child(rate_axis(
            y_ceiling,
            input.rate_unit,
            [y_ceiling, midpoint, 0.0].into_iter(),
            px(28.),
            pal.text_3,
            cx,
        ))
        .child(chart)
}

fn paint_waveform_paths(
    bounds: Bounds<Pixels>,
    input: &WaveformRenderInput,
    y_ceiling: f64,
    window: &mut Window,
) {
    let w = f32::from(bounds.size.width).max(1.0);
    let h = f32::from(bounds.size.height).max(1.0);
    let pad_t = f32::from(window.rem_size()) * TypeToken::Micro.base_line_height_px() / 32.0;
    let pad_b = pad_t;
    let ch = (h - pad_t - pad_b).max(1.0);
    let span_ms = (input.end_ms - input.start_ms).max(1) as f64;

    for frac in [0.0_f32, 0.5, 1.0] {
        let y = bounds.origin.y + px(pad_t + ch * (1.0 - frac));
        let mut line = PathBuilder::stroke(px(1.0));
        line.move_to(point(bounds.origin.x, y));
        line.line_to(point(bounds.origin.x + bounds.size.width, y));
        if let Ok(path) = line.build() {
            window.paint_path(path, input.palette.grid_line);
        }
    }

    let max_buckets = ((w / 2.0) as usize).max(60);

    let map_pt = |p: &PlotPoint| -> Point<Pixels> {
        let nx = ((p.ts_ms - input.start_ms) as f64 / span_ms).clamp(0.0, 1.0) as f32;
        let x_px = if input.smooth_scroll {
            nx * w
        } else {
            (nx * w).round()
        };
        let (ny, _) = normalize_y(p.value, y_ceiling, input.y_axis_mode);
        point(
            bounds.origin.x + px(x_px),
            bounds.origin.y + px(pad_t + ch * (1.0 - ny as f32)),
        )
    };

    let bottom_y = bounds.origin.y + px(pad_t + ch);

    let paint_series = |pts: &[PlotPoint], color: Hsla, fill_alpha: f32, window: &mut Window| {
        if pts.len() < 2 {
            return;
        }
        if input.area_fill && fill_alpha > 0.0 {
            let mut fill = PathBuilder::fill();
            let first = map_pt(&pts[0]);
            fill.move_to(point(first.x, bottom_y));
            fill.line_to(first);
            for pair in pts.windows(2) {
                let p0 = map_pt(&pair[0]);
                let p1 = map_pt(&pair[1]);
                if input.curve_style == CurveStyle::Step {
                    fill.line_to(point(p1.x, p0.y));
                }
                fill.line_to(p1);
            }
            let last = map_pt(&pts[pts.len() - 1]);
            fill.line_to(point(last.x, bottom_y));
            fill.close();
            if let Ok(path) = fill.build() {
                window.paint_path(path, Hsla { a: fill_alpha, ..color });
            }
        }

        let mut stroke = PathBuilder::stroke(px(1.65));
        stroke.move_to(map_pt(&pts[0]));
        for pair in pts.windows(2) {
            let p0 = map_pt(&pair[0]);
            let p1 = map_pt(&pair[1]);
            match input.curve_style {
                CurveStyle::Step => {
                    stroke.line_to(point(p1.x, p0.y));
                    stroke.line_to(p1);
                }
                CurveStyle::Smooth => {
                    let cx = p0.x + (p1.x - p0.x) * 0.5;
                    stroke.cubic_bezier_to(p1, point(cx, p0.y), point(cx, p1.y));
                }
                CurveStyle::Linear => {
                    stroke.line_to(p1);
                }
            }
        }
        if let Ok(path) = stroke.build() {
            window.paint_path(path, color);
        }
    };

    if input.overlay_proxy {
        let pts = downsample_min_max(&input.raw_slice, max_buckets, |s| s.proxy_bps);
        paint_series(&pts, input.palette.proxy, 0.05, window);
    }
    if input.show_down {
        let pts = downsample_min_max(&input.raw_slice, max_buckets, |s| s.down_bps);
        paint_series(&pts, input.palette.down, 0.14, window);
    }
    if input.show_up {
        let pts = downsample_min_max(&input.raw_slice, max_buckets, |s| s.up_bps);
        paint_series(&pts, input.palette.up, 0.08, window);
    }

    if let Some(ts) = input.hover_ts_ms {
        let nx = ((ts - input.start_ms) as f64 / span_ms).clamp(0.0, 1.0) as f32;
        let x = bounds.origin.x + px(nx * w);
        let mut hair = PathBuilder::stroke(px(1.0));
        hair.move_to(point(x, bounds.origin.y + px(pad_t)));
        hair.line_to(point(x, bottom_y));
        if let Ok(path) = hair.build() {
            window.paint_path(path, input.palette.accent);
        }
    }
}
