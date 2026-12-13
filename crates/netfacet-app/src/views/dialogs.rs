//! Native GPUI Kit 0.13 `Dialog` + `DialogId` editors and confirmations:
//! - Application Traffic Rule Editor (with live `rules.preview`, duplicate check, and MSIX guard)
//! - Firewall Rule Editor (full CRUD, port/CIDR validation, live matched-apps preview)
//! - LAN Device Rename & Manual Random-MAC Merge Dialogs
//! - Explicit Destructive Action Confirmation & Standard-User One-Shot UAC Confirmation Dialogs

use std::{collections::HashSet, rc::Rc};

use gpui_kit::{
    AnyElement, App, Context, Entity, Subscription, TestSupportExt as _, WeakEntity, Window,
    assets::IconName,
    component::{
        Disableable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        dialog::{DialogEntrance, DialogId},
        h_flex,
        input::{Input, InputEvent, InputState},
        switch::Switch,
        v_flex,
    },
    div, prelude::*, px,
};
use netfacet_protocol::{
    AppIdentity, AppRow, DeviceRow, FirewallAction, FirewallDirection, FirewallProtocol,
    FirewallRow, FirewallSpec, FirewallTarget, Id, RuleDraft, RuleFlags, RuleMatch, RulePreview,
};
use netfacet_view_logic::format::clean_display_path;
use netfacet_view_logic::pages_logic::{
    format_port_ranges, parse_port_ranges, parse_remote_cidrs,
    preview_firewall_target_matches_with_sid, validate_device_merge, validate_firewall_spec,
};

