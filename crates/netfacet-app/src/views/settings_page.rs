//! Settings navigation, preference editors, and service diagnostics.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use gpui_kit::{
    AnyElement, Context, Entity, FontWeight, Hsla, ScrollEvent, ScrollHandle, TestSupportExt as _,
    Window,
    assets::IconName,
    component::{
        Disableable as _, ElementExt as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::InputState,
        scroll::ScrollableElement as _,
        slider::{Slider, SliderState},
        switch::Switch,
        v_flex,
    },
    div,
    prelude::*,
    px,
};
use netfacet_protocol::{
    CollectionSettings, ComponentState, DiscoverySettings, Id, LimitsSettings,
    NotificationSettings, RuleMatch, RuleRow, Scope, SettingsDomain, SettingsSection,
    SettingsSnapshot, StorageSettings,
};
use netfacet_view_logic::{
    format::{RateUnit, SizeBase, clean_display_path, fmt_size},
    history_nav::WeekStart,
    live_chart::YAxisMode,
    pages_logic::{DiagnosticsHealthLevel, fmt_local_datetime, summarize_diagnostics},
};

use crate::{
    autostart::AutostartStatus,
    brand::ui_icon,
    pipe_client::{JobPurpose, ServiceConnectionState},
    state::{
        ActiveJobEntry, BackendMode, CurveStyle, NetFacetViewModel, OverviewLayout, ProportionBasis,
    },
    theme::{AccentChoice, Palette, ThemeMode, TypeToken, UiScale, mono_font, text_rem},
    views::{
        proxy_catalog_modal::render_proxy_catalog_summary_row,
        ui_kit::{
            action_btn_danger_outline, action_btn_primary, action_btn_secondary, action_btn_subtle,
            panel_card, help_tip, page_title, section_title, segmented_bar, status_pill,
        },
    },
};

pub const SETTINGS_SECTIONS: [(&str, &str); 8] = [
    ("general", "常规"),
    ("appearance", "外观"),
    ("charts", "图表"),
    ("rules", "统计与规则"),
    ("storage", "历史与存储"),
    ("notifications", "通知与限额"),
    ("lan", "局域网"),
    ("advanced", "高级"),
];

fn settings_anchor_icon(id: &str) -> IconName {
    match id {
        "general" => IconName::SlidersHorizontal,
        "appearance" => IconName::Monitor,
        "charts" => IconName::ChartLine,
        "rules" => IconName::ListFilter,
        "storage" => IconName::Database,
        "notifications" => IconName::Bell,
        "lan" => IconName::Wifi,
        "advanced" => IconName::Activity,
        _ => IconName::Settings,
    }
}

pub fn settings_section_element_id(id: &str) -> &'static str {
    match id {
        "general" => "sec-general",
        "appearance" => "sec-appearance",
        "charts" => "sec-charts",
        "rules" => "sec-rules",
        "storage" => "sec-storage",
        "notifications" => "sec-notifications",
        "lan" => "sec-lan",
        "advanced" => "sec-advanced",
        _ => "sec-general",
    }
}

mod search;
pub use search::SettingsSearchAction;

#[derive(Default)]
pub struct SettingsScrollTracker {
    pub content_origin_y: f32,
    pub section_offsets: HashMap<&'static str, f32>,
    search: search::SearchResults,
    pub last_synced_offset_y: Option<f32>,
    pub last_synced_max_y: Option<f32>,
}

impl SettingsScrollTracker {
    pub fn compute_active_section(&self, scroll_y: f32, max_scroll_y: f32) -> &'static str {
        let scrolled = (-scroll_y).max(0.0);
        if max_scroll_y > 2.0 && scrolled >= max_scroll_y - 4.0 {
            return "advanced";
        }
        let mut active = "general";
        for (sec, _) in SETTINGS_SECTIONS {
            if let Some(&sec_y) = self.section_offsets.get(sec) {
                if sec_y <= scrolled + 28.0 {
                    active = sec;
                }
            }
        }
        active
    }

    pub fn sync_if_changed(&mut self, scroll_y: f32, max_scroll_y: f32) -> Option<&'static str> {
        if self.section_offsets.is_empty() {
            return None;
        }
        let offset_changed = self
            .last_synced_offset_y
            .is_none_or(|prev| (prev - scroll_y).abs() > 0.5);
        let max_changed = self
            .last_synced_max_y
            .is_none_or(|prev| (prev - max_scroll_y).abs() > 0.5);
        if !offset_changed && !max_changed {
            return None;
        }
        self.last_synced_offset_y = Some(scroll_y);
        self.last_synced_max_y = Some(max_scroll_y);
        Some(self.compute_active_section(scroll_y, max_scroll_y))
    }

    pub fn record_synced(&mut self, scroll_y: f32, max_scroll_y: f32) {
        self.last_synced_offset_y = Some(scroll_y);
        self.last_synced_max_y = Some(max_scroll_y);
    }
}

pub struct SettingsHandlers<V: 'static> {
    pub on_mutate_pref:
        Rc<dyn Fn(&mut V, Box<dyn FnOnce(&mut NetFacetViewModel)>, &mut Window, &mut Context<V>)>,
    pub on_toggle_autostart: Rc<dyn Fn(&mut V, bool, &mut Window, &mut Context<V>)>,
    pub on_update_service_section:
        Rc<dyn Fn(&mut V, SettingsSection, &mut Window, &mut Context<V>)>,
    pub on_reset_service_domain: Rc<dyn Fn(&mut V, SettingsDomain, &mut Window, &mut Context<V>)>,
    pub on_add_rule: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_edit_rule: Rc<dyn Fn(&mut V, RuleRow, &mut Window, &mut Context<V>)>,
    pub on_delete_rule: Rc<dyn Fn(&mut V, Id, String, &mut Window, &mut Context<V>)>,
    pub on_open_proxy_catalog: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_open_custom_rules: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_srum_import: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_cancel_job: Rc<dyn Fn(&mut V, u64, &mut Window, &mut Context<V>)>,
    pub on_storage_backup: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_storage_restore: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_storage_retry: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_export_diagnostics: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_refresh_diagnostics: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_copy_diagnostics: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_toggle_diagnostics_raw: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_anchor: Rc<dyn Fn(&mut V, &'static str, &mut Window, &mut Context<V>)>,
    pub on_search: Rc<dyn Fn(&mut V, SettingsSearchAction, &mut Window, &mut Context<V>)>,
    pub on_scroll_sync: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
}

fn default_service_snapshot() -> SettingsSnapshot {
    SettingsSnapshot {
        revision: 0,
        history_time_zone: String::new(),
        collection: CollectionSettings::default(),
        storage: StorageSettings::default(),
        limits: LimitsSettings::default(),
        discovery: DiscoverySettings::default(),
        notifications: NotificationSettings::default(),
    }
}

fn diag_health_colors(level: DiagnosticsHealthLevel, pal: Palette) -> (Hsla, Hsla) {
    match level {
        DiagnosticsHealthLevel::Healthy => (pal.ok, pal.ok_soft),
        DiagnosticsHealthLevel::Attention => (pal.up, pal.up_fill),
        DiagnosticsHealthLevel::Degraded => (pal.err, pal.err_soft),
    }
}

fn job_progress_pct(job: &ActiveJobEntry) -> u32 {
    match job.status.total_units {
        Some(t) if t > 0 => ((job.status.completed_units * 100) / t).min(100) as u32,
        _ => 0,
    }
}

/// grouped setting card row shell (`px_4 py_2`, clean border separator, child indent).
fn set_row_shell(pal: Palette, child: bool) -> gpui_kit::Div {
    h_flex()
        .px_4()
        .py_2()
        .when(child, |el| {
            el.pl_7()
                .bg(pal.bg_subtle)
                .border_l_2()
                .border_color(pal.accent)
        })
        .border_b_1()
        .border_color(pal.border)
        .justify_between()
        .items_center()
        .flex_wrap()
        .gap_3()
}

struct SettingsBuildCtx<'a, V: 'static> {
    vm: &'a NetFacetViewModel,
    pal: Palette,
    kw: &'a str,
    section: (&'static str, &'static str),
    tracker: &'a Rc<RefCell<SettingsScrollTracker>>,
    svc_disabled: bool,
    svc_settings: &'a SettingsSnapshot,
    tz_offset_min: i32,
    handlers: &'a SettingsHandlers<V>,
}

impl<V: 'static> SettingsBuildCtx<'_, V> {
    fn row(&self, name: &'static str, aliases: &'static str, child: bool) -> gpui_kit::Div {
        self.track_row(name, aliases, set_row_shell(self.pal, child))
            .child(
                div()
                    .text_size(text_rem(if child { 14. } else { 14.5 }))
                    .text_color(if child {
                        self.pal.text_2
                    } else {
                        self.pal.text_1
                    })
                    .child(name),
            )
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn settings_switch_row<V: 'static>(
    ctx: &SettingsBuildCtx<'_, V>,
    id: &'static str,
    label: &'static str,
    aliases: &'static str,
    tip: Option<(&'static str, &'static str)>,
    checked: bool,
    child: bool,
    toggle: fn(&mut NetFacetViewModel, bool),
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = ctx.pal;
    let cb = ctx.handlers.on_mutate_pref.clone();
    ctx.track_row(label, aliases, set_row_shell(pal, child))
        .child(
            h_flex()
                .gap_1p5()
                .items_center()
                .child(
                    div()
                        .text_size(text_rem(14.5))
                        .text_color(if child { pal.text_2 } else { pal.text_1 })
                        .child(label),
                )
                .when_some(tip, |el, (tid, ttxt)| el.child(help_tip(tid, ttxt, pal))),
        )
        .child(Switch::new(id).checked(checked).on_change(cx.listener(
            move |this, val: &bool, window, cx| {
                let v = *val;
                cb(this, Box::new(move |vm| toggle(vm, v)), window, cx);
            },
        )))
        .into_any_element()
}

#[inline(never)]
fn push_settings_section(
    sec_id: &'static str,
    title: &'static str,
    rows: Vec<AnyElement>,
    pal: Palette,
    tracker: &Rc<RefCell<SettingsScrollTracker>>,
    section_elements: &mut Vec<AnyElement>,
) {
    let tr = tracker.clone();
    section_elements.push(
        v_flex()
            .id(settings_section_element_id(sec_id))
            .test_support()
            .gap_2p5()
            .on_prepaint(move |bounds, _, _| {
                let mut guard = tr.borrow_mut();
                let rel_y = (f32::from(bounds.origin.y) - guard.content_origin_y).max(0.0);
                guard.section_offsets.insert(sec_id, rel_y);
            })
            .child(section_title(title, pal))
            .child(panel_card(pal).overflow_hidden().children(rows))
            .into_any_element(),
    );
}

#[inline(never)]
fn build_settings_general_rows<V: 'static>(
    ctx: &SettingsBuildCtx<'_, V>,
    cx: &mut Context<V>,
) -> Vec<AnyElement> {
    let vm = ctx.vm;
    let pal = ctx.pal;
    let mut rows = Vec::new();
    {
        let (checked, status_desc, status_col) = match &vm.view.autostart_status {
            AutostartStatus::Enabled { .. } => {
                (true, "已启用（随当前用户登录自动启动）".to_string(), pal.ok)
            }
            AutostartStatus::EnabledOtherPath { command } => (
                true,
                format!("启动项路径或参数不匹配（{command}），关闭后重新开启可更新"),
                pal.up,
            ),
            AutostartStatus::Disabled => (false, "未启用".into(), pal.text_3),
            AutostartStatus::Unavailable(reason) => {
                (false, format!("启动项状态不可用：{reason}"), pal.err)
            }
        };
        let on_as = ctx.handlers.on_toggle_autostart.clone();
        rows.push(
            ctx.track_row(
                "开机自启动",
                "启动项 注册表 当前用户 hkcu 登录 自动启动 启动时隐藏至托盘 后台启动",
                set_row_shell(pal, false),
            )
            .id("pref-autostart-row")
            .test_support()
            .child(
                v_flex()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(
                                div()
                                    .text_size(text_rem(14.5))
                                    .text_color(pal.text_1)
                                    .child("开机自启动"),
                            )
                            .child(help_tip(
                                "tip-autostart",
                                "仅在开启时为当前用户配置登录启动项，不影响其他系统用户。",
                                pal,
                            )),
                    )
                    .child(
                        div()
                            .text_size(text_rem(13.))
                            .text_color(status_col)
                            .child(status_desc),
                    ),
            )
            .child(
                Switch::new("pref-autostart")
                    .checked(checked)
                    .on_change(cx.listener(move |this, val: &bool, window, cx| {
                        on_as(this, *val, window, cx);
                    })),
            )
            .into_any_element(),
        );
    }
    if vm.view.autostart_status.is_enabled_for_current() {
        rows.push(settings_switch_row(
            ctx,
            "pref-starthidden",
            "自启动时隐藏至托盘",
            "启动最小化 后台启动 登录",
            None,
            vm.prefs.autostart_hidden,
            true,
            |vm, v| vm.prefs.autostart_hidden = v,
            cx,
        ));
    }
    rows.push(settings_switch_row(
        ctx,
        "pref-closetray",
        "关闭窗口后留在托盘",
        "关闭到托盘 最小化 后台运行",
        Some((
            "tip-close-tray",
            "关闭窗口后可从托盘重新打开。最小化仍保留任务栏图标。",
        )),
        vm.prefs.close_to_tray,
        false,
        |vm, v| vm.prefs.close_to_tray = v,
        cx,
    ));
    rows.push(settings_switch_row(
        ctx,
        "pref-single-click-detail",
        "单击应用行时立即打开详情面板",
        "应用列表 单击详情 点击详情",
        None,
        vm.prefs.open_detail_on_single_click,
        false,
        |vm, v| vm.prefs.open_detail_on_single_click = v,
        cx,
    ));
    rows
}

