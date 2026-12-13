//! Context menu lifetime, selection targets and root-level actions.
use super::Apps;
use crate::{
    NetFacetApp,
    elevation::open_file_location,
    features::rules::app_rule_editor_target,
    pipe_client::PipeCommand,
    state::{BackendMode, row_key_for_app_row},
    views::{
        apps_page::{
            AppsVisibleRow, CtxCopyAppName, CtxCopyAppPath, CtxCreateFirewallRule, CtxEditAppRule,
            CtxOpenFileLocation, CtxToggleDisableCapture, CtxToggleExcludeFromTotal,
            CtxToggleHideFromRanking, CtxToggleProxyCore, CtxViewConnections, CtxViewDetails,
        },
        dialogs::{open_app_rule_dialog, open_firewall_rule_dialog},
    },
};
use gpui_kit::{
    ClipboardItem, Context, DismissEvent, Entity, EntityId, InteractiveElement, Subscription,
    Window, component::menu::PopupMenu,
};
use netfacet_protocol::{AppIdentity, Request, RulePatch};
use netfacet_view_logic::{
    detail_state::DetailTarget, format::clean_display_path, rules_eval::TriState,
    selection::RowKey as LogicRowKey,
};
use std::{cell::Cell, rc::Rc};

impl Apps {
    pub(super) fn observe_root_menu(
        awaiting_obs: Rc<Cell<bool>>,
        cx: &mut Context<NetFacetApp>,
    ) -> Subscription {
        let weak_menu = cx.entity().downgrade();
        cx.observe_new::<PopupMenu>(move |menu, _window, cx| {
            let entity = cx.entity();
            if awaiting_obs.replace(false) && !menu.is_empty() {
                let weak = weak_menu.clone();
                let menu_entity = entity.clone();
                cx.defer(move |cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.attach_apps_context_menu(&menu_entity, cx);
                    });
                });
            }
        })
    }
}

impl NetFacetApp {
    fn attach_apps_context_menu(&mut self, menu: &Entity<PopupMenu>, cx: &mut Context<Self>) {
        let menu_id = menu.entity_id();
        self.apps.context_menu_id = Some(menu_id);
        self.capture_frozen_order_if_needed(cx);
        self.vm.view.apps_context_menu_open = true;
        self.sync_apps_table_selection_cursor(cx);

        let sub_dismiss = cx.subscribe(menu, move |this, _, _: &DismissEvent, cx| {
            this.on_apps_context_menu_closed(menu_id, cx);
        });
        let sub_release = cx.observe_release(menu, move |this, _, cx| {
            this.on_apps_context_menu_closed(menu_id, cx);
        });
        self.apps.context_menu_subs = vec![sub_dismiss, sub_release];
        cx.notify();
    }

    pub(crate) fn clear_apps_context_menu(&mut self) {
        self.apps.context_menu_id = None;
        self.apps.context_menu_subs.clear();
        self.vm.view.apps_context_menu_open = false;
    }

    fn on_apps_context_menu_closed(&mut self, menu_id: EntityId, cx: &mut Context<Self>) {
        if self.apps.context_menu_id != Some(menu_id) {
            return;
        }
        self.clear_apps_context_menu();
        if !self.vm.view.is_apps_reorder_deferred() {
            self.vm.view.apps_frozen_order.clear();
            self.sync_apps_table(cx);
        }
        cx.notify();
    }

    pub(super) fn prepare_apps_context_target(&mut self, row_ix: usize, cx: &mut Context<Self>) {
        let row_opt = self.apps_table.read(cx).delegate().row_at(row_ix).cloned();
        if let Some(AppsVisibleRow::Item(item)) = row_opt {
            self.capture_frozen_order_if_needed(cx);
            let key = row_key_for_app_row(&item);
            self.vm.view.apps_context_target = Some(key.clone());
            self.vm.view.apps_selection.ensure_context_target(key);
            // Update delegate rows/selected_keys WITHOUT calling `TableState::set_selected_row`
            // here: `set_selected_row` clears `TableState.right_clicked_row = None`, which would
            // abort GPUI's `ContextMenu` builder right before `delegate.context_menu()` runs.
            // Cursor sync completes inside `attach_apps_context_menu` once the menu is built.
            self.sync_apps_table_delegate_only(cx);
            cx.notify();
        }
    }

