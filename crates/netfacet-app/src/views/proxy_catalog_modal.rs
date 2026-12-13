//! Dedicated Built-in Proxy Core Catalog & User Rules Management Modal (`proxy-catalog-modal`)
//! plus a 1-line summary row for the Settings page so the large built-in catalog never bloats
//! Settings with an endless inline list.
//!
//! Features:
//! - Clean separation between Built-in Catalog (`BUILTIN_PROXY_CORES`) and User Custom Rules (`RuleRow`).
//! - Live search across family/display name/projects/executable aliases.
//! - Filter pills (`全部` / `已覆盖` / `当前运行`), family expand/collapse + Expand All / Collapse All.
//! - Clickable exact `.exe` alias override chips opening the Application Rule Editor dialog cleanly.
//! - Independent smooth scroll container preserving parent Settings scroll & state on close.

use std::{collections::{HashMap, HashSet}, rc::Rc};

use gpui_kit::{
    ClipboardItem, Context, Entity, FontWeight, Global, Hsla, ScrollHandle, SharedString,
    TestSupportExt as _, Window,
    assets::IconName,
    component::{
        Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::InputState,
        scroll::ScrollableMask,
        tooltip::Tooltip,
        v_flex,
    },
    div, prelude::*, px,
};
use netfacet_protocol::{
    Id, RuleMatch, RuleRow,
    proxy_catalog::{BUILTIN_PROXY_CORES, ProxyCore},
};
use netfacet_view_logic::format::clean_display_path;

use crate::{
    brand::ui_icon,
    state::{NetFacetViewModel, ProxyCatalogFilter, ProxyCatalogTab},
    theme::{Palette, TypeToken, UiMetrics, mono_font, ui_font},
    views::ui_kit::{
        action_btn_danger_outline, action_btn_primary, action_btn_secondary, action_btn_subtle,
        copy_icon_btn, help_tip, segmented_bar,
    },
};

const DEFAULT_VISIBLE_ALIASES: usize = 6;

