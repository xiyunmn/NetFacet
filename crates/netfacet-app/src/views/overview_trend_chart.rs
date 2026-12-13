//! Interactive Overview Period Trend Chart (supports both compact Overview card and enlarged Focus view).
//!
//! Guarantees:
//! - Explicit selected date range and resolved time granularity header (`按小时` / `按天` / `按周` / `按月`).
//! - Authentic Y-axis traffic units (`compute_nice_y_axis`) and X-axis time ticks (`compute_x_axis_ticks`).
//! - Strict visual and readout distinction between collected `0 B`, positive `RX/TX` traffic, and
//!   missing/uncollected (`NoData` / `Disabled` / `NotApplicable`) buckets — zero fabricated data.
//! - Real hover readout, click selection, double-click / button drilldown into History, and Focus zoom.

use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    Anchor, AnchoredPositionMode, Bounds, Context, FontWeight, Hsla, MouseMoveEvent, Pixels,
    ScrollHandle, SharedString, TestSupportExt as _, Window, anchored,
    assets::IconName,
    component::{
        Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex, v_flex,
    },
    canvas, deferred, div, fill, point, prelude::*, px, relative, size,
};
use netfacet_protocol::{Availability, Grain, HistoryResult, TimeRange};
use netfacet_view_logic::{
    format::{SizeBase, fmt_size, fmt_size_compact},
    history_nav::{Granularity, HistoryDataset},
    trend_axis::{
        TrendXTickAnchor, compute_nice_y_axis, compute_x_axis_tick_placements,
        compute_x_axis_ticks, hit_test_trend_bucket,
    },
};

use crate::{
    brand::ui_icon,
    state::OverviewTrendViewState,
    theme::{Palette, TypeToken, UiMetrics, mono_font, ui_font},
    views::ui_kit::{panel_card, card_title},
};

#[derive(Debug, Clone)]
pub struct OverviewTrendBucket {
    pub label: String,
    pub short_tick: String,
    pub rx: u64,
    pub tx: u64,
    pub availability: Availability,
    pub interval: Option<TimeRange>,
    pub future: bool,
}

impl OverviewTrendBucket {
    pub fn total(&self) -> u64 {
        self.rx.saturating_add(self.tx)
    }

    pub fn is_collected(&self) -> bool {
        matches!(
            self.availability,
            Availability::Complete | Availability::Partial
        )
    }
}

#[derive(Debug, Clone)]
pub struct OverviewTrendModel {
    pub range_label: String,
    pub grain_label: &'static str,
    pub buckets: Vec<OverviewTrendBucket>,
    pub empty_message: Option<String>,
    pub is_error: bool,
}

fn clean_trend_display_label(label: &str) -> String {
    let trimmed = label.trim();
    if let Some((head, tail)) = trimmed.rsplit_once(' ') {
        let tb = tail.as_bytes();
        let is_utc_offset = tail == "Z"
            || (tb.len() == 6
                && (tb[0] == b'+' || tb[0] == b'-')
                && tb[3] == b':'
                && tb[1..3].iter().all(u8::is_ascii_digit)
                && tb[4..6].iter().all(u8::is_ascii_digit));
        if is_utc_offset && !head.trim().is_empty() {
            return head.trim().to_string();
        }
    }
    trimmed.to_string()
}

fn short_tick_from_label(label: &str, is_hourly: bool) -> String {
    let trimmed = label.trim();
    if is_hourly {
        // e.g. "2026-12-11 08:00" -> "08:00", "08:00" -> "08:00"
        return trimmed.split_whitespace().find(|s| {
            let bytes = s.as_bytes();
            bytes.len() >= 5 && bytes[2] == b':' && bytes[..2].iter().all(u8::is_ascii_digit)
                && bytes[3..5].iter().all(u8::is_ascii_digit)
        }).and_then(|time| time.get(..5)).unwrap_or(trimmed).to_string();
    }
    // e.g. "2026-12-11" -> "12-11"
    if trimmed.len() == 10 && trimmed.as_bytes().get(4) == Some(&b'-') {
        return trimmed[5..].to_string();
    }
    trimmed.to_string()
}

