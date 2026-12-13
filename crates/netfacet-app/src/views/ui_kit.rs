//! shared visual primitives, compact typography helpers,
//! lightweight copy affordances, floating quick-return pill, and reusable Calendar-only Date Range
//! Selector (`Popover` + GPUI Kit 2-month `Calendar`).

use std::rc::Rc;

use gpui_kit::{
    Anchor, AnyElement, App, ClipboardItem, Context, Div, Entity, FontWeight, Hsla, SharedString,
    TestSupportExt as _, Window,
    assets::IconName,
    component::{
        Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        calendar::{Calendar, CalendarState, Date as KitDate},
        h_flex,
        input::{Input, InputState},
        popover::Popover,
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
    prelude::*,
    px,
};
use jiff::civil;
use netfacet_protocol::{AdapterClass, Id, NetworkIdentity, NetworkRow, NetworkSelection, Scope};
use netfacet_view_logic::{
    date_range::format_yyyymmdd,
    history_nav::{
        WeekStart, add_days, days_in_month, is_network_eligible_for_scope, ymd_to_yyyymmdd,
        yyyymmdd_to_ymd,
    },
};

use crate::{
    brand::ui_icon,
    state::{DateSelection, NavTab, PeriodPreset, QuickReturnContext},
    theme::{Palette, TypeToken, text_rem, ui_font},
    views::history_page::{all_networks_label_for_scope, scope_label},
};

pub mod menu_width {
    use crate::theme::text_rem;
    use gpui_kit::Rems;

    pub fn compact() -> Rems { text_rem(142.) }
    pub fn standard() -> Rems { text_rem(162.) }
    pub fn extended() -> Rems { text_rem(202.) }
    pub fn form() -> Rems { text_rem(222.) }
    pub fn suggestions() -> Rems { text_rem(270.) }
    pub const NETWORK: f32 = 310.;
}

pub fn search_input(state: &Entity<InputState>, id: &'static str) -> Input {
    Input::new(state)
        .id(id)
        .small()
        .prefix(gpui_kit::component::Icon::new(IconName::Search).size(px(15.)))
        .cleanable(true)
}

/// Returns the Lucide `IconName` corresponding to each top-level navigation page.
pub fn nav_icon_for_tab(tab: NavTab) -> IconName {
    match tab {
        NavTab::Overview => IconName::LayoutDashboard,
        NavTab::Apps => IconName::Layers,
        NavTab::History => IconName::ChartLine,
        NavTab::Connections => IconName::Globe,
        NavTab::Firewall => IconName::Shield,
        NavTab::Devices => IconName::Monitor,
        NavTab::Notifications => IconName::Bell,
        NavTab::Settings => IconName::Settings,
        NavTab::About => IconName::Info,
    }
}

/// Compact page title (`15.5px` base semibold, descender-safe line height).
pub fn page_title(text: impl Into<SharedString>, pal: Palette) -> Div {
    div()
        .text_size(TypeToken::PageTitle.rem())
        .line_height(TypeToken::PageTitle.line_height_rem())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(pal.text_1)
        .child(text.into())
}

/// Compact section title (`13.5px` base semibold, descender-safe line height).
pub fn section_title(text: impl Into<SharedString>, pal: Palette) -> Div {
    div()
        .text_size(TypeToken::SectionTitle.rem())
        .line_height(TypeToken::SectionTitle.line_height_rem())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(pal.text_1)
        .child(text.into())
}

/// Card header title (`12.5px` base semibold, descender-safe line height).
pub fn card_title(text: impl Into<SharedString>, pal: Palette) -> Div {
    div()
        .text_size(TypeToken::CardTitle.rem())
        .line_height(TypeToken::CardTitle.line_height_rem())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(pal.text_1)
        .child(text.into())
}

/// Elevated rounded card container matching (`bg_card` + `1px border` + `8px radius`).
pub fn panel_card(pal: Palette) -> Div {
    v_flex()
        .bg(pal.bg_card)
        .border_1()
        .border_color(pal.border)
        .rounded(px(8.))
}

/// Compact segmented control wrapper (`bg_subtle` + `1px border` + `6px radius`).
pub fn segmented_bar(pal: Palette) -> Div {
    h_flex()
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(6.))
        .bg(pal.bg_subtle)
        .border_1()
        .border_color(pal.border)
        .items_center()
}

/// Compact `?` hover tooltip badge used sparingly ONLY when concise domain clarification is needed.
pub fn help_tip(id: &'static str, tooltip_text: &'static str, pal: Palette) -> impl IntoElement {
    Button::new(id)
        .ghost()
        .compact()
        .w(px(18.))
        .h(px(18.))
        .rounded_full()
        .border_1()
        .border_color(pal.border_strong)
        .text_size(TypeToken::Micro.rem())
        .text_color(pal.text_3)
        .label("?")
        .tooltip(tooltip_text)
}

