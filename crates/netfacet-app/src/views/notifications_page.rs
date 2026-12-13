//! Notifications workspace wired to `notifications.list`, `notifications.mark_read`,
//! `notifications.dismiss`, `notifications.watch`, and real `NotificationsChanged` push events.

use std::rc::Rc;

use gpui_kit::{
    Context, FontWeight, Hsla, TestSupportExt as _, Window,
    assets::IconName,
    component::{
        Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex, v_flex,
    },
    div, prelude::*, px,
};
use netfacet_protocol::{Id, Level, NotificationKind, NotificationPayload, NotificationRow};
use netfacet_view_logic::pages_logic::{
    NotificationNavTarget, fmt_local_datetime, format_notification,
};

use crate::{
    brand::ui_icon,
    state::{BackendMode, NetFacetViewModel},
    theme::{Palette, text_rem},
    views::ui_kit::{
        action_btn_secondary, action_btn_subtle, panel_card, notice_strip, page_title,
        segmented_bar,
    },
};

pub struct NotificationsHandlers<V: 'static> {
    pub on_unread_only: Rc<dyn Fn(&mut V, bool, &mut Window, &mut Context<V>)>,
    pub on_kind_filter: Rc<dyn Fn(&mut V, Option<NotificationKind>, &mut Window, &mut Context<V>)>,
    pub on_mark_all_read: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_dismiss_all: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_toggle_read: Rc<dyn Fn(&mut V, Id, bool, &mut Window, &mut Context<V>)>,
    pub on_dismiss_one: Rc<dyn Fn(&mut V, Id, &mut Window, &mut Context<V>)>,
    pub on_toggle_expand: Rc<dyn Fn(&mut V, Id, &mut Window, &mut Context<V>)>,
    pub on_navigate:
        Rc<dyn Fn(&mut V, NotificationNavTarget, Option<NotificationRow>, &mut Window, &mut Context<V>)>,
}