#[inline(never)]
fn build_settings_theme_row<V: 'static>(
    ctx: &SettingsBuildCtx<'_, V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let vm = ctx.vm;
    let pal = ctx.pal;
    let cb1 = ctx.handlers.on_mutate_pref.clone();
    let cb2 = ctx.handlers.on_mutate_pref.clone();
    let cb3 = ctx.handlers.on_mutate_pref.clone();
    ctx.row(
        "外观主题",
        "外观模式 跟随系统 深色 浅色 暗黑 夜间 亮色 黑暗",
        false,
    )
    .child(
        segmented_bar(pal)
            .child(
                Button::new("pref-theme-system")
                    .small()
                    .ghost()
                    .label("跟随系统")
                    .when(vm.prefs.follow_system_theme, |b| b.primary())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cb1(
                            this,
                            Box::new(|vm| vm.prefs.follow_system_theme = true),
                            window,
                            cx,
                        );
                    })),
            )
            .child(
                Button::new("pref-theme-dark")
                    .small()
                    .ghost()
                    .label("深色")
                    .when(
                        !vm.prefs.follow_system_theme && vm.prefs.theme == ThemeMode::Dark,
                        |b| b.primary(),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cb2(
                            this,
                            Box::new(|vm| {
                                vm.prefs.follow_system_theme = false;
                                vm.prefs.theme = ThemeMode::Dark;
                            }),
                            window,
                            cx,
                        );
                    })),
            )
            .child(
                Button::new("pref-theme-light")
                    .small()
                    .ghost()
                    .label("浅色")
                    .when(
                        !vm.prefs.follow_system_theme && vm.prefs.theme == ThemeMode::Light,
                        |b| b.primary(),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cb3(
                            this,
                            Box::new(|vm| {
                                vm.prefs.follow_system_theme = false;
                                vm.prefs.theme = ThemeMode::Light;
                            }),
                            window,
                            cx,
                        );
                    })),
            ),
    )
    .into_any_element()
}

#[inline(never)]
fn build_settings_accent_row<V: 'static>(
    ctx: &SettingsBuildCtx<'_, V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = ctx.pal;
    let prefs = &ctx.vm.prefs;
    let mode = prefs.effective_theme(ctx.vm.view.system_theme);
    let check_color = pal.accent_foreground();
    let check_size = 14. * prefs.ui_scale.factor();
    ctx.track_row(
        "界面强调色",
        "颜色 配色 蓝色 天蓝 青色 翠绿 草绿 琥珀 橙色 珊瑚红 玫红 兰紫 紫色 中性灰",
        set_row_shell(pal, false),
    )
    .child(
        h_flex()
            .flex_shrink_0()
            .gap_2()
            .child(
                div()
                    .text_size(text_rem(14.5))
                    .text_color(pal.text_1)
                    .child("界面强调色"),
            )
            .child(
                div()
                    .min_w(text_rem(46.))
                    .whitespace_nowrap()
                    .text_size(TypeToken::Body.rem())
                    .text_color(pal.accent_text)
                    .child(prefs.accent.label()),
            ),
    )
    .child(
        h_flex()
            .flex_1()
            .min_w_0()
            .flex_wrap()
            .justify_end()
            .gap_1()
            .children(AccentChoice::ALL.into_iter().map(|accent| {
                let cb = ctx.handlers.on_mutate_pref.clone();
                let active = prefs.accent == accent;
                let color = accent.color_for_mode(mode);
                Button::new(("acc-pick", accent as usize))
                    .ghost()
                    .small()
                    .w(text_rem(28.))
                    .h(text_rem(28.))
                    .p_0()
                    .rounded_full()
                    .accessibility_label(accent.label())
                    .tooltip(accent.label())
                    .toggled(active)
                    .when(active, |button| button.border_2().border_color(color))
                    .child(
                        h_flex()
                            .size(text_rem(20.))
                            .flex_shrink_0()
                            .rounded_full()
                            .justify_center()
                            .bg(color)
                            .when(active, |dot| {
                                dot.child(ui_icon(IconName::Check, check_size, check_color))
                            }),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cb(this, Box::new(move |vm| vm.prefs.accent = accent), window, cx);
                    }))
            })),
    )
    .into_any_element()
}

#[inline(never)]
fn build_settings_overview_layout_row<V: 'static>(
    ctx: &SettingsBuildCtx<'_, V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let vm = ctx.vm;
    let pal = ctx.pal;
    let cb1 = ctx.handlers.on_mutate_pref.clone();
    let cb2 = ctx.handlers.on_mutate_pref.clone();
    let side_by_side = vm.prefs.overview_widgets.pack_rows(true).iter().any(|row| {
        row.iter().any(|item| item.id == crate::state::OverviewWidgetId::LiveChart)
            && row.iter().any(|item| item.id == crate::state::OverviewWidgetId::PeriodTrend)
    });
    ctx.row("概览双图布局", "概览布局 左右并排 上下堆叠", false)
        .child(
            segmented_bar(pal)
                .child(
                    Button::new("pref-ov-side")
                        .small()
                        .ghost()
                        .icon(IconName::Columns2)
                        .label("左右并排")
                        .when(side_by_side, |b| b.primary())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if side_by_side { return; }
                            cb1(
                                this,
                                Box::new(|vm| {
                                    vm.prefs.overview_layout = OverviewLayout::SideBySide;
                                    vm.prefs
                                        .overview_widgets
                                        .set_col_span(crate::state::OverviewWidgetId::LiveChart, 8);
                                    vm.prefs.overview_widgets.set_col_span(
                                        crate::state::OverviewWidgetId::PeriodTrend,
                                        4,
                                    );
                                }),
                                window,
                                cx,
                            );
                        })),
                )
                .child(
                    Button::new("pref-ov-stack")
                        .small()
                        .ghost()
                        .icon(IconName::Rows2)
                        .label("上下堆叠")
                        .when(!side_by_side, |b| {
                            b.primary()
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if !side_by_side { return; }
                            cb2(
                                this,
                                Box::new(|vm| {
                                    vm.prefs.overview_layout = OverviewLayout::Stacked;
                                    vm.prefs.overview_widgets.set_col_span(
                                        crate::state::OverviewWidgetId::LiveChart,
                                        12,
                                    );
                                    vm.prefs.overview_widgets.set_col_span(
                                        crate::state::OverviewWidgetId::PeriodTrend,
                                        12,
                                    );
                                }),
                                window,
                                cx,
                            );
                        })),
                ),
        )
        .into_any_element()
}

#[inline(never)]
fn build_settings_prop_basis_row<V: 'static>(
    ctx: &SettingsBuildCtx<'_, V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let vm = ctx.vm;
    let pal = ctx.pal;
    let cb1 = ctx.handlers.on_mutate_pref.clone();
    let cb2 = ctx.handlers.on_mutate_pref.clone();
    ctx.row("占比条计算基准", "占比基准 相对最大 总流量", true)
        .child(
            segmented_bar(pal)
                .child(
                    Button::new("pref-pb-max")
                        .small()
                        .ghost()
                        .label("相对最大值")
                        .when(
                            vm.prefs.proportion_basis == ProportionBasis::Relative,
                            |b| b.primary(),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cb1(
                                this,
                                Box::new(|vm| {
                                    vm.prefs.proportion_basis = ProportionBasis::Relative
                                }),
                                window,
                                cx,
                            );
                        })),
                )
                .child(
                    Button::new("pref-pb-tot")
                        .small()
                        .ghost()
                        .label("占应用汇总百分比")
                        .when(vm.prefs.proportion_basis == ProportionBasis::Total, |b| {
                            b.primary()
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cb2(
                                this,
                                Box::new(|vm| vm.prefs.proportion_basis = ProportionBasis::Total),
                                window,
                                cx,
                            );
                        })),
                ),
        )
        .into_any_element()
}