/// Lightweight inline copy button (18x18 ghost icon, writes cleanly to GPUI clipboard without visual clutter).
pub fn copy_icon_btn<V: 'static>(
    id: impl Into<gpui_kit::ElementId>,
    tooltip_text: impl Into<SharedString>,
    value_to_copy: String,
    feedback_label: String,
    pal: Palette,
    cx: &Context<V>,
    on_copied: Rc<dyn Fn(&mut V, String, &mut Context<V>)>,
) -> impl IntoElement {
    Button::new(id)
        .ghost()
        .compact()
        .w(px(20.))
        .h(px(20.))
        .rounded(px(4.))
        .child(ui_icon(IconName::Copy, 12.0, pal.text_3))
        .tooltip(tooltip_text.into())
        .on_click(cx.listener(move |this, _, _window, cx| {
            cx.stop_propagation();
            cx.write_to_clipboard(ClipboardItem::new_string(value_to_copy.clone()));
            on_copied(this, feedback_label.clone(), cx);
        }))
}

/// Temporary, non-draggable title bar action shown only after a quick jump.
pub fn render_quick_return_pill<V: 'static>(
    ctx_ret: &QuickReturnContext,
    pal: Palette,
    cx: &Context<V>,
    on_return: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    on_dismiss: Rc<dyn Fn(&mut V, &mut Context<V>)>,
) -> impl IntoElement {
    let label = format!("返回{}", ctx_ret.source_label);
    h_flex()
        .id("quick-return-pill")
        .occlude()
        .test_support()
        .aria_label(label.clone())
        .flex_shrink_0()
        .rounded(px(6.))
        .overflow_hidden()
        .bg(pal.accent_soft)
        .border_1()
        .border_color(pal.accent)
        .items_center()
        .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            h_flex()
                .id("quick-return-btn")
                .test_support()
                .aria_label(label.clone())
                .h(text_rem(23.)).px_2().gap_1().items_center()
                .rounded_l(px(5.))
                .cursor_pointer()
                .hover(|s| s.bg(pal.bg_selected))
                .text_color(pal.accent_text)
                .child(ui_icon(IconName::ArrowLeft, 15.0, pal.accent_text))
                .child(
                    div()
                        .text_size(TypeToken::BodyCompact.rem())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(pal.accent_text)
                        .whitespace_nowrap()
                        .child(label),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    on_return(this, window, cx);
                })),
        )
        .child(div().w(px(1.)).h(text_rem(13.)).bg(pal.border_strong))
        .child(
            h_flex()
                .id("quick-return-dismiss")
                .test_support()
                .aria_label("关闭返回提示")
                .w(text_rem(23.)).h(text_rem(23.)).items_center().justify_center()
                .rounded_r(px(5.))
                .cursor_pointer()
                .hover(|s| s.bg(pal.bg_selected))
                .child(ui_icon(IconName::Close, 12.0, pal.accent_text))
                .on_click(cx.listener(move |this, _, _window, cx| {
                    cx.stop_propagation();
                    on_dismiss(this, cx);
                })),
        )
}

/// Compact status pill badge (`11px` base medium, rounded pill).
pub fn status_pill(text: impl Into<SharedString>, fg: Hsla, bg: Hsla) -> Div {
    h_flex()
        .px_2()
        .py(px(2.))
        .rounded_full()
        .bg(bg)
        .items_center()
        .gap_1()
        .text_size(TypeToken::Meta.rem())
        .line_height(TypeToken::Meta.line_height_rem())
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(fg))
        .child(text.into())
}

/// Compact inline notice banner (`12px` base text inside a subtle rounded card strip).
pub fn notice_strip(text: impl Into<SharedString>, accent_fg: Hsla, pal: Palette) -> Div {
    h_flex()
        .px_2p5()
        .py_1p5()
        .rounded(px(6.))
        .bg(pal.bg_card)
        .border_1()
        .border_color(pal.border)
        .items_center()
        .gap_1p5()
        .text_size(TypeToken::BodyCompact.rem())
        .line_height(TypeToken::BodyCompact.line_height_rem())
        .text_color(accent_fg)
        .child(ui_icon(IconName::Info, 13.5, accent_fg))
        .child(text.into())
}

/// Primary call-to-action button (solid accent fill, use sparingly for top-level creations/exports).
pub fn action_btn_primary(
    id: impl Into<gpui_kit::ElementId>,
    label: impl Into<SharedString>,
) -> Button {
    Button::new(id).small().primary().label(label)
}

/// Secondary action button with crisp bordered surface (clear visual affordance in Settings/Toolbars).
pub fn action_btn_secondary(
    id: impl Into<gpui_kit::ElementId>,
    label: impl Into<SharedString>,
    pal: Palette,
) -> Button {
    Button::new(id)
        .small()
        .ghost()
        .bg(pal.bg_card)
        .border_1()
        .border_color(pal.border_strong)
        .text_color(pal.text_1)
        .label(label)
}

