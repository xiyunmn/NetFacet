//! Rule edits and invalidation of dependent views.
use crate::NetFacetApp;
use crate::pipe_client::PipeCommand;
use crate::state::{BackendMode, NavTab, NetFacetViewModel};
use gpui_kit::{Context, Window};
use netfacet_protocol::{
    ApiError, Id, Mutation, Outcome, Reply, Request, RuleDraft, RulePreview, RulesSnapshot,
};
use netfacet_protocol::{AppIdentity, RuleFlags, RuleMatch};
use netfacet_view_logic::format::clean_display_path;

pub(super) fn app_rule_editor_target(
    vm: &NetFacetViewModel,
    app: &AppIdentity,
) -> (Option<Id>, RuleDraft) {
    let data = &vm.data;
    let active = data
        .apps
        .iter()
        .chain(data.apps_proxy_rows.iter().flatten())
        .find(|row| row.app.id == app.id && row.rule.revision == data.rule_revision)
        .map(|row| row.rule);
    if let Some(id) = active.and_then(|rule| rule.rule_id) {
        if let Some(rule) = data.rules.iter().find(|r| r.id == id) {
            return (Some(id), rule.draft.clone());
        }
    }
    // A detail can outlive the list it came from, including a filter change.
    let normalize = |path: &str| clean_display_path(&path.replace('/', "\\").to_lowercase());
    let path = app.exe_path.as_deref().map(normalize);
    let filename = path.as_deref().and_then(|p| p.rsplit('\\').next());
    let matched = data
        .rules
        .iter()
        .filter_map(|row| {
            let priority = match &row.draft.matcher {
                RuleMatch::Path(p) if path.as_ref() == Some(&normalize(p)) => 0,
                RuleMatch::Msix(m)
                    if app
                        .msix_key
                        .as_ref()
                        .is_some_and(|s| s.eq_ignore_ascii_case(m)) =>
                {
                    1
                }
                RuleMatch::Exe(e) if filename.is_some_and(|s| s == e.to_lowercase()) => 2,
                _ => return None,
            };
            Some((priority, row))
        })
        .min_by_key(|(priority, _)| *priority);
    if let Some((_, row)) = matched {
        return (Some(row.id), row.draft.clone());
    }
    let mut draft = default_draft_for_app(Some(app));
    if let Some(rule) = active {
        draft.flags = rule.flags;
    }
    (None, draft)
}

#[cfg(test)]
#[test]
fn rule_editor_resolves_verbatim_path_before_filename() {
    let mut vm = NetFacetViewModel::new();
    let mut app = vm.data.apps[0].app.clone();
    app.exe_path = Some(r"\\?\D:\工具\FlClashCore.exe".into());
    vm.data.apps.clear();
    vm.data.rules = [
        RuleMatch::Exe("flclashcore.exe".into()),
        RuleMatch::Path(r"d:\工具\flclashcore.exe".into()),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, matcher)| netfacet_protocol::RuleRow {
        id: (i + 1) as Id,
        updated_ms: 0,
        draft: RuleDraft {
            matcher,
            flags: RuleFlags {
                is_proxy_core: i == 1,
                ..Default::default()
            },
        },
    })
    .collect();
    let (id, draft) = app_rule_editor_target(&vm, &app);
    assert_eq!(id, Some(2));
    assert!(draft.flags.is_proxy_core);
}

pub(super) fn default_draft_for_app(app: Option<&AppIdentity>) -> RuleDraft {
    let matcher = if let Some(a) = app {
        if let Some(p) = &a.exe_path {
            RuleMatch::Path(clean_display_path(p))
        } else if let Some(m) = &a.msix_key {
            RuleMatch::Msix(m.clone())
        } else {
            RuleMatch::Exe(format!("{}.exe", a.display_name))
        }
    } else {
        RuleMatch::Exe(String::new())
    };
    RuleDraft {
        matcher,
        flags: RuleFlags::default(),
    }
}

impl NetFacetApp {
    /// Revokes all in-flight rule-dependent foreground/background request states, pending
    /// history export bindings, loading flags, and cached rule-dependent snapshots in one step.
    pub(crate) fn cancel_and_invalidate_rule_dependent_state(&mut self) {
        self.overview.invalidate_queries();
        self.vm.data.invalidate_rule_dependent_snapshots();
        self.cancel_history_requests();
        self.vm.data.overview_query_seq = self.vm.data.overview_query_seq.wrapping_add(1).max(1);
        self.vm.data.history_query_seq = self.alloc_history_wire_seq();
        self.vm.data.apps_query_seq = self.vm.data.apps_query_seq.wrapping_add(1).max(1);
        self.apps.reset_fetch();
        self.vm.data.apps.clear();
    }

    pub(crate) fn invalidate_and_refresh_after_rule_change(&mut self, cx: &mut Context<Self>) {
        self.invalidate_and_refresh_after_rule_change_internal(true, cx);
    }