#[inline(never)]
fn build_settings_appearance_rows<V: 'static>(
    ctx: &SettingsBuildCtx<'_, V>,
    ui_scale_slider: &Entity<SliderState>,
    cx: &mut Context<V>,
) -> Vec<AnyElement> {
    let vm = ctx.vm;
    let pal = ctx.pal;
    let mut rows = Vec::new();
    rows.push(build_settings_theme_row(ctx, cx));
    {
        let cur_scale = vm.prefs.ui_scale;
        let slider_scale = UiScale::new(ui_scale_slider.read(cx).value().end().round() as u8);
        let cb_dec = ctx.handlers.on_mutate_pref.clone();
        let cb_inc = ctx.handlers.on_mutate_pref.clone();
        let cb_rst = ctx.handlers.on_mutate_pref.clone();
        let control_height = px(28.);
        let step_button = |id: &'static str, icon: IconName, disabled: bool| {
            Button::new(id)
                .ghost()
                .compact()
                .size(control_height)
                .rounded(px(6.))
                .bg(pal.bg_card)
                .border_1()
                .border_color(pal.border)
                .disabled(disabled)
                .child(ui_icon(
                    icon,
                    13.,
                    if disabled { pal.text_3 } else { pal.text_1 },
                ))
        };
        rows.push(
            ctx.track_row(
                "界面比例",
                "界面缩放 缩放比例 滑条 字体大小 字号 信息密度 紧凑 舒展 行高 放大 缩小 dpi",
                set_row_shell(pal, false),
            )
            .id("pref-ui-scale-row")
            .test_support()
            .items_start()
            .child(
                h_flex()
                    .h(control_height)
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_size(TypeToken::Body.rem())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(pal.text_1)
                            .child("界面比例"),
                    )
                    .child(
                        div()
                            .id("pref-ui-scale-value")
                            .test_support()
                            .w(px(52.))
                            .text_center()
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(pal.bg_subtle)
                            .border_1()
                            .border_color(pal.border)
                            .text_size(TypeToken::Micro.rem())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.accent_text)
                            .child(slider_scale.short_label()),
                    ),
            )
            .child(
                h_flex()
                    .items_start()
                    .gap_2()
                    .child(
                        step_button(
                            "pref-ui-scale-dec",
                            IconName::Minus,
                            cur_scale.pct() <= UiScale::MIN_PCT,
                        )
                        .tooltip("缩小 5%")
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                cb_dec(
                                    this,
                                    Box::new(|vm| {
                                        let next = vm.prefs.ui_scale.step_down();
                                        vm.prefs.set_ui_scale(next);
                                    }),
                                    window,
                                    cx,
                                );
                            },
                        )),
                    )
                    .child(
                        v_flex()
                            .w(px(210.))
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .id("pref-ui-scale-slider-host")
                                    .test_support()
                                    .aria_label(slider_scale.short_label())
                                    .w_full()
                                    .h(control_height)
                                    .items_center()
                                    .child(
                                        Slider::new(ui_scale_slider)
                                            .horizontal()
                                            .accessibility_label("界面比例"),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .justify_between()
                                    .font(mono_font(cx))
                                    .text_size(TypeToken::Micro.rem())
                                    .text_color(pal.text_3)
                                    .child(div().flex_1().child(format!("{}%", UiScale::MIN_PCT)))
                                    .child(UiScale::default().short_label())
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_right()
                                            .child(format!("{}%", UiScale::MAX_PCT)),
                                    ),
                            ),
                    )
                    .child(
                        step_button(
                            "pref-ui-scale-inc",
                            IconName::Plus,
                            cur_scale.pct() >= UiScale::MAX_PCT,
                        )
                        .tooltip("放大 5%")
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                cb_inc(
                                    this,
                                    Box::new(|vm| {
                                        let next = vm.prefs.ui_scale.step_up();
                                        vm.prefs.set_ui_scale(next);
                                    }),
                                    window,
                                    cx,
                                );
                            },
                        )),
                    )
                    .child(
                        action_btn_subtle("pref-ui-scale-reset", "恢复默认", pal)
                            .h(control_height)
                            .disabled(cur_scale.is_default())
                            .tooltip("恢复 100%（Ctrl+0）")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cb_rst(
                                    this,
                                    Box::new(|vm| vm.prefs.set_ui_scale(UiScale::default())),
                                    window,
                                    cx,
                                );
                            })),
                    ),
            )
            .into_any_element(),
        );
    }
    rows.push(build_settings_accent_row(ctx, cx));
    rows.push(build_settings_overview_layout_row(ctx, cx));
    rows.push(settings_switch_row(
        ctx,
        "pref-prop-bars",
        "应用列表显示占比条",
        "应用占比 比例条",
        None,
        vm.prefs.show_proportion_bars,
        false,
        |vm, v| vm.prefs.show_proportion_bars = v,
        cx,
    ));
    if vm.prefs.show_proportion_bars {
        rows.push(build_settings_prop_basis_row(ctx, cx));
    }
    rows
}

#[inline(never)]
fn build_settings_yaxis_rows<V: 'static>(
    ctx: &SettingsBuildCtx<'_, V>,
    cx: &mut Context<V>,
) -> Vec<AnyElement> {
    let vm = ctx.vm;
    let pal = ctx.pal;
    let mut rows = Vec::new();
    let cb_a = ctx.handlers.on_mutate_pref.clone();
    let cb_l = ctx.handlers.on_mutate_pref.clone();
    let cb_f = ctx.handlers.on_mutate_pref.clone();
    let is_fixed = matches!(vm.prefs.y_axis_mode, YAxisMode::Fixed(_));
    rows.push(
        ctx.row("Y 轴缩放模式", "y轴 量程 自动 对数 固定上限 纵轴", false)
            .child(
                segmented_bar(pal)
                    .child(
                        Button::new("pref-y-auto")
                            .small()
                            .ghost()
                            .label("自动")
                            .when(vm.prefs.y_axis_mode == YAxisMode::AutoLinear, |b| {
                                b.primary()
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cb_a(
                                    this,
                                    Box::new(|vm| vm.prefs.y_axis_mode = YAxisMode::AutoLinear),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("pref-y-log")
                            .small()
                            .ghost()
                            .label("对数")
                            .when(vm.prefs.y_axis_mode == YAxisMode::Log, |b| b.primary())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cb_l(
                                    this,
                                    Box::new(|vm| vm.prefs.y_axis_mode = YAxisMode::Log),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("pref-y-fixed")
                            .small()
                            .ghost()
                            .label("固定上限")
                            .when(is_fixed, |b| b.primary())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cb_f(
                                    this,
                                    Box::new(|vm| {
                                        if !matches!(vm.prefs.y_axis_mode, YAxisMode::Fixed(_)) {
                                            vm.prefs.y_axis_mode =
                                                YAxisMode::Fixed(50.0 * 1_048_576.0);
                                        }
                                    }),
                                    window,
                                    cx,
                                );
                            })),
                    ),
            )
            .into_any_element(),
    );
    if let YAxisMode::Fixed(cur_max) = vm.prefs.y_axis_mode {
        let caps: [(f64, &'static str); 4] = [
            (10.0 * 1_048_576.0, "10 MB/s"),
            (50.0 * 1_048_576.0, "50 MB/s"),
            (100.0 * 1_048_576.0, "100 MB/s"),
            (500.0 * 1_048_576.0, "500 MB/s"),
        ];
        rows.push(
            ctx.row("固定 Y 轴上限", "固定y轴上限 纵轴 量程", true)
                .child(
                    segmented_bar(pal).children(caps.into_iter().enumerate().map(
                        |(i, (val, lbl))| {
                            let cb = ctx.handlers.on_mutate_pref.clone();
                            let active = (cur_max - val).abs() < 1024.0;
                            Button::new(("pref-ycap", i))
                                .small()
                                .ghost()
                                .label(lbl)
                                .when(active, |b| b.primary())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cb(
                                        this,
                                        Box::new(move |vm| {
                                            vm.prefs.y_axis_mode = YAxisMode::Fixed(val)
                                        }),
                                        window,
                                        cx,
                                    );
                                }))
                        },
                    )),
                )
                .into_any_element(),
        );
    }
    rows
}

#[inline(never)]
fn build_settings_charts_rows<V: 'static>(
    ctx: &SettingsBuildCtx<'_, V>,
    cx: &mut Context<V>,
) -> Vec<AnyElement> {
    let vm = ctx.vm;
    let pal = ctx.pal;
    let mut rows = Vec::new();
    {
        rows.push(
            ctx.row("默认实时时间窗", "默认时间窗 实时波形 60s 120s 300s", false)
                .child(
                    segmented_bar(pal).children(
                        [(30_u32, "30s"), (60, "1m"), (120, "2m"), (300, "5m")]
                            .into_iter()
                            .map(|(s, lbl)| {
                                let cb = ctx.handlers.on_mutate_pref.clone();
                                Button::new(("pref-wave-w", s as usize))
                                    .small()
                                    .ghost()
                                    .label(lbl)
                                    .when(vm.prefs.default_wave_window_secs == s, |b| b.primary())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cb(
                                            this,
                                            Box::new(move |vm| {
                                                vm.prefs.default_wave_window_secs = s;
                                                vm.view.live_chart.temp_window_secs = s;
                                            }),
                                            window,
                                            cx,
                                        );
                                    }))
                            }),
                    ),
                )
                .into_any_element(),
        );
    }
    {
        let cur_coll = ctx.svc_settings.collection.clone();
        let cur_sample_ms = if ctx.svc_disabled {
            vm.prefs.sample_interval_ms
        } else {
            cur_coll.sample_interval_ms
        };
        rows.push(
            ctx.track_row(
                "采样间隔",
                "采样分辨率 250ms 500ms 1000ms 2000ms",
                set_row_shell(pal, false),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .text_size(TypeToken::Body.rem())
                            .text_color(pal.text_1)
                            .child("采样间隔"),
                    )
                    .child(help_tip(
                        "tip-sample-rate",
                        "间隔越短，越容易看清短时变化。图表刷新速度独立于采样间隔。",
                        pal,
                    )),
            )
            .child(
                segmented_bar(pal).children(
                    [
                        (250_u32, "250 ms"),
                        (500, "500 ms"),
                        (1000, "1 秒"),
                        (2000, "2 秒"),
                    ]
                    .into_iter()
                    .map(|(ms, lbl)| {
                        let cb_s = ctx.handlers.on_update_service_section.clone();
                        let cb_p = ctx.handlers.on_mutate_pref.clone();
                        let mut next_coll = cur_coll.clone();
                        next_coll.sample_interval_ms = ms;
                        let is_live = vm.data.mode == BackendMode::LiveService;
                        Button::new(("pref-sample", ms as usize))
                            .xsmall()
                            .ghost()
                            .disabled(ctx.svc_disabled)
                            .label(lbl)
                            .when(!ctx.svc_disabled && cur_sample_ms == ms, |b| b.primary())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if is_live {
                                    cb_s(
                                        this,
                                        SettingsSection::Collection(next_coll.clone()),
                                        window,
                                        cx,
                                    );
                                }
                                cb_p(
                                    this,
                                    Box::new(move |vm| vm.prefs.sample_interval_ms = ms),
                                    window,
                                    cx,
                                );
                            }))
                    }),
                ),
            )
            .into_any_element(),
        );
    }
    rows.push(settings_switch_row(
        ctx,
        "pref-area-fill",
        "填充曲线下方区域",
        "面积填充 阴影",
        None,
        vm.prefs.area_fill,
        false,
        |vm, v| vm.prefs.area_fill = v,
        cx,
    ));
    rows.push(settings_switch_row(
        ctx,
        "pref-smooth-scroll",
        "平滑滚动",
        "滚动动画",
        None,
        vm.prefs.smooth_scroll,
        false,
        |vm, v| vm.prefs.smooth_scroll = v,
        cx,
    ));
    rows.push(settings_switch_row(
        ctx,
        "pref-wave-legend",
        "显示实时图例",
        "波形图例",
        None,
        vm.prefs.show_wave_legend,
        false,
        |vm, v| vm.prefs.show_wave_legend = v,
        cx,
    ));
    rows.push(settings_switch_row(
        ctx,
        "pref-guides",
        "显示峰值与均值参考线",
        "平均值 最高值 辅助线",
        None,
        vm.prefs.show_peak_mean_guides,
        false,
        |vm, v| vm.prefs.show_peak_mean_guides = v,
        cx,
    ));
    rows.push(settings_switch_row(
        ctx,
        "pref-overlay-proxy",
        "显示代理流量曲线",
        "代理叠加",
        None,
        vm.prefs.overlay_proxy,
        false,
        |vm, v| vm.prefs.overlay_proxy = v,
        cx,
    ));
    rows.extend(build_settings_yaxis_rows(ctx, cx));
    {
        let cb_curve = ctx.handlers.on_mutate_pref.clone();
        rows.push(
            ctx.row("曲线样式", "折线 平滑 阶梯", false)
                .child(
                    Button::new("pref-curve-style")
                        .small()
                        .ghost()
                        .border_1()
                        .border_color(pal.border)
                        .bg(pal.bg_subtle)
                        .label(match vm.prefs.curve_style {
                            CurveStyle::Linear => "折线",
                            CurveStyle::Smooth => "轻度平滑",
                            CurveStyle::Step => "阶梯",
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cb_curve(
                                this,
                                Box::new(|vm| {
                                    vm.prefs.curve_style = match vm.prefs.curve_style {
                                        CurveStyle::Linear => CurveStyle::Smooth,
                                        CurveStyle::Smooth => CurveStyle::Step,
                                        CurveStyle::Step => CurveStyle::Linear,
                                    };
                                }),
                                window,
                                cx,
                            );
                        })),
                )
                .into_any_element(),
        );
    }
    {
        let cb_unit = ctx.handlers.on_mutate_pref.clone();
        rows.push(
            ctx.row("速率单位", "网速单位 mb/s mbps 字节 比特", false)
                .child(
                    Button::new("pref-rate-unit")
                        .small()
                        .ghost()
                        .border_1()
                        .border_color(pal.border)
                        .bg(pal.bg_subtle)
                        .label(match vm.prefs.rate_unit {
                            RateUnit::BytesPerSec => "MB/s (字节)",
                            RateUnit::BitsPerSec => "Mbps (比特)",
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cb_unit(
                                this,
                                Box::new(|vm| {
                                    vm.prefs.rate_unit = match vm.prefs.rate_unit {
                                        RateUnit::BytesPerSec => RateUnit::BitsPerSec,
                                        RateUnit::BitsPerSec => RateUnit::BytesPerSec,
                                    };
                                }),
                                window,
                                cx,
                            );
                        })),
                )
                .into_any_element(),
        );
    }
    {
        let cb_base = ctx.handlers.on_mutate_pref.clone();
        rows.push(
            ctx.row("容量进制", "容量单位 流量单位 gib gb 1024 1000", false)
                .child(
                    Button::new("pref-size-base")
                        .small()
                        .ghost()
                        .border_1()
                        .border_color(pal.border)
                        .bg(pal.bg_subtle)
                        .label(match vm.prefs.size_base {
                            SizeBase::Iec1024 => "1024 (GiB)",
                            SizeBase::Si1000 => "1000 (GB)",
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cb_base(
                                this,
                                Box::new(|vm| {
                                    vm.prefs.size_base = match vm.prefs.size_base {
                                        SizeBase::Iec1024 => SizeBase::Si1000,
                                        SizeBase::Si1000 => SizeBase::Iec1024,
                                    };
                                }),
                                window,
                                cx,
                            );
                        })),
                )
                .into_any_element(),
        );
    }
    rows
}