/// Low-emphasis subtle bordered action button (e.g. Retry / Expand / Reset single group).
pub fn action_btn_subtle(
    id: impl Into<gpui_kit::ElementId>,
    label: impl Into<SharedString>,
    pal: Palette,
) -> Button {
    Button::new(id)
        .small()
        .ghost()
        .bg(pal.bg_subtle)
        .border_1()
        .border_color(pal.border)
        .text_color(pal.text_2)
        .label(label)
}

/// Restrained danger outline button (Delete / Restore / Reset Service) with clear warning hierarchy.
pub fn action_btn_danger_outline(
    id: impl Into<gpui_kit::ElementId>,
    label: impl Into<SharedString>,
    pal: Palette,
) -> Button {
    Button::new(id)
        .small()
        .ghost()
        .bg(pal.bg_card)
        .border_1()
        .border_color(gpui_kit::Hsla { a: 0.5, ..pal.err })
        .text_color(pal.err)
        .label(label)
}

/// Section title inside a filter or column-configuration popover.
pub fn popover_section_header(text: impl Into<SharedString>, pal: Palette) -> Div {
    div()
        .px_2()
        .pt_1()
        .pb_0p5()
        .text_size(TypeToken::Meta.rem())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(pal.text_3)
        .child(text.into())
}

/// Left-aligned selectable menu row for Popovers (bypasses GPUI Kit `Button::label`'s centered inner flex)
/// using a fixed-width native check icon slot and optional right-side badge (e.g. `"固定"`).
pub fn popover_check_item(
    id: impl Into<gpui_kit::ElementId>,
    label: impl Into<SharedString>,
    checked: bool,
    disabled: bool,
    right_badge: Option<&'static str>,
    pal: Palette,
) -> Button {
    choice_row(id, label, checked, disabled, right_badge, false, pal)
}

fn choice_row(
    id: impl Into<gpui_kit::ElementId>,
    label: impl Into<SharedString>,
    checked: bool,
    disabled: bool,
    right_badge: Option<&'static str>,
    wrap: bool,
    pal: Palette,
) -> Button {
    let label_str: SharedString = label.into();
    let check_color = if disabled {
        pal.text_3
    } else {
        pal.accent_text
    };
    let text_color = if disabled {
        pal.text_3
    } else if checked {
        pal.text_1
    } else {
        pal.text_2
    };

    Button::new(id)
        .small()
        .ghost()
        .w_full()
        .px_2()
        .disabled(disabled)
        .accessibility_label(label_str.clone())
        .when(wrap, |button| button.h_auto().min_h(text_rem(28.)).py_1())
        .when(checked && !disabled, |b| b.bg(pal.accent_soft))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .w(px(14.))
                        .h(px(14.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(checked, |slot| {
                            slot.child(ui_icon(IconName::Check, 13.0, check_color))
                        }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .when(!wrap, |text| text.truncate())
                        .when(wrap, |text| {
                            text.whitespace_normal()
                                .line_height(TypeToken::BodyCompact.line_height_rem())
                        })
                        .text_left()
                        .text_size(TypeToken::BodyCompact.rem())
                        .when(checked && !disabled, |t| t.font_weight(FontWeight::MEDIUM))
                        .text_color(text_color)
                        .child(label_str),
                )
                .when_some(right_badge, |row, badge| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .px_1p5()
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(pal.bg_subtle)
                            .text_size(TypeToken::Micro.rem())
                            .text_color(pal.text_3)
                            .child(badge),
                    )
                }),
        )
}

pub fn select_trigger(
    id: impl Into<gpui_kit::ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    pal: Palette,
) -> Button {
    let label = label.into();
    let color = if active { pal.accent_text } else { pal.text_1 };
    Button::new(id)
        .small()
        .ghost()
        .border_1()
        .border_color(if active { pal.accent } else { pal.border })
        .bg(if active { pal.accent_soft } else { pal.bg_card })
        .accessibility_label(label.clone())
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_color(color)
                .text_size(TypeToken::Body.rem())
                .child(label),
        )
        .child(ui_icon(IconName::ChevronDown, 12., pal.text_3))
}

pub fn traffic_scope_popover<V: 'static>(
    prefix: &'static str,
    item_prefix: &'static str,
    current: Scope,
    pal: Palette,
    cx: &Context<V>,
    on_scope: Rc<dyn Fn(&mut V, Scope, &mut Window, &mut Context<V>)>,
) -> AnyElement {
    let owner = cx.entity().downgrade();
    Popover::new(SharedString::from(format!("{prefix}-scope-popover")))
        .anchor(Anchor::TopRight)
        .trigger(
            select_trigger(
                SharedString::from(format!("{prefix}-scope-btn")),
                format!("口径：{}", scope_label(current)),
                current != Scope::App,
                pal,
            )
            .w(text_rem(154.))
            .tooltip("切换统计口径"),
        )
        .content(move |_, _, cx| {
            let item = |key: &str, scope| {
                let owner = owner.clone();
                let popup = cx.entity().downgrade();
                let select = on_scope.clone();
                popover_check_item(
                    SharedString::from(format!("{item_prefix}-{key}")),
                    scope_label(scope),
                    current == scope,
                    false,
                    None,
                    pal,
                )
                .on_click(move |_, window, cx| {
                    let _ = owner.update(cx, |this, cx| select(this, scope, window, cx));
                    let _ = popup.update(cx, |state, cx| state.dismiss(window, cx));
                })
            };
            v_flex()
                .font(ui_font(cx))
                .w(menu_width::standard())
                .gap_0p5()
                .child(popover_section_header("常用口径", pal))
                .child(item("app", Scope::App))
                .child(item("phys", Scope::Physical))
                .child(popover_section_header("专项统计", pal))
                .child(item("proxy", Scope::Proxy))
                .child(item("lan", Scope::Lan))
                .child(item("virt", Scope::Virtual))
                .child(item("unattr", Scope::Unattributed))
        })
        .into_any_element()
}

