//! Firewall changes, snapshot acceptance and page interactions.
use crate::NetFacetApp;
use crate::elevation::open_file_location;
use crate::pipe_client::PipeCommand;
use crate::state::BackendMode;
use crate::theme::Palette;
use crate::views::dialogs::{open_confirm_dialog, open_firewall_rule_dialog};
use crate::views::firewall_page::{FirewallHandlers, render_firewall_page};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, Window};
use netfacet_protocol::{ApiError, FirewallRow, FirewallSnapshot, FirewallSpec, Id, Request};
use std::rc::Rc;

impl NetFacetApp {
    pub fn submit_upsert_firewall(
        &mut self,
        id: Option<Id>,
        spec: FirewallSpec,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rev = self.vm.data.firewall_revision;
        let req = Request::FirewallUpsert {
            id,
            spec: spec.clone(),
            expected_revision: rev,
        };
        self.send_or_uac(
            req,
            PipeCommand::UpsertFirewall {
                id,
                spec,
                expected_revision: rev,
            },
            Some(window),
            cx,
        );
    }

    pub fn submit_set_firewall_management(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rev = self.vm.data.firewall_revision;
        let req = Request::FirewallSetManagement {
            enabled,
            expected_revision: rev,
        };
        self.send_or_uac(
            req,
            PipeCommand::SetFirewallManagement {
                enabled,
                expected_revision: rev,
            },
            Some(window),
            cx,
        );
    }

    pub fn submit_set_firewall_enabled(
        &mut self,
        id: Id,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rev = self.vm.data.firewall_revision;
        let req = Request::FirewallSetEnabled {
            ids: vec![id],
            enabled,
            expected_revision: rev,
        };
        self.send_or_uac(
            req,
            PipeCommand::SetFirewallEnabled {
                ids: vec![id],
                enabled,
                expected_revision: rev,
            },
            Some(window),
            cx,
        );
    }

    pub fn submit_delete_firewall(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        let rev = self.vm.data.firewall_revision;
        let req = Request::FirewallDelete {
            ids: vec![id],
            expected_revision: rev,
        };
        self.send_or_uac(
            req,
            PipeCommand::DeleteFirewall {
                ids: vec![id],
                expected_revision: rev,
            },
            Some(window),
            cx,
        );
    }

    pub fn submit_disable_all_firewall(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rev = self.vm.data.firewall_revision;
        self.send_or_uac(
            Request::FirewallDisableAll {
                expected_revision: rev,
            },
            PipeCommand::DisableAllFirewall {
                expected_revision: rev,
            },
            Some(window),
            cx,
        );
    }

    pub fn submit_delete_all_firewall(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rev = self.vm.data.firewall_revision;
        self.send_or_uac(
            Request::FirewallDeleteAll {
                expected_revision: rev,
            },
            PipeCommand::DeleteAllFirewall {
                expected_revision: rev,
            },
            Some(window),
            cx,
        );
    }

    pub(crate) fn request_firewall_if_live(&mut self) {
        if self.vm.data.mode != BackendMode::LiveService || !self.vm.data.connection.is_connected()
        {
            return;
        }
        self.vm.data.firewall_query_seq = self.vm.data.firewall_query_seq.wrapping_add(1).max(1);
        let seq = self.vm.data.firewall_query_seq;
        self.vm.data.firewall_loading = true;
        self.vm.data.firewall_error = None;
        self.vm.data.firewall_truncated_rows = None;
        if let Some(pipe) = self.session.pipe() {
            pipe.send(PipeCommand::FetchFirewall { query_seq: seq });
        }
    }

    pub(crate) fn apply_firewall_snapshot(
        &mut self,
        query_seq: u64,
        result: Result<FirewallSnapshot, ApiError>,
    ) {
        if query_seq != self.vm.data.firewall_query_seq {
            return;
        }
        self.vm.data.firewall_loading = false;
        match result {
            Ok(snap) => {
                self.vm.data.firewall_revision = snap.revision;
                self.vm.data.firewall_management_enabled = snap.management_enabled;
                self.vm.data.firewall_rules = snap.page.rows;
                self.vm.data.firewall_error = None;
            }
            Err(err) => {
                self.vm.data.firewall_rules.clear();
                self.vm.data.firewall_error = Some(err.message);
            }
        }
    }

    pub(crate) fn render_firewall(&self, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let handlers = FirewallHandlers {
            on_set_management: Rc::new(|this: &mut Self, enabled, window, cx| {
                this.submit_set_firewall_management(enabled, window, cx);
            }),
            on_toggle_rule: Rc::new(|this: &mut Self, id, enabled, window, cx| {
                this.submit_set_firewall_enabled(id, enabled, window, cx);
            }),
            on_new_rule: Rc::new(|this: &mut Self, window, cx| {
                let pal = this.current_palette();
                let weak = cx.entity().downgrade();
                open_firewall_rule_dialog(weak, &this.vm.data.apps, None, None, pal, window, cx);
            }),
            on_edit_rule: Rc::new(|this: &mut Self, row: FirewallRow, window, cx| {
                let pal = this.current_palette();
                let weak = cx.entity().downgrade();
                open_firewall_rule_dialog(
                    weak,
                    &this.vm.data.apps,
                    Some(row),
                    None,
                    pal,
                    window,
                    cx,
                );
            }),
            on_delete_rule: Rc::new(|this: &mut Self, id, name, window, cx| {
                let pal = this.current_palette();
                let weak = cx.entity().downgrade();
                open_confirm_dialog(
                    "确认删除防火墙规则",
                    format!(
                        "即将从 NetFacet 防火墙规则组中永久删除规则「{name}」（不影响其他系统防火墙规则）。"
                    ),
                    "确认删除",
                    pal,
                    window,
                    cx,
                    move |win, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.submit_delete_firewall(id, win, cx);
                        });
                    },
                );
            }),
            on_open_location: Rc::new(|this: &mut Self, path, _, cx| {
                if let Err(err) = open_file_location(&path) {
                    this.vm.view.status_toast = Some(err);
                    cx.notify();
                }
            }),
            on_disable_all: Rc::new(|this: &mut Self, window, cx| {
                let pal = this.current_palette();
                let weak = cx.entity().downgrade();
                open_confirm_dialog(
                    "确认全部禁用防火墙规则",
                    "即将禁用 NetFacet 规则组中的所有规则（规则配置会保留，可随时重新启用）。",
                    "全部禁用",
                    pal,
                    window,
                    cx,
                    move |win, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.submit_disable_all_firewall(win, cx);
                        });
                    },
                );
            }),
            on_delete_all: Rc::new(|this: &mut Self, window, cx| {
                let pal = this.current_palette();
                let weak = cx.entity().downgrade();
                open_confirm_dialog(
                    "确认清空 NetFacet 规则组",
                    "此操作将永久删除 NetFacet 防火墙规则组中的全部规则（仅影响 NetFacet 规则组，绝不触碰其他 Windows 防火墙规则）。",
                    "确认清空",
                    pal,
                    window,
                    cx,
                    move |win, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.submit_delete_all_firewall(win, cx);
                        });
                    },
                );
            }),
            on_refresh: Rc::new(|this: &mut Self, _, cx| {
                this.request_firewall_if_live();
                cx.notify();
            }),
        };
        render_firewall_page(&self.vm, pal, cx, handlers).into_any_element()
    }
}