use crate::{
    NetFacetApp,
    brand::ui_icon,
    elevation::{ElevatedAction, describe_elevated_action},
    package_sid::derive_package_sid_from_family,
    theme::{Palette, text_rem, ui_font},
    views::ui_kit::{
        action_btn_danger_outline, action_btn_secondary, help_tip, popover_check_item, segmented_bar,
    },
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RuleMatchKind {
    Path,
    Msix,
    Exe,
}

fn format_path_input(input: &Entity<InputState>, window: &mut Window, cx: &mut App) {
    let value = input.read(cx).value();
    let path = clean_display_path(&value);
    if path != value.as_str() {
        input.update(cx, |input, cx| input.replace_all(path, window, cx));
    }
}

pub struct AppRuleEditorState {
    pub rule_id: Option<Id>,
    pub match_kind: RuleMatchKind,
    pub allow_msix: bool,
    pub path_hint: Option<String>,
    pub msix_hint: Option<String>,
    pub exe_hint: Option<String>,
    pub pattern_input: Entity<InputState>,
    pub flags: RuleFlags,
    pub validation_error: Option<String>,
    _pattern_sub: Option<Subscription>,
}

impl AppRuleEditorState {
    pub fn build_draft(&self, cx: &App) -> Result<RuleDraft, String> {
        let pat = self.pattern_input.read(cx).value().trim().to_string();
        if pat.is_empty() {
            return Err("匹配表达式不能为空".into());
        }
        let matcher = match self.match_kind {
            RuleMatchKind::Path => RuleMatch::Path(clean_display_path(&pat)),
            RuleMatchKind::Msix => {
                if !self.allow_msix {
                    return Err("该应用无 MSIX 包标识，无法使用 MSIX 匹配".into());
                }
                RuleMatch::Msix(pat)
            }
            RuleMatchKind::Exe => RuleMatch::Exe(pat),
        };
        Ok(RuleDraft {
            matcher,
            flags: self.flags,
        })
    }
}

/// Opens the Application Traffic Rule Editor modal with live `rules.preview` and MSIX identity guard.
pub fn open_app_rule_dialog(
    app_entity: WeakEntity<NetFacetApp>,
    rule_id: Option<Id>,
    initial_draft: RuleDraft,
    target_app: Option<AppIdentity>,
    pal: Palette,
    window: &mut Window,
    cx: &mut Context<NetFacetApp>,
) -> DialogId {
    let allow_msix = target_app
        .as_ref()
        .map(|a| a.msix_key.is_some())
        .unwrap_or_else(|| matches!(initial_draft.matcher, RuleMatch::Msix(_)));
    let (match_kind, init_pat) = match &initial_draft.matcher {
        RuleMatch::Path(p) => (RuleMatchKind::Path, clean_display_path(p)),
        RuleMatch::Msix(m) => (RuleMatchKind::Msix, m.clone()),
        RuleMatch::Exe(e) => (RuleMatchKind::Exe, e.clone()),
    };
    let path_hint = target_app.as_ref().and_then(|app| app.exe_path.as_deref()).map(clean_display_path);
    let msix_hint = target_app.as_ref().and_then(|a| a.msix_key.clone());
    let exe_hint = path_hint.as_deref()
        .or_else(|| (match_kind == RuleMatchKind::Path).then_some(init_pat.as_str()))
        .and_then(|path| path.rsplit('\\').next())
        .map(str::to_string);

    let pattern_input = cx.new(|cx| {
        let mut inp = InputState::new(window, cx).placeholder("完整路径 / MSIX 包标识 / EXE 名称");
        inp.set_value(init_pat, window, cx);
        inp
    });

    let state = cx.new(|_| AppRuleEditorState {
        rule_id,
        match_kind,
        allow_msix,
        path_hint,
        msix_hint,
        exe_hint,
        pattern_input: pattern_input.clone(),
        flags: initial_draft.flags,
        validation_error: None,
        _pattern_sub: None,
    });

    // Trigger initial rules.preview & subscribe to pattern changes (owned by dialog state, zero mem::forget)
    let state_for_sub = state.downgrade();
    let sub = cx.subscribe_in(&pattern_input, window, move |this, input, ev, window, cx| {
        let Some(state) = state_for_sub.upgrade() else { return };
        if matches!(ev, InputEvent::Blur) && state.read(cx).match_kind == RuleMatchKind::Path {
            format_path_input(input, window, cx);
        } else if matches!(ev, InputEvent::Change) {
            if let Ok(draft) = state.read(cx).build_draft(cx) {
                this.request_rule_preview(state.read(cx).rule_id, draft, cx);
            } else {
                cx.notify();
            }
        }
    });
    state.update(cx, |s, _| {
        s._pattern_sub = Some(sub);
    });
    // Trigger initial preview immediately
    if let Ok(draft) = state.read(cx).build_draft(cx) {
        let app_init = app_entity.clone();
        cx.defer(move |cx| {
            let _ = app_init.update(cx, |this, cx| {
                this.request_rule_preview(rule_id, draft, cx);
            });
        });
    }

    let title_str = if rule_id.is_some() {
        "编辑应用统计规则"
    } else {
        "新建应用统计规则"
    };

    window.open_dialog(cx, move |dialog, _window, cx| {
        let st = state.read(cx);
        let mk = st.match_kind;
        let allow_msix = st.allow_msix;
        let flags = st.flags;
        let err_msg = st.validation_error.clone();
        let inp = st.pattern_input.clone();

        let (preview, preview_err): (Option<RulePreview>, Option<String>) = app_entity
            .upgrade()
            .filter(|_| !inp.read(cx).value().trim().is_empty())
            .map(|a| {
                let d = &a.read(cx).vm.data;
                (d.rule_preview.clone(), d.rule_preview_error.clone())
            })
            .unwrap_or((None, None));

        let st_path = state.clone();
        let st_msix = state.clone();
        let st_exe = state.clone();
        let app_p1 = app_entity.clone();
        let app_p2 = app_entity.clone();
        let app_p3 = app_entity.clone();

        let mk_kind_btn = |id: &'static str,
                           lbl: &'static str,
                           kind: RuleMatchKind,
                           disabled: bool,
                           st_c: Entity<AppRuleEditorState>,
                           app_c: WeakEntity<NetFacetApp>| {
            Button::new(id)
                .small()
                .ghost()
                .disabled(disabled)
                .label(lbl)
                .when(mk == kind, |b| b.primary())
                .on_click(move |_, window, cx| {
                    if st_c.read(cx).match_kind == kind {
                        return;
                    }
                    let hint = st_c.update(cx, |s, cx| {
                        let current = s.pattern_input.read(cx).value();
                        match s.match_kind {
                            RuleMatchKind::Path => s.path_hint = Some(clean_display_path(&current)),
                            RuleMatchKind::Msix => s.msix_hint = Some(current.to_string()),
                            RuleMatchKind::Exe => s.exe_hint = Some(current.to_string()),
                        }
                        s.match_kind = kind;
                        s.validation_error = None;
                        cx.notify();
                        match kind {
                            RuleMatchKind::Path => s.path_hint.clone(),
                            RuleMatchKind::Msix => s.msix_hint.clone(),
                            RuleMatchKind::Exe => s.exe_hint.clone(),
                        }
                    });
                    let inp_ent = st_c.read(cx).pattern_input.clone();
                    inp_ent.update(cx, |input, cx| input.set_value(hint.unwrap_or_default(), window, cx));
                    if let Ok(draft) = st_c.read(cx).build_draft(cx) {
                        let rid = st_c.read(cx).rule_id;
                        let _ = app_c.update(cx, |this, cx| this.request_rule_preview(rid, draft, cx));
                    }
                })
        };

        let st_f1 = state.clone();
        let st_f2 = state.clone();
        let st_f3 = state.clone();
        let st_f4 = state.clone();

        let st_save = state.clone();
        let app_save = app_entity.clone();
        let app_del = app_entity.clone();

        dialog
            .centered()
            .entrance(DialogEntrance::FadeSlide)
            .title(title_str)
            .width(px(520.))
            .child(
                v_flex()
                    .id("app-rule-dialog-body")
                    .test_support()
                    .font(ui_font(cx))
                    .gap_3()
                    .text_size(text_rem(14.))
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .child(div().text_color(pal.text_2).child("匹配方式"))
                                    .child(help_tip(
                                        "tip-rule-match-prio",
                                        "生效优先级：完整路径 > MSIX 包标识 > EXE 名称。",
                                        pal,
                                    )),
                            )
                            .child(
                                segmented_bar(pal)
                                    .self_start()
                                    .child(mk_kind_btn("rule-mk-path", "完整路径", RuleMatchKind::Path, false, st_path, app_p1))
                                    .child(
                                        mk_kind_btn(
                                            "rule-mk-msix",
                                            "MSIX 包标识",
                                            RuleMatchKind::Msix,
                                            !allow_msix,
                                            st_msix,
                                            app_p2,
                                        )
                                        .tooltip(if allow_msix {
                                            "按商店应用包标识匹配"
                                        } else {
                                            "当前程序无 MSIX 包标识，不可用"
                                        }),
                                    )
                                    .child(mk_kind_btn("rule-mk-exe", "EXE 名称", RuleMatchKind::Exe, false, st_exe, app_p3)),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(div().text_color(pal.text_2).child("匹配表达式"))
                            .child(Input::new(&inp).id("rule-pattern-input").small()),
                    )
                    .child(
                        v_flex()
                            .gap_2()
                            .py_2()
                            .border_t_1()
                            .border_b_1()
                            .border_color(pal.border)
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child("从应用排行隐藏")
                                            .child(help_tip(
                                                "tip-rule-hide",
                                                "仅从排行榜折叠到「其他应用」，仍计入应用总量。",
                                                pal,
                                            )),
                                    )
                                    .child(
                                        Switch::new("rule-fl-hide")
                                            .checked(flags.hide_from_ranking)
                                            .on_change(move |v: &bool, _, cx| {
                                                st_f1.update(cx, |s, _| {
                                                    s.flags.hide_from_ranking = *v
                                                });
                                            }),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child("从应用总量排除")
                                            .child(help_tip(
                                                "tip-rule-excl",
                                                "将该应用的流量从净总量、趋势、排行与占比中排除，原始记录保留。",
                                                pal,
                                            )),
                                    )
                                    .child(
                                        Switch::new("rule-fl-excl")
                                            .checked(flags.exclude_from_app_total)
                                            .on_change(move |v: &bool, _, cx| {
                                                st_f2.update(cx, |s, _| {
                                                    s.flags.exclude_from_app_total = *v
                                                });
                                            }),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child("标记为代理核心")
                                            .child(help_tip(
                                                "tip-rule-proxy",
                                                "标记后，新流量单独统计；可识别的历史流量不计入应用总量，原始记录保留。",
                                                pal,
                                            )),
                                    )
                                    .child(
                                        Switch::new("rule-fl-proxy")
                                            .checked(flags.is_proxy_core)
                                            .on_change(move |v: &bool, _, cx| {
                                                st_f3.update(cx, |s, _| {
                                                    s.flags.is_proxy_core = *v
                                                });
                                            }),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child("停止应用采集")
                                            .child(help_tip(
                                                "tip-rule-stop",
                                                "停止为该应用记录新的应用级流量，不影响网卡物理接口统计。",
                                                pal,
                                            )),
                                    )
                                    .child(
                                        Switch::new("rule-fl-stop")
                                            .checked(flags.disable_app_capture)
                                            .on_change(move |v: &bool, _, cx| {
                                                st_f4.update(cx, |s, _| {
                                                    s.flags.disable_app_capture = *v
                                                });
                                            }),
                                    ),
                            ),
                    )
                    .when_some(preview, |el, prev| {
                        let matched_names: Vec<String> = prev
                            .matched_apps
                            .iter()
                            .take(6)
                            .map(|a| a.display_name.clone())
                            .collect();
                        el.child(
                            v_flex()
                                .id("rule-preview-box")
                                .test_support()
                                .p_2p5()
                                .rounded(px(5.))
                                .bg(pal.bg_subtle)
                                .border_1()
                                .border_color(if prev.duplicate_rule_id.is_some() {
                                    pal.up
                                } else {
                                    pal.border
                                })
                                .gap_1()
                                .child(
                                    div()
                                        .text_color(pal.text_1)
                                        .child(format!("预计命中应用：{} 项", prev.total_matches)),
                                )
                                .when(!matched_names.is_empty(), |e| {
                                    let list_text = if prev.total_matches as usize > matched_names.len() {
                                        format!("{} 等 {} 项", matched_names.join("、"), prev.total_matches)
                                    } else {
                                        matched_names.join("、")
                                    };
                                    e.child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(pal.text_2)
                                            .child(list_text),
                                    )
                                })
                                .when_some(prev.duplicate_rule_id, |e, dup_id| {
                                    e.child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .text_color(pal.up)
                                            .child(ui_icon(IconName::TriangleAlert, 13.5, pal.up))
                                            .child(format!(
                                                "已存在相同匹配规则（规则 #{dup_id}），保存将冲突或覆盖"
                                            )),
                                    )
                                }),
                        )
                    })
                    .when_some(preview_err, |el, err| {
                        el.child(div().text_color(pal.err).child(format!("预览校验失败：{err}")))
                    })
                    .when_some(err_msg, |el, err| {
                        el.child(
                            div()
                                .id("rule-dlg-error")
                                .test_support()
                                .text_color(pal.err)
                                .child(err),
                        )
                    }),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_between()
                    .child(
                        h_flex().when_some(rule_id, |el, rid| {
                            let app_d = app_del.clone();
                            el.child(
                                action_btn_danger_outline("rule-dialog-delete", "删除此规则", pal)
                                    .on_click(move |_, window, cx| {
                                        window.close_dialog(cx);
                                        let _ = app_d.update(cx, |this, cx| {
                                            this.submit_delete_rules(vec![rid], window, cx);
                                        });
                                    }),
                            )
                        }),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                action_btn_secondary("rule-dialog-cancel", "取消", pal)
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            )
                            .child(
                                Button::new("rule-dialog-save")
                                    .small()
                                    .primary()
                                    .label("保存规则")
                                    .on_click(move |_, window, cx| {
                                        match st_save.read(cx).build_draft(cx) {
                                            Ok(draft) => {
                                                let rid = st_save.read(cx).rule_id;
                                                window.close_dialog(cx);
                                                let _ = app_save.update(cx, |this, cx| {
                                                    this.submit_upsert_rule(rid, draft, window, cx);
                                                });
                                            }
                                            Err(err) => {
                                                st_save.update(cx, |s, cx| {
                                                    s.validation_error = Some(err);
                                                    cx.notify();
                                                });
                                            }
                                        }
                                    }),
                            ),
                    ),
            )
    })
}