#[inline(never)]
fn build_settings_collection_row<V: 'static>(
    ctx: &SettingsBuildCtx<'_, V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let vm = ctx.vm;
    let pal = ctx.pal;
    let dns_comp = match &vm.data.connection {
        ServiceConnectionState::Connected(info) => info
            .components
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case("dns")),
        _ => None,
    };
    let (dns_status_text, dns_status_col) = match dns_comp {
        Some(c) if c.state == ComponentState::Unavailable => (
            format!(
                "不可用：{}",
                c.last_error.as_deref().unwrap_or("无本机 DNS 事件")
            ),
            pal.up,
        ),
        Some(c) if c.state == ComponentState::Failed => (
            format!("异常：{}", c.last_error.as_deref().unwrap_or("未知原因")),
            pal.err,
        ),
        Some(c) if c.state == ComponentState::Running => ("运行中".into(), pal.ok),
        _ => ("就绪".into(), pal.text_3),
    };
    let coll = ctx.svc_settings.collection.clone();
    let mk_coll = |id: &'static str,
                   lbl: &'static str,
                   aliases: &'static str,
                   checked: bool,
                   setter: fn(&mut CollectionSettings, bool),
                   cx: &mut Context<V>| {
        let cb = ctx.handlers.on_update_service_section.clone();
        let base = coll.clone();
        ctx.row(lbl, aliases, false).child(
            Switch::new(id)
                .disabled(ctx.svc_disabled)
                .checked(checked)
                .on_change(cx.listener(move |this, val: &bool, window, cx| {
                    let mut next = base.clone();
                    setter(&mut next, *val);
                    cb(this, SettingsSection::Collection(next), window, cx);
                })),
        )
    };
    let cb_dns = ctx.handlers.on_update_service_section.clone();
    let base_dns = coll.clone();
    v_flex()
        .child(mk_coll(
            "svc-cap-etw",
            "统计应用流量",
            "etw 采集开关 进程流量",
            coll.etw_enabled,
            |c, v| c.etw_enabled = v,
            cx,
        ))
        .child(mk_coll(
            "svc-cap-if",
            "物理 / 虚拟网卡接口计数器采集",
            "物理网卡 物理接口 采集开关",
            coll.interfaces_enabled,
            |c, v| c.interfaces_enabled = v,
            cx,
        ))
        .child(mk_coll(
            "svc-cap-proxy",
            "本地代理核心 / TUN 自动识别建议",
            "梯子 代理识别 vpn 采集开关",
            coll.proxy_suggestions,
            |c, v| c.proxy_suggestions = v,
            cx,
        ))
        .child(
            ctx.track_row("DNS 关联解析", "域名 ptr 反向解析 dns解析 采集开关", set_row_shell(pal, false))
                .child(
                    v_flex()
                        .gap_0p5()
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(
                                    div()
                                        .text_size(text_rem(14.5))
                                        .text_color(pal.text_1)
                                        .child("DNS 关联解析"),
                                )
                                .child(help_tip(
                                    "tip-dns-assoc",
                                    "根据本机 DNS 查询记录关联域名；无本机 DNS 记录时，后台限速 PTR 结果将单独标注为「PTR 反向解析」。",
                                    pal,
                                )),
                        )
                        .child(
                            div()
                                .text_size(text_rem(13.))
                                .text_color(dns_status_col)
                                .child(dns_status_text),
                        ),
                )
                .child(
                    Switch::new("svc-cap-dns")
                        .disabled(ctx.svc_disabled)
                        .checked(coll.dns_enabled)
                        .on_change(cx.listener(move |this, val: &bool, window, cx| {
                            let mut next = base_dns.clone();
                            next.dns_enabled = *val;
                            cb_dns(this, SettingsSection::Collection(next), window, cx);
                        })),
                ),
        )
        .into_any_element()
}

#[inline(never)]
fn build_settings_rules_table_row<V: 'static>(
    ctx: &SettingsBuildCtx<'_, V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let vm = ctx.vm;
    let pal = ctx.pal;
    let on_add = ctx.handlers.on_add_rule.clone();
    ctx.track_row(
        "用户自定义规则",
        "应用规则 统计规则 新建规则 代理 排除 忽略 隐藏 停采 exe ssot 路径 进程名",
        v_flex(),
    )
    .px_4()
    .py_3p5()
    .border_b_1()
    .border_color(pal.border)
    .gap_2p5()
    .child(
        h_flex()
            .justify_between()
            .items_center()
            .gap_2()
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .text_size(text_rem(14.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(pal.text_1)
                            .child(format!("用户自定义规则（{} 条）", vm.data.rules.len())),
                    )
                    .child(help_tip(
                        "tip-rules-ssot",
                        "依次匹配路径、应用包和文件名。删除自定义规则后恢复自动识别。",
                        pal,
                    )),
            )
            .child(
                action_btn_primary("rules-add-btn", "+ 新建规则").on_click(cx.listener(
                    move |this, _, window, cx| {
                        on_add(this, window, cx);
                    },
                )),
            ),
    )
    .child(
        v_flex()
            .id("rules-ssot-table")
            .test_support()
            .border_1()
            .border_color(pal.border)
            .rounded(px(8.))
            .overflow_hidden()
            .when(vm.data.rules.is_empty(), |el| {
                el.child(
                    div()
                        .px_3p5()
                        .py_3p5()
                        .text_size(text_rem(13.5))
                        .text_color(pal.text_3)
                        .child("暂无自定义规则"),
                )
            })
            .children(vm.data.rules.iter().take(3).enumerate().map(|(ix, rule)| {
                let is_last = ix + 1 == vm.data.rules.len().min(3);
                let display_path;
                let (kind_lbl, val) = match &rule.draft.matcher {
                    RuleMatch::Path(p) => {
                        display_path = clean_display_path(p);
                        ("完整路径", display_path.as_str())
                    }
                    RuleMatch::Msix(m) => ("MSIX 包", m.as_str()),
                    RuleMatch::Exe(e) => ("EXE 名称", e.as_str()),
                };
                let mut tags = Vec::new();
                if rule.draft.flags.is_proxy_core {
                    tags.push("代理核心");
                }
                if rule.draft.flags.hide_from_ranking {
                    tags.push("隐藏排行");
                }
                if rule.draft.flags.exclude_from_app_total {
                    tags.push("排除汇总");
                }
                if rule.draft.flags.disable_app_capture {
                    tags.push("停止采集");
                }
                if tags.is_empty() {
                    tags.push("常规应用");
                }
                let r_edit = rule.clone();
                let rid = rule.id;
                let r_name = val.to_string();
                let cb_e = ctx.handlers.on_edit_rule.clone();
                let cb_d = ctx.handlers.on_delete_rule.clone();
                h_flex()
                    .px_3p5()
                    .py_2p5()
                    .when(!is_last, |el| el.border_b_1().border_color(pal.border))
                    .justify_between()
                    .items_center()
                    .gap_3()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_size(text_rem(14.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(pal.text_1)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(val.to_string()),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .flex_wrap()
                                    .text_size(text_rem(12.5))
                                    .child(div().text_color(pal.text_3).child(kind_lbl))
                                    .child(
                                        div().text_color(pal.accent_text).child(tags.join(" · ")),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .flex_shrink_0()
                            .child(
                                action_btn_secondary(("rule-edit", rid as usize), "编辑", pal)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cb_e(this, r_edit.clone(), window, cx);
                                    })),
                            )
                            .child(
                                action_btn_danger_outline(("rule-del", rid as usize), "删除", pal)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cb_d(this, rid, r_name.clone(), window, cx);
                                    })),
                            ),
                    )
            })),
    )
    .when(vm.data.rules.len() > 3, |el| {
        let open = ctx.handlers.on_open_custom_rules.clone();
        el.child(
            h_flex().justify_end().child(
                action_btn_subtle("rules-show-more", "查看全部规则", pal)
                    .on_click(cx.listener(move |this, _, window, cx| open(this, window, cx))),
            ),
        )
    })
    .into_any_element()
}

