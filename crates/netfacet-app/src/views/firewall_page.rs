//! Firewall management page wired to all 7 `firewall.*` protocol methods.
//!
//! Strictly separates:
//! - Pause/Resume rule management (`firewall.set_management`)
//! - Disable existing rules (`firewall.set_enabled` / `firewall.disable_all`)
//! - Delete rules in the `NetFacet` group only (`firewall.delete` / `firewall.delete_all`)
//!
//! No permanent red delete buttons on rows; edit / open location / delete live in row actions & Popover,
//! and every destructive action requires explicit confirmation.

use std::rc::Rc;

use gpui_kit::{
    ClipboardItem, Context, FontWeight, Hsla, TestSupportExt as _, Window,
    assets::IconName,
    component::{
        Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        popover::Popover,
        switch::Switch,
        tooltip::Tooltip,
        v_flex,
    },
    div, prelude::*, px,
};
use netfacet_protocol::{FirewallAction, FirewallRow, FirewallTarget, Id, SyncState};
use netfacet_view_logic::{
    format::clean_display_path,
    pages_logic::{
        firewall_action_label, firewall_direction_label, firewall_protocol_label,
        format_port_ranges, profile_mask_label, sync_state_label,
    },
};

use crate::{
    brand::ui_icon,
    state::{BackendMode, NetFacetViewModel},
    theme::{Palette, text_rem, ui_font},
    views::ui_kit::{
        action_btn_danger_outline, action_btn_secondary, panel_card, help_tip, notice_strip,
        page_title, popover_action_item, section_title, status_pill,
    },
};

pub struct FirewallHandlers<V: 'static> {
    pub on_set_management: Rc<dyn Fn(&mut V, bool, &mut Window, &mut Context<V>)>,
    pub on_toggle_rule: Rc<dyn Fn(&mut V, Id, bool, &mut Window, &mut Context<V>)>,
    pub on_new_rule: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_edit_rule: Rc<dyn Fn(&mut V, FirewallRow, &mut Window, &mut Context<V>)>,
    pub on_delete_rule: Rc<dyn Fn(&mut V, Id, String, &mut Window, &mut Context<V>)>,
    pub on_open_location: Rc<dyn Fn(&mut V, String, &mut Window, &mut Context<V>)>,
    pub on_disable_all: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_delete_all: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_refresh: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
}