pub struct FirewallEditorState {
    pub rule_id: Option<Id>,
    pub name_input: Entity<InputState>,
    pub target_is_sid: bool,
    pub allow_package_sid: bool,
    pub path_hint: Option<String>,
    original_path: Option<String>,
    pub derived_sid_hint: Option<String>,
    pub verified_msix_apps: Vec<(String, String, String)>,
    pub target_input: Entity<InputState>,
    _target_sub: Option<Subscription>,
    pub action: FirewallAction,
    pub direction: FirewallDirection,
    pub protocol: FirewallProtocol,
    pub local_ports_input: Entity<InputState>,
    pub remote_ports_input: Entity<InputState>,
    pub remote_cidrs_input: Entity<InputState>,
    pub profile_mask: u8,
    pub enabled: bool,
    pub validation_error: Option<String>,
}

impl FirewallEditorState {
    fn switch_target(&mut self, use_sid: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.target_is_sid == use_sid || (use_sid && !self.allow_package_sid) {
            return;
        }
        let current = self.target_input.read(cx).value();
        let next = if use_sid {
            self.path_hint = Some(clean_display_path(&current));
            self.derived_sid_hint.clone()
        } else {
            self.derived_sid_hint = Some(current.to_string());
            self.path_hint.clone()
        };
        self.target_is_sid = use_sid;
        self.validation_error = None;
        self.target_input.update(cx, |input, cx| input.set_value(next.unwrap_or_default(), window, cx));
        cx.notify();
    }