pub fn render_notifications_page<V: 'static>(
    vm: &NetFacetViewModel,
    pal: Palette,
    cx: &mut Context<V>,
    handlers: NotificationsHandlers<V>,
) -> impl IntoElement {
    let is_live = vm.data.mode == BackendMode::LiveService;
    let is_connected = vm.data.connection.is_connected();

    let app_names = vm.data.app_names_map();
    let device_names = vm.data.device_names_map();
    let tz_offset_min = vm
        .data
        .history_timezone
        .as_ref()
        .and_then(|tz| tz.offset_minutes(vm.data.now_ms).ok())
        .unwrap_or(480);

    let filtered: Vec<&NotificationRow> = vm
        .data
        .notifications
        .iter()
        .filter(|n| !vm.query.notifications_unread_only || !n.read)
        .filter(|n| vm.query.notifications_kind.is_none_or(|k| n.kind == k))
        .collect();

    let on_unread = handlers.on_unread_only.clone();
    let on_unread2 = handlers.on_unread_only.clone();
    let on_mark_all = handlers.on_mark_all_read.clone();
    let on_dismiss_all = handlers.on_dismiss_all.clone();

    let kind_btn = |id: &'static str, lbl: &'static str, k: Option<NotificationKind>| {
        let active = vm.query.notifications_kind == k;
        let cb = handlers.on_kind_filter.clone();
        Button::new(id)
            .small()
            .ghost()
            .label(lbl)
            .when(active, |b| b.primary())
            .on_click(cx.listener(move |this, _, window, cx| cb(this, k, window, cx)))
    };

    let status_notice: Option<(String, Hsla)> = if is_live && !is_connected {
        Some(("未连接到监控服务，无法加载通知记录".into(), pal.up))
    } else if let Some(err) = vm.data.notifications_error.clone() {
        Some((format!("通知加载失败：{err}"), pal.err))
    } else if let Some(n) = vm.data.notifications_truncated_rows {
        Some((format!("仅显示前 {n} 条通知，请缩小筛选"), pal.up))
    } else {
        None
    };

    let metrics = vm.prefs.metrics();
    v_flex()
        .size_full()
        .px(px(metrics.page_pad_x))
        .py(px(metrics.page_pad_y))
        .gap(px(metrics.section_gap))
        // header
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .flex_wrap()
                .gap_3()
                .child(
                    h_flex()
                        .gap_2p5()
                        .items_center()
                        .child(page_title("通知", pal))
                        .child(
                            div()
                                .id("notif-unread-badge")
                                .test_support()
                                .px_2p5()
                                .py(px(3.))
                                .rounded_full()
                                .bg(if vm.data.unread_notifications > 0 {
                                    pal.accent_soft
                                } else {
                                    pal.bg_subtle
                                })
                                .text_size(text_rem(13.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if vm.data.unread_notifications > 0 {
                                    pal.accent_text
                                } else {
                                    pal.text_2
                                })
                                .child(format!("{} 条未读", vm.data.unread_notifications)),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            action_btn_secondary("notif-mark-all-read", "全部标为已读", pal)
                                .disabled(vm.data.unread_notifications == 0)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_mark_all(this, window, cx);
                                })),
                        )
                        .child(
                            action_btn_subtle("notif-dismiss-all", "清空全部", pal)
                                .icon(IconName::Trash)
                                .disabled(vm.data.notifications.is_empty())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_dismiss_all(this, window, cx);
                                })),
                        ),
                ),
        )
        // Filter segmented controls (wraps cleanly at narrow widths)
        .child(
            h_flex()
                .gap_2p5()
                .flex_wrap()
                .items_center()
                .child(
                    segmented_bar(pal)
                        .child(
                            Button::new("notif-filter-all")
                                .small()
                                .ghost()
                                .label("全部")
                                .when(!vm.query.notifications_unread_only, |b| b.primary())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_unread(this, false, window, cx);
                                })),
                        )
                        .child(
                            Button::new("notif-filter-unread")
                                .small()
                                .ghost()
                                .label("仅未读")
                                .when(vm.query.notifications_unread_only, |b| b.primary())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_unread2(this, true, window, cx);
                                })),
                        ),
                )
                .child(
                    segmented_bar(pal)
                        .flex_wrap()
                        .child(kind_btn("nk-all", "全部类型", None))
                        .child(kind_btn("nk-newapp", "新应用", Some(NotificationKind::NewApp)))
                        .child(kind_btn(
                            "nk-proxy",
                            "代理建议",
                            Some(NotificationKind::ProxySuggestion),
                        ))
                        .child(kind_btn(
                            "nk-limit",
                            "配额预警",
                            Some(NotificationKind::LimitWarning),
                        ))
                        .child(kind_btn(
                            "nk-limit-exc",
                            "配额超限",
                            Some(NotificationKind::LimitExceeded),
                        ))
                        .child(kind_btn(
                            "nk-dev",
                            "设备上线",
                            Some(NotificationKind::DeviceSeen),
                        ))
                        .child(kind_btn(
                            "nk-dev-miss",
                            "设备离线",
                            Some(NotificationKind::DeviceMissing),
                        ))
                        .child(kind_btn(
                            "nk-issue",
                            "采集异常",
                            Some(NotificationKind::CollectionIssue),
                        )),
                ),
        )
        .when_some(status_notice, |el, (msg, col)| {
            el.child(
                notice_strip(msg, col, pal)
                    .id("notif-status-notice")
                    .test_support(),
            )
        })
        // Notification cards list
        .child(
            v_flex()
                .id("notif-list")
                .test_support()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .restrict_scroll_to_axis()
                .gap_2p5()
                .when(filtered.is_empty(), |el| {
                    let has_filters = vm.query.notifications_unread_only
                        || vm.query.notifications_kind.is_some();
                    let is_filtered_empty = !vm.data.notifications.is_empty() && has_filters;
                    let cb_reset_unread = handlers.on_unread_only.clone();
                    let cb_reset_kind = handlers.on_kind_filter.clone();
                    el.child(
                        panel_card(pal)
                            .flex_1()
                            .min_h(px(240.))
                            .py_12()
                            .items_center()
                            .justify_center()
                            .gap_2()
                            .child(ui_icon(IconName::Bell, 28.0, pal.text_3))
                            .child(
                                div()
                                    .text_size(text_rem(14.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(pal.text_2)
                                    .child(if vm.data.notifications_loading {
                                        "正在加载通知记录…"
                                    } else if is_filtered_empty {
                                        "当前筛选条件下无匹配通知"
                                    } else {
                                        "暂无通知记录"
                                    }),
                            )
                            .when(!vm.data.notifications_loading && !is_filtered_empty, |e| {
                                e.child(
                                    div()
                                        .text_size(text_rem(13.))
                                        .text_color(pal.text_3)
                                        .child("新应用联网、配额预警、设备变动与采集异常会汇总在此"),
                                )
                            })
                            .when(is_filtered_empty, |e| {
                                e.child(
                                    action_btn_secondary("notif-reset-filters", "显示全部通知", pal)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            cb_reset_unread(this, false, window, cx);
                                            cb_reset_kind(this, None, window, cx);
                                        })),
                                )
                            }),
                    )
                })
                .children(filtered.into_iter().map(|n| {
                    let id = n.id;
                    let read = n.read;
                    let expanded = vm.view.expanded_notifications.contains(&id);
                    let fmt = format_notification(n, &app_names, &device_names, vm.prefs.size_base);
                    let level_col = match n.level {
                        Level::Error => pal.err,
                        Level::Warning => pal.up,
                        Level::Info => pal.accent,
                    };
                    let time_str = if n.occurrences > 1 && n.first_ms != n.last_ms {
                        format!(
                            "首次 {} · 最近 {}",
                            fmt_local_datetime(n.first_ms, tz_offset_min),
                            fmt_local_datetime(n.last_ms, tz_offset_min)
                        )
                    } else {
                        fmt_local_datetime(n.last_ms, tz_offset_min)
                    };

                    let cb_exp = handlers.on_toggle_expand.clone();
                    let cb_read = handlers.on_toggle_read.clone();
                    let cb_dis = handlers.on_dismiss_one.clone();
                    let cb_nav = handlers.on_navigate.clone();
                    let nav_target = fmt.nav_target.clone();
                    let row_clone = n.clone();
                    let nav_lbl = match &n.payload {
                        NotificationPayload::ProxySuggestion { .. } => "按建议配置规则",
                        NotificationPayload::App { .. } => "查看应用",
                        NotificationPayload::Device { .. } => "查看设备",
                        NotificationPayload::Limit { .. } => "查看历史/限额",
                        NotificationPayload::CollectionIssue { .. } => "查看诊断",
                    };

                    panel_card(pal)
                        .id(("notif-row", id as usize))
                        .test_support()
                        .px_4()
                        .py_3p5()
                        .when(!read, |el| el.border_l_4().border_color(level_col))
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .flex_wrap()
                                .gap_3()
                                .child(
                                    v_flex()
                                        .id(("notif-body", id as usize))
                                        .test_support()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_1()
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            cb_exp(this, id, window, cx);
                                        }))
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .flex_wrap()
                                                .when(!read, |el| {
                                                    el.child(
                                                        div()
                                                            .w(px(8.))
                                                            .h(px(8.))
                                                            .rounded_full()
                                                            .bg(level_col),
                                                    )
                                                })
                                                .child(
                                                    div()
                                                        .text_size(text_rem(15.))
                                                        .font_weight(if read {
                                                            FontWeight::NORMAL
                                                        } else {
                                                            FontWeight::SEMIBOLD
                                                        })
                                                        .text_color(if read {
                                                            pal.text_2
                                                        } else {
                                                            pal.text_1
                                                        })
                                                        .child(fmt.title),
                                                )
                                                .child(
                                                    div()
                                                        .px_2()
                                                        .py(px(2.))
                                                        .rounded(px(6.))
                                                        .bg(pal.bg_subtle)
                                                        .text_size(text_rem(12.5))
                                                        .text_color(pal.text_2)
                                                        .child(fmt.kind_label),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_size(text_rem(14.))
                                                .text_color(pal.text_2)
                                                .child(if expanded {
                                                    fmt.detail
                                                } else {
                                                    fmt.summary
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_size(text_rem(13.))
                                                .text_color(pal.text_3)
                                                .child(time_str),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .gap_1p5()
                                        .items_center()
                                        .flex_wrap()
                                        .child(
                                            action_btn_subtle(("notif-nav", id as usize), nav_lbl, pal)
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    cb_nav(
                                                        this,
                                                        nav_target.clone(),
                                                        Some(row_clone.clone()),
                                                        window,
                                                        cx,
                                                    );
                                                })),
                                        )
                                        .child(
                                            Button::new(("notif-toggle-read", id as usize))
                                                .small()
                                                .ghost()
                                                .label(if read { "标为未读" } else { "标为已读" })
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    cb_read(this, id, !read, window, cx);
                                                })),
                                        )
                                        .child(
                                            Button::new(("notif-dismiss", id as usize))
                                                .small()
                                                .ghost()
                                                .label("忽略")
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    cb_dis(this, id, window, cx);
                                                })),
                                        ),
                                ),
                        )
                })),
        )
}