pub(super) struct NetworkChoice {
    pub id: Id,
    pub name: String,
    group: (u8, &'static str),
    guid: String,
    status: Option<&'static str>,
    checked: bool,
}

impl NetworkChoice {
    pub fn new(row: &NetworkRow, checked: bool) -> Self {
        let (group, guid) = match &row.identity {
            NetworkIdentity::Profile { profile_guid, .. } => ((0, "网络配置文件"), profile_guid),
            NetworkIdentity::Adapter {
                interface_guid,
                class,
            } => {
                let name = row.name.to_ascii_lowercase();
                let filter = ["-wfp ", "-kaspersky lab ndis", "-virtualbox ndis", "-npcap packet driver",
                    "-qos packet scheduler", "extension filter", "-hyper-v virtual switch extension"]
                    .iter().any(|s| name.contains(s));
                let group = match class {
                    _ if filter => Self::SYSTEM,
                    AdapterClass::Physical => (1, "物理接口"),
                    AdapterClass::Virtual => (2, "虚拟接口"),
                    AdapterClass::Unknown => (3, "未分类接口"),
                    AdapterClass::Loopback | AdapterClass::Filter => Self::SYSTEM,
                };
                (group, interface_guid)
            }
        };
        Self {
            id: row.id,
            name: row.name.clone(),
            group,
            guid: guid.clone(),
            status: if row.removed {
                Some("已移除")
            } else if !row.connected {
                Some("已断开")
            } else {
                None
            },
            checked,
        }
    }