    pub fn build_spec(&self, cx: &App) -> Result<FirewallSpec, String> {
        let name = self.name_input.read(cx).value().trim().to_string();
        let target_val = self.target_input.read(cx).value().trim().to_string();
        let target = if self.target_is_sid {
            if !self.allow_package_sid {
                return Err("当前目标无已验证的 MSIX 身份，禁止使用 Package SID 目标".into());
            }
            FirewallTarget::PackageSid(target_val)
        } else {
            let path = clean_display_path(&target_val);
            let unchanged = self.original_path.as_ref().filter(|original| clean_display_path(original) == path);
            FirewallTarget::Path(unchanged.cloned().unwrap_or(path))
        };
        let local_ports = parse_port_ranges(self.local_ports_input.read(cx).value().as_str())?;
        let remote_ports = parse_port_ranges(self.remote_ports_input.read(cx).value().as_str())?;
        let remote_cidrs = parse_remote_cidrs(self.remote_cidrs_input.read(cx).value().as_str())?;
        let spec = FirewallSpec {
            name,
            target,
            action: self.action,
            direction: self.direction,
            protocol: self.protocol,
            local_ports,
            remote_ports,
            remote_cidrs,
            profile_mask: self.profile_mask,
            enabled: self.enabled,
        };
        validate_firewall_spec(&spec)?;
        Ok(spec)
    }
}

