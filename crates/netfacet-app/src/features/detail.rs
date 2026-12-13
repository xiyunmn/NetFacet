//! Detail drawer, including the query binding for its host history.
use crate::elevation::open_file_location;
use crate::pipe_client::PipeCommand;
use crate::state::{BackendMode, NavTab};
use crate::theme::Palette;
use crate::views::dialogs::{
    open_app_rule_dialog, open_confirm_dialog, open_device_merge_dialog, open_device_rename_dialog,
    open_firewall_rule_dialog,
};
use crate::views::other_pages::{DetailPanelHandlers, render_detail_panel};
use crate::{NetFacetApp, features::rules::app_rule_editor_target};
use gpui_kit::{AnyElement, Context};
use netfacet_protocol::{
    ApiError, AppIdentity, Direction, HostRow, HostsQuery, Id, NetworkSelection, Outcome, Page,
    PageRequest, Reply, Request, Sort, SortField, TrafficFilter,
};
use netfacet_view_logic::detail_state::DetailTarget;
use std::rc::Rc;

impl NetFacetApp {
    pub(crate) fn active_detail_app_id(&self) -> Option<Id> {
        if !self.vm.view.detail.open {
            return None;
        }
        match self.vm.view.detail.target {
            Some(DetailTarget::App { app_id } | DetailTarget::Process { app_id, .. }) => {
                Some(app_id)
            }
            _ => None,
        }
    }

    pub(crate) fn sync_open_detail_hosts(&mut self) {
        if let Some(app_id) = self.active_detail_app_id() {
            self.request_detail_hosts(app_id);
        } else {
            self.vm.data.clear_detail_hosts();
        }
    }

    pub(crate) fn request_detail_hosts(&mut self, app_id: Id) {
        let bind_key = match self.vm.data.resolve_detail_hosts_bind_key(
            app_id,
            &self.vm.query,
            self.vm.view.active_tab,
        ) {
            Ok(key) => key,
            Err(err) => {
                self.vm.data.clear_detail_hosts();
                self.vm.data.detail_hosts_error = Some(err);
                return;
            }
        };
        let query = HostsQuery {
            traffic: TrafficFilter {
                scope: bind_key.scope,
                networks: NetworkSelection::AllEligible {},
                app_ids: vec![bind_key.app_id],
                direction: Direction::Total,
            },
            range: bind_key.range,
            daily_hours: None,
            grouping: netfacet_protocol::HostGrouping::Host,
            search: String::new(),
            sort: vec![Sort {
                field: SortField::TotalBytes,
                descending: true,
            }],
            page: PageRequest {
                limit: 20,
                cursor: None,
            },
        };

        // Immediately clear cached hosts if target/scope/range changed so another app's hosts
        // can NEVER display while the new query is loading or disconnected.
        if self.vm.data.detail_hosts_bind_key.as_ref() != Some(&bind_key) {
            self.vm.data.detail_hosts.clear();
            self.vm.data.detail_hosts_app_id = None;
            self.vm.data.detail_hosts_bind_key = None;
            self.vm.data.detail_hosts_truncated_rows = None;
        }
        // Always advance query seq so any earlier in-flight async reply for a previous app/range is rejected.
        self.vm.data.detail_hosts_query_seq =
            self.vm.data.detail_hosts_query_seq.wrapping_add(1).max(1);
        let seq = self.vm.data.detail_hosts_query_seq;
        self.vm.data.detail_hosts_error = None;

        if self.vm.data.mode == BackendMode::DemoMock {
            self.vm.data.detail_hosts_loading = false;
            self.vm.data.detail_hosts_pending_key = None;
            if let Outcome::Ok(Reply::Hosts(page)) =
                self.vm.data.handle_mock(Request::HostsHistory(query))
            {
                self.vm.data.detail_hosts = page.rows;
                self.vm.data.detail_hosts_app_id = Some(bind_key.app_id);
                self.vm.data.detail_hosts_bind_key = Some(bind_key);
            }
            return;
        }
        if !self.vm.data.connection.is_connected() {
            self.vm.data.detail_hosts_loading = false;
            self.vm.data.detail_hosts_pending_key = None;
            return;
        }
        self.vm.data.detail_hosts_pending_key = Some(bind_key);
        self.vm.data.detail_hosts_loading = true;
        self.vm.data.detail_hosts_truncated_rows = None;
        if let Some(pipe) = self.session.pipe() {
            pipe.send(PipeCommand::FetchHosts {
                query_seq: seq,
                for_detail: true,
                query,
            });
        }
    }