#[inline(never)]
fn build_settings_rules_rows<V: 'static>(
    ctx: &SettingsBuildCtx<'_, V>,
    cx: &mut Context<V>,
) -> Vec<AnyElement> {
    let vm = ctx.vm;
    let pal = ctx.pal;
    let mut rows = Vec::new();
    {
        let cb1 = ctx.handlers.on_mutate_pref.clone();
        let cb2 = ctx.handlers.on_mutate_pref.clone();
        rows.push(
            ctx.row("默认统计口径", "应用流量 物理接口", false)
                .child(
                    segmented_bar(pal)
                        .child(
                            Button::new("pref-def-sc-app")
                                .small()
                                .ghost()
                                .label("应用流量")
                                .when(vm.prefs.default_scope == Scope::App, |b| b.primary())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cb1(
                                        this,
                                        Box::new(|vm| vm.prefs.default_scope = Scope::App),
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new("pref-def-sc-phys")
                                .small()
                                .ghost()
                                .label("物理接口流量")
                                .when(vm.prefs.default_scope == Scope::Physical, |b| b.primary())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cb2(
                                        this,
                                        Box::new(|vm| vm.prefs.default_scope = Scope::Physical),
                                        window,
                                        cx,
                                    );
                                })),
                        ),
                )
                .into_any_element(),
        );
    }
    {
        rows.push(
            ctx.row("每周起始日", "周一 周日 周六 日历 星期", false)
                .child(
                    segmented_bar(pal).children(
                        [
                            (WeekStart::Monday, "周一"),
                            (WeekStart::Sunday, "周日"),
                            (WeekStart::Saturday, "周六"),
                        ]
                        .into_iter()
                        .map(|(ws, lbl)| {
                            let cb = ctx.handlers.on_mutate_pref.clone();
                            Button::new(("pref-ws", ws as usize))
                                .small()
                                .ghost()
                                .label(lbl)
                                .when(vm.prefs.week_start == ws, |b| b.primary())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cb(
                                        this,
                                        Box::new(move |vm| vm.prefs.week_start = ws),
                                        window,
                                        cx,
                                    );
                                }))
                        }),
                    ),
                )
                .into_any_element(),
        );
    }
    rows.push(build_settings_collection_row(ctx, cx));
    rows.push(build_settings_rules_table_row(ctx, cx));
    rows.push(
        ctx.track_row(
            "内置代理核心识别库",
            "梯子 加速器 代理识别 内置识别 管理识别库",
            v_flex(),
        )
        .child(render_proxy_catalog_summary_row(
            vm,
            pal,
            vm.prefs.metrics(),
            cx,
            ctx.handlers.on_open_proxy_catalog.clone(),
        ))
        .into_any_element(),
    );
    rows
}

#[inline(never)]
fn build_settings_srum_row<V: 'static>(
    ctx: &SettingsBuildCtx<'_, V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let vm = ctx.vm;
    let pal = ctx.pal;
    let srum_job = vm.view.active_job_for(JobPurpose::SrumImport).cloned();
    let srum_summary = match vm.data.srum_status.as_ref() {
        Some(s) => {
            let ts = s
                .last_run_ms
                .map(|ms| fmt_local_datetime(ms, ctx.tz_offset_min))
                .unwrap_or_else(|| "尚未执行".into());
            format!(
                "最近执行：{ts} · 已导入 {} 条 · 跳过 {} 条",
                s.imported_rows, s.skipped_rows
            )
        }
        None => {
            if vm.data.mode == BackendMode::LiveService && !vm.data.connection.is_connected() {
                "未连接到监控服务".into()
            } else {
                "尚未执行导入".into()
            }
        }
    };
    let srum_err_text = vm
        .data
        .srum_status
        .as_ref()
        .and_then(|s| s.error.as_ref().map(|e| e.message.clone()))
        .or_else(|| vm.data.srum_error.clone());
    let on_imp = ctx.handlers.on_srum_import.clone();
    let on_c = ctx.handlers.on_cancel_job.clone();

    ctx.track_row(
        "导入 Windows 流量历史",
        "srum 历史导入 导入历史 粗粒度 跳过",
        v_flex(),
    )
    .id("srum-status-card")
    .test_support()
    .px_4()
    .py_3()
    .border_b_1()
    .border_color(pal.border)
    .gap_1p5()
    .child(
        h_flex()
            .justify_between()
            .items_center()
            .flex_wrap()
            .gap_3()
            .child(
                v_flex()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .child(
                                div()
                                    .text_size(text_rem(14.5))
                                    .text_color(pal.text_1)
                                    .child("导入 Windows 流量历史"),
                            )
                            .child(help_tip(
                                "tip-srum-import",
                                "Windows 保存的用量记录精度较低，可在历史统计中单独查看。",
                                pal,
                            )),
                    )
                    .child(
                        div()
                            .text_size(text_rem(13.))
                            .text_color(pal.text_2)
                            .child(srum_summary),
                    ),
            )
            .child(if let Some(job) = srum_job {
                let jid = job.job_id;
                let cancelling = job.cancelling;
                let pct = job_progress_pct(&job);
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .text_size(text_rem(13.5))
                            .text_color(pal.accent_text)
                            .child(if cancelling {
                                "正在取消…".into()
                            } else {
                                format!("导入中 {pct}%")
                            }),
                    )
                    .child(
                        action_btn_subtle(
                            "srum-cancel-btn",
                            if cancelling {
                                "正在取消…"
                            } else {
                                "取消"
                            },
                            pal,
                        )
                        .disabled(cancelling)
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                on_c(this, jid, window, cx);
                            },
                        )),
                    )
                    .into_any_element()
            } else {
                action_btn_secondary("srum-import-btn", "立即导入", pal)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        on_imp(this, window, cx);
                    }))
                    .into_any_element()
            }),
    )
    .when_some(srum_err_text, |el, err| {
        el.child(
            div()
                .id("srum-error-reason")
                .test_support()
                .text_size(text_rem(13.))
                .text_color(pal.up)
                .child(format!("跳过 / 异常说明：{err}")),
        )
    })
    .into_any_element()
}

#[inline(never)]
fn build_settings_backup_row<V: 'static>(
    ctx: &SettingsBuildCtx<'_, V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let vm = ctx.vm;
    let pal = ctx.pal;
    let backup_job = vm.view.active_job_for(JobPurpose::Backup).cloned();
    let on_bk = ctx.handlers.on_storage_backup.clone();
    let on_rs = ctx.handlers.on_storage_restore.clone();
    let on_rt = ctx.handlers.on_storage_retry.clone();
    let on_cb = ctx.handlers.on_cancel_job.clone();
    ctx.track_row(
        "数据库备份与恢复",
        "备份数据库 恢复数据库 重试存储 wal",
        v_flex(),
    )
    .px_4()
    .py_3()
    .gap_2()
    .child(
        h_flex()
            .justify_between()
            .items_center()
            .flex_wrap()
            .gap_3()
            .child(
                v_flex()
                    .gap_0p5()
                    .child(
                        div()
                            .text_size(text_rem(14.5))
                            .text_color(pal.text_1)
                            .child("数据库备份与恢复"),
                    )
                    .child(
                        div()
                            .text_size(text_rem(13.))
                            .text_color(pal.text_3)
                            .child(r"C:\ProgramData\NetFacet\data.db"),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(if let Some(job) = backup_job {
                        let jid = job.job_id;
                        let cancelling = job.cancelling;
                        let pct = job_progress_pct(&job);
                        action_btn_subtle(
                            "storage-backup-cancel",
                            if cancelling {
                                "正在取消…".into()
                            } else {
                                format!("取消备份 ({pct}%)")
                            },
                            pal,
                        )
                        .disabled(cancelling)
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                on_cb(this, jid, window, cx);
                            },
                        ))
                    } else {
                        action_btn_secondary("storage-backup-btn", "备份数据库…", pal).on_click(
                            cx.listener(move |this, _, window, cx| {
                                on_bk(this, window, cx);
                            }),
                        )
                    })
                    .child(
                        action_btn_danger_outline("storage-restore-btn", "从备份恢复…", pal)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_rs(this, window, cx);
                            })),
                    )
                    .child(
                        action_btn_subtle("storage-retry-btn", "重试写入", pal).on_click(
                            cx.listener(move |this, _, window, cx| {
                                on_rt(this, window, cx);
                            }),
                        ),
                    ),
            ),
    )
    .when_some(vm.view.restore_upload_progress, |el, (sent, total)| {
        el.child(
            div()
                .text_size(text_rem(13.))
                .text_color(pal.accent_text)
                .child(format!(
                    "正在上传备份文件：{} / {}",
                    fmt_size(sent, vm.prefs.size_base),
                    fmt_size(total, vm.prefs.size_base)
                )),
        )
    })
    .into_any_element()
}

#[inline(never)]
fn build_settings_storage_rows<V: 'static>(
    ctx: &SettingsBuildCtx<'_, V>,
    cx: &mut Context<V>,
) -> Vec<AnyElement> {
    let pal = ctx.pal;
    let mut rows = Vec::new();
    {
        let cur_ret = ctx.svc_settings.storage.retention_days;
        rows.push(
            ctx.row("历史数据保留时长", "保留天数 保存期限 清理历史", false)
                .child(
                    segmented_bar(pal).children(
                        [
                            (Some(30_u16), "30 天"),
                            (Some(90), "90 天"),
                            (Some(180), "180 天"),
                            (Some(365), "1 年"),
                            (None, "不限"),
                        ]
                        .into_iter()
                        .enumerate()
                        .map(|(i, (days, lbl))| {
                            let cb = ctx.handlers.on_update_service_section.clone();
                            Button::new(("svc-ret", i))
                                .small()
                                .ghost()
                                .disabled(ctx.svc_disabled)
                                .label(lbl)
                                .when(!ctx.svc_disabled && cur_ret == days, |b| b.primary())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cb(
                                        this,
                                        SettingsSection::Storage(StorageSettings {
                                            retention_days: days,
                                        }),
                                        window,
                                        cx,
                                    );
                                }))
                        }),
                    ),
                )
                .into_any_element(),
        );
    }
    rows.push(build_settings_srum_row(ctx, cx));
    rows.push(build_settings_backup_row(ctx, cx));
    rows
}