/// Opens the Firewall Rule Editor dialog for creating or editing a rule in the `NetFacet` group.
pub fn open_firewall_rule_dialog(
    app_entity: WeakEntity<NetFacetApp>,
    apps: &[AppRow],
    existing: Option<FirewallRow>,
    prefill_app: Option<AppIdentity>,
    pal: Palette,
    window: &mut Window,
    cx: &mut Context<NetFacetApp>,
) -> DialogId {
    let rule_id = existing.as_ref().map(|r| r.id);
    let mut known_apps: Vec<_> = apps.iter().map(|row| row.app.clone()).collect();
    if let Some(app) = &prefill_app {
        if !known_apps.iter().any(|known| known.id == app.id) {
            known_apps.push(app.clone());
        }
    }
    for app in &mut known_apps {
        app.exe_path = app.exe_path.as_deref().map(|path| clean_display_path(path).to_lowercase());
    }
    let verified_msix_apps: Vec<(String, String, String)> = apps
        .iter()
        .filter_map(|r| {
            let family = r.app.msix_key.as_deref()?;
            let sid = derive_package_sid_from_family(family).ok()?;
            Some((r.app.display_name.clone(), family.to_string(), sid))
        })
        .collect();

    let mut initial_err: Option<String> = None;
    let mut path_hint: Option<String> = None;
    let mut original_path = None;
    let mut derived_sid_hint: Option<String> = None;
    let allow_package_sid: bool;

    let (init_name, init_sid, init_target, init_act, init_dir, init_proto, init_lp, init_rp, init_cidrs, init_mask, init_en) =
        if let Some(row) = existing {
            let (is_sid, tgt) = match row.desired.target {
                FirewallTarget::Path(p) => {
                    let path = clean_display_path(&p);
                    original_path = Some(p);
                    path_hint = Some(path.clone());
                    (false, path)
                }
                FirewallTarget::PackageSid(s) => {
                    derived_sid_hint = Some(s.clone());
                    (true, s)
                }
            };
            allow_package_sid = is_sid || !verified_msix_apps.is_empty();
            (
                row.desired.name,
                is_sid,
                tgt,
                row.desired.action,
                row.desired.direction,
                row.desired.protocol,
                format_port_ranges(&row.desired.local_ports),
                format_port_ranges(&row.desired.remote_ports),
                row.desired.remote_cidrs.join(", "),
                row.desired.profile_mask,
                row.desired.enabled,
            )
        } else if let Some(app) = prefill_app {
            path_hint = app.exe_path.as_deref().map(clean_display_path);
            if let Some(family) = app.msix_key.as_deref() {
                match derive_package_sid_from_family(family) {
                    Ok(sid) => {
                        derived_sid_hint = Some(sid);
                    }
                    Err(err) => {
                        initial_err = Some(err);
                    }
                }
            }
            // Strict MSIX identity guard: apps without a verified MSIX identity cannot use PackageSid.
            allow_package_sid = derived_sid_hint.is_some();
            let (is_sid, tgt) = if let Some(p) = path_hint.clone() {
                (false, p)
            } else if let Some(sid) = derived_sid_hint.clone() {
                (true, sid)
            } else {
                (false, String::new())
            };
            (
                format!("阻止 {} 出站", app.display_name),
                is_sid,
                tgt,
                FirewallAction::Block,
                FirewallDirection::Outbound,
                FirewallProtocol::Any,
                String::new(),
                String::new(),
                String::new(),
                0b111,
                true,
            )
        } else {
            allow_package_sid = !verified_msix_apps.is_empty();
            derived_sid_hint = verified_msix_apps.first().map(|(_, _, sid)| sid.clone());
            (
                String::new(),
                false,
                String::new(),
                FirewallAction::Block,
                FirewallDirection::Outbound,
                FirewallProtocol::Any,
                String::new(),
                String::new(),
                String::new(),
                0b111,
                true,
            )
        };

    let name_input = cx.new(|cx| {
        let mut i = InputState::new(window, cx).placeholder("规则名称（例：阻止某应用出站）");
        i.set_value(init_name, window, cx);
        i
    });
    let target_input = cx.new(|cx| {
        let mut i = InputState::new(window, cx)
            .placeholder("输入程序路径或应用包 SID");
        i.set_value(init_target, window, cx);
        i
    });
    let local_ports_input = cx.new(|cx| {
        let mut i = InputState::new(window, cx).placeholder("留空为全部（如 80, 443）");
        i.set_value(init_lp, window, cx);
        i
    });
    let remote_ports_input = cx.new(|cx| {
        let mut i = InputState::new(window, cx).placeholder("留空为全部（如 443）");
        i.set_value(init_rp, window, cx);
        i
    });
    let remote_cidrs_input = cx.new(|cx| {
        let mut i = InputState::new(window, cx).placeholder("留空为全部（如 192.168.1.0/24）");
        i.set_value(init_cidrs, window, cx);
        i
    });

    let state = cx.new(|_| FirewallEditorState {
        rule_id,
        name_input,
        target_is_sid: init_sid,
        allow_package_sid,
        path_hint,
        original_path,
        derived_sid_hint,
        verified_msix_apps,
        target_input: target_input.clone(),
        _target_sub: None,
        action: init_act,
        direction: init_dir,
        protocol: init_proto,
        local_ports_input,
        remote_ports_input,
        remote_cidrs_input,
        profile_mask: init_mask,
        enabled: init_en,
        validation_error: initial_err,
    });
    let state_for_sub = state.downgrade();
    let sub = cx.subscribe_in(&target_input, window, move |_, input, ev, window, cx| {
        let Some(state) = state_for_sub.upgrade() else { return };
        if matches!(ev, InputEvent::Blur) && !state.read(cx).target_is_sid {
            format_path_input(input, window, cx);
        } else if matches!(ev, InputEvent::Change) {
            cx.notify();
        }
    });
    state.update(cx, |state, _| state._target_sub = Some(sub));

    let title_str = if rule_id.is_some() {
        "编辑防火墙规则"
    } else {
        "新建防火墙规则"
    };

    window.open_dialog(cx, move |dialog, _window, cx| {
        let st = state.read(cx);
        let name_inp = st.name_input.clone();
        let tgt_inp = st.target_input.clone();
        let lp_inp = st.local_ports_input.clone();
        let rp_inp = st.remote_ports_input.clone();
        let cidr_inp = st.remote_cidrs_input.clone();
        let is_sid = st.target_is_sid;
        let allow_sid = st.allow_package_sid;
        let msix_choices = st.verified_msix_apps.clone();
        let act = st.action;
        let dir = st.direction;
        let proto = st.protocol;
        let mask = st.profile_mask;
        let enabled = st.enabled;
        let err_msg = st.validation_error.clone();

        // Live matched-apps preview sharing the exact same WinAPI `derive_package_sid_from_family` helper
        let current_target = {
            let value = tgt_inp.read(cx).value();
            if is_sid {
                FirewallTarget::PackageSid(value.trim().to_string())
            } else {
                FirewallTarget::Path(clean_display_path(&value).to_lowercase())
            }
        };
        let matched: Vec<String> = preview_firewall_target_matches_with_sid(
            &current_target,
            &known_apps,
            |family| derive_package_sid_from_family(family).ok(),
        )
        .into_iter()
        .map(|a| a.display_name.clone())
        .collect();

        let target_sec = build_fw_target_section(
            state.clone(),
            tgt_inp,
            is_sid,
            allow_sid,
            msix_choices,
            matched,
            pal,
        );
        let adp_row = build_fw_action_dir_proto_row(state.clone(), act, dir, proto, pal);
        let ports_row = build_fw_ports_and_cidrs(lp_inp, rp_inp, cidr_inp, pal);
        let prof_row = build_fw_profiles_and_enabled(state.clone(), mask, enabled, pal);
        let footer = build_fw_footer(state.clone(), app_entity.clone(), pal);

        dialog
            .centered()
            .entrance(DialogEntrance::FadeSlide)
            .title(title_str)
            .width(px(560.))
            .child(
                v_flex()
                    .id("fw-rule-dialog-body")
                    .test_support()
                    .font(ui_font(cx))
                    .gap_2p5()
                    .text_size(text_rem(14.))
                    .child(
                        v_flex()
                            .gap_1()
                            .child(div().text_color(pal.text_2).child("规则名称"))
                            .child(Input::new(&name_inp).id("fw-dlg-name").small()),
                    )
                    .child(target_sec)
                    .child(adp_row)
                    .child(ports_row)
                    .child(prof_row)
                    .when_some(err_msg, |el, err| {
                        el.child(
                            div()
                                .id("fw-dlg-error")
                                .test_support()
                                .text_color(pal.err)
                                .child(err),
                        )
                    }),
            )
            .footer(footer)
    })
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn build_fw_target_section(
    state: Entity<FirewallEditorState>,
    tgt_inp: Entity<InputState>,
    is_sid: bool,
    allow_sid: bool,
    msix_choices: Vec<(String, String, String)>,
    matched: Vec<String>,
    pal: Palette,
) -> AnyElement {
    let st_t1 = state.clone();
    let st_t2 = state.clone();
    v_flex()
        .gap_1()
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(div().text_color(pal.text_2).child("目标程序"))
                        .child(help_tip(
                            "tip-fw-group-scope",
                            "规则仅写入 Windows 防火墙「NetFacet」规则组，不影响系统其他规则。",
                            pal,
                        )),
                )
                .child(
                    segmented_bar(pal)
                        .child(
                            Button::new("fw-dlg-tgt-path")
                                .small()
                                .ghost()
                                .label("EXE 路径")
                                .when(!is_sid, |b| b.primary())
                                .on_click(move |_, window, cx| {
                                    st_t1.update(cx, |state, cx| state.switch_target(false, window, cx));
                                }),
                        )
                        .child(
                            Button::new("fw-dlg-tgt-sid")
                                .small()
                                .ghost()
                                .disabled(!allow_sid)
                                .label("应用包 SID")
                                .tooltip(if allow_sid {
                                    "按应用包 SID 匹配商店应用"
                                } else {
                                    "当前目标无已验证的商店应用身份，不可用"
                                })
                                .when(is_sid, |b| b.primary())
                                .on_click(move |_, window, cx| {
                                    st_t2.update(cx, |state, cx| state.switch_target(true, window, cx));
                                }),
                        ),
                ),
        )
        .child(Input::new(&tgt_inp).id("fw-dlg-target").small())
        .when(is_sid && !msix_choices.is_empty(), |el| {
            let st_pick = state.clone();
            el.child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .items_center()
                    .child(div().text_color(pal.text_3).child("从商店应用选择："))
                    .children(msix_choices.into_iter().enumerate().map(
                        |(ix, (app_name, _family, sid))| {
                            let st_c = st_pick.clone();
                            Button::new(("fw-dlg-msix-pick", ix))
                                .small()
                                .ghost()
                                .label(app_name)
                                .on_click(move |_, window, cx| {
                                    let inp = st_c.read(cx).target_input.clone();
                                    inp.update(cx, |i, cx| {
                                        i.set_value(sid.clone(), window, cx);
                                    });
                                    st_c.update(cx, |s, cx| {
                                        s.target_is_sid = true;
                                        s.derived_sid_hint = Some(sid.clone());
                                        s.validation_error = None;
                                        cx.notify();
                                    });
                                })
                        },
                    )),
            )
        })
        .child(
            div()
                .id("fw-dlg-match-preview")
                .test_support()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_color(if matched.is_empty() { pal.text_3 } else { pal.accent })
                .child(if matched.is_empty() {
                    "尚无匹配应用".to_string()
                } else {
                    format!("匹配应用：{}", matched.join("、"))
                }),
        )
        .into_any_element()
}

