//! Settings navigation, persisted preferences and service configuration.
use crate::pipe_client::{PipeCommand, ServiceConnectionState};
use crate::state::{BackendMode, NavTab, ProxyCatalogFilter, ProxyCatalogTab};
use crate::theme::{Palette, UiMetrics, sync_kit_theme};
use crate::views::dialogs::{open_app_rule_dialog, open_confirm_dialog};
use crate::views::proxy_catalog_modal::{ProxyCatalogModalHandlers, render_proxy_catalog_modal};
use crate::views::settings_page::{SettingsHandlers, SettingsSearchAction, render_settings_page};
use crate::{NetFacetApp, features::rules::default_draft_for_app};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, Window, point, px};
use netfacet_protocol::{
    ApiError, Diagnostics, Request, RuleDraft, RuleFlags, RuleMatch, RuleRow, SettingsSection,
    SettingsSnapshot,
};
use netfacet_view_logic::pages_logic::format_diagnostics_raw_report;
use std::rc::Rc;
use std::time::Duration;
mod storage;

use crate::theme::UiScale;
use gpui_kit::{
    Entity, Subscription, Task,
    component::{
        input::{InputEvent, InputState},
        slider::{SliderEvent, SliderState},
    },
};
pub(crate) struct Settings {
    highlight_task: Option<Task<()>>,
    pending_scroll: Option<&'static str>,
    _subscriptions: [Subscription; 3],
}

impl Settings {
    pub(crate) fn bind(
        ui_scale_slider: &Entity<SliderState>,
        settings_search_input: &Entity<InputState>,
        builtin_proxy_search_input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<NetFacetApp>,
    ) -> Self {
        let s_ui_scale_slider = cx.subscribe_in(
            ui_scale_slider,
            window,
            |this, _slider, ev: &SliderEvent, window, cx| match ev {
                SliderEvent::Change(_) => cx.notify(),
                SliderEvent::Release(val) => {
                    let next_scale = UiScale::new(val.end().round() as u8);
                    if this.vm.prefs.ui_scale != next_scale {
                        this.vm.prefs.set_ui_scale(next_scale);
                        let eff = this.vm.prefs.effective_theme(this.vm.view.system_theme);
                        sync_kit_theme(
                            eff,
                            this.vm.prefs.accent,
                            this.vm.prefs.ui_scale,
                            window,
                            cx,
                        );
                        this.sync_all_tables(cx);
                        this.sync_live_waveform_panels(cx);
                    }
                    this.save_preferences();
                    cx.notify();
                }
            },
        );

        let s_settings = cx.subscribe(settings_search_input, |this, input, ev, cx| {
            if matches!(ev, InputEvent::Change) {
                let next = input.read(cx).value().to_string();
                this.vm.view.settings_search_open =
                    !next.trim().is_empty() && this.vm.view.active_tab == NavTab::Settings;
                this.vm.view.settings_search_index = 0;
                this.vm.view.settings_search = next;
                cx.notify();
            } else if matches!(ev, InputEvent::Blur) && this.vm.view.settings_search_open {
                this.vm.view.settings_search_open = false;
                cx.notify();
            }
        });

        let s_builtin_proxy = cx.subscribe(builtin_proxy_search_input, |this, input, ev, cx| {
            if matches!(ev, InputEvent::Change) {
                this.vm.view.builtin_proxy_search = input.read(cx).value().to_string();
                cx.notify();
            }
        });

        Self {
            highlight_task: None,
            pending_scroll: None,
            _subscriptions: [s_ui_scale_slider, s_settings, s_builtin_proxy],
        }
    }
}

impl NetFacetApp {
    pub fn submit_update_service_section(
        &mut self,
        section: SettingsSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rev = self
            .vm
            .data
            .service_settings
            .as_ref()
            .map(|s| s.revision)
            .unwrap_or(0);
        let req = Request::SettingsUpdate {
            section: section.clone(),
            expected_revision: rev,
        };
        self.send_or_uac(
            req,
            PipeCommand::UpdateSettings {
                section,
                expected_revision: rev,
            },
            Some(window),
            cx,
        );
    }

