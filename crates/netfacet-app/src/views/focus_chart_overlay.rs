//! Full-workspace Focus Observation Overlay (`focus-chart-overlay`) for both the Live Waveform
//! (`30s..1h` extended windows, fine Y/X ticks, Y-axis mode / guide / sampling resolution toggles,
//! precision brush) and the Overview Period Trend chart.
//!
//! Returning via `← 返回` or `Esc` restores the parent page with ZERO loss of filters, scroll,
//! or window state.

use std::rc::Rc;

use gpui_kit::{
    Context, Entity, FontWeight, SharedString, TestSupportExt as _, Window,
    assets::IconName,
    component::{
        Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex, v_flex,
    },
    div, prelude::*, px,
};
use netfacet_view_logic::live_chart::YAxisMode;

use crate::{
    brand::ui_icon,
    state::{FocusChartKind, NetFacetViewModel, Preferences},
    theme::{Palette, TypeToken, UiMetrics, ui_font},
    views::{
        live_waveform_panel::LiveWaveformPanel,
        overview_trend_chart::{
            OverviewTrendHandlers, OverviewTrendModel, render_overview_trend_chart,
        },
        ui_kit::segmented_bar,
    },
};

pub struct FocusOverlayHandlers<V: 'static> {
    pub on_close: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_mutate_pref: Rc<dyn Fn(&mut V, Box<dyn FnOnce(&mut Preferences)>, &mut Window, &mut Context<V>)>,
    pub trend_handlers: OverviewTrendHandlers<V>,
}