    fn effective_context_app_ids(&self) -> Vec<i64> {
        let mut ids: Vec<i64> = self
            .vm
            .view
            .apps_selection
            .iter()
            .filter_map(|k| k.app_id())
            .collect();
        if ids.is_empty() {
            if let Some(id) = self
                .vm
                .view
                .apps_context_target
                .as_ref()
                .and_then(|k| k.app_id())
            {
                ids.push(id);
            }
        }
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    fn effective_single_context_app(&self) -> Option<AppIdentity> {
        let aid = self.effective_context_app_ids().first().copied()?;
        self.vm
            .data
            .apps
            .iter()
            .find(|a| a.app.id == aid)
            .map(|a| a.app.clone())
    }

    fn apply_tri_state_rule_toggle(
        &mut self,
        which: &str,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let app_ids = self.effective_context_app_ids();
        if app_ids.is_empty() {
            return;
        }
        let target_rows: Vec<&netfacet_protocol::AppRow> = self
            .vm
            .data
            .apps
            .iter()
            .filter(|r| app_ids.contains(&r.app.id))
            .collect();
        let mut patch = RulePatch::default();
        match which {
            "hide" => {
                let ts = TriState::from_bools(
                    target_rows.iter().map(|r| r.rule.flags.hide_from_ranking),
                );
                patch.hide_from_ranking = Some(ts.next_batch_value());
            }
            "exclude" => {
                let ts = TriState::from_bools(
                    target_rows
                        .iter()
                        .map(|r| r.rule.flags.exclude_from_app_total),
                );
                patch.exclude_from_app_total = Some(ts.next_batch_value());
            }
            "proxy" => {
                let ts =
                    TriState::from_bools(target_rows.iter().map(|r| r.rule.flags.is_proxy_core));
                patch.is_proxy_core = Some(ts.next_batch_value());
            }
            "disable" => {
                let ts = TriState::from_bools(
                    target_rows.iter().map(|r| r.rule.flags.disable_app_capture),
                );
                patch.disable_app_capture = Some(ts.next_batch_value());
            }
            _ => return,
        }
        if self.vm.data.mode == BackendMode::DemoMock {
            if let Err(err) = self.vm.data.patch_apps_rule(app_ids, patch, &self.vm.query) {
                self.vm.view.status_toast = Some(err.message);
            } else {
                self.vm.view.status_toast = Some("应用规则已更新".into());
            }
            self.sync_apps_table(cx);
            cx.notify();
            return;
        }
        let rev = self.vm.data.rule_revision;
        let req = Request::RulesPatchApps {
            app_ids: app_ids.clone(),
            patch: patch.clone(),
            expected_revision: rev,
        };
        self.send_or_uac(
            req,
            PipeCommand::PatchAppsRule {
                app_ids,
                patch,
                expected_revision: rev,
            },
            window,
            cx,
        );
    }

    pub(crate) fn bind_apps_actions<E: InteractiveElement>(root: E, cx: &mut Context<Self>) -> E {
        root.on_action(cx.listener(|this, _: &CtxViewDetails, _, cx| {
            if let Some(app_id) = this
                .vm
                .view
                .apps_context_target
                .as_ref()
                .and_then(LogicRowKey::app_id)
                .or_else(|| this.effective_context_app_ids().first().copied())
            {
                let target = match this.vm.view.apps_context_target.as_ref() {
                    Some(LogicRowKey::Process {
                        pid,
                        start_time_utc,
                        ..
                    }) => DetailTarget::Process {
                        app_id,
                        pid: *pid,
                        start_time_utc: *start_time_utc,
                    },
                    _ => DetailTarget::App { app_id },
                };

                this.open_apps_detail(app_id, target);
            }
            cx.notify();
        }))
        .on_action(cx.listener(|this, _: &CtxViewConnections, _, cx| {
            if let Some(app_id) = this.effective_context_app_ids().first().copied() {
                this.open_apps_connections(app_id, cx);
            }
        }))
        .on_action(cx.listener(|this, _: &CtxCopyAppName, _, cx| {
            if let Some(app) = this.effective_single_context_app() {
                cx.write_to_clipboard(ClipboardItem::new_string(app.display_name.clone()));
                this.vm.view.status_toast = Some(format!("已复制应用名称：{}", app.display_name));
                cx.notify();
            }
        }))
        .on_action(cx.listener(|this, _: &CtxCopyAppPath, _, cx| {
            if let Some(app) = this.effective_single_context_app() {
                if let Some(raw) = app.exe_path.as_deref() {
                    let clean = clean_display_path(raw);
                    cx.write_to_clipboard(ClipboardItem::new_string(clean));
                    this.vm.view.status_toast = Some("已复制可执行文件路径".into());
                    cx.notify();
                }
            }
        }))
        .on_action(cx.listener(|this, _: &CtxEditAppRule, window, cx| {
            if let Some(app) = this.effective_single_context_app() {
                let (rid, draft) = app_rule_editor_target(&this.vm, &app);
                let pal = this.current_palette();
                let weak = cx.entity().downgrade();
                open_app_rule_dialog(weak, rid, draft, Some(app), pal, window, cx);
            }
        }))
        .on_action(cx.listener(|this, _: &CtxCreateFirewallRule, window, cx| {
            if let Some(app) = this.effective_single_context_app() {
                let pal = this.current_palette();
                let weak = cx.entity().downgrade();
                open_firewall_rule_dialog(
                    weak,
                    &this.vm.data.apps,
                    None,
                    Some(app),
                    pal,
                    window,
                    cx,
                );
            }
        }))
        .on_action(cx.listener(|this, _: &CtxOpenFileLocation, _, cx| {
            if let Some(path) = this.effective_single_context_app().and_then(|a| a.exe_path) {
                if let Err(err) = open_file_location(&path) {
                    this.vm.view.status_toast = Some(err);
                    cx.notify();
                }
            }
        }))
        .on_action(
            cx.listener(|this, _: &CtxToggleHideFromRanking, window, cx| {
                this.apply_tri_state_rule_toggle("hide", Some(window), cx);
            }),
        )
        .on_action(
            cx.listener(|this, _: &CtxToggleExcludeFromTotal, window, cx| {
                this.apply_tri_state_rule_toggle("exclude", Some(window), cx);
            }),
        )
        .on_action(cx.listener(|this, _: &CtxToggleProxyCore, window, cx| {
            this.apply_tri_state_rule_toggle("proxy", Some(window), cx);
        }))
        .on_action(
            cx.listener(|this, _: &CtxToggleDisableCapture, window, cx| {
                this.apply_tri_state_rule_toggle("disable", Some(window), cx);
            }),
        )
    }
}