    pub(crate) fn invalidate_and_refresh_after_rule_change_internal(
        &mut self,
        fetch_rules: bool,
        cx: &mut Context<Self>,
    ) {
        self.cancel_and_invalidate_rule_dependent_state();
        if self.vm.data.mode == BackendMode::LiveService && self.vm.data.connection.is_connected() {
            if fetch_rules {
                if let Some(pipe) = self.session.pipe() {
                    pipe.send(PipeCommand::FetchRules);
                }
            }
            self.request_apps_if_live();
            self.sync_apps_table(cx);
            self.request_overview_history_if_live();
            self.sync_open_detail_hosts();
            if self.vm.view.active_tab == NavTab::History {
                self.request_history_if_live();
            }
        } else {
            self.vm.data.refresh_all(&self.vm.query);
            self.sync_open_detail_hosts();
            self.sync_all_tables(cx);
        }
    }

    pub(crate) fn refresh_after_mutation(&mut self, cx: &mut Context<Self>) {
        self.cancel_and_invalidate_rule_dependent_state();
        if self.vm.data.mode == BackendMode::LiveService && self.vm.data.connection.is_connected() {
            if let Some(pipe) = self.session.pipe() {
                pipe.send(PipeCommand::FetchRules);
                pipe.send(PipeCommand::FetchSettings);
                pipe.send(PipeCommand::FetchDiagnostics);
                pipe.send(PipeCommand::FetchSrumStatus);
            }
            self.request_apps_if_live();
            self.sync_apps_table(cx);
            self.request_overview_history_if_live();
            if self.vm.view.active_tab == NavTab::History {
                self.request_history_if_live();
            }
            self.request_firewall_if_live();
            self.request_devices_if_live();
            self.request_notifications_if_live();
        } else {
            self.vm.data.refresh_all(&self.vm.query);
            self.sync_all_tables(cx);
        }
    }

    // --- Dialog & Action Submission Entrypoints ---

    pub fn request_rule_preview(
        &mut self,
        id: Option<Id>,
        draft: RuleDraft,
        cx: &mut Context<Self>,
    ) {
        self.vm.data.rule_preview_error = None;
        if self.vm.data.mode == BackendMode::DemoMock {
            match self
                .vm
                .data
                .handle_mock(Request::RulesPreview { id, draft })
            {
                Outcome::Ok(Reply::RulePreview(prev)) => {
                    self.vm.data.rule_preview = Some(prev);
                }
                Outcome::Error(err) => {
                    self.vm.data.rule_preview = None;
                    self.vm.data.rule_preview_error = Some(err.message);
                }
                _ => {}
            }
            cx.notify();
            return;
        }
        if let Some(pipe) = self.session.pipe() {
            if self.vm.data.connection.is_connected() {
                pipe.send(PipeCommand::PreviewRule { id, draft });
            }
        }
    }

    pub fn submit_upsert_rule(
        &mut self,
        id: Option<Id>,
        draft: RuleDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rev = self.vm.data.rule_revision;
        let req = Request::RulesUpsert {
            id,
            draft: draft.clone(),
            expected_revision: rev,
        };
        self.send_or_uac(
            req,
            PipeCommand::UpsertRule {
                id,
                draft,
                expected_revision: rev,
            },
            Some(window),
            cx,
        );
    }

    pub fn submit_delete_rules(
        &mut self,
        ids: Vec<Id>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rev = self.vm.data.rule_revision;
        let req = Request::RulesDelete {
            ids: ids.clone(),
            expected_revision: rev,
        };
        self.send_or_uac(
            req,
            PipeCommand::DeleteRules {
                ids,
                expected_revision: rev,
            },
            Some(window),
            cx,
        );
    }

    pub(crate) fn apply_rules(
        &mut self,
        res: Result<RulesSnapshot, ApiError>,
        cx: &mut Context<Self>,
    ) {
        match res {
            Ok(snap) => {
                let prev = self.vm.data.rule_revision;
                self.vm.data.rules = snap.rows;
                if prev > 0 && snap.revision > prev {
                    self.vm.data.rule_revision = snap.revision;
                    self.invalidate_and_refresh_after_rule_change_internal(false, cx);
                } else {
                    self.vm.data.rule_revision = prev.max(snap.revision);
                }
            }
            Err(err) => {
                self.vm.view.status_toast =
                    Some(if err.code == netfacet_protocol::ErrorCode::Busy {
                        "服务繁忙，暂时无法刷新应用规则".into()
                    } else {
                        format!("获取规则列表失败：{}", err.message)
                    });
            }
        }
    }

    pub(crate) fn apply_rule_preview(&mut self, res: Result<RulePreview, ApiError>) {
        match res {
            Ok(prev) => {
                self.vm.data.rule_preview = Some(prev);
                self.vm.data.rule_preview_error = None;
            }
            Err(err) => {
                self.vm.data.rule_preview = None;
                self.vm.data.rule_preview_error = Some(err.message);
            }
        }
    }

    pub(crate) fn apply_rules_patch(
        &mut self,
        res: Result<Mutation, ApiError>,
        cx: &mut Context<Self>,
    ) {
        match res {
            Ok(m) => {
                self.vm.data.rule_revision = self.vm.data.rule_revision.max(m.revision);
                self.vm.view.status_toast = Some("应用规则已更新".into());
                self.invalidate_and_refresh_after_rule_change(cx);
            }
            Err(err) => {
                self.vm.view.status_toast = Some(format!("更新规则失败：{}", err.message));
                if let Some(pipe) = self.session.pipe() {
                    pipe.send(PipeCommand::FetchRules);
                }
            }
        }
    }
}
