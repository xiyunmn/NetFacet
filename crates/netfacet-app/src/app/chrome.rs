//! Window navigation rail and status bar.
use crate::NetFacetApp;
use crate::brand::ui_icon;
use crate::pipe_client::ServiceConnectionState;
use crate::state::{BackendMode, NavTab, current_service_today_day};
use crate::theme::{Palette, TypeToken, text_rem};
use crate::views::ui_kit::nav_icon_for_tab;
use crate::views::ui_kit::status_pill;
use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{Context, FontWeight, div, px};
use netfacet_protocol::{Availability, Direction, NetworkSelection, Scope};
use netfacet_view_logic::format::{fmt_rate, fmt_size};
use netfacet_view_logic::history_nav::{Granularity, HistoryDataset, HistoryDatasetQuery};
use std::time::Duration;

impl NetFacetApp {
    pub(crate) fn render_service_status(
        &self,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::AnyElement> {
        let conn_chip = match (
            &self.vm.data.mode,
            &self.vm.data.connection,
            self.show_demo_badge,
        ) {
            (BackendMode::DemoMock, _, true) => Some(("演示模式", pal.up, pal.up_fill)),
            (BackendMode::LiveService, ServiceConnectionState::Connecting, _) => {
                Some(("连接中…", pal.text_2, pal.bg_subtle))
            }
            (BackendMode::LiveService, ServiceConnectionState::Connected(info), _) => {
                if info.permissions.manage_machine {
                    Some(("运行中 · 管理员", pal.ok, pal.ok_soft))
                } else {
                    Some(("运行中", pal.ok, pal.ok_soft))
                }
            }
            (BackendMode::LiveService, ServiceConnectionState::Disconnected { .. }, _) => {
                Some(("未连接服务", pal.err, pal.err_soft))
            }
            _ => None,
        };

        let diag_svc_ver = match &self.vm.data.connection {
            ServiceConnectionState::Connected(info) => format!("v{}", info.service_version),
            ServiceConnectionState::Connecting => "正在连接…".into(),
            ServiceConnectionState::Disconnected { .. } => "未连接".into(),
            ServiceConnectionState::DemoMode => "演示模式".into(),
        };
        let diag_tz = match &self.vm.data.connection {
            ServiceConnectionState::Connected(info) => info.history_time_zone.clone(),
            _ => "—".into(),
        };
        let diag_perm = match &self.vm.data.connection {
            ServiceConnectionState::Connected(info) if info.permissions.manage_machine => {
                "管理员权限（可直接修改系统设置）"
            }
            ServiceConnectionState::Connected(_) => "标准权限（修改系统项时按需弹出 UAC 确认）",
            ServiceConnectionState::DemoMode => "演示模式（隔离数据，不影响系统）",
            _ => "未连接后台服务",
        };
        let diag_can_reconnect = self.vm.data.mode == BackendMode::LiveService
            && !self.vm.data.connection.is_connected();
        let weak_diag = cx.entity().downgrade();

        conn_chip
            .map(|(lbl, fg, bg)| {
                Popover::new("titlebar-diag-popover")
                    .trigger(
                        Button::new("connection-status-chip")
                            .ghost()
                            .compact()
                            .rounded_full()
                            .bg(bg)
                            .child(status_pill(lbl, fg, bg)),
                    )
                    .content(move |_, _, cx| {
                        let pop_weak = cx.entity().downgrade();
                        let w_rec = weak_diag.clone();
                        let w_set = weak_diag.clone();
                        v_flex()
                            .w(px(320.))
                            .p_1()
                            .gap_2p5()
                            .child(
                                div()
                                    .text_size(text_rem(15.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text_1)
                                    .child("服务状态概览"),
                            )
                            .child(
                                v_flex()
                                    .gap_1p5()
                                    .p_2p5()
                                    .rounded(px(8.))
                                    .bg(pal.bg_subtle)
                                    .border_1()
                                    .border_color(pal.border)
                                    .text_size(text_rem(13.5))
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .child(div().text_color(pal.text_3).child("后台服务"))
                                            .child(
                                                div()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(pal.text_1)
                                                    .child(diag_svc_ver.clone()),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .child(div().text_color(pal.text_3).child("历史时区"))
                                            .child(
                                                div().text_color(pal.text_1).child(diag_tz.clone()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .pt_1()
                                            .border_t_1()
                                            .border_color(pal.border)
                                            .text_size(text_rem(13.))
                                            .text_color(pal.text_2)
                                            .child(diag_perm),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .justify_end()
                                    .gap_2()
                                    .when(diag_can_reconnect, |el| {
                                        let w = w_rec.clone();
                                        let pw = pop_weak.clone();
                                        el.child(
                                            Button::new("diag-pop-reconnect")
                                                .small()
                                                .primary()
                                                .label("重新连接")
                                                .on_click(move |_, window, cx| {
                                                    let _ = w.update(cx, |this, cx| {
                                                        this.reconnect_service(cx);
                                                    });
                                                    let _ = pw
                                                        .update(cx, |p, cx| p.dismiss(window, cx));
                                                }),
                                        )
                                    })
                                    .child(
                                        Button::new("diag-pop-settings")
                                            .small()
                                            .ghost()
                                            .border_1()
                                            .border_color(pal.border)
                                            .label("前往系统设置")
                                            .on_click(move |_, window, cx| {
                                                let _ = w_set.update(cx, |this, cx| {
                                                    if this.vm.view.active_tab != NavTab::Settings {
                                                        let lbl = this
                                                            .vm
                                                            .view
                                                            .active_tab
                                                            .label()
                                                            .to_string();
                                                        this.push_quick_return(lbl);
                                                        this.switch_tab_internal(
                                                            NavTab::Settings,
                                                            true,
                                                            cx,
                                                        );
                                                    }
                                                });
                                                let _ = pop_weak
                                                    .update(cx, |p, cx| p.dismiss(window, cx));
                                            }),
                                    ),
                            )
                    })
            })
            .map(IntoElement::into_any_element)
    }

    pub(crate) fn render_sidebar(&self, pal: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_kit::{Animation, AnimationExt as _};
        let metrics = self.vm.prefs.metrics();
        let rail = self.vm.view.sidebar_collapsed;
        let width = if rail {
            54.0
        } else {
            self.vm.view.sidebar_width
        };
        let nav_button = |tab: NavTab| {
            let active = self.vm.view.active_tab == tab;
            let icon_name = nav_icon_for_tab(tab);
            let unread = if tab == NavTab::Notifications {
                self.vm.data.unread_notifications
            } else {
                0
            };
            let icon_color = if active { pal.accent } else { pal.text_2 };
            let text_color = if active { pal.accent_text } else { pal.text_2 };
            let hover_bg = if pal.is_dark {
                gpui_kit::Hsla {
                    a: 0.45,
                    ..pal.bg_hover
                }
            } else {
                gpui_kit::Hsla {
                    a: 0.55,
                    ..pal.bg_hover
                }
            };

            div()
                .id(("nav-tab", tab as usize))
                .test_support()
                .aria_label(tab.label())
                .relative()
                .w_full()
                .h(px(metrics.nav_item_h))
                .px(if rail { px(0.) } else { px(10.) })
                .rounded(px(metrics.radius))
                .cursor_pointer()
                .flex()
                .items_center()
                .when(rail, |el| el.justify_center())
                .when(!rail, |el| el.justify_start().gap_2())
                .when(active, |el| el.bg(pal.bg_selected))
                .when(!active, |el| el.hover(move |s| s.bg(hover_bg)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.switch_tab(tab, cx);
                }))
                .when(active, |el| {
                    el.child(
                        div()
                            .absolute()
                            .left(px(0.))
                            .top(px(7.))
                            .bottom(px(7.))
                            .w(px(3.))
                            .rounded_full()
                            .bg(pal.accent)
                            .with_animation(
                                ("nav-focus", tab as usize),
                                Animation::new(Duration::from_millis(120)),
                                |bar, progress| {
                                    let padding = px(7. + 5. * (1. - progress).powi(3));
                                    bar.top(padding).bottom(padding)
                                },
                            ),
                    )
                })
                .child(ui_icon(icon_name, 16.0, icon_color))
                .when(!rail, |el| {
                    el.child(
                        div()
                            .flex_1()
                            .text_size(TypeToken::Body.rem())
                            .line_height(TypeToken::Body.line_height_rem())
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(text_color)
                            .child(tab.label()),
                    )
                })
                .when(!rail && unread > 0, |el| {
                    el.child(
                        div()
                            .px_1p5()
                            .py(px(1.))
                            .rounded_full()
                            .bg(pal.accent_soft)
                            .text_size(TypeToken::Micro.rem())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.accent_text)
                            .child(unread.to_string()),
                    )
                })
        };

        v_flex()
            .w(px(width))
            .h_full()
            .bg(pal.bg_sidebar)
            .px(if rail { px(6.) } else { px(8.) })
            .py_1p5()
            .justify_between()
            .child(
                v_flex()
                    .gap(px(2.))
                    .child(
                        h_flex()
                            .when(rail, |el| el.justify_center())
                            .when(!rail, |el| el.justify_between().px_1())
                            .pb_1()
                            .items_center()
                            .when(!rail, |el| {
                                el.child(
                                    div()
                                        .text_size(TypeToken::Micro.rem())
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(pal.text_3)
                                        .child("监控视图"),
                                )
                            })
                            .child(
                                Button::new("sidebar-collapse")
                                    .xsmall()
                                    .ghost()
                                    .compact()
                                    .child(ui_icon(
                                        if rail {
                                            IconName::PanelLeftOpen
                                        } else {
                                            IconName::PanelLeftClose
                                        },
                                        15.0,
                                        pal.text_2,
                                    ))
                                    .tooltip(if rail {
                                        "展开导航侧栏"
                                    } else {
                                        "折叠导航侧栏"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.vm.view.sidebar_collapsed =
                                            !this.vm.view.sidebar_collapsed;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .children(NavTab::TOP.into_iter().map(nav_button)),
            )
            .child(
                v_flex()
                    .gap(px(2.))
                    .children(NavTab::BOTTOM.into_iter().map(nav_button)),
            )
    }

    pub(crate) fn render_status_bar(
        &self,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let metrics = self.vm.prefs.metrics();
        let app_version = env!("CARGO_PKG_VERSION");
        let (priv_label, priv_color, priv_bg) = match (&self.vm.data.mode, &self.vm.data.connection)
        {
            (BackendMode::DemoMock, _) | (_, ServiceConnectionState::DemoMode) => {
                ("演示模式", pal.up, pal.up_fill)
            }
            (BackendMode::LiveService, ServiceConnectionState::Connected(info)) => {
                if info.permissions.manage_machine {
                    ("管理员模式", pal.ok, pal.ok_soft)
                } else {
                    ("标准权限 · 按需确认", pal.accent_text, pal.accent_soft)
                }
            }
            (BackendMode::LiveService, ServiceConnectionState::Connecting) => {
                ("正在连接服务", pal.text_2, pal.bg_subtle)
            }
            (BackendMode::LiveService, ServiceConnectionState::Disconnected { .. }) => {
                ("服务未连接", pal.err, pal.err_soft)
            }
        };
        let sample = self.vm.data.live_ring.back().filter(|s| {
            s.available
                && (self.vm.data.mode == BackendMode::DemoMock
                    || (self.vm.data.connection.is_connected()
                        && matches!(
                            self.vm.data.live_latest_availability,
                            Some(Availability::Complete | Availability::Partial)
                        )))
        });
        let speed = |v: Option<f64>| {
            v.map(|n| fmt_rate(n, self.vm.prefs.rate_unit))
                .unwrap_or_else(|| "—".into())
        };
        let today = if self.vm.data.mode == BackendMode::DemoMock {
            let day = current_service_today_day(&self.vm).unwrap_or(self.vm.query.history_to_day);
            let q = HistoryDatasetQuery {
                from_day: day,
                to_day: day,
                exact_hours: None,
                daily_window: None,
                scope: Scope::App,
                direction: Direction::Total,
                networks: &NetworkSelection::AllEligible {},
                granularity: Granularity::Day,
                week_start: self.vm.prefs.week_start,
                drill_app_id: None,
            };
            let data = HistoryDataset::build(&q, &self.vm.data.apps, &self.vm.data.networks);
            fmt_size(
                data.total_rx.saturating_add(data.total_tx),
                self.vm.prefs.size_base,
            )
        } else {
            self.overview
                .today_status()
                .filter(|(range, scope, _)| {
                    *scope == Scope::App
                        && self.vm.data.connection.is_connected()
                        && range.start_ms <= self.vm.data.now_ms
                        && self.vm.data.now_ms < range.end_ms
                })
                .map(|(_, _, total)| fmt_size(total, self.vm.prefs.size_base))
                .unwrap_or_else(|| "—".into())
        };

        h_flex()
            .id("netfacet-statusbar")
            .w_full()
            .h(px((24.0 * metrics.factor).round().clamp(22.0, 31.0)))
            .px_3()
            .bg(pal.bg_chrome)
            .border_t_1()
            .border_color(pal.border)
            .justify_between()
            .items_center()
            .gap_3()
            .text_size(TypeToken::Meta.rem())
            .text_color(pal.text_2)
            .child(
                h_flex()
                    .gap_2p5()
                    .items_center()
                    .whitespace_nowrap()
                    .child(
                        div()
                            .id("status-up")
                            .test_support()
                            .font(crate::theme::mono_font(cx))
                            .min_w(px(73. * metrics.factor))
                            .text_color(pal.up)
                            .child(format!("↑ {}", speed(sample.map(|s| s.up_bps)))),
                    )
                    .child(
                        div()
                            .id("status-down")
                            .test_support()
                            .font(crate::theme::mono_font(cx))
                            .min_w(px(73. * metrics.factor))
                            .text_color(pal.down)
                            .child(format!("↓ {}", speed(sample.map(|s| s.down_bps)))),
                    )
                    .child(div().h(px(13.)).w(px(1.)).bg(pal.border_strong))
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(div().text_color(pal.text_2).child("今日累计"))
                            .child(
                                div()
                                    .id("status-today")
                                    .test_support()
                                    .text_color(pal.text_1)
                                    .font(crate::theme::mono_font(cx))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(today),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .id("statusbar-priv-chip")
                            .px_2()
                            .py(px(1.))
                            .rounded_full()
                            .bg(priv_bg)
                            .text_size(TypeToken::Micro.rem())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(priv_color)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.vm.view.active_tab != NavTab::Settings {
                                    let lbl = this.vm.view.active_tab.label().to_string();
                                    this.push_quick_return(lbl);
                                    this.switch_tab_internal(NavTab::Settings, true, cx);
                                }
                            }))
                            .child(priv_label),
                    )
                    .child(
                        div()
                            .text_color(pal.text_3)
                            .child(format!("v{app_version}")),
                    ),
            )
    }
}