fn grain_display_label(grain: Grain) -> &'static str {
    match grain {
        Grain::Hour => "按小时",
        Grain::Day => "按天",
        Grain::Week => "按周",
        Grain::Month => "按月",
        Grain::Auto => "自动粒度",
    }
}

fn logic_grain_display_label(grain: Granularity) -> &'static str {
    match grain {
        Granularity::Hour => "按小时",
        Granularity::Day => "按天",
        Granularity::Week => "按周",
        Granularity::Month => "按月",
        Granularity::Auto => "自动粒度",
    }
}

/// Builds a pure display model strictly from real Demo dataset or protocol `HistoryResult`
/// (never fabricates buckets when disconnected, loading, or empty).
pub fn build_overview_trend_model(
    demo_dataset: Option<&HistoryDataset>,
    live_result: Option<&HistoryResult>,
    is_connected: bool,
    overview_error: Option<&str>,
    range_label: &str,
    now_ms: i64,
) -> OverviewTrendModel {
    if let Some(ds) = demo_dataset {
        let is_hourly = ds.resolved_granularity == Granularity::Hour;
        let buckets: Vec<OverviewTrendBucket> = ds
            .trend_buckets
            .iter()
            .map(|b| OverviewTrendBucket {
                label: b.label.clone(),
                short_tick: short_tick_from_label(&b.label, is_hourly),
                rx: b.rx,
                tx: b.tx,
                availability: Availability::Complete,
                interval: None,
                future: false,
            })
            .collect();
        return OverviewTrendModel {
            range_label: range_label.to_string(),
            grain_label: logic_grain_display_label(ds.resolved_granularity),
            empty_message: buckets.is_empty().then(|| "当前时段无采集记录".to_string()),
            buckets,
            is_error: false,
        };
    }

    if !is_connected {
        return OverviewTrendModel {
            range_label: range_label.to_string(),
            grain_label: "—",
            buckets: Vec::new(),
            empty_message: Some("未连接服务，暂无趋势数据".to_string()),
            is_error: false,
        };
    }

    if let Some(err) = overview_error {
        return OverviewTrendModel {
            range_label: range_label.to_string(),
            grain_label: "—",
            buckets: Vec::new(),
            empty_message: Some(format!("趋势查询失败：{err}")),
            is_error: true,
        };
    }

    let Some(res) = live_result else {
        return OverviewTrendModel {
            range_label: range_label.to_string(),
            grain_label: "加载中",
            buckets: Vec::new(),
            empty_message: Some("正在加载趋势数据…".to_string()),
            is_error: false,
        };
    };

    let is_hourly = res.resolved_grain == Grain::Hour;
    let buckets: Vec<OverviewTrendBucket> = res
        .page
        .rows
        .iter()
        .map(|r| {
            let lbl = if r.local_label.trim().is_empty() {
                format!("{}", r.interval.start_ms)
            } else {
                r.local_label.clone()
            };
            OverviewTrendBucket {
                short_tick: short_tick_from_label(&lbl, is_hourly),
                label: lbl,
                rx: r.amount.bytes.rx,
                tx: r.amount.bytes.tx,
                availability: r.amount.availability,
                interval: Some(r.interval),
                future: now_ms > 0 && r.interval.start_ms > now_ms
                    && r.amount.availability == Availability::NoData,
            }
        })
        .collect();

    OverviewTrendModel {
        range_label: range_label.to_string(),
        grain_label: grain_display_label(res.resolved_grain),
        empty_message: buckets.is_empty().then(|| "当前时段无采集记录".to_string()),
        buckets,
        is_error: false,
    }
}