pub fn render_firewall_page<V: 'static>(
    vm: &NetFacetViewModel,
    pal: Palette,
    cx: &mut Context<V>,
    handlers: FirewallHandlers<V>,
) -> impl IntoElement {
    let is_live = vm.data.mode == BackendMode::LiveService;
    let is_connected = vm.data.connection.is_connected();
    let can_manage = vm.data.connection.can_manage_machine();
    let mgmt_on = vm.data.firewall_management_enabled;

    let on_mgmt = handlers.on_set_management.clone();
    let on_new = handlers.on_new_rule.clone();
    let on_dis_all = handlers.on_disable_all.clone();
    let on_del_all = handlers.on_delete_all.clone();
    let on_refresh = handlers.on_refresh.clone();

    let status_notice: Option<(String, Hsla)> = if is_live && !is_connected {
        Some(("未连接到监控服务，无法读取或管理防火墙规则".into(), pal.up))
    } else if let Some(err) = vm.data.firewall_error.clone() {
        Some((format!("防火墙操作异常：{err}"), pal.err))
    } else if let Some(n) = vm.data.firewall_truncated_rows {
        Some((format!("仅显示前 {n} 条防火墙规则，请缩小筛选"), pal.up))
    } else if is_live && !can_manage {
        Some((
            "当前为只读模式：查看规则无需提权，修改、新建或删除规则时将请求管理员确认".into(),
            pal.accent_text,
        ))
    } else {
        None
    };

    let mgmt_pill = if mgmt_on {
        status_pill(
            "规则管理已启用",
            pal.ok,
            Hsla {
                a: 0.14,
                ..pal.ok
            },
        )
    } else {
        status_pill(
            "规则管理已暂停",
            pal.up,
            Hsla {
                a: 0.14,
                ..pal.up
            },
        )
    };

    let metrics = vm.prefs.metrics();
    v_flex()
        .size_full()
        .px(px(metrics.page_pad_x))
        .py(px(metrics.page_pad_y))
        .gap(px(metrics.section_gap))
        // page header + management switch + primary/secondary actions
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .flex_wrap()
                .gap_3()
                .child(
                    h_flex()
                        .gap_3()
                        .items_center()
                        .flex_wrap()
                        .child(page_title("防火墙", pal))
                        .child(help_tip(
                            "fw-help-tip",
                            "仅管理 Windows 防火墙「NetFacet」规则组；暂停规则管理、停用规则与删除规则三者彼此独立，不影响系统其他规则。",
                            pal,
                        ))
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    Switch::new("fw-mgmt-switch")
                                        .checked(mgmt_on)
                                        .on_change(cx.listener(move |this, val: &bool, window, cx| {
                                            on_mgmt(this, *val, window, cx);
                                        })),
                                )
                                .child(mgmt_pill),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .flex_wrap()
                        .child(
                            Button::new("fw-new-rule")
                                .small()
                                .primary()
                                .icon(IconName::Plus)
                                .label("新建规则")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_new(this, window, cx);
                                })),
                        )
                        .child(
                            action_btn_secondary("fw-disable-all", "停用全部", pal)
                                .disabled(vm.data.firewall_rules.is_empty())
                                .tooltip("停用 NetFacet 规则组内所有规则（保留规则定义）")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_dis_all(this, window, cx);
                                })),
                        )
                        .child(
                            action_btn_danger_outline("fw-delete-all", "删除全部", pal)
                                .disabled(vm.data.firewall_rules.is_empty())
                                .tooltip("永久删除 NetFacet 规则组内所有规则（不影响系统其他防火墙规则）")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_del_all(this, window, cx);
                                })),
                        )
                        .child(
                            action_btn_secondary("fw-refresh", "刷新", pal)
                                .icon(IconName::RefreshCw)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_refresh(this, window, cx);
                                })),
                        ),
                ),
        )
        .when_some(status_notice, |el, (msg, col)| {
            el.child(
                notice_strip(msg, col, pal)
                    .id("fw-status-notice")
                    .test_support(),
            )
        })
        // grouped rules card
        .child(
            panel_card(pal)
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .child(
                    h_flex()
                        .px_4()
                        .py_3()
                        .border_b_1()
                        .border_color(pal.border)
                        .justify_between()
                        .items_center()
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(ui_icon(IconName::Shield, 16.0, pal.accent_text))
                                .child(section_title("NetFacet 规则组", pal)),
                        )
                        .child({
                            let issue_cnt = vm
                                .data
                                .firewall_rules
                                .iter()
                                .filter(|r| {
                                    matches!(r.state, SyncState::Failed | SyncState::Drifted)
                                })
                                .count();
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .text_size(text_rem(13.))
                                        .text_color(pal.text_3)
                                        .child(format!("共 {} 条规则", vm.data.firewall_rules.len())),
                                )
                                .when(issue_cnt > 0, |el| {
                                    el.child(status_pill(
                                        format!("{issue_cnt} 条待同步"),
                                        pal.up,
                                        pal.up_fill,
                                    ))
                                })
                        }),
                )
                .child(
                    v_flex()
                        .id("fw-rules-list")
                        .test_support()
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .restrict_scroll_to_axis()
                        .when(vm.data.firewall_rules.is_empty(), |el| {
                            el.child(
                                v_flex()
                                    .flex_1()
                                    .py_12()
                                    .items_center()
                                    .justify_center()
                                    .gap_2()
                                    .child(ui_icon(IconName::ShieldCheck, 28.0, pal.text_3))
                                    .child(
                                        div()
                                            .text_size(text_rem(14.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(pal.text_2)
                                            .child(if vm.data.firewall_loading {
                                                "正在同步防火墙规则…"
                                            } else {
                                                "当前暂无防火墙规则"
                                            }),
                                    )
                                    .when(!vm.data.firewall_loading, |e| {
                                        e.child(
                                            div()
                                                .text_size(text_rem(13.))
                                                .text_color(pal.text_3)
                                                .child(if mgmt_on {
                                                    "点击右上角「新建规则」添加拦截或放行规则"
                                                } else {
                                                    "规则管理已暂停，开启后新规则将自动同步生效"
                                                }),
                                        )
                                    }),
                            )
                        })
                        .children(vm.data.firewall_rules.iter().enumerate().map(|(ix, r)| {
                            let is_last = ix + 1 == vm.data.firewall_rules.len();
                            let id = r.id;
                            let row_clone = r.clone();
                            let rule_name = r.desired.name.clone();
                            let cb_toggle = handlers.on_toggle_rule.clone();
                            let cb_edit = handlers.on_edit_rule.clone();
                            let cb_del = handlers.on_delete_rule.clone();
                            let cb_open = handlers.on_open_location.clone();
                            let entity_weak = cx.entity().downgrade();

                            let (target_kind, target_val, openable_path) = match &r.desired.target {
                                FirewallTarget::Path(p) => {
                                    ("程序路径", clean_display_path(p), Some(p.clone()))
                                }
                                FirewallTarget::PackageSid(s) => ("应用包标识", s.clone(), None),
                            };
                            let target_label = format!("{target_kind}：{target_val}");
                            let mut meta_parts = vec![
                                firewall_direction_label(r.desired.direction).to_string(),
                                firewall_protocol_label(r.desired.protocol).to_string(),
                                format!("网络：{}", profile_mask_label(r.desired.profile_mask)),
                            ];
                            if !r.desired.remote_ports.is_empty() {
                                meta_parts.push(format!(
                                    "远程端口：{}",
                                    format_port_ranges(&r.desired.remote_ports)
                                ));
                            }
                            if !r.desired.local_ports.is_empty() {
                                meta_parts.push(format!(
                                    "本地端口：{}",
                                    format_port_ranges(&r.desired.local_ports)
                                ));
                            }
                            if !r.desired.remote_cidrs.is_empty() {
                                meta_parts.push(format!(
                                    "远程网段：{}",
                                    r.desired.remote_cidrs.join(", ")
                                ));
                            }

                            let sync_col = match r.state {
                                SyncState::Applied => pal.ok,
                                SyncState::Pending => pal.text_2,
                                SyncState::Drifted => pal.up,
                                SyncState::Failed => pal.err,
                            };
                            let action_col = match r.desired.action {
                                FirewallAction::Block => pal.err,
                                FirewallAction::Allow => pal.ok,
                            };

                            let row_menu = Popover::new(("fw-more-pop", id as usize))
                                .anchor(gpui_kit::Anchor::TopRight)
                                .trigger(
                                    Button::new(("fw-more-btn", id as usize))
                                        .small()
                                        .ghost()
                                        .compact()
                                        .accessibility_label("更多操作")
                                        .child(ui_icon(IconName::Ellipsis, 14.0, pal.text_2))
                                        .tooltip("编辑 / 打开程序位置 / 删除"),
                                )
                                .content(move |_, _, cx| {
                                    let pop_weak = cx.entity().downgrade();
                                    let w_edit = entity_weak.clone();
                                    let w_del = entity_weak.clone();
                                    let w_open = entity_weak.clone();
                                    let r_edit = row_clone.clone();
                                    let n_del = rule_name.clone();
                                    let p_open = openable_path.clone();
                                    let cb_e = cb_edit.clone();
                                    let cb_d = cb_del.clone();
                                    let cb_o = cb_open.clone();
                                    let p1 = pop_weak.clone();
                                    let p2 = pop_weak.clone();
                                    let p3 = pop_weak;

                                    v_flex()
                                        .font(ui_font(cx))
                                        .w(super::ui_kit::menu_width::compact())
                                        .gap_0p5()
                                        .child(
                                            popover_action_item(
                                                ("fw-act-edit", id as usize),
                                                Some(IconName::Pencil),
                                                "编辑规则…",
                                                false,
                                                pal,
                                            )
                                            .on_click(move |_, window, cx| {
                                                let cb_i = cb_e.clone();
                                                let r_i = r_edit.clone();
                                                let _ = w_edit
                                                    .update(cx, |this, cx| cb_i(this, r_i, window, cx));
                                                let _ = p1.update(cx, |p, cx| p.dismiss(window, cx));
                                            }),
                                        )
                                        .when_some(p_open, |el, path_str| {
                                            el.child(
                                                popover_action_item(
                                                    ("fw-act-open", id as usize),
                                                    Some(IconName::FolderOpen),
                                                    "打开程序位置",
                                                    false,
                                                    pal,
                                                )
                                                .on_click(move |_, window, cx| {
                                                    let cb_i = cb_o.clone();
                                                    let p_i = path_str.clone();
                                                    let _ = w_open.update(cx, |this, cx| {
                                                        cb_i(this, p_i, window, cx)
                                                    });
                                                    let _ = p2.update(cx, |p, cx| p.dismiss(window, cx));
                                                }),
                                            )
                                        })
                                        .child(
                                            div()
                                                .my_0p5()
                                                .border_t_1()
                                                .border_color(pal.border),
                                        )
                                        .child(
                                            popover_action_item(
                                                ("fw-act-del", id as usize),
                                                Some(IconName::Trash),
                                                "删除规则…",
                                                true,
                                                pal,
                                            )
                                            .on_click(move |_, window, cx| {
                                                let cb_i = cb_d.clone();
                                                let n_i = n_del.clone();
                                                let _ = w_del.update(cx, |this, cx| {
                                                    cb_i(this, id, n_i, window, cx)
                                                });
                                                let _ = p3.update(cx, |p, cx| p.dismiss(window, cx));
                                            }),
                                        )
                                });

                            h_flex()
                                .id(("fw-row", id as usize))
                                .test_support()
                                .px_4()
                                .py_3()
                                .when(!is_last, |el| el.border_b_1().border_color(pal.border))
                                .hover(|s| s.bg(pal.bg_hover))
                                .justify_between()
                                .items_center()
                                .gap_4()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_1()
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .flex_wrap()
                                                .child(
                                                    div()
                                                        .px_2()
                                                        .py(px(2.))
                                                        .rounded(px(6.))
                                                        .bg(Hsla {
                                                            a: 0.13,
                                                            ..action_col
                                                        })
                                                        .text_size(text_rem(13.))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(action_col)
                                                        .child(firewall_action_label(r.desired.action)),
                                                )
                                                .child(
                                                    div()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(text_rem(15.))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(pal.text_1)
                                                        .child(r.desired.name.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .px_2()
                                                        .py(px(1.))
                                                        .rounded_full()
                                                        .bg(Hsla {
                                                            a: 0.12,
                                                            ..sync_col
                                                        })
                                                        .text_size(text_rem(13.))
                                                        .text_color(sync_col)
                                                        .child(sync_state_label(r.state)),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .min_w_0()
                                                .gap_1()
                                                .items_center()
                                                .child(
                                                    div()
                                                        .id(("fw-target-label", id as usize))
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(text_rem(13.5))
                                                        .text_color(pal.text_2)
                                                        .child(target_label.clone())
                                                        .tooltip(move |window, cx| {
                                                            Tooltip::new(target_label.clone()).build(window, cx)
                                                        }),
                                                )
                                                .child(
                                                    Button::new(("fw-copy-target", id as usize))
                                                        .ghost()
                                                        .compact()
                                                        .w(px(20.))
                                                        .h(px(20.))
                                                        .child(ui_icon(IconName::Copy, 12., pal.text_3))
                                                        .tooltip(format!("复制{target_kind}"))
                                                        .on_click(move |_, _, cx| {
                                                            cx.write_to_clipboard(ClipboardItem::new_string(target_val.clone()));
                                                        }),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .text_size(text_rem(13.))
                                                .text_color(pal.text_3)
                                                .child(meta_parts.join(" · ")),
                                        )
                                        .when_some(r.last_error.clone(), |el, err| {
                                            el.child(
                                                div()
                                                    .text_size(text_rem(13.))
                                                    .text_color(pal.err)
                                                    .child(format!("同步失败：{err}")),
                                            )
                                        }),
                                )
                                .child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .gap_2p5()
                                        .items_center()
                                        .child(
                                            Switch::new(("fw-sw", id as usize))
                                                .checked(r.desired.enabled)
                                                .on_change(cx.listener(
                                                    move |this, val: &bool, window, cx| {
                                                        cb_toggle(this, id, *val, window, cx);
                                                    },
                                                )),
                                        )
                                        .child(row_menu),
                                )
                        })),
                ),
        )
}