#[inline(never)]
fn build_settings_notifications_rows<V: 'static>(
    ctx: &SettingsBuildCtx<'_, V>,
    cx: &mut Context<V>,
) -> Vec<AnyElement> {
    let vm = ctx.vm;
    let pal = ctx.pal;
    let mut rows = Vec::new();
    let cur_limits = ctx.svc_settings.limits.clone();
    let cur_notifs = ctx.svc_settings.notifications.clone();
    let daily_enabled = cur_limits.daily_bytes.is_some();
    let monthly_enabled = cur_limits.monthly_bytes.is_some();
    let daily_gb = cur_limits
        .daily_bytes
        .map(|b| (b / 1_073_741_824).max(1))
        .unwrap_or(10);
    let monthly_gb = cur_limits
        .monthly_bytes
        .map(|b| (b / 1_073_741_824).max(1))
        .unwrap_or(200);

    {
        let cb_s = ctx.handlers.on_update_service_section.clone();
        let base_lim = cur_limits.clone();
        rows.push(
            ctx.row("每日流量限额", "每日限额 日配额 每天", false)
                .child(
                    Switch::new("pref-daily-limit")
                        .disabled(ctx.svc_disabled)
                        .checked(daily_enabled)
                        .on_change(cx.listener(move |this, val: &bool, window, cx| {
                            let v = *val;
                            let mut next = base_lim.clone();
                            next.daily_bytes = if v { Some(10 * 1_073_741_824) } else { None };
                            cb_s(this, SettingsSection::Limits(next), window, cx);
                        })),
                )
                .into_any_element(),
        );
        if daily_enabled {
            rows.push(
                ctx.row("每日限额阈值", "每日上限 日配额", true)
                    .child(
                        segmented_bar(pal).children([5_u64, 10, 20, 50, 100].into_iter().map(
                            |gb| {
                                let cb_s = ctx.handlers.on_update_service_section.clone();
                                let mut next = cur_limits.clone();
                                next.daily_bytes = Some(gb * 1_073_741_824);
                                Button::new(("pref-daily-gb", gb as usize))
                                    .small()
                                    .ghost()
                                    .disabled(ctx.svc_disabled)
                                    .label(format!("{gb} GiB"))
                                    .when(!ctx.svc_disabled && daily_gb == gb, |b| b.primary())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cb_s(
                                            this,
                                            SettingsSection::Limits(next.clone()),
                                            window,
                                            cx,
                                        );
                                    }))
                            },
                        )),
                    )
                    .into_any_element(),
            );
        }
    }
    {
        let cb_s = ctx.handlers.on_update_service_section.clone();
        let base_lim = cur_limits.clone();
        rows.push(
            ctx.row("每月流量限额", "每月限额 月配额 月度限额", false)
                .child(
                    Switch::new("pref-monthly-limit")
                        .disabled(ctx.svc_disabled)
                        .checked(monthly_enabled)
                        .on_change(cx.listener(move |this, val: &bool, window, cx| {
                            let v = *val;
                            let mut next = base_lim.clone();
                            next.monthly_bytes = if v { Some(200 * 1_073_741_824) } else { None };
                            cb_s(this, SettingsSection::Limits(next), window, cx);
                        })),
                )
                .into_any_element(),
        );
        if monthly_enabled {
            rows.push(
                ctx.row("每月限额上限", "每月阈值 月配额", true)
                    .child(
                        segmented_bar(pal).children([100_u64, 200, 500, 1024].into_iter().map(
                            |gb| {
                                let cb_s = ctx.handlers.on_update_service_section.clone();
                                let mut next = cur_limits.clone();
                                next.monthly_bytes = Some(gb * 1_073_741_824);
                                Button::new(("pref-mon-gb", gb as usize))
                                    .small()
                                    .ghost()
                                    .disabled(ctx.svc_disabled)
                                    .label(if gb == 1024 {
                                        "1 TiB".into()
                                    } else {
                                        format!("{gb} GiB")
                                    })
                                    .when(!ctx.svc_disabled && monthly_gb == gb, |b| b.primary())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cb_s(
                                            this,
                                            SettingsSection::Limits(next.clone()),
                                            window,
                                            cx,
                                        );
                                    }))
                            },
                        )),
                    )
                    .into_any_element(),
            );
            let cb_rds = ctx.handlers.on_update_service_section.clone();
            let cur_day = cur_limits.month_reset_day.clamp(1, 28);
            let base_lim2 = cur_limits.clone();
            rows.push(
                ctx.row("月度限额重置日", "每月重置 结算日 账单日", true)
                    .child(
                        Button::new("pref-month-reset-day")
                            .small()
                            .ghost()
                            .border_1()
                            .border_color(pal.border)
                            .bg(pal.bg_card)
                            .disabled(ctx.svc_disabled)
                            .label(format!("每月 {} 日", cur_day))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let next_day = (cur_day % 28) + 1;
                                let mut next = base_lim2.clone();
                                next.month_reset_day = next_day;
                                cb_rds(this, SettingsSection::Limits(next), window, cx);
                            })),
                    )
                    .into_any_element(),
            );
        }
    }
    {
        let cb_s = ctx.handlers.on_update_service_section.clone();
        let base_n = cur_notifs.clone();
        let new_app_on = cur_notifs.new_app;
        rows.push(
            ctx.row("新应用首次联网通知", "首次连接 新程序 首次访问", false)
                .child(
                    Switch::new("pref-notify-newapp")
                        .disabled(ctx.svc_disabled)
                        .checked(new_app_on)
                        .on_change(cx.listener(move |this, val: &bool, window, cx| {
                            let mut next = base_n.clone();
                            next.new_app = *val;
                            cb_s(this, SettingsSection::Notifications(next), window, cx);
                        })),
                )
                .into_any_element(),
        );
        if new_app_on {
            let cb_s = ctx.handlers.on_update_service_section.clone();
            let base_n2 = cur_notifs.clone();
            rows.push(
                ctx.row("合并同应用多进程通知", "合并通知 通知去重", true)
                    .child(
                        Switch::new("pref-merge-proc")
                            .disabled(ctx.svc_disabled)
                            .checked(cur_notifs.merge_processes)
                            .on_change(cx.listener(move |this, val: &bool, window, cx| {
                                let mut next = base_n2.clone();
                                next.merge_processes = *val;
                                cb_s(this, SettingsSection::Notifications(next), window, cx);
                            })),
                    )
                    .into_any_element(),
            );
        }
    }
    {
        let cb = ctx.handlers.on_mutate_pref.clone();
        let delivery_note = vm
            .view
            .last_system_notification_status
            .as_ref()
            .map(|s| s.summary())
            .unwrap_or_else(|| "通过系统托盘弹出通知".into());
        rows.push(
            ctx.track_row("启用 Windows 系统通知", "托盘通知 弹窗 桌面通知", set_row_shell(pal, false))
                .child(
                    v_flex()
                        .gap_0p5()
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(
                                    div()
                                        .text_size(text_rem(14.5))
                                        .text_color(pal.text_1)
                                        .child("启用 Windows 系统通知"),
                                )
                                .child(help_tip(
                                    "tip-win-notify",
                                    "通过 Windows 托盘弹出系统通知；实际显示同时受系统通知与专注助手设置影响。",
                                    pal,
                                )),
                        )
                        .child(
                            div()
                                .id("win-notify-status")
                                .test_support()
                                .text_size(text_rem(13.))
                                .text_color(pal.text_3)
                                .child(delivery_note),
                        ),
                )
                .child(
                    Switch::new("pref-win-notify")
                        .checked(vm.prefs.win_notifications)
                        .on_change(cx.listener(move |this, val: &bool, window, cx| {
                            let v = *val;
                            cb(
                                this,
                                Box::new(move |vm| vm.prefs.win_notifications = v),
                                window,
                                cx,
                            );
                        })),
                )
                .into_any_element(),
        );
    }
    rows
}

#[inline(never)]
fn build_settings_lan_rows<V: 'static>(
    ctx: &SettingsBuildCtx<'_, V>,
    cx: &mut Context<V>,
) -> Vec<AnyElement> {
    let pal = ctx.pal;
    let mut rows = Vec::new();
    let cur_disc = ctx.svc_settings.discovery.clone();
    let cur_notifs = ctx.svc_settings.notifications.clone();
    {
        let cb_s = ctx.handlers.on_update_service_section.clone();
        let auto_on = cur_disc.enabled;
        let base_d = cur_disc.clone();
        rows.push(
            ctx.row(
                "局域网设备定期发现扫描",
                "定期扫描 自动扫描 扫描周期 lan",
                false,
            )
            .child(
                Switch::new("pref-lan-autoscan")
                    .disabled(ctx.svc_disabled)
                    .checked(auto_on)
                    .on_change(cx.listener(move |this, val: &bool, window, cx| {
                        let mut next = base_d.clone();
                        next.enabled = *val;
                        cb_s(this, SettingsSection::Discovery(next), window, cx);
                    })),
            )
            .into_any_element(),
        );
        if auto_on {
            rows.push(
                ctx.row("定期扫描间隔", "扫描周期 扫描频率", true)
                    .child(
                        segmented_bar(pal).children([5_u16, 15, 30, 60].into_iter().map(|m| {
                            let cb = ctx.handlers.on_update_service_section.clone();
                            let mut next = cur_disc.clone();
                            next.scan_interval_minutes = m;
                            Button::new(("svc-lan-iv", m as usize))
                                .small()
                                .ghost()
                                .disabled(ctx.svc_disabled)
                                .label(format!("{m} 分钟"))
                                .when(
                                    !ctx.svc_disabled && cur_disc.scan_interval_minutes == m,
                                    |b| b.primary(),
                                )
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cb(this, SettingsSection::Discovery(next.clone()), window, cx);
                                }))
                        })),
                    )
                    .into_any_element(),
            );
        }
    }
    {
        let cb_s1 = ctx.handlers.on_update_service_section.clone();
        let base_n1 = cur_notifs.clone();
        let dev_changes_on = cur_notifs.device_changes;
        rows.push(
            ctx.row("局域网设备上下线通知", "上线提醒 离线提醒 设备变更", false)
                .child(
                    Switch::new("svc-notif-device-changes")
                        .disabled(ctx.svc_disabled)
                        .checked(dev_changes_on)
                        .on_change(cx.listener(move |this, val: &bool, window, cx| {
                            let mut next = base_n1.clone();
                            next.device_changes = *val;
                            cb_s1(this, SettingsSection::Notifications(next), window, cx);
                        })),
                )
                .into_any_element(),
        );
        if dev_changes_on {
            let cb_s2 = ctx.handlers.on_update_service_section.clone();
            let base_n2 = cur_notifs.clone();
            rows.push(
                ctx.row("仅提醒已关注设备", "关注设备通知", true)
                    .child(
                        Switch::new("pref-lan-watched-only")
                            .disabled(ctx.svc_disabled)
                            .checked(cur_notifs.watched_devices_only)
                            .on_change(cx.listener(move |this, val: &bool, window, cx| {
                                let mut next = base_n2.clone();
                                next.watched_devices_only = *val;
                                cb_s2(this, SettingsSection::Notifications(next), window, cx);
                            })),
                    )
                    .into_any_element(),
            );
        }
    }
    {
        let cb_arp = ctx.handlers.on_update_service_section.clone();
        let base_d1 = cur_disc.clone();
        rows.push(
            ctx.row("启用主动 ARP / NDP 探测", "主动扫描 设备发现", false)
                .child(
                    Switch::new("svc-lan-arp")
                        .disabled(ctx.svc_disabled)
                        .checked(cur_disc.arp_ndp)
                        .on_change(cx.listener(move |this, val: &bool, window, cx| {
                            let mut next = base_d1.clone();
                            next.arp_ndp = *val;
                            cb_arp(this, SettingsSection::Discovery(next), window, cx);
                        })),
                )
                .into_any_element(),
        );
        let cb_pub = ctx.handlers.on_update_service_section.clone();
        let base_d2 = cur_disc.clone();
        rows.push(
            ctx.row("公用网络静默（不执行主动扫描）", "公共网络", false)
                .child(
                    Switch::new("svc-lan-quiet-pub")
                        .disabled(ctx.svc_disabled)
                        .checked(cur_disc.quiet_on_public)
                        .on_change(cx.listener(move |this, val: &bool, window, cx| {
                            let mut next = base_d2.clone();
                            next.quiet_on_public = *val;
                            cb_pub(this, SettingsSection::Discovery(next), window, cx);
                        })),
                )
                .into_any_element(),
        );
    }
    rows
}