#[derive(Default)]
struct ExpandedAliasCores(HashSet<&'static str>);

impl Global for ExpandedAliasCores {}

fn select_visible_alias_indices(
    core: &ProxyCore,
    rules: &[RuleRow],
    running: &HashSet<String>,
    cat_kw: &str,
    expanded: bool,
) -> (Vec<usize>, usize) {
    let total = core.executable_names.len();
    if expanded || total <= DEFAULT_VISIBLE_ALIASES {
        return ((0..total).collect(), 0);
    }
    let mut picked = Vec::with_capacity(DEFAULT_VISIBLE_ALIASES.max(8));
    picked.push(0);
    for (ix, &exe) in core.executable_names.iter().enumerate().skip(1) {
        let lower = exe.to_ascii_lowercase();
        let kw_hit = !cat_kw.is_empty() && lower.contains(cat_kw);
        let ov_hit = core.automatic && rule_overrides_exe(rules, exe);
        let run_hit = running.contains(&lower);
        if kw_hit || ov_hit || run_hit {
            picked.push(ix);
        }
    }
    for ix in 1..total {
        if picked.len() >= DEFAULT_VISIBLE_ALIASES {
            break;
        }
        if !picked.contains(&ix) {
            picked.push(ix);
        }
    }
    picked.sort_unstable();
    picked.dedup();
    let hidden = total.saturating_sub(picked.len());
    (picked, hidden)
}

pub fn rule_overrides_exe(rules: &[RuleRow], exe: &str) -> bool {
    rules.iter().any(|r| {
        if r.draft.flags.is_proxy_core {
            return false;
        }
        match &r.draft.matcher {
            RuleMatch::Exe(e) => e.eq_ignore_ascii_case(exe),
            RuleMatch::Path(p) => {
                let base = p.rsplit(['\\', '/']).next().unwrap_or(p);
                base.eq_ignore_ascii_case(exe)
            }
            RuleMatch::Msix(_) => false,
        }
    })
}

pub fn rule_overrides_proxy_core(rules: &[RuleRow], core: &ProxyCore) -> (usize, usize) {
    let total = core.executable_names.len();
    let overridden = core
        .executable_names
        .iter()
        .filter(|name| rule_overrides_exe(rules, name))
        .count();
    (overridden, total)
}

fn core_matches_catalog_search(core: &ProxyCore, kw: &str) -> bool {
    if kw.is_empty() {
        return true;
    }
    core.family.to_ascii_lowercase().contains(kw)
        || core.display_name.to_ascii_lowercase().contains(kw)
        || core.id.to_ascii_lowercase().contains(kw)
        || core
            .projects
            .iter()
            .any(|p| p.to_ascii_lowercase().contains(kw))
        || core
            .executable_names
            .iter()
            .any(|e| e.to_ascii_lowercase().contains(kw))
}

fn running_exe_set(vm: &NetFacetViewModel) -> HashSet<String> {
    let mut set = HashSet::new();
    for app in &vm.data.apps {
        if let Some(exe) = app.app.exe_path.as_deref() {
            let base = exe.rsplit(['\\', '/']).next().unwrap_or(exe);
            set.insert(base.to_ascii_lowercase());
        }
        set.insert(app.app.display_name.to_ascii_lowercase());
    }
    if let Some(proxy_rows) = vm.data.apps_proxy_rows.as_ref() {
        for app in proxy_rows {
            if let Some(exe) = app.app.exe_path.as_deref() {
                let base = exe.rsplit(['\\', '/']).next().unwrap_or(exe);
                set.insert(base.to_ascii_lowercase());
            }
            set.insert(app.app.display_name.to_ascii_lowercase());
        }
    }
    set
}

fn core_is_detected_running(core: &ProxyCore, running: &HashSet<String>) -> bool {
    core.executable_names
        .iter()
        .any(|exe| running.contains(&exe.to_ascii_lowercase()))
}

/// Compact 1-line summary row inside Settings -> 统计与规则, replacing the old long inline catalog list.
pub fn render_proxy_catalog_summary_row<V: 'static>(
    vm: &NetFacetViewModel,
    pal: Palette,
    metrics: UiMetrics,
    cx: &mut Context<V>,
    on_open_modal: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
) -> impl IntoElement {
    let auto_total = BUILTIN_PROXY_CORES.iter().filter(|c| c.automatic).count();
    let family_cnt: usize = {
        let mut s = HashSet::new();
        for c in BUILTIN_PROXY_CORES {
            s.insert(c.family);
        }
        s.len()
    };
    let overridden_exes: usize = BUILTIN_PROXY_CORES
        .iter()
        .filter(|c| c.automatic)
        .map(|c| rule_overrides_proxy_core(&vm.data.rules, c).0)
        .sum();
    let summary_text = if overridden_exes > 0 {
        format!("内置 {family_cnt} 个家族 · {auto_total} 项自动识别 · 已覆盖 {overridden_exes} 项")
    } else {
        format!("内置 {family_cnt} 个家族 · {auto_total} 项自动识别")
    };

    h_flex()
        .id("builtin-proxy-catalog-summary")
        .test_support()
        .px(px(metrics.card_pad_x + 4.0))
        .py(px(metrics.card_pad_y + 2.0))
        .justify_between()
        .items_center()
        .flex_wrap()
        .gap_2()
        .child(
            v_flex()
                .gap_0p5()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .text_size(TypeToken::Body.rem())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(pal.text_1)
                                .child("内置代理核心识别库"),
                        )
                        .child(
                            div()
                                .px_1p5()
                                .py(px(1.))
                                .rounded_full()
                                .bg(pal.bg_subtle)
                                .text_size(TypeToken::Micro.rem())
                                .text_color(pal.text_2)
                                .child(format!("{auto_total} 项")),
                        ),
                )
                .child(
                    div()
                        .text_size(TypeToken::Meta.rem())
                        .text_color(pal.text_3)
                        .child(summary_text),
                ),
        )
        .child(
            action_btn_secondary("open-proxy-catalog-btn", "管理识别库…", pal).on_click(
                cx.listener(move |this, _, window, cx| {
                    on_open_modal(this, window, cx);
                }),
            ),
        )
}

pub struct ProxyCatalogModalHandlers<V: 'static> {
    pub on_close: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_switch_tab: Rc<dyn Fn(&mut V, ProxyCatalogTab, &mut Context<V>)>,
    pub on_switch_filter: Rc<dyn Fn(&mut V, ProxyCatalogFilter, &mut Context<V>)>,
    pub on_toggle_family: Rc<dyn Fn(&mut V, String, &mut Window, &mut Context<V>)>,
    pub on_expand_all: Rc<dyn Fn(&mut V, bool, &mut Context<V>)>,
    pub on_override_exe: Rc<dyn Fn(&mut V, String, &mut Window, &mut Context<V>)>,
    pub on_new_rule: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_edit_rule: Rc<dyn Fn(&mut V, RuleRow, &mut Window, &mut Context<V>)>,
    pub on_delete_rule: Rc<dyn Fn(&mut V, Id, String, &mut Window, &mut Context<V>)>,
    pub on_copied: Rc<dyn Fn(&mut V, String, &mut Context<V>)>,
}