#[inline(never)]
fn build_fw_action_group(
    state: Entity<FirewallEditorState>,
    act: FirewallAction,
    pal: Palette,
) -> AnyElement {
    let st_a1 = state.clone();
    let st_a2 = state;
    h_flex()
        .gap_1()
        .items_center()
        .child(div().text_color(pal.text_2).child("动作："))
        .child(
            Button::new("fw-dlg-act-block")
                .small()
                .ghost()
                .label("阻止")
                .when(act == FirewallAction::Block, |b| b.primary())
                .on_click(move |_, _, cx| {
                    st_a1.update(cx, |s, cx| {
                        s.action = FirewallAction::Block;
                        cx.notify();
                    });
                }),
        )
        .child(
            Button::new("fw-dlg-act-allow")
                .small()
                .ghost()
                .label("允许")
                .when(act == FirewallAction::Allow, |b| b.primary())
                .on_click(move |_, _, cx| {
                    st_a2.update(cx, |s, cx| {
                        s.action = FirewallAction::Allow;
                        cx.notify();
                    });
                }),
        )
        .into_any_element()
}

#[inline(never)]
fn build_fw_direction_group(
    state: Entity<FirewallEditorState>,
    dir: FirewallDirection,
    pal: Palette,
) -> AnyElement {
    let st_d1 = state.clone();
    let st_d2 = state;
    h_flex()
        .gap_1()
        .items_center()
        .child(div().text_color(pal.text_2).child("方向："))
        .child(
            Button::new("fw-dlg-dir-out")
                .small()
                .ghost()
                .label("出站")
                .when(dir == FirewallDirection::Outbound, |b| b.primary())
                .on_click(move |_, _, cx| {
                    st_d1.update(cx, |s, cx| {
                        s.direction = FirewallDirection::Outbound;
                        cx.notify();
                    });
                }),
        )
        .child(
            Button::new("fw-dlg-dir-in")
                .small()
                .ghost()
                .label("入站")
                .when(dir == FirewallDirection::Inbound, |b| b.primary())
                .on_click(move |_, _, cx| {
                    st_d2.update(cx, |s, cx| {
                        s.direction = FirewallDirection::Inbound;
                        cx.notify();
                    });
                }),
        )
        .into_any_element()
}

#[inline(never)]
fn build_fw_protocol_group(
    state: Entity<FirewallEditorState>,
    proto: FirewallProtocol,
    pal: Palette,
) -> AnyElement {
    let st_p1 = state.clone();
    let st_p2 = state.clone();
    let st_p3 = state;
    h_flex()
        .gap_1()
        .items_center()
        .child(div().text_color(pal.text_2).child("协议："))
        .child(
            Button::new("fw-dlg-proto-any")
                .small()
                .ghost()
                .label("全部")
                .when(proto == FirewallProtocol::Any, |b| b.primary())
                .on_click(move |_, _, cx| {
                    st_p1.update(cx, |s, cx| {
                        s.protocol = FirewallProtocol::Any;
                        cx.notify();
                    });
                }),
        )
        .child(
            Button::new("fw-dlg-proto-tcp")
                .small()
                .ghost()
                .label("TCP")
                .when(proto == FirewallProtocol::Tcp, |b| b.primary())
                .on_click(move |_, _, cx| {
                    st_p2.update(cx, |s, cx| {
                        s.protocol = FirewallProtocol::Tcp;
                        cx.notify();
                    });
                }),
        )
        .child(
            Button::new("fw-dlg-proto-udp")
                .small()
                .ghost()
                .label("UDP")
                .when(proto == FirewallProtocol::Udp, |b| b.primary())
                .on_click(move |_, _, cx| {
                    st_p3.update(cx, |s, cx| {
                        s.protocol = FirewallProtocol::Udp;
                        cx.notify();
                    });
                }),
        )
        .into_any_element()
}

#[inline(never)]
fn build_fw_action_dir_proto_row(
    state: Entity<FirewallEditorState>,
    act: FirewallAction,
    dir: FirewallDirection,
    proto: FirewallProtocol,
    pal: Palette,
) -> AnyElement {
    h_flex()
        .gap_4()
        .child(build_fw_action_group(state.clone(), act, pal))
        .child(build_fw_direction_group(state.clone(), dir, pal))
        .child(build_fw_protocol_group(state, proto, pal))
        .into_any_element()
}

#[inline(never)]
fn build_fw_ports_and_cidrs(
    lp_inp: Entity<InputState>,
    rp_inp: Entity<InputState>,
    cidr_inp: Entity<InputState>,
    pal: Palette,
) -> AnyElement {
    v_flex()
        .gap_2p5()
        .child(
            h_flex()
                .gap_2()
                .child(
                    v_flex()
                        .flex_1()
                        .gap_1()
                        .child(div().text_color(pal.text_2).child("本地端口（可选）"))
                        .child(Input::new(&lp_inp).id("fw-dlg-lports").small()),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .gap_1()
                        .child(div().text_color(pal.text_2).child("远程端口（可选）"))
                        .child(Input::new(&rp_inp).id("fw-dlg-rports").small()),
                ),
        )
        .child(
            v_flex()
                .gap_1()
                .child(div().text_color(pal.text_2).child("远程 IP / CIDR（可选）"))
                .child(Input::new(&cidr_inp).id("fw-dlg-cidrs").small()),
        )
        .into_any_element()
}