const SUPPORTED_SAMPLE_INTERVALS_MS: &[(u32, &str)] = &[
    (250, "250ms"),
    (500, "500ms"),
    (1000, "1s"),
    (2000, "2s"),
];

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub fn render_focus_chart_overlay<V: 'static>(
    kind: FocusChartKind,
    vm: &NetFacetViewModel,
    scope_context_label: String,
    focus_wave_panel: &Entity<LiveWaveformPanel>,
    trend_model: OverviewTrendModel,
    pal: Palette,
    metrics: UiMetrics,
    cx: &mut Context<V>,
    handlers: FocusOverlayHandlers<V>,
) -> impl IntoElement {
    let on_close = handlers.on_close.clone();
    let title = match kind {
        FocusChartKind::LiveWaveform => "实时流量 · 聚焦观察",
        FocusChartKind::OverviewTrend => "周期趋势 · 聚焦观察",
    };

    v_flex()
        .id("focus-chart-overlay")
        .test_support()
        .aria_label(format!("{kind:?}"))
        .font(ui_font(cx))
        .absolute()
        .inset_0()
        .bg(pal.bg_canvas)
        .p(px(metrics.page_pad_x))
        .gap(px(metrics.section_gap))
        .on_scroll(|_, _, cx| {
            cx.stop_propagation();
        })
        // Compact Focus Top Bar
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .flex_wrap()
                .gap_2()
                .px_3()
                .py_2()
                .rounded(px(metrics.radius_lg))
                .bg(pal.bg_card)
                .border_1()
                .border_color(pal.border)
                .child(
                    h_flex()
                        .items_center()
                        .flex_wrap()
                        .min_w_0()
                        .gap_2()
                        .child(
                            Button::new("focus-chart-back-btn")
                                .small()
                                .ghost()
                                .flex_shrink_0()
                                .px_2p5()
                                .bg(pal.bg_card)
                                .border_1()
                                .border_color(pal.border_strong)
                                .text_color(pal.text_1)
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1()
                                        .whitespace_nowrap()
                                        .child(ui_icon(IconName::ArrowLeft, 13.0, pal.text_1))
                                        .child("返回概览"),
                                )
                                .tooltip("返回 (Esc)")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_close(this, window, cx);
                                })),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(TypeToken::SectionTitle.rem())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.text_1)
                                .whitespace_nowrap()
                                .child(title),
                        )
                        .child(
                            div()
                                .max_w(px(260.))
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .px_2()
                                .py(px(2.))
                                .rounded_full()
                                .bg(pal.bg_subtle)
                                .border_1()
                                .border_color(pal.border)
                                .text_size(TypeToken::Micro.rem())
                                .text_color(pal.text_2)
                                .child(scope_context_label),
                        ),
                )
                .when(kind == FocusChartKind::LiveWaveform, |el| {
                    let cb_lin = handlers.on_mutate_pref.clone();
                    let cb_log = handlers.on_mutate_pref.clone();
                    let cb_guides = handlers.on_mutate_pref.clone();
                    let cb_proxy = handlers.on_mutate_pref.clone();
                    let y_mode = vm.prefs.y_axis_mode;
                    let show_guides = vm.prefs.show_peak_mean_guides;
                    let overlay_proxy = vm.prefs.overlay_proxy;
                    let sample_ms = vm.prefs.sample_interval_ms;

                    el.child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .flex_wrap()
                            // Y-Axis Scale
                            .child(
                                segmented_bar(pal)
                                    .child(
                                        Button::new("focus-yaxis-linear")
                                            .xsmall()
                                            .ghost()
                                            .label("线性 Y 轴")
                                            .when(matches!(y_mode, YAxisMode::AutoLinear), |b| {
                                                b.primary()
                                            })
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                cb_lin(
                                                    this,
                                                    Box::new(|p| p.y_axis_mode = YAxisMode::AutoLinear),
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        Button::new("focus-yaxis-log")
                                            .xsmall()
                                            .ghost()
                                            .label("对数 Y 轴")
                                            .when(matches!(y_mode, YAxisMode::Log), |b| b.primary())
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                cb_log(
                                                    this,
                                                    Box::new(|p| p.y_axis_mode = YAxisMode::Log),
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    ),
                            )
                            // Sampling resolution (honest supported backend intervals; decoupled from display refresh)
                            .child(
                                segmented_bar(pal).children(
                                    SUPPORTED_SAMPLE_INTERVALS_MS.iter().copied().map(
                                        |(ms, lbl)| {
                                            let cb_ms = handlers.on_mutate_pref.clone();
                                            Button::new(SharedString::from(format!(
                                                "focus-sample-{ms}"
                                            )))
                                            .xsmall()
                                            .ghost()
                                            .label(lbl)
                                            .tooltip("采样间隔")
                                            .when(sample_ms == ms, |b| b.primary())
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                cb_ms(
                                                    this,
                                                    Box::new(move |p| p.sample_interval_ms = ms),
                                                    window,
                                                    cx,
                                                );
                                            }))
                                        },
                                    ),
                                ),
                            )
                            // Peak/Mean guide & Proxy overlay toggles
                            .child(
                                Button::new("focus-toggle-guides")
                                    .xsmall()
                                    .ghost()
                                    .border_1()
                                    .border_color(if show_guides {
                                        pal.accent
                                    } else {
                                        pal.border
                                    })
                                    .bg(if show_guides {
                                        pal.accent_soft
                                    } else {
                                        pal.bg_subtle
                                    })
                                    .text_color(if show_guides {
                                        pal.accent_text
                                    } else {
                                        pal.text_2
                                    })
                                    .label("均值参考线")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cb_guides(
                                            this,
                                            Box::new(|p| {
                                                p.show_peak_mean_guides = !p.show_peak_mean_guides
                                            }),
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("focus-toggle-proxy")
                                    .xsmall()
                                    .ghost()
                                    .border_1()
                                    .border_color(if overlay_proxy {
                                        pal.proxy
                                    } else {
                                        pal.border
                                    })
                                    .bg(if overlay_proxy {
                                        pal.proxy_soft
                                    } else {
                                        pal.bg_subtle
                                    })
                                    .text_color(if overlay_proxy {
                                        pal.proxy
                                    } else {
                                        pal.text_2
                                    })
                                    .label("叠加代理")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cb_proxy(
                                            this,
                                            Box::new(|p| p.overlay_proxy = !p.overlay_proxy),
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    )
                }),
        )
        // Main enlarged observation canvas
        .child(
            div()
                .flex_1()
                .min_h(px(360.))
                .w_full()
                .child(match kind {
                    FocusChartKind::LiveWaveform => focus_wave_panel.clone().into_any_element(),
                    FocusChartKind::OverviewTrend => render_overview_trend_chart(
                        "focus-trend",
                        trend_model,
                        &vm.view.overview_trend_view,
                        vm.prefs.size_base,
                        pal,
                        metrics,
                        false,
                        cx,
                        handlers.trend_handlers,
                    )
                    .into_any_element(),
                }),
        )
}