    pub(crate) fn apply_detail_hosts(
        &mut self,
        query_seq: u64,
        result: Result<Page<HostRow>, ApiError>,
    ) {
        if query_seq != self.vm.data.detail_hosts_query_seq {
            return;
        }
        let Some(pending_key) = self.vm.data.detail_hosts_pending_key.take() else {
            self.vm.data.detail_hosts_loading = false;
            return;
        };
        self.vm.data.detail_hosts_loading = false;
        // Strictly reject late/mismatched async replies if Detail drawer closed,
        // switched to another app/device, or period/scope changed since dispatch.
        let expected_key = self
            .active_detail_app_id()
            .filter(|&aid| aid == pending_key.app_id)
            .and_then(|aid| {
                self.vm
                    .data
                    .resolve_detail_hosts_bind_key(aid, &self.vm.query, self.vm.view.active_tab)
                    .ok()
            });
        if expected_key.as_ref() != Some(&pending_key) {
            return;
        }
        match result {
            Ok(page) => {
                self.vm.data.detail_hosts = page.rows;
                self.vm.data.detail_hosts_app_id = Some(pending_key.app_id);
                self.vm.data.detail_hosts_bind_key = Some(pending_key);
                self.vm.data.detail_hosts_error = None;
            }
            Err(err) => {
                self.vm.data.detail_hosts.clear();
                self.vm.data.detail_hosts_app_id = None;
                self.vm.data.detail_hosts_bind_key = None;
                self.vm.data.detail_hosts_error = Some(err.message);
            }
        }
    }

    pub(crate) fn render_detail(
        &self,
        pal: Palette,
        detail_overlay: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.vm.view.detail.open
            && !matches!(self.vm.view.active_tab, NavTab::Settings | NavTab::About)
        {
            let detail_handlers = DetailPanelHandlers {
                on_toggle_lock: Rc::new(|this: &mut Self, _, cx| {
                    this.vm.view.detail.toggle_lock();
                    cx.notify();
                }),
                on_close: Rc::new(|this: &mut Self, _, cx| {
                    this.vm.view.detail.close();
                    this.vm.data.clear_detail_hosts();
                    cx.notify();
                }),
                on_view_connections: Rc::new(|this: &mut Self, app_id, _, cx| {
                    let src_lbl = this.vm.view.active_tab.label().to_string();
                    this.push_quick_return(src_lbl);
                    this.vm.query.connections_app_filter = Some(app_id);
                    this.switch_tab_internal(NavTab::Connections, true, cx);
                }),
                on_edit_app_rule: Rc::new(|this: &mut Self, app: AppIdentity, window, cx| {
                    let (rid, draft) = app_rule_editor_target(&this.vm, &app);
                    let pal = this.current_palette();
                    let weak = cx.entity().downgrade();
                    open_app_rule_dialog(weak, rid, draft, Some(app), pal, window, cx);
                }),
                on_create_firewall: Rc::new(|this: &mut Self, app: AppIdentity, window, cx| {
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
                }),
                on_open_location: Rc::new(|this: &mut Self, path, _, cx| {
                    if let Err(err) = open_file_location(&path) {
                        this.vm.view.status_toast = Some(err);
                        cx.notify();
                    }
                }),
                on_rename_device: Rc::new(|this: &mut Self, dev, window, cx| {
                    let pal = this.current_palette();
                    let weak = cx.entity().downgrade();
                    open_device_rename_dialog(weak, dev, pal, window, cx);
                }),
                on_merge_device: Rc::new(|this: &mut Self, dev, window, cx| {
                    let pal = this.current_palette();
                    let weak = cx.entity().downgrade();
                    let all = this.vm.data.devices.clone();
                    open_device_merge_dialog(weak, dev, all, pal, window, cx);
                }),
                on_remove_device: Rc::new(|this: &mut Self, dev, window, cx| {
                    let pal = this.current_palette();
                    let weak = cx.entity().downgrade();
                    let id = dev.id;
                    open_confirm_dialog(
                        "确认删除设备记录",
                        format!("即将移除局域网设备记录「{}」。", dev.label),
                        "确认删除",
                        pal,
                        window,
                        cx,
                        move |win, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.submit_remove_device(id, win, cx);
                            });
                        },
                    );
                }),
                on_copied: Rc::new(|this: &mut Self, msg, cx| {
                    this.vm.view.status_toast = Some(msg);
                    cx.notify();
                }),
            };
            render_detail_panel(
                &self.vm,
                pal,
                &self.icon_cache,
                detail_overlay,
                cx,
                detail_handlers,
            )
        } else {
            None
        }
    }
}