#[inline(never)]
fn build_fw_profiles_and_enabled(
    state: Entity<FirewallEditorState>,
    mask: u8,
    enabled: bool,
    pal: Palette,
) -> AnyElement {
    let st_en = state.clone();
    h_flex()
        .justify_between()
        .items_center()
        .child(
            h_flex()
                .gap_3()
                .items_center()
                .child(div().text_color(pal.text_2).child("网络类型："))
                .children([
                    ("fw-dlg-prof-dom", "域", 1),
                    ("fw-dlg-prof-priv", "专用", 2),
                    ("fw-dlg-prof-pub", "公用", 4),
                ].into_iter().map(|(id, label, bit)| {
                    let state = state.clone();
                    Checkbox::new(id)
                        .small()
                        .label(label)
                        .checked(mask & bit != 0)
                        .on_change(move |checked, _, cx| {
                            state.update(cx, |state, cx| {
                                if *checked {
                                    state.profile_mask |= bit;
                                } else {
                                    state.profile_mask &= !bit;
                                }
                                cx.notify();
                            });
                        })
                })),
        )
        .child(
            h_flex()
                .gap_1p5()
                .items_center()
                .child(div().text_color(pal.text_2).child("启用"))
                .child(
                    Switch::new("fw-dlg-enabled")
                        .checked(enabled)
                        .on_change(move |v: &bool, _, cx| {
                            st_en.update(cx, |s, _| s.enabled = *v);
                        }),
                ),
        )
        .into_any_element()
}

#[inline(never)]
fn build_fw_footer(
    st_save: Entity<FirewallEditorState>,
    app_save: WeakEntity<NetFacetApp>,
    pal: Palette,
) -> AnyElement {
    h_flex()
        .w_full()
        .justify_end()
        .gap_2()
        .child(
            action_btn_secondary("fw-dlg-cancel", "取消", pal)
                .on_click(|_, window, cx| window.close_dialog(cx)),
        )
        .child(
            Button::new("fw-dlg-save")
                .small()
                .primary()
                .label("保存防火墙规则")
                .on_click(move |_, window, cx| match st_save.read(cx).build_spec(cx) {
                    Ok(spec) => {
                        let rid = st_save.read(cx).rule_id;
                        window.close_dialog(cx);
                        let _ = app_save.update(cx, |this, cx| {
                            this.submit_upsert_firewall(rid, spec, window, cx);
                        });
                    }
                    Err(err) => {
                        st_save.update(cx, |s, cx| {
                            s.validation_error = Some(err);
                            cx.notify();
                        });
                    }
                }),
        )
        .into_any_element()
}

struct DeviceRenameState {
    device_id: Id,
    label_input: Entity<InputState>,
    watched: bool,
    error: Option<String>,
}

pub fn open_device_rename_dialog(
    app_entity: WeakEntity<NetFacetApp>,
    device: DeviceRow,
    pal: Palette,
    window: &mut Window,
    cx: &mut Context<NetFacetApp>,
) -> DialogId {
    let label_input = cx.new(|cx| {
        let mut i = InputState::new(window, cx).placeholder("设备名称");
        i.set_value(device.label.clone(), window, cx);
        i
    });
    let state = cx.new(|_| DeviceRenameState {
        device_id: device.id,
        label_input,
        watched: device.watched,
        error: None,
    });

    window.open_dialog(cx, move |dialog, _window, cx| {
        let st = state.read(cx);
        let inp = st.label_input.clone();
        let watched = st.watched;
        let err = st.error.clone();
        let st_w = state.clone();
        let st_s = state.clone();
        let app_s = app_entity.clone();

        dialog
            .centered()
            .entrance(DialogEntrance::FadeSlide)
            .title("重命名局域网设备")
            .width(px(400.))
            .child(
                v_flex()
                    .font(ui_font(cx))
                    .gap_3()
                    .text_size(text_rem(14.))
                    .child(Input::new(&inp).id("dev-rename-input").small())
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child("关注此设备（上下线提醒）")
                            .child(
                                Switch::new("dev-rename-watch")
                                    .checked(watched)
                                    .on_change(move |v: &bool, _, cx| {
                                        st_w.update(cx, |s, _| s.watched = *v);
                                    }),
                            ),
                    )
                    .when_some(err, |el, e| el.child(div().text_color(pal.err).child(e))),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        action_btn_secondary("dev-ren-cancel", "取消", pal)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("dev-ren-save")
                            .small()
                            .primary()
                            .label("保存")
                            .on_click(move |_, window, cx| {
                                let label = st_s.read(cx).label_input.read(cx).value().trim().to_string();
                                if label.is_empty() {
                                    st_s.update(cx, |s, cx| {
                                        s.error = Some("设备名称不能为空".into());
                                        cx.notify();
                                    });
                                    return;
                                }
                                let id = st_s.read(cx).device_id;
                                let watched = st_s.read(cx).watched;
                                window.close_dialog(cx);
                                let _ = app_s.update(cx, |this, cx| {
                                    this.submit_update_device(id, label, watched, window, cx);
                                });
                            }),
                    ),
            )
    })
}

struct DeviceMergeState {
    keep: DeviceRow,
    candidates: Vec<DeviceRow>,
    selected_remove_ids: HashSet<Id>,
    error: Option<String>,
}