#[inline(never)]
fn build_settings_diag_metrics_box<V: 'static>(
    d: &netfacet_protocol::Diagnostics,
    expanded: bool,
    size_base: SizeBase,
    tz_offset_min: i32,
    pal: Palette,
    on_toggle_raw: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    cx: &mut Context<V>,
) -> AnyElement {
    let summary = summarize_diagnostics(d, size_base);
    let (health_fg, health_bg) = diag_health_colors(summary.health, pal);

    let comp_summary = {
        let mut parts = vec![format!("{} 运行", summary.running_count)];
        if summary.disabled_count > 0 {
            parts.push(format!("{} 关闭", summary.disabled_count));
        }
        let warn_cnt = summary.unavailable_count + summary.failed_count;
        if warn_cnt > 0 {
            parts.push(format!("{warn_cnt} 需关注"));
        }
        parts.join(" · ")
    };

    let storage_val = if !d.storage_gaps.is_empty() {
        format!("{} 段记录不完整", d.storage_gaps.len())
    } else {
        "正常".to_string()
    };

    let tile = |label: &'static str, value: String, val_col: Hsla| {
        v_flex()
            .flex_1()
            .min_w(px(170.))
            .px_3()
            .py_2()
            .rounded(px(8.))
            .bg(pal.bg_card)
            .border_1()
            .border_color(pal.border)
            .gap_0p5()
            .child(
                div()
                    .text_size(text_rem(12.))
                    .text_color(pal.text_3)
                    .child(label),
            )
            .child(
                div()
                    .text_size(text_rem(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(val_col)
                    .child(value),
            )
    };

    let raw_metric_row = |k: &'static str, v: String, col: Hsla| {
        h_flex()
            .justify_between()
            .items_center()
            .gap_3()
            .child(div().text_color(pal.text_2).child(k))
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(col)
                    .child(v),
            )
    };

    v_flex()
        .id("diag-metrics-box")
        .test_support()
        .p_3p5()
        .rounded(px(8.))
        .bg(pal.bg_subtle)
        .border_1()
        .border_color(pal.border)
        .gap_2p5()
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(status_pill(
                    summary.headline_zh.clone(),
                    health_fg,
                    health_bg,
                ))
                .child(
                    div()
                        .text_size(text_rem(12.5))
                        .text_color(pal.text_3)
                        .child(format!(
                            "最近落盘：{}",
                            d.last_commit_ms
                                .map(|ms| fmt_local_datetime(ms, tz_offset_min))
                                .unwrap_or_else(|| "—".into())
                        )),
                ),
        )
        .child(
            h_flex()
                .gap_2()
                .flex_wrap()
                .child(tile("服务组件", comp_summary, pal.text_1))
                .child(tile(
                    "事件丢包",
                    if summary.total_dropped_events == 0 {
                        "0 条".into()
                    } else {
                        format!("{} 条", summary.total_dropped_events)
                    },
                    if summary.total_dropped_events > 0 {
                        pal.err
                    } else {
                        pal.ok
                    },
                ))
                .child(tile(
                    "本地存储",
                    storage_val,
                    if summary.has_storage_warning {
                        pal.up
                    } else {
                        pal.text_1
                    },
                )),
        )
        .when(!summary.anomalies.is_empty(), |el| {
            el.child(
                v_flex()
                    .id("diag-anomaly-list")
                    .test_support()
                    .gap_1p5()
                    .children(summary.anomalies.iter().map(|a| {
                        let (fg, bg) = diag_health_colors(a.severity, pal);
                        h_flex()
                            .px_3()
                            .py_2()
                            .rounded(px(7.))
                            .bg(bg)
                            .border_1()
                            .border_color(pal.border)
                            .justify_between()
                            .items_center()
                            .gap_3()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_size(text_rem(13.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(fg)
                                            .child(a.component_zh.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(text_rem(12.5))
                                            .text_color(pal.text_2)
                                            .child(a.summary_zh.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(text_rem(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(fg)
                                    .child(match a.severity {
                                        DiagnosticsHealthLevel::Degraded => "异常",
                                        _ => "提示",
                                    }),
                            )
                    })),
            )
        })
        .child(
            h_flex().justify_between().items_center().pt_1().child(
                action_btn_subtle(
                    "diag-toggle-raw",
                    if expanded {
                        "收起详情"
                    } else {
                        "查看详情"
                    },
                    pal,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_toggle_raw(this, window, cx);
                })),
            ),
        )
        .when(expanded, |el| {
            el.child(
                v_flex()
                    .id("diag-raw-details")
                    .test_support()
                    .p_3()
                    .rounded(px(8.))
                    .bg(pal.bg_card)
                    .border_1()
                    .border_color(pal.border)
                    .gap_1p5()
                    .text_size(text_rem(13.))
                    .child(raw_metric_row(
                        "ETW 事件速率",
                        format!("{:.0} 事件/秒", d.etw_events_per_sec),
                        pal.text_1,
                    ))
                    .child(raw_metric_row(
                        "丢包事件下界（ETW / 用户队列）",
                        format!(
                            "{}（ETW {} / 队列 {}）",
                            d.dropped_events, d.etw_events_lost, d.user_queue_dropped_events
                        ),
                        if d.dropped_events > 0 {
                            pal.err
                        } else {
                            pal.ok
                        },
                    ))
                    .child(raw_metric_row(
                        "ETW 实时缓冲丢失 / 解码异常",
                        format!("{} / {}", d.etw_realtime_buffers_lost, d.decode_errors),
                        pal.text_1,
                    ))
                    .child(raw_metric_row(
                        "队列深度 / 峰值 / 最大滞后",
                        format!(
                            "{} / {} / {} ms",
                            d.queue_depth, d.queue_high_water, d.max_consumer_lag_ms
                        ),
                        pal.text_1,
                    ))
                    .child(raw_metric_row(
                        "实时环形缓冲（点数 / 内存 / 淘汰）",
                        format!(
                            "{} / {}（{} · 淘汰 {}）",
                            d.ring_points,
                            d.nominal_ring_capacity,
                            fmt_size(d.ring_bytes, size_base),
                            d.ring_evictions
                        ),
                        pal.text_1,
                    ))
                    .child(raw_metric_row(
                        "IPC 丢帧 / 活跃订阅数",
                        format!("{} / {}", d.ipc_dropped_frames, d.subscriber_count),
                        pal.text_1,
                    ))
                    .child(raw_metric_row(
                        "WAL 大小 / 待落盘 / 存储空洞",
                        format!(
                            "{} / {} / {}",
                            fmt_size(d.wal_bytes, size_base),
                            fmt_size(d.storage_pending_bytes, size_base),
                            d.storage_gaps.len()
                        ),
                        pal.text_1,
                    ))
                    .when(!summary.components.is_empty(), |inner| {
                        inner.child(
                            v_flex()
                                .pt_2()
                                .mt_1()
                                .border_t_1()
                                .border_color(pal.border)
                                .gap_1()
                                .child(
                                    div()
                                        .text_size(text_rem(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(pal.text_3)
                                        .child("底层组件明细（含原始英文错误）"),
                                )
                                .children(summary.components.iter().map(|c| {
                                    let st_col = match c.state {
                                        ComponentState::Running => pal.ok,
                                        ComponentState::Disabled => pal.text_3,
                                        ComponentState::Unavailable => pal.up,
                                        ComponentState::Failed => pal.err,
                                    };
                                    v_flex()
                                        .py_1()
                                        .border_b_1()
                                        .border_color(pal.border)
                                        .gap_0p5()
                                        .child(
                                            h_flex()
                                                .justify_between()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    h_flex()
                                                        .gap_1p5()
                                                        .items_center()
                                                        .child(
                                                            div()
                                                                .text_color(pal.text_1)
                                                                .child(c.label_zh.clone()),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(text_rem(12.))
                                                                .text_color(pal.text_3)
                                                                .child(c.raw_name.clone()),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(st_col)
                                                        .child(c.state_zh),
                                                ),
                                        )
                                        .when_some(c.raw_error.clone(), |r, err| {
                                            r.child(
                                                div()
                                                    .text_size(text_rem(12.))
                                                    .text_color(pal.text_3)
                                                    .child(err),
                                            )
                                        })
                                })),
                        )
                    }),
            )
        })
        .into_any_element()
}

#[inline(never)]
fn build_settings_diag_row<V: 'static>(
    ctx: &SettingsBuildCtx<'_, V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let vm = ctx.vm;
    let pal = ctx.pal;
    let diag_job = vm
        .view
        .active_job_for(JobPurpose::DiagnosticsExport)
        .cloned();
    let on_exp_d = ctx.handlers.on_export_diagnostics.clone();
    let on_ref_d = ctx.handlers.on_refresh_diagnostics.clone();
    let on_copy_d = ctx.handlers.on_copy_diagnostics.clone();
    let on_toggle_raw = ctx.handlers.on_toggle_diagnostics_raw.clone();
    let on_cd = ctx.handlers.on_cancel_job.clone();
    let metrics_box = vm.data.diagnostics.as_ref().map(|d| {
        build_settings_diag_metrics_box(
            d,
            vm.view.diagnostics_expanded,
            vm.prefs.size_base,
            ctx.tz_offset_min,
            pal,
            on_toggle_raw,
            cx,
        )
    });
    ctx.track_row(
        "运行诊断",
        "etw 丢包 缓冲 导出诊断包 诊断指标 复制详情 组件状态",
        v_flex(),
    )
    .px_4()
    .py_3p5()
    .border_b_1()
    .border_color(pal.border)
    .gap_2p5()
    .child(
        h_flex()
            .justify_between()
            .items_center()
            .flex_wrap()
            .gap_2()
            .child(
                div()
                    .text_size(text_rem(14.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(pal.text_1)
                    .child("运行诊断"),
            )
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        action_btn_secondary("diag-refresh-btn", "刷新", pal).on_click(
                            cx.listener(move |this, _, window, cx| {
                                on_ref_d(this, window, cx);
                            }),
                        ),
                    )
                    .child(
                        action_btn_secondary("diag-copy-btn", "复制详情", pal)
                            .disabled(vm.data.diagnostics.is_none())
                            .tooltip("复制完整原始诊断指标与组件状态文本")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_copy_d(this, window, cx);
                            })),
                    )
                    .child(if let Some(job) = diag_job {
                        let jid = job.job_id;
                        let cancelling = job.cancelling;
                        let pct = job_progress_pct(&job);
                        action_btn_subtle(
                            "diag-cancel-btn",
                            if cancelling {
                                "正在取消…".into()
                            } else {
                                format!("取消导出 ({pct}%)")
                            },
                            pal,
                        )
                        .disabled(cancelling)
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                on_cd(this, jid, window, cx);
                            },
                        ))
                    } else {
                        action_btn_primary("diag-export-btn", "导出诊断包…").on_click(cx.listener(
                            move |this, _, window, cx| {
                                on_exp_d(this, window, cx);
                            },
                        ))
                    }),
            ),
    )
    .children(metrics_box)
    .when(
        vm.data.diagnostics.is_none() && vm.data.mode == BackendMode::LiveService,
        |el| {
            el.child(
                div()
                    .py_1()
                    .text_size(text_rem(13.5))
                    .text_color(pal.text_3)
                    .child("未连接到监控服务，暂无实时诊断快照"),
            )
        },
    )
    .into_any_element()
}