    pub fn submit_toggle_autostart(&mut self, enable: bool, cx: &mut Context<Self>) {
        match self.autostart.set_enabled(enable) {
            Ok(status) => {
                self.vm.prefs.start_with_windows = status.is_enabled_for_current();
                self.vm.view.autostart_status = status;
                self.save_preferences();
                self.vm.view.status_toast = Some(if enable {
                    "已写入当前用户开机自启动项（HKCU\\...\\Run）".into()
                } else {
                    "已移除当前用户开机自启动项".into()
                });
            }
            Err(err) => {
                self.vm.view.autostart_status = self.autostart.query_status();
                self.vm.view.status_toast = Some(err);
            }
        }
        cx.notify();
    }

    fn handle_settings_search(
        &mut self,
        action: SettingsSearchAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            SettingsSearchAction::Move(delta) => {
                let tracker = self.settings_tracker.borrow();
                let count = tracker.search_count();
                if count == 0 {
                    return;
                }
                let index = (self.vm.view.settings_search_index as i32 + delta)
                    .rem_euclid(count as i32) as usize;
                self.vm.view.settings_search_index = index;
                tracker.scroll_to_result(index);
            }
            SettingsSearchAction::Open => {
                self.vm.view.settings_search_open = !self.vm.view.settings_search.trim().is_empty();
            }
            SettingsSearchAction::Dismiss => {
                self.vm.view.settings_search_open = false;
            }
            SettingsSearchAction::Clear => {
                self.vm.view.settings_search_open = false;
                self.vm.view.settings_search_index = 0;
                self.vm.view.settings_search.clear();
                self.settings_search_input
                    .update(cx, |input, cx| input.set_value("", window, cx));
            }
            SettingsSearchAction::Select(index) => {
                let destination = self
                    .settings_tracker
                    .borrow_mut()
                    .reveal_result(index, &self.settings_scroll);
                let Some((section, row)) = destination else {
                    return;
                };
                self.settings.pending_scroll = None;
                self.vm.view.settings_active_section = section;
                self.vm.view.settings_highlight = Some(row);
                self.vm.view.settings_search_open = false;
                self.vm.view.settings_search.clear();
                self.settings_search_input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.focus.focus(window, cx);
                self.settings.highlight_task = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(1600))
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        this.vm.view.settings_highlight = None;
                        cx.notify();
                    });
                }));
            }
        }
        cx.notify();
    }

    pub fn sync_settings_scroll_anchor(&mut self, cx: &mut Context<Self>) {
        if let Some(target_sec) = self.settings.pending_scroll {
            if self
                .settings_tracker
                .borrow()
                .section_offsets
                .contains_key(target_sec)
            {
                self.scroll_settings_to_section(target_sec, cx);
            }
            return;
        }
        let offset_y = f32::from(self.settings_scroll.offset().y);
        let max_y = f32::from(self.settings_scroll.max_offset().y);
        let active = {
            let mut tracker = self.settings_tracker.borrow_mut();
            tracker.record_synced(offset_y, max_y);
            tracker.compute_active_section(offset_y, max_y)
        };
        if self.vm.view.settings_active_section != active {
            self.vm.view.settings_active_section = active;
            cx.notify();
        }
    }

    pub fn scroll_settings_to_section(&mut self, sec: &'static str, cx: &mut Context<Self>) {
        self.vm.view.settings_active_section = sec;
        let target_y = self
            .settings_tracker
            .borrow()
            .section_offsets
            .get(sec)
            .copied();
        if let Some(target_y) = target_y {
            let max_y = f32::from(self.settings_scroll.max_offset().y);
            let clamped = target_y.clamp(0.0, max_y.max(0.0));
            self.settings_scroll.set_offset(point(px(0.), px(-clamped)));
            self.settings_tracker
                .borrow_mut()
                .record_synced(-clamped, max_y);
            self.settings.pending_scroll = None;
        } else {
            self.settings.pending_scroll = Some(sec);
        }
        cx.notify();
    }

    pub fn open_settings_section(
        &mut self,
        sec: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings_section_internal(sec, false, window, cx);
    }

    pub(crate) fn open_settings_section_quick(
        &mut self,
        sec: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings_section_internal(sec, true, window, cx);
    }

    fn open_settings_section_internal(
        &mut self,
        sec: &'static str,
        preserve_quick_return: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.vm.view.settings_search.is_empty() {
            self.vm.view.settings_search.clear();
            self.vm.view.settings_search_open = false;
            self.settings_search_input
                .update(cx, |inp, cx| inp.set_value("", window, cx));
        }
        self.switch_tab_internal(NavTab::Settings, preserve_quick_return, cx);
        self.scroll_settings_to_section(sec, cx);
    }

    pub(crate) fn sync_settings_for_render(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(target_sec) = self.settings.pending_scroll {
            if self
                .settings_tracker
                .borrow()
                .section_offsets
                .contains_key(target_sec)
            {
                let weak = cx.entity().downgrade();
                window.defer(cx, move |_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        if let Some(sec) = this.settings.pending_scroll {
                            this.scroll_settings_to_section(sec, cx);
                        }
                    });
                });
            }
        } else {
            let offset_y = f32::from(self.settings_scroll.offset().y);
            let max_y = f32::from(self.settings_scroll.max_offset().y);
            if let Some(active) = self
                .settings_tracker
                .borrow_mut()
                .sync_if_changed(offset_y, max_y)
            {
                self.vm.view.settings_active_section = active;
            }
        }
    }

    pub(crate) fn render_settings(&self, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let handlers = SettingsHandlers {
            on_search: Rc::new(|this: &mut Self, action, window, cx| {
                this.handle_settings_search(action, window, cx);
            }),
            on_mutate_pref: Rc::new(|this: &mut Self, mutator, window, cx| {
                let prev_eff = this.vm.prefs.effective_theme(this.vm.view.system_theme);
                let prev_accent = this.vm.prefs.accent;
                let prev_scale = this.vm.prefs.ui_scale;
                let prev_overlay = this.vm.prefs.overlay_proxy;
                let prev_sample_ms = this.vm.prefs.sample_interval_ms;
                let prev_ws = this.vm.prefs.week_start;
                let prev_def_scope = this.vm.prefs.default_scope;
                let prev_win_notif = this.vm.prefs.win_notifications;
                mutator(&mut this.vm);
                let next_eff = this.vm.prefs.effective_theme(this.vm.view.system_theme);
                if next_eff != prev_eff
                    || this.vm.prefs.accent != prev_accent
                    || this.vm.prefs.ui_scale != prev_scale
                {
                    sync_kit_theme(
                        next_eff,
                        this.vm.prefs.accent,
                        this.vm.prefs.ui_scale,
                        window,
                        cx,
                    );
                }
                if this.vm.prefs.ui_scale != prev_scale {
                    let pct = this.vm.prefs.ui_scale.pct() as f32;
                    this.ui_scale_slider
                        .update(cx, |s, cx| s.set_value(pct, window, cx));
                }
                if this.vm.prefs.overlay_proxy != prev_overlay {
                    this.request_live_subscribe_if_live();
                }
                if this.vm.prefs.sample_interval_ms != prev_sample_ms
                    && this.vm.data.mode == BackendMode::DemoMock
                    && this.session.refresh_active()
                {
                    this.start_live_timer(cx);
                }
                if this.vm.prefs.default_scope != prev_def_scope {
                    this.vm.query.overview_scope = this.vm.prefs.default_scope;
                    this.vm.query.history_scope = this.vm.prefs.default_scope;
                }
                this.sync_notification_preferences(prev_win_notif);
                if this.vm.prefs.week_start != prev_ws {
                    this.rebuild_date_pickers(window, cx);
                }
                this.save_preferences();
                this.sync_all_tables(cx);
                this.sync_live_waveform_panels(cx);
                cx.notify();
            }),
            on_toggle_autostart: Rc::new(|this: &mut Self, enabled, _, cx| {
                this.submit_toggle_autostart(enabled, cx);
            }),
            on_update_service_section: Rc::new(|this: &mut Self, section, window, cx| {
                this.submit_update_service_section(section, window, cx);
            }),
            on_reset_service_domain: Rc::new(|this: &mut Self, domain, window, cx| {
                let pal = this.current_palette();
                let weak = cx.entity().downgrade();
                open_confirm_dialog(
                    "确认重置服务配置",
                    "即将把 NetFacetService 的采集、保留时长、限额与局域网配置恢复为默认值（不删除历史数据或规则）。",
                    "确认重置",
                    pal,
                    window,
                    cx,
                    move |win, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            let rev = this
                                .vm
                                .data
                                .service_settings
                                .as_ref()
                                .map(|s| s.revision)
                                .unwrap_or(0);
                            this.send_or_uac(
                                Request::SettingsReset {
                                    domain,
                                    expected_revision: rev,
                                },
                                PipeCommand::ResetSettings {
                                    domain,
                                    expected_revision: rev,
                                },
                                Some(win),
                                cx,
                            );
                        });
                    },
                );
            }),
            on_add_rule: Rc::new(|this: &mut Self, window, cx| {
                let pal = this.current_palette();
                let weak = cx.entity().downgrade();
                let draft = default_draft_for_app(None);
                open_app_rule_dialog(weak, None, draft, None, pal, window, cx);
            }),
            on_edit_rule: Rc::new(|this: &mut Self, row: RuleRow, window, cx| {
                let pal = this.current_palette();
                let weak = cx.entity().downgrade();
                open_app_rule_dialog(weak, Some(row.id), row.draft, None, pal, window, cx);
            }),
            on_delete_rule: Rc::new(|this: &mut Self, id, label, window, cx| {
                let pal = this.current_palette();
                let weak = cx.entity().downgrade();
                open_confirm_dialog(
                    "确认删除应用统计规则",
                    format!("删除「{label}」的规则？历史统计将重新计算。"),
                    "确认删除",
                    pal,
                    window,
                    cx,
                    move |win, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.submit_delete_rules(vec![id], win, cx);
                        });
                    },
                );
            }),
            on_open_proxy_catalog: Rc::new(|this: &mut Self, window, cx| {
                this.vm.view.proxy_catalog_tab = ProxyCatalogTab::Builtin;
                this.vm.view.settings_pre_modal_scroll_y =
                    Some(f32::from(this.settings_scroll.offset().y));
                this.vm.view.proxy_catalog_modal_open = true;
                this.focus.focus(window, cx);
                cx.notify();
            }),
            on_open_custom_rules: Rc::new(|this: &mut Self, window, cx| {
                this.vm.view.proxy_catalog_tab = ProxyCatalogTab::CustomRules;
                this.proxy_catalog_scroll.set_offset(point(px(0.), px(0.)));
                this.vm.view.settings_pre_modal_scroll_y =
                    Some(f32::from(this.settings_scroll.offset().y));
                this.vm.view.proxy_catalog_modal_open = true;
                this.focus.focus(window, cx);
                cx.notify();
            }),
            on_srum_import: Rc::new(|this: &mut Self, window, cx| {
                this.submit_srum_import(window, cx);
            }),
            on_cancel_job: Rc::new(|this: &mut Self, jid, window, cx| {
                this.submit_cancel_job(jid, window, cx);
            }),
            on_storage_backup: Rc::new(|this: &mut Self, window, cx| {
                this.submit_storage_backup(window, cx);
            }),
            on_storage_restore: Rc::new(|this: &mut Self, window, cx| {
                this.submit_storage_restore(window, cx);
            }),
            on_storage_retry: Rc::new(|this: &mut Self, window, cx| {
                this.send_or_uac(
                    Request::SettingsRetryStorage,
                    PipeCommand::RetryStorage,
                    Some(window),
                    cx,
                );
            }),
            on_export_diagnostics: Rc::new(|this: &mut Self, window, cx| {
                this.submit_export_diagnostics(window, cx);
            }),
            on_refresh_diagnostics: Rc::new(|this: &mut Self, _, cx| {
                if let Some(pipe) = this.session.pipe() {
                    if this.vm.data.connection.is_connected() {
                        pipe.send(PipeCommand::FetchDiagnostics);
                    }
                } else {
                    this.vm.data.refresh_all(&this.vm.query);
                }
                cx.notify();
            }),
            on_copy_diagnostics: Rc::new(|this: &mut Self, _, cx| {
                if let Some(diag) = this.vm.data.diagnostics.as_ref() {
                    let text = format_diagnostics_raw_report(diag, this.vm.prefs.size_base);
                    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text));
                    this.vm.view.status_toast = Some("已复制完整原始诊断详情到剪贴板".into());
                    cx.notify();
                }
            }),
            on_toggle_diagnostics_raw: Rc::new(|this: &mut Self, _, cx| {
                this.vm.view.diagnostics_expanded = !this.vm.view.diagnostics_expanded;
                cx.notify();
            }),
            on_anchor: Rc::new(|this: &mut Self, sec, _, cx| {
                this.scroll_settings_to_section(sec, cx);
            }),
            on_scroll_sync: Rc::new(|this: &mut Self, window, cx| {
                this.sync_settings_scroll_anchor(cx);
                let weak = cx.entity().downgrade();
                window.defer(cx, move |_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.sync_settings_scroll_anchor(cx);
                    });
                });
            }),
        };
        render_settings_page(
            &self.vm,
            pal,
            &self.settings_search_input,
            &self.ui_scale_slider,
            &self.settings_scroll,
            &self.settings_tracker,
            cx,
            handlers,
        )
        .into_any_element()
    }

    pub(crate) fn render_proxy_catalog(
        &self,
        pal: Palette,
        metrics: UiMetrics,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.vm.view.proxy_catalog_modal_open.then(|| {
            render_proxy_catalog_modal(
                &self.vm,
                &self.builtin_proxy_search_input,
                &self.proxy_catalog_scroll,
                pal,
                metrics,
                cx,
                ProxyCatalogModalHandlers {
                    on_close: Rc::new(|this: &mut Self, _, cx| {
                        this.vm.view.proxy_catalog_modal_open = false;
                        if let Some(y) = this.vm.view.settings_pre_modal_scroll_y.take() {
                            this.settings_scroll.set_offset(point(px(0.), px(y)));
                        }
                        cx.notify();
                    }),
                    on_switch_tab: Rc::new(|this: &mut Self, tab: ProxyCatalogTab, cx| {
                        this.vm.view.proxy_catalog_tab = tab;
                        cx.notify();
                    }),
                    on_switch_filter: Rc::new(|this: &mut Self, flt: ProxyCatalogFilter, cx| {
                        this.vm.view.proxy_catalog_filter = flt;
                        cx.notify();
                    }),
                    on_toggle_family: Rc::new(|this: &mut Self, fam, _, cx| {
                        if !this.vm.view.expanded_proxy_families.remove(&fam) {
                            this.vm.view.expanded_proxy_families.insert(fam);
                        }
                        cx.notify();
                    }),
                    on_expand_all: Rc::new(|this: &mut Self, expand, cx| {
                        if expand {
                            for c in netfacet_protocol::proxy_catalog::BUILTIN_PROXY_CORES {
                                this.vm
                                    .view
                                    .expanded_proxy_families
                                    .insert(c.family.to_string());
                            }
                        } else {
                            this.vm.view.expanded_proxy_families.clear();
                        }
                        cx.notify();
                    }),
                    on_override_exe: Rc::new(|this: &mut Self, exe_name, window, cx| {
                        let pal = this.current_palette();
                        let weak = cx.entity().downgrade();
                        let draft = RuleDraft {
                            matcher: RuleMatch::Exe(exe_name),
                            flags: RuleFlags::default(),
                        };
                        open_app_rule_dialog(weak, None, draft, None, pal, window, cx);
                    }),
                    on_new_rule: Rc::new(|this: &mut Self, window, cx| {
                        let pal = this.current_palette();
                        let weak = cx.entity().downgrade();
                        let draft = default_draft_for_app(None);
                        open_app_rule_dialog(weak, None, draft, None, pal, window, cx);
                    }),
                    on_edit_rule: Rc::new(|this: &mut Self, row: RuleRow, window, cx| {
                        let pal = this.current_palette();
                        let weak = cx.entity().downgrade();
                        open_app_rule_dialog(weak, Some(row.id), row.draft, None, pal, window, cx);
                    }),
                    on_delete_rule: Rc::new(|this: &mut Self, id, label, window, cx| {
                        let pal = this.current_palette();
                        let weak = cx.entity().downgrade();
                        open_confirm_dialog(
                            "确认删除应用统计规则",
                            format!("删除「{label}」的规则？历史统计将重新计算。"),
                            "确认删除",
                            pal,
                            window,
                            cx,
                            move |win, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.submit_delete_rules(vec![id], win, cx);
                                });
                            },
                        );
                    }),
                    on_copied: Rc::new(|this: &mut Self, msg, cx| {
                        this.vm.view.status_toast = Some(msg);
                        cx.notify();
                    }),
                },
            )
            .into_any_element()
        })
    }

    pub(crate) fn apply_diagnostics(&mut self, res: Result<Diagnostics, ApiError>) {
        if let Ok(diag) = res {
            self.vm.data.diagnostics = Some(diag);
        }
    }

    pub(crate) fn apply_settings_snapshot(
        &mut self,
        res: Result<SettingsSnapshot, ApiError>,
        cx: &mut Context<Self>,
    ) {
        if let Ok(snap) = res {
            if matches!(snap.collection.sample_interval_ms, 250 | 500 | 1000 | 2000) {
                self.vm.prefs.sample_interval_ms = snap.collection.sample_interval_ms;
            }
            self.vm.data.service_settings = Some(snap);
            self.sync_live_waveform_panels(cx);
        }
    }

    pub(crate) fn apply_settings_update(
        &mut self,
        res: Result<SettingsSnapshot, ApiError>,
        cx: &mut Context<Self>,
    ) {
        match res {
            Ok(snap) => {
                let prev_interval = self.vm.prefs.sample_interval_ms;
                if matches!(snap.collection.sample_interval_ms, 250 | 500 | 1000 | 2000) {
                    self.vm.prefs.sample_interval_ms = snap.collection.sample_interval_ms;
                    if let ServiceConnectionState::Connected(info) = &mut self.vm.data.connection {
                        info.live_sample_interval_ms = snap.collection.sample_interval_ms;
                    }
                }
                let interval_changed = snap.collection.sample_interval_ms != prev_interval;
                self.vm.data.service_settings = Some(snap);
                self.vm.view.status_toast = Some("已同步服务设置".into());
                if interval_changed {
                    self.request_live_subscribe_if_live();
                }
                self.sync_live_waveform_panels(cx);
            }
            Err(err) => {
                self.vm.view.status_toast = Some(format!("更新服务设置失败：{}", err.message));
                if self.vm.data.connection.is_connected() {
                    if let Some(pipe) = self.session.pipe() {
                        pipe.send(PipeCommand::FetchSettings);
                    }
                }
            }
        }
    }
}