    const SYSTEM: (u8, &'static str) = (4, "系统过滤驱动与底层接口");
}

pub(super) fn network_choice_list(
    prefix: &'static str,
    choices: &[NetworkChoice],
    pal: Palette,
    window: &mut Window,
    cx: &mut App,
    bind: impl Fn(Id, Button) -> Button,
) -> AnyElement {
    let viewport = window.viewport_size();
    let item_prefix = SharedString::from(format!("{prefix}-item"));
    let mut panel = v_flex().w(px(menu_width::NETWORK).min(viewport.width - px(48.))).gap_1();
    let mut query = String::new();
    if choices.len() > 8 {
        let search = window.use_keyed_state(
            SharedString::from(format!("{prefix}-search")),
            cx,
            |window, cx| InputState::new(window, cx).placeholder("搜索网络或网卡…"),
        );
        query = search.read(cx).value().trim().to_lowercase();
        panel = panel.child(search_input(&search, "network-search").w_full());
    }
    let mut sorted: Vec<_> = choices
        .iter()
        .filter(|row| {
            query.is_empty()
                || row.group.1.contains(&query)
                || row.name.to_lowercase().contains(&query)
        })
        .collect();
    sorted.sort_unstable_by_key(|row| (row.group, row.status, &row.name, row.id));
    let mut list = v_flex()
        .w_full()
        .max_h(px(380.).min(viewport.height * 0.52))
        .pr_2()
        .gap_0p5()
        .when(sorted.is_empty(), |list| {
            let message = if query.is_empty() {
                "暂无可选网络"
            } else {
                "没有匹配的网络"
            };
            list.child(popover_section_header(message, pal))
        });
    for group in sorted.chunk_by(|left, right| left.group == right.group) {
        let title = format!("{} · {}", group[0].group.1, group.len());
        if group[0].group == NetworkChoice::SYSTEM && query.is_empty() {
            let has_selected = group.iter().any(|row| row.checked) && !choices.iter().all(|row| row.checked);
            let expanded = window.use_keyed_state(
                SharedString::from(format!("{prefix}-system-open-{has_selected}")),
                cx,
                |_, _| has_selected,
            );
            let open = *expanded.read(cx);
            let icon = if open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            };
            list = list.child(
                popover_action_item(
                    SharedString::from(format!("{prefix}-system")),
                    Some(icon),
                    title,
                    false,
                    pal,
                )
                .on_click(move |_, _, cx| {
                    expanded.update(cx, |state, cx| {
                        *state = !*state;
                        cx.notify();
                    });
                }),
            );
            if !open {
                continue;
            }
        } else {
            list = list.child(popover_section_header(title, pal));
        }
        for rows in
            group.chunk_by(|left, right| left.name == right.name && left.status == right.status)
        {
            for row in rows {
                let label = if rows.len() > 1 || row.name.is_empty() {
                    format!("{} · #{}", row.name, row.id)
                } else {
                    row.name.clone()
                };
                let button = choice_row(
                    (item_prefix.clone(), row.id as usize),
                    label,
                    row.checked,
                    false,
                    row.status,
                    true,
                    pal,
                )
                .tooltip(format!("{}\n{} · {}", row.name, row.group.1, row.guid));
                list = list.child(bind(row.id, button));
            }
        }
    }
    panel
        .child(
            list.overflow_y_scrollbar()
                .id(SharedString::from(format!("{prefix}-scroll"))),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub fn traffic_network_popover<V: 'static>(
    prefix: &'static str,
    networks: &[NetworkRow],
    scope: Scope,
    selection: &NetworkSelection,
    pal: Palette,
    cx: &Context<V>,
    on_toggle: Rc<dyn Fn(&mut V, Id, &mut Window, &mut Context<V>)>,
    on_all: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    on_clear: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
) -> (String, AnyElement) {
    let all_label = all_networks_label_for_scope(scope);
    let is_all = matches!(selection, NetworkSelection::AllEligible {});
    let is_empty = matches!(selection, NetworkSelection::Selected { ids, include_unknown: false } if ids.is_empty());
    let summary = match selection {
        NetworkSelection::AllEligible {} => all_label.to_string(),
        NetworkSelection::Selected { .. } if is_empty => "未选择".to_string(),
        NetworkSelection::Selected {
            ids,
            include_unknown,
        } => {
            format!("已选 {} 项", ids.len() + usize::from(*include_unknown))
        }
    };
    let choices: Vec<_> = networks
        .iter()
        .filter(|row| is_network_eligible_for_scope(scope, row))
        .map(|row| {
            let checked = match selection {
                NetworkSelection::AllEligible {} => true,
                NetworkSelection::Selected { ids, .. } => ids.contains(&row.id),
            };
            NetworkChoice::new(row, checked)
        })
        .collect();
    let owner = cx.entity().downgrade();
    let count = if is_all {
        format!("全部 {} 项", choices.len())
    } else {
        summary.clone()
    };
    let popup = Popover::new(SharedString::from(format!("{prefix}-popover")))
        .anchor(Anchor::TopRight)
        .trigger(
            select_trigger(
                SharedString::from(format!("{prefix}-btn")),
                format!("网络：{summary}"),
                !is_all,
                pal,
            )
            .w(text_rem(154.))
            .tooltip("按当前口径筛选网络"),
        )
        .content(move |_, window, cx| {
            let popup = cx.entity().downgrade();
            let all_owner = owner.clone();
            let clear_owner = owner.clone();
            let select_all = on_all.clone();
            let clear = on_clear.clone();
            v_flex()
                .font(ui_font(cx))
                .gap_1()
                .child(
                    h_flex()
                        .gap_1()
                        .pb_1()
                        .border_b_1()
                        .border_color(pal.border)
                        .child(
                            Button::new(SharedString::from(format!("{prefix}-all")))
                                .small()
                                .ghost()
                                .label(all_label)
                                .when(is_all, |button| {
                                    button.bg(pal.accent_soft).text_color(pal.accent_text)
                                })
                                .on_click(move |_, window, cx| {
                                    let _ = all_owner
                                        .update(cx, |this, cx| select_all(this, window, cx));
                                    let _ = popup.update(cx, |state, cx| state.dismiss(window, cx));
                                }),
                        )
                        .child(
                            Button::new(SharedString::from(format!("{prefix}-clear")))
                                .small()
                                .ghost()
                                .label("清空选择")
                                .when(is_empty, |button| {
                                    button.bg(pal.accent_soft).text_color(pal.accent_text)
                                })
                                .on_click(move |_, window, cx| {
                                    let _ =
                                        clear_owner.update(cx, |this, cx| clear(this, window, cx));
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_right()
                                .text_color(pal.text_3)
                                .text_size(TypeToken::Meta.rem())
                                .child(count.clone()),
                        ),
                )
                .child(network_choice_list(
                    prefix,
                    &choices,
                    pal,
                    window,
                    cx,
                    |id, button| {
                        let owner = owner.clone();
                        let toggle = on_toggle.clone();
                        button.on_click(move |_, window, cx| {
                            let _ = owner.update(cx, |this, cx| toggle(this, id, window, cx));
                        })
                    },
                ))
        });
    (summary, popup.into_any_element())
}

/// Left-aligned action row for Popover menus with an optional native icon and danger styling.
pub fn popover_action_item(
    id: impl Into<gpui_kit::ElementId>,
    icon: Option<IconName>,
    label: impl Into<SharedString>,
    danger: bool,
    pal: Palette,
) -> Button {
    let label_str: SharedString = label.into();
    let fg = if danger { pal.err } else { pal.text_1 };
    let icon_fg = if danger { pal.err } else { pal.text_2 };

    Button::new(id)
        .small()
        .ghost()
        .w_full()
        .px_2()
        .accessibility_label(label_str.clone())
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap_2()
                .when_some(icon, |row, ic| {
                    row.child(
                        div()
                            .w(px(14.))
                            .h(px(14.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(ui_icon(ic, 13.0, icon_fg)),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_left()
                        .text_size(TypeToken::BodyCompact.rem())
                        .text_color(fg)
                        .child(label_str),
                ),
        )
}

/// Preset entry shown in the left quick-pick rail of the Calendar Range Popover.
#[derive(Debug, Clone, Copy)]
pub struct CalendarPresetEntry {
    pub id: &'static str,
    pub label: &'static str,
    pub start: civil::Date,
    pub end: civil::Date,
}

fn day_to_civil(day: i32) -> civil::Date {
    let (y, m, d) = yyyymmdd_to_ymd(day);
    civil::date(y as i16, m as i8, d as i8)
}

fn civil_to_day(d: civil::Date) -> i32 {
    ymd_to_yyyymmdd(d.year() as i32, d.month() as u8, d.day() as u8)
}

fn format_civil(d: civil::Date) -> String {
    format!("{:04}-{:02}-{:02}", d.year(), d.month(), d.day())
}

fn inclusive_day_span(start: civil::Date, end: civil::Date) -> i64 {
    (start.until(end).map(|s| s.get_days() as i64).unwrap_or(0)).abs() + 1
}

/// Builds the 7 Chinese calendar quick-pick presets anchored to `today_yyyymmdd`.
pub fn calendar_presets_for_today(today_yyyymmdd: i32) -> Vec<CalendarPresetEntry> {
    let today = day_to_civil(today_yyyymmdd);
    let yesterday = day_to_civil(add_days(today_yyyymmdd, -1));
    let last7 = day_to_civil(add_days(today_yyyymmdd, -6));
    let last30 = day_to_civil(add_days(today_yyyymmdd, -29));
    let last90 = day_to_civil(add_days(today_yyyymmdd, -90));

    let (y, m, _) = yyyymmdd_to_ymd(today_yyyymmdd);
    let month_start = civil::date(y as i16, m as i8, 1);
    let (py, pm) = if m == 1 { (y - 1, 12) } else { (y, m - 1) };
    let prev_month_start = civil::date(py as i16, pm as i8, 1);
    let prev_month_end = civil::date(py as i16, pm as i8, days_in_month(py, pm) as i8);

    vec![
        CalendarPresetEntry {
            id: "today",
            label: "今日",
            start: today,
            end: today,
        },
        CalendarPresetEntry {
            id: "yesterday",
            label: "昨日",
            start: yesterday,
            end: yesterday,
        },
        CalendarPresetEntry {
            id: "last7",
            label: "近 7 天",
            start: last7,
            end: today,
        },
        CalendarPresetEntry {
            id: "this-month",
            label: "本月",
            start: month_start,
            end: today,
        },
        CalendarPresetEntry {
            id: "last30",
            label: "近 30 天",
            start: last30,
            end: today,
        },
        CalendarPresetEntry {
            id: "prev-month",
            label: "上月",
            start: prev_month_start,
            end: prev_month_end,
        },
        CalendarPresetEntry {
            id: "last90",
            label: "近 3 个月",
            start: last90,
            end: today,
        },
    ]
}

fn week_start_to_jiff_dow(ws: WeekStart) -> civil::Weekday {
    match ws {
        WeekStart::Monday => civil::Weekday::Monday,
        WeekStart::Sunday => civil::Weekday::Sunday,
        WeekStart::Saturday => civil::Weekday::Saturday,
    }
}

/// State & entities backing the shared Calendar-only free date-range selector on a page.
pub struct SharedCalendarRange<'a> {
    pub calendar: &'a Entity<CalendarState>,
    pub committed_from_day: i32,
    pub committed_to_day: i32,
    pub open: bool,
    pub week_start: WeekStart,
}

/// Reusable Calendar-only date-range bar combining:
/// 1) Optional quick preset pills (`今日`/`昨日`/`近 7 天`/`本月`)
/// 2) Controlled `Popover` wrapping GPUI Kit's 2-month localized `Calendar` with:
///    - Explicit Start / End status chips & current picking step indicator
///    - Left quick-pick presets rail that populates the calendar draft cleanly
///    - Explicit `取消` / `应用` footer where `应用` is enabled ONLY once both Start & End exist
///
/// Reused across Overview, Apps, History, and Connections -> Historical Hosts.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub fn render_shared_date_range_bar<V: 'static>(
    id_prefix: &'static str,
    state: SharedCalendarRange<'_>,
    today_yyyymmdd: i32,
    active_preset: Option<PeriodPreset>,
    show_quick_pills: bool,
    pal: Palette,
    cx: &Context<V>,
    on_preset: Option<Rc<dyn Fn(&mut V, PeriodPreset, &mut Window, &mut Context<V>)>>,
    on_open_change: Rc<dyn Fn(&mut V, bool, &mut Window, &mut Context<V>)>,
    on_apply_range: Rc<dyn Fn(&mut V, i32, i32, &mut Window, &mut Context<V>)>,
) -> impl IntoElement {
    let weak = cx.entity().downgrade();
    let cal_entity = state.calendar.clone();
    let is_open = state.open;
    let first_dow = week_start_to_jiff_dow(state.week_start);
    let presets = calendar_presets_for_today(today_yyyymmdd);

    let trigger_label = if state.committed_from_day == state.committed_to_day {
        format_yyyymmdd(state.committed_from_day)
    } else {
        format!(
            "{} 至 {}",
            format_yyyymmdd(state.committed_from_day),
            format_yyyymmdd(state.committed_to_day)
        )
    };

    let trigger_btn_id = SharedString::from(format!("{id_prefix}-calendar-btn"));
    let pop_id = SharedString::from(format!("{id_prefix}-calendar-popover"));
    let apply_btn_id = SharedString::from(format!("{id_prefix}-calendar-apply"));
    let cancel_btn_id = SharedString::from(format!("{id_prefix}-calendar-cancel"));
    let status_id = SharedString::from(format!("{id_prefix}-calendar-status"));

    let on_open_for_pop = on_open_change.clone();
    let weak_open = weak.clone();

    let cal_popover = Popover::new(pop_id)
        .open(is_open)
        .on_open_change(move |next_open, window, cx| {
            let cb = on_open_for_pop.clone();
            let _ = weak_open.update(cx, |this, cx| cb(this, *next_open, window, cx));
        })
        .trigger(
            Button::new(trigger_btn_id)
                .small()
                .ghost()
                .border_1()
                .border_color(if is_open { pal.accent } else { pal.border })
                .bg(pal.bg_card)
                .child(ui_icon(IconName::Calendar, 15.0, pal.text_2))
                .child(
                    div()
                        .text_size(text_rem(13.5))
                        .text_color(pal.text_1)
                        .child(trigger_label),
                ),
        )
        .content(move |_, _window, cx| {
            let draft = cal_entity.read(cx).date();
            let (draft_start, draft_end) = match draft {
                KitDate::Range(s, e) => (s, e),
                KitDate::Single(s) => (s, s),
            };
            let awaiting_start = draft_start.is_none();
            let awaiting_end = draft_start.is_some() && draft_end.is_none();
            let is_complete = draft_start.is_some() && draft_end.is_some();

            let (phase_text, phase_fg, phase_bg) = if awaiting_end {
                ("请选择结束日期".to_string(), pal.accent_text, pal.accent_soft)
            } else if awaiting_start {
                ("请选择开始日期".to_string(), pal.accent_text, pal.accent_soft)
            } else if let (Some(s), Some(e)) = (draft_start, draft_end) {
                let days = inclusive_day_span(s, e);
                (format!("已选 {days} 天"), pal.ok, pal.ok_soft)
            } else {
                ("请选择日期".to_string(), pal.text_2, pal.bg_subtle)
            };

            let footer_text = match (draft_start, draft_end) {
                (Some(s), Some(e)) => {
                    let (lo, hi) = if s <= e { (s, e) } else { (e, s) };
                    let days = inclusive_day_span(lo, hi);
                    format!("{} 至 {}（共 {days} 天）", format_civil(lo), format_civil(hi))
                }
                (Some(s), None) => {
                    format!("起点 {}，请再点选结束日期", format_civil(s))
                }
                _ => "请选择开始与结束日期".to_string(),
            };

            let cal_for_presets = cal_entity.clone();
            let weak_apply = weak.clone();
            let weak_cancel = weak.clone();
            let on_apply = on_apply_range.clone();
            let on_cancel = on_open_change.clone();

            v_flex()
                .font(ui_font(cx))
                .gap_3()
                // Header: Start chip -> End chip + explicit phase badge
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .gap_3()
                        .pb_2()
                        .border_b_1()
                        .border_color(pal.border)
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    h_flex()
                                        .px_2p5()
                                        .py_1()
                                        .rounded(px(6.))
                                        .bg(if awaiting_start {
                                            pal.accent_soft
                                        } else {
                                            pal.bg_subtle
                                        })
                                        .border_1()
                                        .border_color(if awaiting_start {
                                            pal.accent
                                        } else {
                                            pal.border
                                        })
                                        .gap_1p5()
                                        .items_center()
                                        .child(
                                            div()
                                                .text_size(text_rem(12.5))
                                                .text_color(pal.text_3)
                                                .child("开始"),
                                        )
                                        .child(
                                            div()
                                                .text_size(text_rem(13.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(if draft_start.is_some() {
                                                    pal.text_1
                                                } else {
                                                    pal.accent_text
                                                })
                                                .child(
                                                    draft_start
                                                        .map(format_civil)
                                                        .unwrap_or_else(|| "待选择".to_string()),
                                                ),
                                        ),
                                )
                                .child(div().text_size(text_rem(13.)).text_color(pal.text_3).child("至"))
                                .child(
                                    h_flex()
                                        .px_2p5()
                                        .py_1()
                                        .rounded(px(6.))
                                        .bg(if awaiting_end {
                                            pal.accent_soft
                                        } else {
                                            pal.bg_subtle
                                        })
                                        .border_1()
                                        .border_color(if awaiting_end {
                                            pal.accent
                                        } else {
                                            pal.border
                                        })
                                        .gap_1p5()
                                        .items_center()
                                        .child(
                                            div()
                                                .text_size(text_rem(12.5))
                                                .text_color(pal.text_3)
                                                .child("结束"),
                                        )
                                        .child(
                                            div()
                                                .text_size(text_rem(13.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(if draft_end.is_some() {
                                                    pal.text_1
                                                } else {
                                                    pal.accent_text
                                                })
                                                .child(
                                                    draft_end
                                                        .map(format_civil)
                                                        .unwrap_or_else(|| "待选择".to_string()),
                                                ),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .id(status_id.clone())
                                .test_support()
                                .aria_label(phase_text.clone())
                                .px_2()
                                .py(px(3.))
                                .rounded(px(6.))
                                .bg(phase_bg)
                                .text_size(text_rem(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(phase_fg)
                                .child(phase_text),
                        ),
                )
                // Body: Left quick presets + Right 2-month localized Calendar
                .child(
                    h_flex()
                        .gap_3()
                        .items_start()
                        .child(
                            v_flex()
                                .w(px(96.))
                                .gap_1()
                                .children(presets.iter().copied().map(|preset| {
                                    let cal_i = cal_for_presets.clone();
                                    let matched = draft_start == Some(preset.start)
                                        && draft_end == Some(preset.end);
                                    Button::new(SharedString::from(format!(
                                        "{id_prefix}-cal-preset-{}",
                                        preset.id
                                    )))
                                    .small()
                                    .ghost()
                                    .w_full()
                                    .px_2()
                                    .accessibility_label(preset.label)
                                    .when(matched, |b| b.primary())
                                    .child(div().w_full().text_left().child(preset.label))
                                    .on_click(move |_, window, cx| {
                                        cal_i.update(cx, |cal, cx| {
                                            cal.set_date(
                                                KitDate::Range(Some(preset.start), Some(preset.end)),
                                                window,
                                                cx,
                                            );
                                        });
                                    })
                                })),
                        )
                        .child(
                            Calendar::new(&cal_entity)
                                .number_of_months(2)
                                .first_day_of_week(first_dow)
                                .small(),
                        ),
                )
                // Footer: summary + Cancel / Apply (Apply disabled until range complete)
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .gap_3()
                        .pt_2()
                        .border_t_1()
                        .border_color(pal.border)
                        .child(
                            div()
                                .text_size(text_rem(13.))
                                .text_color(if is_complete { pal.text_2 } else { pal.accent_text })
                                .child(footer_text),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new(cancel_btn_id.clone())
                                        .small()
                                        .ghost()
                                        .label("取消")
                                        .on_click(move |_, window, cx| {
                                            let cb = on_cancel.clone();
                                            let _ = weak_cancel.update(cx, |this, cx| {
                                                cb(this, false, window, cx);
                                            });
                                        }),
                                )
                                .child(
                                    Button::new(apply_btn_id.clone())
                                        .small()
                                        .primary()
                                        .disabled(!is_complete)
                                        .label("应用")
                                        .on_click(move |_, window, cx| {
                                            if let (Some(s), Some(e)) = (draft_start, draft_end) {
                                                let (lo, hi) = if s <= e { (s, e) } else { (e, s) };
                                                let cb = on_apply.clone();
                                                let _ = weak_apply.update(cx, |this, cx| {
                                                    cb(
                                                        this,
                                                        civil_to_day(lo),
                                                        civil_to_day(hi),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }
                                        }),
                                ),
                        ),
                )
        });

    h_flex()
        .gap_1p5()
        .items_center()
        .flex_wrap()
        .when(show_quick_pills, |el| {
            if let Some(cb_preset) = on_preset {
                el.child(
                    segmented_bar(pal).children(PeriodPreset::ALL.into_iter().map(|p| {
                        let active = active_preset == Some(p);
                        let cb = cb_preset.clone();
                        Button::new((id_prefix, p as usize))
                            .small()
                            .ghost()
                            .label(p.label())
                            .when(active, |b| b.primary())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cb(this, p, window, cx);
                            }))
                    })),
                )
            } else {
                el
            }
        })
        .child(cal_popover)
}

/// Returns the active quick `PeriodPreset` ONLY when `sel` is an explicit `DateSelection::Preset`.
/// User-submitted `DateSelection::Custom` ranges stay fixed and never re-highlight quick presets.
pub fn active_preset_for_selection(
    sel: DateSelection,
    _today_day: Option<i32>,
) -> Option<PeriodPreset> {
    sel.preset()
}