#[inline(never)]
fn build_settings_reset_row<V: 'static>(
    ctx: &SettingsBuildCtx<'_, V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = ctx.pal;
    let cb_r_app = ctx.handlers.on_mutate_pref.clone();
    let cb_r_gen = ctx.handlers.on_mutate_pref.clone();
    let cb_r_svc = ctx.handlers.on_reset_service_domain.clone();
    let cb_r_all = ctx.handlers.on_mutate_pref.clone();
    ctx.track_row(
        "恢复默认设置",
        "恢复全部默认设置 重置外观与图表 重置常规与托盘 重置服务配置",
        v_flex(),
    )
    .px_4()
    .py_3p5()
    .gap_2p5()
    .child(
        h_flex()
            .gap_1p5()
            .items_center()
            .child(
                div()
                    .text_size(text_rem(14.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(pal.text_1)
                    .child("恢复默认设置"),
            )
            .child(help_tip(
                "tip-reset-scope",
                "仅重置所选领域的偏好设置，不会删除历史流量数据库、应用统计规则或防火墙规则。",
                pal,
            )),
    )
    .child(
        h_flex()
            .gap_2()
            .flex_wrap()
            .child(
                action_btn_secondary("reset-appearance-btn", "重置外观与图表", pal).on_click(
                    cx.listener(move |this, _, window, cx| {
                        cb_r_app(
                            this,
                            Box::new(|vm| {
                                let def = crate::state::Preferences::default();
                                vm.prefs.follow_system_theme = def.follow_system_theme;
                                vm.prefs.theme = def.theme;
                                vm.prefs.accent = def.accent;
                                vm.prefs.set_ui_scale(def.ui_scale);
                                vm.prefs.overview_layout = def.overview_layout;
                                vm.prefs.overview_widgets = def.overview_widgets;
                                vm.prefs.curve_style = def.curve_style;
                                vm.prefs.area_fill = def.area_fill;
                                vm.prefs.y_axis_mode = def.y_axis_mode;
                                vm.prefs.show_wave_legend = def.show_wave_legend;
                                vm.prefs.smooth_scroll = def.smooth_scroll;
                                vm.prefs.rate_unit = def.rate_unit;
                                vm.prefs.size_base = def.size_base;
                                vm.view.status_toast = Some("已重置外观与图表偏好".into());
                            }),
                            window,
                            cx,
                        );
                    }),
                ),
            )
            .child(
                action_btn_secondary("reset-general-btn", "重置常规与托盘", pal).on_click(
                    cx.listener(move |this, _, window, cx| {
                        cb_r_gen(
                            this,
                            Box::new(|vm| {
                                let def = crate::state::Preferences::default();
                                vm.prefs.autostart_hidden = def.autostart_hidden;
                                vm.prefs.minimize_to_tray = def.minimize_to_tray;
                                vm.prefs.close_to_tray = def.close_to_tray;
                                vm.prefs.tray_low_memory_mode = def.tray_low_memory_mode;
                                vm.prefs.open_detail_on_single_click =
                                    def.open_detail_on_single_click;
                                vm.view.status_toast = Some("已重置常规与托盘偏好".into());
                            }),
                            window,
                            cx,
                        );
                    }),
                ),
            )
            .child(
                action_btn_danger_outline("reset-service-settings-btn", "重置服务配置", pal)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cb_r_svc(this, SettingsDomain::All, window, cx);
                    })),
            )
            .child(
                action_btn_danger_outline("pref-reset-all", "恢复全部默认设置", pal).on_click(
                    cx.listener(move |this, _, window, cx| {
                        cb_r_all(
                            this,
                            Box::new(|vm| {
                                vm.prefs = Default::default();
                                vm.view.live_chart.temp_window_secs =
                                    vm.prefs.default_wave_window_secs;
                                vm.view.sidebar_width = vm.prefs.sidebar_width;
                                vm.view.detail_width = vm.prefs.detail_width;
                                vm.view.status_toast =
                                    Some("已恢复默认设置（保留数据库与规则）".into());
                            }),
                            window,
                            cx,
                        );
                    }),
                ),
            ),
    )
    .into_any_element()
}

#[inline(never)]
fn build_settings_advanced_rows<V: 'static>(
    ctx: &SettingsBuildCtx<'_, V>,
    cx: &mut Context<V>,
) -> Vec<AnyElement> {
    let vm = ctx.vm;
    let mut rows = Vec::new();
    rows.push(settings_switch_row(
        ctx,
        "pref-low-mem",
        "托盘低内存模式",
        "内存占用 释放资源",
        Some((
            "tip-low-mem",
            "关闭窗口留在托盘时释放前端窗口渲染资源以降低内存占用，从托盘恢复时自动重建窗口。",
        )),
        vm.prefs.tray_low_memory_mode,
        false,
        |vm, v| vm.prefs.tray_low_memory_mode = v,
        cx,
    ));
    rows.push(build_settings_diag_row(ctx, cx));
    rows.push(build_settings_reset_row(ctx, cx));
    rows
}

#[inline(never)]
fn build_settings_anchors<V: 'static>(
    ctx: &SettingsBuildCtx<'_, V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let vm = ctx.vm;
    let pal = ctx.pal;
    v_flex()
        .w(px(SETTINGS_NAV_WIDTH))
        .flex_shrink_0()
        .justify_start()
        .border_r_1()
        .border_color(pal.border)
        .px_3()
        .py_4()
        .gap_1()
        .children(
            SETTINGS_SECTIONS
                .into_iter()
                .enumerate()
                .map(|(ix, (id, lbl))| {
                    let active = vm.view.settings_active_section == id;
                    let cb = ctx.handlers.on_anchor.clone();
                    let icon_col = if active { pal.accent_text } else { pal.text_3 };
                    Button::new(("set-anchor", ix))
                        .ghost()
                        .compact()
                        .w_full()
                        .h(px(36.))
                        .px_2p5()
                        .rounded(px(8.))
                        .justify_start()
                        .when(active, |b| {
                            b.bg(pal.bg_card).border_1().border_color(pal.border)
                        })
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .gap_2p5()
                                .child(div().w(px(3.)).h(px(16.)).rounded_full().bg(if active {
                                    pal.accent
                                } else {
                                    Hsla::transparent_black()
                                }))
                                .child(ui_icon(settings_anchor_icon(id), 16.0, icon_col))
                                .child(
                                    div()
                                        .text_size(text_rem(14.5))
                                        .font_weight(if active {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(if active { pal.text_1 } else { pal.text_2 })
                                        .child(lbl),
                                ),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| cb(this, id, window, cx)))
                }),
        )
        .into_any_element()
}

const SETTINGS_NAV_WIDTH: f32 = 188.;

#[allow(clippy::too_many_arguments)]
pub fn render_settings_page<V: 'static>(
    vm: &NetFacetViewModel,
    pal: Palette,
    search_input: &Entity<InputState>,
    ui_scale_slider: &Entity<SliderState>,
    scroll_handle: &ScrollHandle,
    tracker: &Rc<RefCell<SettingsScrollTracker>>,
    cx: &mut Context<V>,
    handlers: SettingsHandlers<V>,
) -> impl IntoElement {
    let kw = if vm.view.settings_search_open {
        vm.view.settings_search.trim().to_ascii_lowercase()
    } else {
        String::new()
    };
    tracker.borrow_mut().search.begin(&kw);
    let is_live = vm.data.mode == BackendMode::LiveService;
    let svc_ready = vm.data.service_settings.is_some();
    let svc_disabled = is_live && (!vm.data.connection.is_connected() || !svc_ready);
    let svc_settings: SettingsSnapshot = vm
        .data
        .service_settings
        .clone()
        .unwrap_or_else(default_service_snapshot);
    let tz_offset_min = vm
        .data
        .history_timezone
        .as_ref()
        .and_then(|tz| tz.offset_minutes(vm.data.now_ms).ok())
        .unwrap_or(480);

    let mut ctx = SettingsBuildCtx {
        vm,
        pal,
        kw: &kw,
        section: SETTINGS_SECTIONS[0],
        tracker,
        svc_disabled,
        svc_settings: &svc_settings,
        tz_offset_min,
        handlers: &handlers,
    };

    let mut section_elements = Vec::with_capacity(SETTINGS_SECTIONS.len());
    for (id, label) in SETTINGS_SECTIONS {
        ctx.section = (id, label);
        let rows = match id {
            "general" => build_settings_general_rows(&ctx, cx),
            "appearance" => build_settings_appearance_rows(&ctx, ui_scale_slider, cx),
            "charts" => build_settings_charts_rows(&ctx, cx),
            "rules" => build_settings_rules_rows(&ctx, cx),
            "storage" => build_settings_storage_rows(&ctx, cx),
            "notifications" => build_settings_notifications_rows(&ctx, cx),
            "lan" => build_settings_lan_rows(&ctx, cx),
            "advanced" => build_settings_advanced_rows(&ctx, cx),
            _ => unreachable!(),
        };
        let title = if id == "advanced" {
            "高级与运行诊断"
        } else {
            label
        };
        push_settings_section(id, title, rows, pal, tracker, &mut section_elements);
    }
    let anchors = build_settings_anchors(&ctx, cx);

    let tracker_content = tracker.clone();
    let content = v_flex()
        .max_w(px(820.))
        .pb_16()
        .gap_4()
        .on_prepaint(move |bounds, _, _| {
            tracker_content.borrow_mut().content_origin_y = f32::from(bounds.origin.y);
        })
        .children(section_elements);

    let on_scroll = handlers.on_scroll_sync.clone();

    v_flex()
        .size_full()
        .child(
            h_flex()
                .pr_5()
                .py_2p5()
                .border_b_1()
                .border_color(pal.border)
                .items_center()
                .child(div().w(px(SETTINGS_NAV_WIDTH)).flex_shrink_0().pl_5().child(page_title("设置", pal)))
                .child(div().flex_1().min_w_0().pl_6().child(search::render(&ctx, search_input, cx))),
        )
        .child(
            h_flex()
                .flex_1()
                .min_h_0()
                .items_stretch()
                .child(anchors)
                .child(
                    div()
                        .id("settings-scroll-host")
                        .test_support()
                        .relative()
                        .flex_1()
                        .h_full()
                        .min_h_0()
                        .child(
                            div()
                                .id("settings-scroll-container")
                                .test_support()
                                .size_full()
                                .overflow_y_scroll()
                                .restrict_scroll_to_axis()
                                .track_scroll(scroll_handle)
                                .px_6()
                                .py_5()
                                .on_scroll(cx.listener(move |this, _: &ScrollEvent, window, cx| {
                                    on_scroll(this, window, cx);
                                }))
                                .child(content),
                        )
                        .vertical_scrollbar(scroll_handle),
                ),
        )
}