pub struct OverviewTrendHandlers<V: 'static> {
    pub on_hover: Rc<dyn Fn(&mut V, Option<usize>, &mut Context<V>)>,
    pub on_select: Rc<dyn Fn(&mut V, Option<usize>, &mut Context<V>)>,
    pub on_drill_bucket: Rc<dyn Fn(&mut V, OverviewTrendBucket, &mut Window, &mut Context<V>)>,
    pub on_jump_history: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_open_focus: Option<Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>>,
}

/// Renders the interactive Overview Period Trend panel (either compact dashboard card or Focus view).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub fn render_overview_trend_chart<V: 'static>(
    id_prefix: &'static str,
    model: OverviewTrendModel,
    view_state: &OverviewTrendViewState,
    size_base: SizeBase,
    pal: Palette,
    metrics: UiMetrics,
    compact: bool,
    cx: &mut Context<V>,
    handlers: OverviewTrendHandlers<V>,
) -> impl IntoElement {
    let bucket_count = model.buckets.len();
    let hovered_idx = view_state.hovered_idx.filter(|&i| i < bucket_count);
    let selected_idx = view_state.selected_idx.filter(|&i| i < bucket_count);

    let max_bytes = model
        .buckets
        .iter()
        .filter(|b| b.is_collected())
        .map(OverviewTrendBucket::total)
        .max()
        .unwrap_or(0);
    let y_axis = compute_nice_y_axis(max_bytes, size_base);
    let ceiling_bytes = y_axis.ceiling_bytes.max(1);

    let y_ticks_display = if compact {
        // 3 clean ticks (100%, 50%, 0) for compact card readability
        vec![
            y_axis.ticks[0].clone(),
            y_axis.ticks[2].clone(),
            y_axis.ticks[4].clone(),
        ]
    } else {
        y_axis.ticks.clone()
    };

    let labels: Vec<String> = model.buckets.iter().map(|b| b.short_tick.clone()).collect();
    let max_x_ticks = if compact { 5 } else { 10 };
    let x_ticks = compute_x_axis_ticks(&labels, max_x_ticks, false);

    let total = model
        .buckets
        .iter()
        .filter(|b| b.is_collected())
        .map(OverviewTrendBucket::total)
        .fold(0_u64, u64::saturating_add);
    let has_collected = model.buckets.iter().any(OverviewTrendBucket::is_collected);
    let readout_el = h_flex()
        .id(SharedString::from(format!("{id_prefix}-readout")))
        .test_support()
        .h(px(22.))
        .flex_shrink_0()
        .items_center()
        .justify_between()
        .gap_2()
        .text_size(TypeToken::Meta.rem())
        .text_color(pal.text_2)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .font(mono_font(cx))
                .child(if let Some(ix) = selected_idx {
                    let b = &model.buckets[ix];
                    if b.is_collected() {
                        format!("{} · {}", b.short_tick, fmt_size_compact(b.total(), size_base))
                    } else if b.future {
                        format!("{} · 尚未到达", b.short_tick)
                    } else {
                        format!("{} · 无采集记录", b.short_tick)
                    }
                } else if has_collected {
                    format!("累计 {}", fmt_size_compact(total, size_base))
                } else {
                    String::new()
                }),
        )
        .when_some(selected_idx, |el, ix| {
            let bucket = model.buckets[ix].clone();
            let drill = handlers.on_drill_bucket.clone();
            el.child(
                Button::new(SharedString::from(format!("{id_prefix}-drill-btn")))
                    .xsmall()
                    .ghost()
                    .compact()
                    .flex_shrink_0()
                    .text_color(pal.accent_text)
                    .label(format!("查看 {} →", bucket.short_tick))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        drill(this, bucket.clone(), window, cx);
                    })),
            )
        })
        .when(selected_idx.is_none(), |el| {
            el.child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(pal.up))
                            .child(div().text_color(pal.text_3).child("上传")),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(pal.down))
                            .child(div().text_color(pal.text_3).child("下载")),
                    ),
            )
        });

    let tip = hovered_idx.map(|ix| {
        let b = &model.buckets[ix];
        let bar_x_frac = (ix as f32 + 0.5) / bucket_count.max(1) as f32;
        let bar_y_frac = if b.is_collected() && b.total() > 0 {
            let h_frac = (b.total() as f64 / ceiling_bytes as f64).clamp(0.0, 1.0) as f32;
            (1.0 - h_frac).clamp(0.04, 0.56)
        } else {
            0.22
        };
        let prefer_right = bar_x_frac < 0.46;
        let (anchor, offset) = if prefer_right {
            (Anchor::TopLeft, point(px(12.), px(-4.)))
        } else {
            (Anchor::TopRight, point(px(-12.), px(-4.)))
        };
        let min_w = (164.0 * metrics.factor).round();

        let mut card = v_flex()
            .id(SharedString::from(format!("{id_prefix}-inspector")))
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
                    .child(clean_trend_display_label(&b.label)),
            );

        if b.is_collected() {
            for (arrow, label, value, color) in [
                ("↑", "上传", b.tx, pal.up),
                ("↓", "下载", b.rx, pal.down),
            ] {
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
                                .child(fmt_size(value, size_base)),
                        ),
                );
            }
            card = card.child(
                h_flex()
                    .pt_1()
                    .mt_0p5()
                    .border_t_1()
                    .border_color(pal.border)
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .whitespace_nowrap()
                    .child(
                        div()
                            .text_size(TypeToken::Meta.rem())
                            .text_color(pal.text_2)
                            .child("合计"),
                    )
                    .child(
                        div()
                            .font(mono_font(cx))
                            .text_size(TypeToken::BodyCompact.rem())
                            .font_weight(FontWeight::BOLD)
                            .text_color(pal.text_1)
                            .child(fmt_size(b.total(), size_base)),
                    ),
            );
        } else {
            card = card.child(
                div()
                    .text_size(TypeToken::Meta.rem())
                    .text_color(pal.text_3)
                    .whitespace_nowrap()
                    .child(match b.availability {
                        _ if b.future => "尚未到达",
                        Availability::Disabled => "采集已关闭",
                        Availability::NotApplicable => "此口径不适用",
                        _ => "无采集记录",
                    }),
            );
        }

        div()
            .absolute()
            .left(relative(bar_x_frac))
            .top(relative(bar_y_frac))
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
    let on_jump = handlers.on_jump_history.clone();
    let on_focus = handlers.on_open_focus.clone();

    let title_text = if model
        .range_label
        .chars()
        .last()
        .is_some_and(|c| c.is_ascii_alphanumeric())
    {
        format!("{} 趋势", model.range_label)
    } else {
        format!("{}趋势", model.range_label)
    };

    let header = h_flex()
        .justify_between()
        .items_center()
        .gap_2()
        .child(
            h_flex()
                .items_center()
                .gap_1p5()
                .flex_1()
                .min_w_0()
                .child(
                    card_title(title_text, pal)
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap(),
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
                        .text_size(TypeToken::Micro.rem())
                        .text_color(pal.text_2)
                        .whitespace_nowrap()
                        .child(model.grain_label),
                ),
        )
        .child(
            h_flex()
                .items_center()
                .gap_1()
                .flex_shrink_0()
                .when_some(on_focus, |el, cb_focus| {
                    el.child(
                        Button::new(SharedString::from(format!("{id_prefix}-focus-btn")))
                            .xsmall()
                            .ghost()
                            .compact()
                            .child(ui_icon(IconName::Maximize, 12.0, pal.text_2))
                            .tooltip("放大观察")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                cb_focus(this, window, cx);
                            })),
                    )
                })
                .child(
                    Button::new("ov-to-hist")
                        .xsmall()
                        .ghost()
                        .text_color(pal.accent_text)
                        .icon(IconName::Clock)
                        .label("历史")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            on_jump(this, window, cx);
                        })),
                ),
        );

    let plot_body = if let Some(msg) = model.empty_message {
        h_flex()
            .flex_1()
            .min_h(px(if compact { 104.0 } else { 240.0 }))
            .items_center()
            .justify_center()
            .text_size(TypeToken::BodyCompact.rem())
            .text_color(if model.is_error { pal.err } else { pal.text_3 })
            .child(msg)
            .into_any_element()
    } else {
        let plot_bounds = Rc::new(Cell::new(Bounds::<Pixels>::default()));
        let bounds_paint = plot_bounds.clone();
        let bounds_move = plot_bounds.clone();
        let bounds_click = plot_bounds.clone();

        let paint_buckets = Rc::new(model.buckets);
        let click_buckets = Rc::clone(&paint_buckets);
        let hovered_for_paint = view_state.hovered_idx;
        let selected_for_paint = selected_idx;

        let on_hover_move = handlers.on_hover.clone();
        let on_hover_leave = handlers.on_hover.clone();
        let on_select_click = handlers.on_select.clone();
        let on_drill_dbl = handlers.on_drill_bucket.clone();

        let y_axis_w = ((if compact { 50.0 } else { 62.0 }) * metrics.factor).round();

        v_flex()
            .flex_1()
            .min_h(px(if compact { 112.0 } else { 260.0 }))
            .gap_1()
            .child(
                h_flex()
                    .flex_1()
                    .min_h(px(if compact { 88.0 } else { 220.0 }))
                    .gap_1p5()
                    .child(
                        // Y-axis traffic unit labels
                        v_flex()
                            .w(px(y_axis_w))
                            .h_full()
                            .justify_between()
                            .items_end()
                            .pr_1()
                            .children(y_ticks_display.iter().map(|t| {
                                let lbl = if t.bytes == 0 {
                                    "0".to_string()
                                } else if compact {
                                    fmt_size_compact(t.bytes, size_base)
                                } else {
                                    t.label.clone()
                                };
                                div()
                                    .font(mono_font(cx))
                                    .text_size(TypeToken::Micro.rem())
                                    .line_height(px(12.))
                                    .text_color(pal.text_3)
                                    .whitespace_nowrap()
                                    .child(lbl)
                            })),
                    )
                    .child(
                        // Interactive plot canvas
                        div()
                            .id(SharedString::from(format!("{id_prefix}-canvas")))
                            .test_support()
                            .aria_label(format!(
                                "buckets={} max={} selected={:?}",
                                bucket_count, max_bytes, selected_idx
                            ))
                            .flex_1()
                            .h_full()
                            .relative()
                            .cursor_pointer()
                            .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
                                let b = bounds_move.get();
                                let w = f32::from(b.size.width);
                                if w <= 1.0 {
                                    return;
                                }
                                let rel_x = f32::from(ev.position.x) - f32::from(b.origin.x);
                                let hit = hit_test_trend_bucket(rel_x, w, bucket_count, false);
                                on_hover_move(this, hit, cx);
                            }))
                            .on_hover(cx.listener(move |this, entered: &bool, _, cx| {
                                if !*entered {
                                    on_hover_leave(this, None, cx);
                                }
                            }))
                            .on_click(cx.listener(
                                move |this, ev: &gpui_kit::ClickEvent, window, cx| {
                                    let b = bounds_click.get();
                                    let w = f32::from(b.size.width);
                                    if w <= 1.0 {
                                        return;
                                    }
                                    let rel_x = f32::from(ev.position().x) - f32::from(b.origin.x);
                                    let hit = hit_test_trend_bucket(rel_x, w, bucket_count, false);
                                    if let Some(ix) = hit {
                                        if ev.click_count() >= 2 {
                                            if let Some(bucket) = click_buckets.get(ix) {
                                                on_drill_dbl(this, bucket.clone(), window, cx);
                                            }
                                        } else {
                                            let next = if selected_idx == Some(ix) {
                                                None
                                            } else {
                                                Some(ix)
                                            };
                                            on_select_click(this, next, cx);
                                        }
                                    }
                                },
                            ))
                            .child(
                                canvas(
                                    move |bounds, _, _| {
                                        bounds_paint.set(bounds);
                                    },
                                    move |bounds, _, window, _| {
                                        let ox = f32::from(bounds.origin.x);
                                        let oy = f32::from(bounds.origin.y);
                                        let w = f32::from(bounds.size.width).max(1.0);
                                        let h = f32::from(bounds.size.height).max(1.0);

                                        // Horizontal gridlines matching Y ticks
                                        for t in &y_ticks_display {
                                            let y = oy + h * (1.0 - t.frac);
                                            let col = if t.frac <= 0.001 {
                                                pal.border_strong
                                            } else {
                                                pal.grid_line
                                            };
                                            window.paint_quad(fill(
                                                Bounds::new(
                                                    point(px(ox), px(y.min(oy + h - 1.0))),
                                                    size(px(w), px(1.0)),
                                                ),
                                                col,
                                            ));
                                        }

                                        let n = paint_buckets.len();
                                        if n == 0 {
                                            return;
                                        }
                                        let slot_w = w / n as f32;
                                        let gap = (slot_w * 0.22).clamp(1.5, 6.0);
                                        let bar_w = (slot_w - gap).max(2.0);
                                        let pad_x = (slot_w - bar_w) * 0.5;
                                        let plot_h = (h - 2.0).max(1.0);

                                        for (ix, bucket) in paint_buckets.iter().enumerate() {
                                            let slot_x = ox + ix as f32 * slot_w;
                                            let bx = slot_x + pad_x;
                                            let is_hov = hovered_for_paint == Some(ix);
                                            let is_sel = selected_for_paint == Some(ix);

                                            // Hover/Selection subtle vertical column highlight
                                            if is_hov || is_sel {
                                                let col_bg = if is_sel {
                                                    Hsla { a: 0.16, ..pal.accent }
                                                } else {
                                                    Hsla { a: 0.10, ..pal.text_2 }
                                                };
                                                window.paint_quad(fill(
                                                    Bounds::new(
                                                        point(px(slot_x), px(oy)),
                                                        size(px(slot_w), px(h)),
                                                    ),
                                                    col_bg,
                                                ));
                                            }

                                            if bucket.future {
                                                continue;
                                            }
                                            if !bucket.is_collected() {
                                                // Missing / NoData / Disabled: distinct subtle hatched-look slot + hollow bottom tick (NEVER looks like 0 or traffic)
                                                let miss_bg = if bucket.availability == Availability::Disabled {
                                                    Hsla { a: 0.09, ..pal.up }
                                                } else {
                                                    Hsla { a: 0.05, ..pal.text_3 }
                                                };
                                                window.paint_quad(fill(
                                                    Bounds::new(
                                                        point(px(bx), px(oy + 2.0)),
                                                        size(px(bar_w), px((plot_h - 4.0).max(2.0))),
                                                    ),
                                                    miss_bg,
                                                ));
                                                // Small dashed/dotted bottom indicator
                                                let dot_w = (bar_w * 0.5).max(2.0);
                                                window.paint_quad(fill(
                                                    Bounds::new(
                                                        point(px(bx + (bar_w - dot_w) * 0.5), px(oy + plot_h - 3.0)),
                                                        size(px(dot_w), px(2.0)),
                                                    ),
                                                    pal.border_strong,
                                                ));
                                                continue;
                                            }

                                            let tot = bucket.total();
                                            if tot == 0 {
                                                // Collected genuine 0 B: crisp thin baseline bar in muted primary color
                                                window.paint_quad(fill(
                                                    Bounds::new(
                                                        point(px(bx), px(oy + plot_h - 2.0)),
                                                        size(px(bar_w), px(2.0)),
                                                    ),
                                                    Hsla { a: 0.55, ..pal.text_3 },
                                                ));
                                                continue;
                                            }

                                            let total_h = ((tot as f64 / ceiling_bytes as f64) as f32 * plot_h)
                                                .clamp(3.0, plot_h);
                                            let rx_h = ((bucket.rx as f64 / tot as f64) as f32 * total_h).max(0.0);
                                            let tx_h = (total_h - rx_h).max(0.0);
                                            let top_y = oy + plot_h - total_h;
                                            let alpha = if is_hov || is_sel {
                                                1.0
                                            } else if hovered_for_paint.is_some() || selected_for_paint.is_some() {
                                                0.68
                                            } else {
                                                0.92
                                            };

                                            if tx_h >= 0.5 {
                                                window.paint_quad(fill(
                                                    Bounds::new(
                                                        point(px(bx), px(top_y)),
                                                        size(px(bar_w), px(tx_h)),
                                                    ),
                                                    Hsla { a: alpha, ..pal.up },
                                                ));
                                            }
                                            if rx_h >= 0.5 {
                                                window.paint_quad(fill(
                                                    Bounds::new(
                                                        point(px(bx), px(top_y + tx_h)),
                                                        size(px(bar_w), px(rx_h)),
                                                    ),
                                                    Hsla { a: alpha, ..pal.down },
                                                ));
                                            }
                                            if is_sel {
                                                window.paint_quad(fill(
                                                    Bounds::new(
                                                        point(px(bx), px((top_y - 2.0).max(oy))),
                                                        size(px(bar_w), px(2.0)),
                                                    ),
                                                    pal.accent,
                                                ));
                                            }
                                        }
                                    },
                                )
                                .size_full(),
                            )
                            .children(tip),
                    ),
            )
            // X-axis time ticks strictly positioned on the same plot area via `tick.frac`
            // (with soft boundary clamping so endpoints never overflow `[0, plot_width]`).
            .child({
                let ref_plot_w = if compact { 240.0 } else { 800.0 };
                let char_w = 6.4 * metrics.scale.factor();
                let x_placements = compute_x_axis_tick_placements(&x_ticks, ref_plot_w, char_w);
                h_flex()
                    .w_full()
                    .gap_1p5()
                    .items_center()
                    .child(div().w(px(y_axis_w)).flex_shrink_0())
                    .child(
                        div()
                            .id(SharedString::from(format!("{id_prefix}-x-axis")))
                            .test_support()
                            .aria_label(format!("{}", x_placements.len()))
                            .relative()
                            .flex_1()
                            .h(px(16.0))
                            .children(x_placements.into_iter().enumerate().map(|(ti, p)| {
                                let base = div()
                                    .id(SharedString::from(format!("{id_prefix}-x-tick-{ti}")))
                                    .test_support()
                                    .aria_label(format!(
                                        "idx={} frac={:.4} {}",
                                        p.index, p.frac, p.label
                                    ))
                                    .absolute()
                                    .top_0()
                                    .h_full()
                                    .w(px(p.box_width_px))
                                    .flex()
                                    .items_center()
                                    .font(mono_font(cx))
                                    .text_size(TypeToken::Micro.rem())
                                    .line_height(px(13.))
                                    .text_color(pal.text_3)
                                    .whitespace_nowrap()
                                    .child(p.label);
                                match p.anchor {
                                    TrendXTickAnchor::LeftEdge => base.left_0().justify_start(),
                                    TrendXTickAnchor::CenterAtFrac => base
                                        .left(relative(p.frac))
                                        .ml(px(-p.box_width_px * 0.5))
                                        .justify_center(),
                                    TrendXTickAnchor::RightEdge => base.right_0().justify_end(),
                                }
                            })),
                    )
            })
            .into_any_element()
    };

    panel_card(pal)
        .size_full()
        .px(px(metrics.card_pad_x))
        .py(px(metrics.card_pad_y))
        .gap(px(metrics.item_gap))
        .child(header)
        .child(readout_el)
        .child(plot_body)
}

#[allow(dead_code)]
pub fn _keep_scroll_import(_: &ScrollHandle) {}