pub fn open_device_merge_dialog(
    app_entity: WeakEntity<NetFacetApp>,
    keep: DeviceRow,
    all_devices: Vec<DeviceRow>,
    pal: Palette,
    window: &mut Window,
    cx: &mut Context<NetFacetApp>,
) -> DialogId {
    let candidates: Vec<DeviceRow> = all_devices
        .into_iter()
        .filter(|d| d.id != keep.id)
        .collect();
    let state = cx.new(|_| DeviceMergeState {
        keep,
        candidates,
        selected_remove_ids: HashSet::new(),
        error: None,
    });

    window.open_dialog(cx, move |dialog, _window, cx| {
        let st = state.read(cx);
        let keep_name = st.keep.label.clone();
        let keep_id = st.keep.id;
        let cands = st.candidates.clone();
        let selected = st.selected_remove_ids.clone();
        let err = st.error.clone();
        let st_save = state.clone();
        let app_save = app_entity.clone();

        dialog
            .centered()
            .entrance(DialogEntrance::FadeSlide)
            .title("手动合并随机 MAC 设备")
            .width(px(460.))
            .child(
                v_flex()
                    .font(ui_font(cx))
                    .gap_2p5()
                    .text_size(text_rem(14.))
                    .child(
                        div()
                            .text_color(pal.text_2)
                            .child(format!("保留主设备：「{keep_name}」。勾选要并入该设备的重复记录：")),
                    )
                    .when(cands.is_empty(), |el| {
                        el.child(div().text_color(pal.text_3).child("当前没有其他可合并设备"))
                    })
                    .when(!cands.is_empty(), |el| {
                        el.child(
                            v_flex()
                                .id("dev-merge-cand-list")
                                .max_h(px(260.))
                                .overflow_y_scroll()
                                .gap_1()
                                .children(cands.into_iter().map(|c| {
                                    let cid = c.id;
                                    let is_sel = selected.contains(&cid);
                                    let mac = c.addresses.first().map(|a| a.mac.as_str()).unwrap_or("—");
                                    let st_c = state.clone();
                                    popover_check_item(
                                        ("dev-merge-cand", cid as usize),
                                        format!("{}（{}）", c.label, mac),
                                        is_sel,
                                        false,
                                        None,
                                        pal,
                                    )
                                    .on_click(move |_, _, cx| {
                                        st_c.update(cx, |s, cx| {
                                            if !s.selected_remove_ids.remove(&cid) {
                                                s.selected_remove_ids.insert(cid);
                                            }
                                            s.error = None;
                                            cx.notify();
                                        });
                                    })
                                })),
                        )
                    })
                    .when_some(err, |el, e| el.child(div().text_color(pal.err).child(e))),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        action_btn_secondary("dev-merge-cancel", "取消", pal)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("dev-merge-confirm")
                            .small()
                            .primary()
                            .label("确认合并")
                            .on_click(move |_, window, cx| {
                                let remove_ids: Vec<Id> = st_save
                                    .read(cx)
                                    .selected_remove_ids
                                    .iter()
                                    .copied()
                                    .collect();
                                if let Err(err) = validate_device_merge(keep_id, &remove_ids) {
                                    st_save.update(cx, |s, cx| {
                                        s.error = Some(err);
                                        cx.notify();
                                    });
                                    return;
                                }
                                window.close_dialog(cx);
                                let _ = app_save.update(cx, |this, cx| {
                                    this.submit_merge_devices(keep_id, remove_ids, window, cx);
                                });
                            }),
                    ),
            )
    })
}

/// Opens a reusable explicit confirmation dialog for destructive operations.
pub fn open_confirm_dialog(
    title: impl Into<String>,
    description: impl Into<String>,
    confirm_label: impl Into<String>,
    pal: Palette,
    window: &mut Window,
    cx: &mut Context<NetFacetApp>,
    on_confirm: impl Fn(&mut Window, &mut App) + 'static,
) -> DialogId {
    let title = title.into();
    let description = description.into();
    let confirm_label = confirm_label.into();
    let on_confirm = Rc::new(on_confirm);

    window.open_dialog(cx, move |dialog, _window, cx| {
        let cb = on_confirm.clone();
        dialog
            .centered()
            .entrance(DialogEntrance::FadeSlide)
            .title(title.clone())
            .width(px(440.))
            .child(
                div()
                    .id("confirm-dialog-desc")
                    .test_support()
                    .font(ui_font(cx))
                    .text_size(text_rem(14.))
                    .text_color(pal.text_2)
                    .child(description.clone()),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        action_btn_secondary("confirm-dlg-cancel", "取消", pal)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("confirm-dlg-ok")
                            .small()
                            .primary()
                            .label(confirm_label.clone())
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                cb(window, cx);
                            }),
                    ),
            )
    })
}

/// Opens an explicit UAC elevation prompt when a standard user triggers an admin mutation.
pub fn open_uac_confirm_dialog(
    app_entity: WeakEntity<NetFacetApp>,
    action: ElevatedAction,
    pal: Palette,
    window: &mut Window,
    cx: &mut Context<NetFacetApp>,
) -> DialogId {
    let summary = describe_elevated_action(&action);
    window.open_dialog(cx, move |dialog, _window, cx| {
        let action_c = action.clone();
        let app_c = app_entity.clone();
        dialog
            .centered()
            .entrance(DialogEntrance::FadeSlide)
            .title("需要管理员权限")
            .width(px(470.))
            .child(
                v_flex()
                    .id("uac-confirm-body")
                    .test_support()
                    .font(ui_font(cx))
                    .gap_2()
                    .text_size(text_rem(14.))
                    .child(
                        div()
                            .text_color(pal.text_1)
                            .child(format!("即将执行管理操作：{summary}")),
                    )
                    .child(
                        div()
                            .text_color(pal.text_2)
                            .child("当前处于只读模式。确认后将弹出 Windows 管理员授权（UAC）以执行本次管理操作，不会自动或静默提权。"),
                    ),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        action_btn_secondary("uac-dlg-cancel", "取消", pal)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("uac-dlg-run")
                            .small()
                            .primary()
                            .label("通过 UAC 确认执行")
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                let a = action_c.clone();
                                let _ = app_c.update(cx, |this, cx| {
                                    this.run_uac_elevated_action(a, cx);
                                });
                            }),
                    ),
            )
    })
}