/// Renders the dedicated modal overlay for searching, browsing, and overriding Built-in Proxy Rules
/// cleanly separated from User Custom Rules.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub fn render_proxy_catalog_modal<V: 'static>(
    vm: &NetFacetViewModel,
    builtin_search_input: &Entity<InputState>,
    scroll_handle: &ScrollHandle,
    pal: Palette,
    metrics: UiMetrics,
    cx: &mut Context<V>,
    handlers: ProxyCatalogModalHandlers<V>,
) -> impl IntoElement {
    let cat_kw = vm.view.builtin_proxy_search.trim().to_ascii_lowercase();
    let running = running_exe_set(vm);
    let active_tab = vm.view.proxy_catalog_tab;
    let active_filter = vm.view.proxy_catalog_filter;

    let mut family_order: Vec<&'static str> = Vec::new();
    let mut by_family: HashMap<&'static str, Vec<&'static ProxyCore>> = HashMap::new();
    let mut auto_total = 0usize;
    let mut overridden_exe_total = 0usize;
    for core in BUILTIN_PROXY_CORES {
        if core.automatic {
            auto_total += 1;
            overridden_exe_total += rule_overrides_proxy_core(&vm.data.rules, core).0;
        }
        if !core_matches_catalog_search(core, &cat_kw) {
            continue;
        }
        let matches_filter = match active_filter {
            ProxyCatalogFilter::All => true,
            ProxyCatalogFilter::Overridden => {
                core.automatic && rule_overrides_proxy_core(&vm.data.rules, core).0 > 0
            }
            ProxyCatalogFilter::DetectedRunning => core_is_detected_running(core, &running),
        };
        if !matches_filter {
            continue;
        }
        if !by_family.contains_key(core.family) {
            family_order.push(core.family);
        }
        by_family.entry(core.family).or_default().push(core);
    }

    let matched_core_total: usize = by_family.values().map(Vec::len).sum();
    let expanded_alias_cores: HashSet<&'static str> = cx
        .try_global::<ExpandedAliasCores>()
        .map(|g| g.0.clone())
        .unwrap_or_default();

    let on_close_backdrop = handlers.on_close.clone();
    let on_close_btn = handlers.on_close.clone();
    let on_close_footer = handlers.on_close.clone();
    let on_tab_builtin = handlers.on_switch_tab.clone();
    let on_tab_custom = handlers.on_switch_tab.clone();
    let on_expand = handlers.on_expand_all.clone();
    let on_collapse = handlers.on_expand_all.clone();
    let on_new_rule = handlers.on_new_rule.clone();

    let all_expanded = !family_order.is_empty()
        && family_order
            .iter()
            .all(|f| vm.view.expanded_proxy_families.contains(*f));

    let backdrop_color = if pal.is_dark {
        Hsla { a: 0.62, ..gpui_kit::Hsla::black() }
    } else {
        Hsla { a: 0.36, ..gpui_kit::Hsla::black() }
    };

    div()
        .id("proxy-catalog-modal-backdrop")
        .test_support()
        .font(ui_font(cx))
        .absolute()
        .inset_0()
        .bg(backdrop_color)
        .flex()
        .items_center()
        .justify_center()
        .p_6()
        .on_click(cx.listener(move |this, _, window, cx| {
            on_close_backdrop(this, window, cx);
        }))
        .on_scroll(|_, _, cx| {
            cx.stop_propagation();
        })
        .child(
            v_flex()
                .id("proxy-catalog-modal")
                .test_support()
                .aria_label(format!(
                    "builtin={} custom={} overridden={}",
                    auto_total,
                    vm.data.rules.len(),
                    overridden_exe_total
                ))
                .w(px(760.))
                .max_w_full()
                .max_h(px(620.))
                .rounded(px(metrics.radius_lg + 2.0))
                .bg(pal.bg_card)
                .border_1()
                .border_color(pal.border_strong)
                .shadow_lg()
                .overflow_hidden()
                .on_click(|_, _, cx| {
                    cx.stop_propagation();
                })
                .on_scroll(|_, _, cx| {
                    cx.stop_propagation();
                })
                // Header
                .child(
                    h_flex()
                        .px_4()
                        .py_3()
                        .border_b_1()
                        .border_color(pal.border)
                        .bg(pal.bg_subtle)
                        .justify_between()
                        .items_center()
                        .gap_3()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(TypeToken::SectionTitle.rem())
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(pal.text_1)
                                        .child("代理核心识别库与自定义规则"),
                                )
                                .child(help_tip(
                                    "proxy-catalog-help-tip",
                                    "生效优先级：自定义路径规则 > 自定义进程名规则 > 内置识别库。点击任意内置进程名可新建覆盖规则。",
                                    pal,
                                ))
                                .child(
                                    div()
                                        .px_2()
                                        .py(px(1.))
                                        .rounded_full()
                                        .bg(pal.bg_card)
                                        .border_1()
                                        .border_color(pal.border)
                                        .text_size(TypeToken::Micro.rem())
                                        .text_color(pal.text_2)
                                        .child(format!(
                                            "内置 {auto_total} · 自定义 {} · 覆盖 {overridden_exe_total}",
                                            vm.data.rules.len()
                                        )),
                                ),
                        )
                        .child(
                            Button::new("proxy-catalog-close-btn")
                                .xsmall()
                                .ghost()
                                .compact()
                                .child(ui_icon(IconName::Close, 14.0, pal.text_2))
                                .tooltip("关闭 (Esc)")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    on_close_btn(this, window, cx);
                                })),
                        ),
                )
                // Control toolbar: Tabs + Search + Filter + Expand/New
                .child(
                    h_flex()
                        .px_4()
                        .py_2()
                        .border_b_1()
                        .border_color(pal.border)
                        .justify_between()
                        .items_center()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .flex_wrap()
                                .child(
                                    segmented_bar(pal)
                                        .child(
                                            Button::new("proxy-catalog-tab-builtin")
                                                .xsmall()
                                                .ghost()
                                                .label(format!("内置识别库 ({auto_total})"))
                                                .when(active_tab == ProxyCatalogTab::Builtin, |b| {
                                                    b.primary()
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    on_tab_builtin(this, ProxyCatalogTab::Builtin, cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("proxy-catalog-tab-custom")
                                                .xsmall()
                                                .ghost()
                                                .label(format!("用户自定义规则 ({})", vm.data.rules.len()))
                                                .when(active_tab == ProxyCatalogTab::CustomRules, |b| {
                                                    b.primary()
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    on_tab_custom(this, ProxyCatalogTab::CustomRules, cx);
                                                })),
                                        ),
                                )
                                .when(active_tab == ProxyCatalogTab::Builtin, |el| {
                                    el.child(segmented_bar(pal).children(
                                        [
                                            (ProxyCatalogFilter::All, "全部"),
                                            (ProxyCatalogFilter::Overridden, "已覆盖"),
                                            (ProxyCatalogFilter::DetectedRunning, "已检测到"),
                                        ]
                                        .into_iter()
                                        .map(|(f, lbl)| {
                                            let cb = handlers.on_switch_filter.clone();
                                            Button::new(("proxy-catalog-filter", f as usize))
                                                .xsmall()
                                                .ghost()
                                                .label(lbl)
                                                .when(active_filter == f, |b| b.primary())
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cb(this, f, cx);
                                                }))
                                        }),
                                    ))
                                }),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .when(active_tab == ProxyCatalogTab::Builtin, |el| {
                                    el.child(
                                        super::ui_kit::search_input(builtin_search_input, "builtin-proxy-search")
                                            .w(px(216.)),
                                    )
                                    .child(if all_expanded {
                                        action_btn_subtle("proxy-catalog-collapse-all", "全部收起", pal)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                on_collapse(this, false, cx);
                                            }))
                                    } else {
                                        action_btn_subtle("proxy-catalog-expand-all", "全部展开", pal)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                on_expand(this, true, cx);
                                            }))
                                    })
                                })
                                .when(active_tab == ProxyCatalogTab::CustomRules, |el| {
                                    el.child(
                                        action_btn_primary("proxy-catalog-new-rule", "新建规则")
                                            .icon(IconName::Plus)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                on_new_rule(this, window, cx);
                                            })),
                                    )
                                }),
                        ),
                )
                // Scrollable Body
                .child(
                    div()
                        .id("proxy-catalog-scroll-area")
                        .h(px(420.))
                        .overflow_hidden()
                        .relative()
                        .child(
                            v_flex()
                                .id("proxy-catalog-scroll-content")
                                .size_full()
                                .overflow_y_scroll()
                                .track_scroll(scroll_handle)
                                .p_3()
                                .gap_2()
                                .child(if active_tab == ProxyCatalogTab::Builtin {
                                    let empty_builtin_msg = if !cat_kw.is_empty() {
                                        "未找到匹配的代理核心或进程名"
                                    } else {
                                        match active_filter {
                                            ProxyCatalogFilter::Overridden => "暂无已覆盖的内置项",
                                            ProxyCatalogFilter::DetectedRunning => {
                                                "当前未检测到运行中的内置代理核心"
                                            }
                                            ProxyCatalogFilter::All => "暂无内置代理核心条目",
                                        }
                                    };
                                    v_flex()
                                        .id("builtin-proxy-catalog")
                                        .test_support()
                                        .border_1()
                                        .border_color(pal.border)
                                        .rounded(px(7.))
                                        .overflow_hidden()
                                        .when(family_order.is_empty(), |el| {
                                            el.child(
                                                v_flex()
                                                    .py_12()
                                                    .items_center()
                                                    .justify_center()
                                                    .gap_2()
                                                    .child(ui_icon(
                                                        IconName::Layers,
                                                        24.0,
                                                        pal.text_3,
                                                    ))
                                                    .child(
                                                        div()
                                                            .text_size(TypeToken::BodyCompact.rem())
                                                            .text_color(pal.text_2)
                                                            .child(empty_builtin_msg),
                                                    ),
                                            )
                                        })
                                        .children(family_order.iter().enumerate().map(|(fam_ix, &family)| {
                                            let entries = by_family.get(family).map(Vec::as_slice).unwrap_or(&[]);
                                            let is_last_fam = fam_ix + 1 == family_order.len();
                                            let expanded = !cat_kw.is_empty()
                                                || active_filter != ProxyCatalogFilter::All
                                                || vm.view.expanded_proxy_families.contains(family);
                                            let fam_owned = family.to_string();
                                            let cb_toggle = handlers.on_toggle_family.clone();
                                            let exe_count: usize = entries.iter().map(|c| c.executable_names.len()).sum();

                                            v_flex()
                                                .when(!is_last_fam, |el| el.border_b_1().border_color(pal.border))
                                                .child(
                                                    h_flex()
                                                        .id(("builtin-proxy-family", fam_ix))
                                                        .test_support()
                                                        .px_3()
                                                        .py_1p5()
                                                        .bg(pal.bg_subtle)
                                                        .justify_between()
                                                        .items_center()
                                                        .cursor_pointer()
                                                        .on_click(cx.listener(move |this, _, window, cx| {
                                                            cb_toggle(this, fam_owned.clone(), window, cx);
                                                        }))
                                                        .child(
                                                            h_flex()
                                                                .gap_2()
                                                                .items_center()
                                                                .child(ui_icon(
                                                                    if expanded {
                                                                        IconName::ChevronDown
                                                                    } else {
                                                                        IconName::ChevronRight
                                                                    },
                                                                    13.0,
                                                                    pal.text_3,
                                                                ))
                                                                .child(
                                                                    div()
                                                                        .text_size(TypeToken::BodyCompact.rem())
                                                                        .font_weight(FontWeight::MEDIUM)
                                                                        .text_color(pal.text_1)
                                                                        .child(family),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .text_size(TypeToken::Micro.rem())
                                                                        .text_color(pal.text_3)
                                                                        .child(format!(
                                                                            "{} 项 · {} 个进程名",
                                                                            entries.len(),
                                                                            exe_count
                                                                        )),
                                                                ),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(TypeToken::Micro.rem())
                                                                .text_color(pal.text_3)
                                                                .child(if expanded { "收起" } else { "展开" }),
                                                        ),
                                                )
                                                .when(expanded, |el| {
                                                    el.children(entries.iter().enumerate().map(|(e_ix, core)| {
                                                        let (overridden_cnt, total_exes) = if core.automatic {
                                                            rule_overrides_proxy_core(&vm.data.rules, core)
                                                        } else {
                                                            (0, core.executable_names.len())
                                                        };
                                                        let detected = core_is_detected_running(core, &running);
                                                        let full_proj_line = core.projects.join(" / ");
                                                        let aliases_expanded = expanded_alias_cores.contains(core.id);
                                                        let (visible_alias_indices, hidden_alias_cnt) =
                                                            select_visible_alias_indices(
                                                                core,
                                                                &vm.data.rules,
                                                                &running,
                                                                &cat_kw,
                                                                aliases_expanded,
                                                            );
                                                        let core_id_for_toggle = core.id;

                                                        v_flex()
                                                            .px_3p5()
                                                            .py_2()
                                                            .border_t_1()
                                                            .border_color(pal.border)
                                                            .gap_1p5()
                                                            .child(
                                                                h_flex()
                                                                    .w_full()
                                                                    .justify_between()
                                                                    .items_center()
                                                                    .gap_2()
                                                                    .child(
                                                                        h_flex()
                                                                            .flex_1()
                                                                            .min_w_0()
                                                                            .gap_2()
                                                                            .items_center()
                                                                            .child(
                                                                                div()
                                                                                    .flex_shrink_0()
                                                                                    .text_size(TypeToken::BodyCompact.rem())
                                                                                    .font_weight(FontWeight::MEDIUM)
                                                                                    .text_color(pal.text_1)
                                                                                    .child(core.display_name),
                                                                            )
                                                                            .when(detected, |r| {
                                                                                r.child(
                                                                                    div()
                                                                                        .flex_shrink_0()
                                                                                        .px_1p5()
                                                                                        .py(px(0.5))
                                                                                        .rounded_full()
                                                                                        .bg(pal.accent_soft)
                                                                                        .text_size(TypeToken::Micro.rem())
                                                                                        .text_color(pal.accent_text)
                                                                                        .child("已检测"),
                                                                                )
                                                                            })
                                                                            .when(!full_proj_line.is_empty(), |r| {
                                                                                let tip_text = SharedString::from(full_proj_line.clone());
                                                                                r.child(
                                                                                    div()
                                                                                        .id(("builtin-proxy-proj", fam_ix * 256 + e_ix))
                                                                                        .flex_1()
                                                                                        .min_w_0()
                                                                                        .overflow_hidden()
                                                                                        .whitespace_nowrap()
                                                                                        .text_ellipsis()
                                                                                        .text_size(TypeToken::Micro.rem())
                                                                                        .text_color(pal.text_3)
                                                                                        .tooltip(move |window, cx| {
                                                                                            Tooltip::new(tip_text.clone()).build(window, cx)
                                                                                        })
                                                                                        .child(full_proj_line),
                                                                                )
                                                                            }),
                                                                    )
                                                                    .child(
                                                                        div().flex_shrink_0().child(if !core.automatic {
                                                                            div()
                                                                                .px_2()
                                                                                .py(px(1.))
                                                                                .rounded_full()
                                                                                .bg(pal.bg_subtle)
                                                                                .text_size(TypeToken::Micro.rem())
                                                                                .text_color(pal.text_2)
                                                                                .child("需手动指定")
                                                                        } else if overridden_cnt > 0 && overridden_cnt == total_exes {
                                                                            div()
                                                                                .px_2()
                                                                                .py(px(1.))
                                                                                .rounded_full()
                                                                                .bg(pal.up_fill)
                                                                                .text_size(TypeToken::Micro.rem())
                                                                                .text_color(pal.up)
                                                                                .child("已全部覆盖")
                                                                        } else if overridden_cnt > 0 {
                                                                            div()
                                                                                .px_2()
                                                                                .py(px(1.))
                                                                                .rounded_full()
                                                                                .bg(pal.up_fill)
                                                                                .text_size(TypeToken::Micro.rem())
                                                                                .text_color(pal.up)
                                                                                .child(format!("已覆盖 {overridden_cnt} 项"))
                                                                        } else {
                                                                            div()
                                                                                .px_2()
                                                                                .py(px(1.))
                                                                                .rounded_full()
                                                                                .bg(pal.ok_soft)
                                                                                .text_size(TypeToken::Micro.rem())
                                                                                .text_color(pal.ok)
                                                                                .child("自动识别")
                                                                        }),
                                                                    ),
                                                            )
                                                            .when(!core.executable_names.is_empty(), |col| {
                                                                col.child(
                                                                    h_flex()
                                                                        .gap_1p5()
                                                                        .flex_wrap()
                                                                        .items_center()
                                                                        .children(visible_alias_indices.into_iter().map(
                                                                            |exe_ix| {
                                                                                let exe = core.executable_names[exe_ix];
                                                                                let exe_overridden = core.automatic
                                                                                    && rule_overrides_exe(&vm.data.rules, exe);
                                                                                let exe_copy = exe.to_string();
                                                                                let cb_copy = handlers.on_copied.clone();
                                                                                let elem_idx = fam_ix * 4096 + e_ix * 64 + exe_ix;
                                                                                if core.automatic {
                                                                                    let exe_owned = exe.to_string();
                                                                                    let cb_ov = handlers.on_override_exe.clone();
                                                                                    let chip_label = if exe_overridden {
                                                                                        format!("{exe} · 已覆盖")
                                                                                    } else {
                                                                                        exe.to_string()
                                                                                    };
                                                                                    h_flex()
                                                                                        .items_center()
                                                                                        .gap_0p5()
                                                                                        .child(
                                                                                            Button::new(("builtin-proxy-exe", elem_idx))
                                                                                                .xsmall()
                                                                                                .ghost()
                                                                                                .bg(if exe_overridden {
                                                                                                    pal.up_fill
                                                                                                } else {
                                                                                                    pal.bg_subtle
                                                                                                })
                                                                                                .border_1()
                                                                                                .border_color(if exe_overridden {
                                                                                                    pal.up
                                                                                                } else {
                                                                                                    pal.border
                                                                                                })
                                                                                                .text_color(if exe_overridden {
                                                                                                    pal.up
                                                                                                } else {
                                                                                                    pal.text_2
                                                                                                })
                                                                                                .label(chip_label)
                                                                                                .tooltip(format!("为 {exe} 新建自定义覆盖规则"))
                                                                                                .on_click(cx.listener(
                                                                                                    move |this, _, window, cx| {
                                                                                                        cb_ov(this, exe_owned.clone(), window, cx);
                                                                                                    },
                                                                                                )),
                                                                                        )
                                                                                        .into_any_element()
                                                                                } else {
                                                                                    h_flex()
                                                                                        .px_1p5()
                                                                                        .py(px(1.))
                                                                                        .rounded(px(4.))
                                                                                        .bg(pal.bg_subtle)
                                                                                        .border_1()
                                                                                        .border_color(pal.border)
                                                                                        .items_center()
                                                                                        .gap_1()
                                                                                        .child(
                                                                                            div()
                                                                                                .font(mono_font(cx))
                                                                                                .text_size(TypeToken::Micro.rem())
                                                                                                .text_color(pal.text_3)
                                                                                                .child(exe),
                                                                                        )
                                                                                        .child(
                                                                                            Button::new(("builtin-proxy-copy", elem_idx))
                                                                                                .ghost()
                                                                                                .compact()
                                                                                                .w(px(16.))
                                                                                                .h(px(16.))
                                                                                                .child(ui_icon(IconName::Copy, 10.0, pal.text_3))
                                                                                                .tooltip("复制进程名")
                                                                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                                                                    cx.write_to_clipboard(ClipboardItem::new_string(exe_copy.clone()));
                                                                                                    cb_copy(this, format!("已复制进程名 {exe_copy}"), cx);
                                                                                                })),
                                                                                        )
                                                                                        .into_any_element()
                                                                                }
                                                                            },
                                                                        ))
                                                                        .when(hidden_alias_cnt > 0 || (aliases_expanded && total_exes > DEFAULT_VISIBLE_ALIASES), |row| {
                                                                            let is_more = hidden_alias_cnt > 0;
                                                                            let toggle_lbl = if is_more {
                                                                                format!("展开其余 {hidden_alias_cnt} 个")
                                                                            } else {
                                                                                "收起别名".to_string()
                                                                            };
                                                                            row.child(
                                                                                Button::new(("builtin-proxy-alias-toggle", fam_ix * 256 + e_ix))
                                                                                    .xsmall()
                                                                                    .ghost()
                                                                                    .border_1()
                                                                                    .border_color(pal.border)
                                                                                    .bg(pal.bg_card)
                                                                                    .text_color(pal.accent_text)
                                                                                    .label(toggle_lbl)
                                                                                    .on_click(cx.listener(move |_, _, _, cx| {
                                                                                        if cx.has_global::<ExpandedAliasCores>() {
                                                                                            cx.update_global::<ExpandedAliasCores, _>(|g, _| {
                                                                                                if !g.0.remove(core_id_for_toggle) {
                                                                                                    g.0.insert(core_id_for_toggle);
                                                                                                }
                                                                                            });
                                                                                        } else {
                                                                                            let mut set = HashSet::new();
                                                                                            set.insert(core_id_for_toggle);
                                                                                            cx.set_global(ExpandedAliasCores(set));
                                                                                        }
                                                                                        cx.notify();
                                                                                    })),
                                                                            )
                                                                        }),
                                                                )
                                                            })
                                                    }))
                                                })
                                        }))
                                        .into_any_element()
                                } else {
                                    // Separated User Custom Rules list
                                    v_flex()
                                        .id("proxy-catalog-custom-rules")
                                        .test_support()
                                        .border_1()
                                        .border_color(pal.border)
                                        .rounded(px(7.))
                                        .overflow_hidden()
                                        .when(vm.data.rules.is_empty(), |el| {
                                            el.child(
                                                v_flex()
                                                    .py_12()
                                                    .items_center()
                                                    .justify_center()
                                                    .gap_2()
                                                    .child(ui_icon(
                                                        IconName::Layers,
                                                        24.0,
                                                        pal.text_3,
                                                    ))
                                                    .child(
                                                        div()
                                                            .text_size(TypeToken::BodyCompact.rem())
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(pal.text_2)
                                                            .child("暂无用户自定义规则"),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(TypeToken::Meta.rem())
                                                            .text_color(pal.text_3)
                                                            .child("可点击右上角「新建规则」，或从内置识别库按进程名覆盖"),
                                                    ),
                                            )
                                        })
                                        .children(vm.data.rules.iter().enumerate().map(|(ix, rule)| {
                                            let (matcher_str, path) = match &rule.draft.matcher {
                                                RuleMatch::Path(raw) => {
                                                    let path = clean_display_path(raw);
                                                    (format!("路径 · {path}"), Some(path))
                                                }
                                                RuleMatch::Exe(exe) => (format!("进程名 · {exe}"), None),
                                                RuleMatch::Msix(msix) => (format!("MSIX · {msix}"), None),
                                            };
                                            let mut tags = Vec::new();
                                            if rule.draft.flags.is_proxy_core {
                                                tags.push("代理核心");
                                            }
                                            if rule.draft.flags.exclude_from_app_total {
                                                tags.push("排除统计");
                                            }
                                            if rule.draft.flags.hide_from_ranking {
                                                tags.push("隐藏");
                                            }
                                            if rule.draft.flags.disable_app_capture {
                                                tags.push("停采");
                                            }
                                            if tags.is_empty() {
                                                tags.push("常规应用（覆盖内置）");
                                            }
                                            let r_edit = rule.clone();
                                            let r_id = rule.id;
                                            let r_name = matcher_str.clone();
                                            let cb_e = handlers.on_edit_rule.clone();
                                            let cb_d = handlers.on_delete_rule.clone();

                                            h_flex()
                                                .px_3()
                                                .py_2()
                                                .when(ix > 0, |e| e.border_t_1().border_color(pal.border))
                                                .justify_between()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    v_flex()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .gap_0p5()
                                                        .child(
                                                            div()
                                                                .id(("modal-rule-matcher", ix))
                                                                .font(mono_font(cx))
                                                                .text_size(TypeToken::BodyCompact.rem())
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(pal.text_1)
                                                                .overflow_hidden()
                                                                .text_ellipsis()
                                                                .whitespace_nowrap()
                                                                .child(matcher_str.clone())
                                                                .tooltip(move |window, cx| {
                                                                    Tooltip::new(matcher_str.clone()).build(window, cx)
                                                                }),
                                                        )
                                                        .child(
                                                            h_flex()
                                                                .gap_1p5()
                                                                .flex_wrap()
                                                                .children(tags.into_iter().map(|t| {
                                                                    div()
                                                                        .px_1p5()
                                                                        .py(px(1.))
                                                                        .rounded(px(4.))
                                                                        .bg(pal.bg_subtle)
                                                                        .text_size(TypeToken::Micro.rem())
                                                                        .text_color(pal.text_2)
                                                                        .child(t)
                                                                })),
                                                        ),
                                                )
                                                .child(
                                                    h_flex()
                                                        .gap_1p5()
                                                        .flex_shrink_0()
                                                        .when_some(path, |row, path| {
                                                            row.child(copy_icon_btn(
                                                                ("modal-rule-copy-path", ix),
                                                                "复制程序路径",
                                                                path,
                                                                "已复制程序路径".into(),
                                                                pal,
                                                                cx,
                                                                handlers.on_copied.clone(),
                                                            ))
                                                        })
                                                        .child(
                                                            action_btn_subtle(
                                                                ("modal-rule-edit", ix),
                                                                "编辑",
                                                                pal,
                                                            )
                                                            .on_click(cx.listener(
                                                                move |this, _, window, cx| {
                                                                    cb_e(this, r_edit.clone(), window, cx);
                                                                },
                                                            )),
                                                        )
                                                        .child(
                                                            action_btn_danger_outline(
                                                                ("modal-rule-del", ix),
                                                                "删除",
                                                                pal,
                                                            )
                                                            .on_click(cx.listener(
                                                                move |this, _, window, cx| {
                                                                    cb_d(this, r_id, r_name.clone(), window, cx);
                                                                },
                                                            )),
                                                        ),
                                                )
                                        }))
                                        .into_any_element()
                                }),
                        )
                        .child(ScrollableMask::new(
                            gpui_kit::Axis::Vertical,
                            scroll_handle,
                        )),
                )
                // Footer
                .child(
                    h_flex()
                        .px_4()
                        .py_2()
                        .border_t_1()
                        .border_color(pal.border)
                        .bg(pal.bg_subtle)
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_size(TypeToken::Meta.rem())
                                .text_color(pal.text_3)
                                .child(if active_tab == ProxyCatalogTab::Builtin {
                                    format!(
                                        "当前显示 {} 个家族 · {} 项",
                                        family_order.len(),
                                        matched_core_total
                                    )
                                } else {
                                    format!("共 {} 条自定义规则", vm.data.rules.len())
                                }),
                        )
                        .child(
                            action_btn_secondary("proxy-catalog-done-btn", "完成", pal).on_click(
                                cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    on_close_footer(this, window, cx);
                                }),
                            ),
                        ),
                ),
        )
}
