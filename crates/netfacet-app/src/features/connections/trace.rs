//! Controller configuration and cancellable route lookups tied to the selected row.
use super::Connections;
use crate::{
    NetFacetApp,
    pipe_client::{PipeCommand, ServiceConnectionState},
    proxy_trace,
    state::{BackendMode, ConnectionsSubTab, NavTab},
};
use gpui_kit::{Context, Task, Window};
use netfacet_protocol::{ApiError, ConnectionRoute, ErrorCode, Transport};
use netfacet_view_logic::pages_logic::service_supports_connection_route;

/// Captured context & generation for an async proxy controller detect/fileRead operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyConfigOpContext {
    pub op_gen: u64,
    pub connection_id: Option<u64>,
    pub row_id: Option<String>,
    pub service_epoch: Option<String>,
}

#[derive(Default)]
pub(super) struct TraceTasks {
    endpoint: Option<proxy_trace::ControllerEndpoint>,
    cancel: Option<proxy_trace::TraceCancellation>,
    task: Option<Task<()>>,
    detect_task: Option<Task<()>>,
}

impl TraceTasks {
    fn cancel_lookup(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
        self.task = None;
    }
}

impl Connections {
    pub(crate) fn stop_proxy_tasks(&mut self) {
        self.trace.cancel_lookup();
        self.trace.detect_task = None;
        self.trace.endpoint = None;
    }
}

impl NetFacetApp {
    pub(crate) fn apply_connection_route(
        &mut self,
        request_seq: u64,
        connection_id: u64,
        service_epoch: String,
        result: Result<ConnectionRoute, ApiError>,
        cx: &mut Context<Self>,
    ) {
        let state = &self.vm.view.conn_route_trace;
        if !state.open
            || !state.loading
            || state.request_seq != request_seq
            || state.connection_id != Some(connection_id)
            || state.service_epoch != service_epoch
        {
            return;
        }
        self.vm.view.conn_route_trace.loading = false;
        match result {
            Ok(route) => {
                self.vm.view.conn_route_trace.route = Some(route);
                self.vm.view.conn_route_trace.error = None;
                self.spawn_core_proxy_trace(cx);
            }
            Err(error) => {
                self.vm.view.conn_route_trace.route = None;
                self.vm.view.conn_route_trace.error = Some(match error.code {
                    ErrorCode::QueryExpired => {
                        "连接已结束或后台已重连，请刷新连接列表后重试。".into()
                    }
                    ErrorCode::SourceUnavailable => "连接信息尚未就绪，请稍后重试。".into(),
                    _ => error.message,
                });
            }
        }
    }

    /// Cancels any in-flight async controller detect / config file read operation.
    pub fn cancel_pending_proxy_controller_config_op(&mut self) {
        self.vm.view.conn_route_trace.core_config_op_gen = self
            .vm
            .view
            .conn_route_trace
            .core_config_op_gen
            .wrapping_add(1)
            .max(1);
        self.vm.view.conn_route_trace.core_detecting = false;
        self.connections.trace.detect_task = None;
    }

    /// Starts a new generation-tagged async controller detect / fileRead operation.
    pub fn begin_proxy_controller_config_op(&mut self) -> ProxyConfigOpContext {
        self.cancel_pending_proxy_controller_config_op();
        let op_gen = self.vm.view.conn_route_trace.core_config_op_gen;
        self.vm.view.conn_route_trace.core_detecting = true;
        self.vm.view.conn_route_trace.core_config_error = None;
        ProxyConfigOpContext {
            op_gen,
            connection_id: self
                .vm
                .view
                .selected_realtime_conn
                .as_ref()
                .and_then(|r| r.connection_id),
            row_id: self
                .vm
                .view
                .selected_realtime_conn
                .as_ref()
                .map(|r| r.row_id.clone()),
            service_epoch: self.current_service_epoch(),
        }
    }

    /// Verifies that an async controller detect / fileRead callback still matches the active
    /// generation, page, trace panel, config popover, selected connection, and service epoch.
    pub fn is_proxy_config_op_valid(&self, ctx: &ProxyConfigOpContext) -> bool {
        self.vm.view.active_tab == NavTab::Connections
            && self.vm.query.connections_subtab == ConnectionsSubTab::Active
            && self.vm.view.conn_route_trace.open
            && self.vm.view.conn_route_trace.core_config_open
            && self.vm.view.conn_route_trace.core_config_op_gen == ctx.op_gen
            && self
                .vm
                .view
                .selected_realtime_conn
                .as_ref()
                .and_then(|r| r.connection_id)
                == ctx.connection_id
            && self
                .vm
                .view
                .selected_realtime_conn
                .as_ref()
                .map(|r| r.row_id.as_str())
                == ctx.row_id.as_deref()
            && self.current_service_epoch() == ctx.service_epoch
    }

    /// Commits a completed async controller detect / fileRead result ONLY if `ctx` is still current.
    /// Returns `true` when committed, `false` when dropped as stale.
    pub fn commit_proxy_controller_config_op(
        &mut self,
        ctx: &ProxyConfigOpContext,
        found: Option<proxy_trace::ControllerEndpoint>,
        display_label: String,
        not_found_err: &'static str,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_proxy_config_op_valid(ctx) {
            return false;
        }
        self.vm.view.conn_route_trace.core_detecting = false;
        if let Some(ep) = found {
            self.connections.trace.endpoint = Some(ep);
            self.vm.view.conn_route_trace.core_configured_addr = Some(display_label);
            self.vm.view.conn_route_trace.core_config_error = None;
            self.vm.view.conn_route_trace.core_config_open = false;
            self.trigger_selected_connection_route_trace(cx);
        } else {
            self.vm.view.conn_route_trace.core_config_error = Some(not_found_err.into());
            cx.notify();
        }
        true
    }

    /// Cancels any in-flight core proxy trace, pending controller config detect/read, and clears stale route results.
    pub(crate) fn clear_connection_route_trace(&mut self, close_panel: bool) {
        self.cancel_pending_proxy_controller_config_op();
        if self.vm.view.conn_route_trace.loading {
            if let Some(pipe) = self.session.pipe() {
                pipe.send(PipeCommand::CancelConnectionRoute);
            }
        }
        self.vm.view.conn_route_trace.request_seq = self
            .vm
            .view
            .conn_route_trace
            .request_seq
            .wrapping_add(1)
            .max(1);
        self.connections.trace.cancel_lookup();
        self.vm.view.conn_route_trace.loading = false;
        self.vm.view.conn_route_trace.route = None;
        self.vm.view.conn_route_trace.error = None;
        self.vm.view.conn_route_trace.core_loading = false;
        self.vm.view.conn_route_trace.core_result = None;
        if close_panel {
            self.vm.view.conn_route_trace.open = false;
            self.vm.view.conn_route_trace.core_config_open = false;
            self.vm.view.conn_route_trace.connection_id = None;
            self.vm.view.conn_route_trace.selected_row = None;
        }
    }

    /// Spawns a non-blocking background task querying the user-configured local Clash-compatible
    /// controller (`proxy_trace.rs`), validating `(request_id, connection_id, service_epoch)` on return.
    fn spawn_core_proxy_trace(&mut self, cx: &mut Context<Self>) {
        self.connections.trace.cancel_lookup();

        let Some(endpoint) = self.connections.trace.endpoint.clone() else {
            self.vm.view.conn_route_trace.core_loading = false;
            self.vm.view.conn_route_trace.core_result = None;
            return;
        };
        let Some(row) = self.vm.view.conn_route_trace.selected_row.clone() else {
            return;
        };
        let Some(conn_id) = self.vm.view.conn_route_trace.connection_id else {
            return;
        };
        let req_id = self.vm.view.conn_route_trace.request_seq;
        let expected_epoch = self.vm.view.conn_route_trace.service_epoch.clone();
        let observed_from_ms = row.observed_from_ms.unwrap_or(self.vm.data.now_ms);

        let parse_sa = |addr: &str, port: u16| -> Option<std::net::SocketAddr> {
            addr.parse::<std::net::IpAddr>()
                .ok()
                .map(|ip| std::net::SocketAddr::new(ip, port))
        };

        let trace_plan = if let Some(route) = self.vm.view.conn_route_trace.route.as_ref() {
            if let Some(hop) = route.local_proxy.as_ref() {
                match (
                    parse_sa(&hop.client.address, hop.client.port),
                    parse_sa(&hop.proxy.address, hop.proxy.port),
                ) {
                    (Some(src), Some(proxy_sa)) => Some((
                        endpoint.clone().with_expected_process(hop.proxy_process),
                        proxy_trace::TraceRequest {
                            request_id: req_id,
                            source: src,
                            transport: Transport::Tcp,
                            observed_from_ms,
                            snapshot_at_ms: route.as_of_ms,
                            peer: proxy_trace::TracePeer::LocalProxy(proxy_sa),
                        },
                    )),
                    _ => None,
                }
            } else {
                match (
                    parse_sa(&row.local_addr, row.local_port),
                    row.remote_addr
                        .as_deref()
                        .zip(row.remote_port)
                        .and_then(|(a, p)| parse_sa(a, p)),
                ) {
                    (Some(src), Some(dst)) => Some((
                        endpoint,
                        proxy_trace::TraceRequest {
                            request_id: req_id,
                            source: src,
                            transport: row.transport,
                            observed_from_ms,
                            snapshot_at_ms: route.as_of_ms,
                            peer: proxy_trace::TracePeer::Destination(dst),
                        },
                    )),
                    _ => None,
                }
            }
        } else {
            None
        };

        let Some((target_endpoint, request)) = trace_plan else {
            self.vm.view.conn_route_trace.core_loading = false;
            return;
        };

        let cancel = proxy_trace::TraceCancellation::default();
        let cancel_bg = cancel.clone();
        self.connections.trace.cancel = Some(cancel);
        self.vm.view.conn_route_trace.core_loading = true;
        self.vm.view.conn_route_trace.core_result = None;

        let bg = cx.background_executor().clone();
        let task = cx.spawn(async move |this, cx| {
            let result = bg
                .spawn(async move {
                    proxy_trace::trace_connection(&target_endpoint, request, &cancel_bg)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.vm.view.conn_route_trace.request_seq != result.request_id
                    || this.vm.view.conn_route_trace.connection_id != Some(conn_id)
                    || this.vm.view.conn_route_trace.service_epoch != expected_epoch
                {
                    return;
                }
                this.vm.view.conn_route_trace.core_loading = false;
                this.vm.view.conn_route_trace.core_result = Some(result);
                cx.notify();
            });
        });
        self.connections.trace.task = Some(task);
    }

    /// Triggers an explicit on-demand route trace for the currently selected live connection.
    /// Never polled automatically in the background, and never queries services `< 0.1.2`.
    pub(super) fn trigger_selected_connection_route_trace(&mut self, cx: &mut Context<Self>) {
        self.connections.trace.cancel_lookup();

        // Never trace a selection that belongs to a previous service epoch.
        let active_epoch = self.current_service_epoch();
        if self.vm.view.selected_realtime_conn_epoch.is_some()
            && self.vm.view.selected_realtime_conn_epoch != active_epoch
        {
            self.clear_realtime_connection_selection_and_trace(cx);
            cx.notify();
            return;
        }

        let Some(row) = self.vm.view.selected_realtime_conn.clone() else {
            self.clear_connection_route_trace(false);
            self.vm.view.conn_route_trace.error = Some("请先选中一条实时连接。".into());
            cx.notify();
            return;
        };
        if self.vm.view.selected_realtime_conn_epoch.is_none() {
            self.vm.view.selected_realtime_conn_epoch = active_epoch;
        }
        let Some(conn_id) = row.connection_id else {
            self.vm.view.conn_route_trace.open = true;
            self.vm.view.conn_route_trace.selected_row = Some(row);
            self.vm.view.conn_route_trace.connection_id = None;
            self.vm.view.conn_route_trace.loading = false;
            self.vm.view.conn_route_trace.route = None;
            self.vm.view.conn_route_trace.core_loading = false;
            self.vm.view.conn_route_trace.core_result = None;
            self.vm.view.conn_route_trace.error =
                Some("本地监听端口无远端对端，仅支持追溯活跃连接。".into());
            cx.notify();
            return;
        };

        self.vm.view.conn_route_trace.open = true;
        self.vm.view.conn_route_trace.selected_row = Some(row);
        self.vm.view.conn_route_trace.connection_id = Some(conn_id);
        self.vm.view.conn_route_trace.request_seq = self
            .vm
            .view
            .conn_route_trace
            .request_seq
            .wrapping_add(1)
            .max(1);
        self.vm.view.conn_route_trace.route = None;
        self.vm.view.conn_route_trace.error = None;
        self.vm.view.conn_route_trace.core_loading = false;
        self.vm.view.conn_route_trace.core_result = None;

        if self.vm.data.mode == BackendMode::DemoMock {
            self.vm.view.conn_route_trace.service_epoch = "mock-epoch-1".into();
            self.vm.view.conn_route_trace.loading = false;
            match self.vm.data.fetch_demo_connection_route(conn_id) {
                Ok(route) => {
                    self.vm.view.conn_route_trace.route = Some(route);
                    self.spawn_core_proxy_trace(cx);
                }
                Err(err) => {
                    self.vm.view.conn_route_trace.error = Some(err);
                }
            }
            cx.notify();
            return;
        }

        match &self.vm.data.connection {
            ServiceConnectionState::Connected(info) => {
                if !service_supports_connection_route(&info.service_version) {
                    self.vm.view.conn_route_trace.loading = false;
                    self.vm.view.conn_route_trace.error = Some(format!(
                        "当前后台服务版本（v{}）低于 0.1.2，暂不支持连接追溯。",
                        info.service_version
                    ));
                    cx.notify();
                    return;
                }
                self.vm.view.conn_route_trace.service_epoch = info.service_epoch.clone();
                if let Some(pipe) = self.session.pipe() {
                    self.vm.view.conn_route_trace.loading = true;
                    pipe.send(PipeCommand::FetchConnectionRoute {
                        request_seq: self.vm.view.conn_route_trace.request_seq,
                        connection_id: conn_id,
                        service_epoch: info.service_epoch.clone(),
                    });
                } else {
                    self.vm.view.conn_route_trace.loading = false;
                    self.vm.view.conn_route_trace.error =
                        Some("服务连接已中断，请重新连接后重试。".into());
                }
            }
            _ => {
                self.vm.view.conn_route_trace.loading = false;
                self.vm.view.conn_route_trace.error =
                    Some("未连接到后台服务，无法执行连接追溯。".into());
            }
        }
        cx.notify();
    }

    pub(super) fn detect_controller(&mut self, cx: &mut Context<Self>) {
        if self.vm.view.conn_route_trace.core_detecting {
            return;
        }
        let op_ctx = self.begin_proxy_controller_config_op();
        let bg = cx.background_executor().clone();
        let task = cx.spawn(async move |weak, cx| {
            let found = bg
                .spawn(async move { proxy_trace::detect_flclash_controller() })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.commit_proxy_controller_config_op(
                    &op_ctx,
                    found,
                    "已检测：本机已知位置".into(),
                    "未发现已启用的控制接口，可从配置文件读取或手动输入地址/管道",
                    cx,
                );
            });
        });
        self.connections.trace.detect_task = Some(task);
        cx.notify();
    }

    pub(super) fn pick_controller_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.vm.view.conn_route_trace.core_detecting {
            return;
        }
        let prompt_rx = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择 Mihomo / Clash YAML 或 sing-box JSON 运行配置".into()),
        });
        let op_ctx = self.begin_proxy_controller_config_op();
        let bg = cx.background_executor().clone();
        let task = cx.spawn_in(window, async move |weak, cx| {
            let picked = prompt_rx.await.ok().and_then(|r| r.ok()).flatten();
            let Some(path) = picked.and_then(|mut v| v.pop()) else {
                let _ = weak.update(cx, |this, cx| {
                    if this.vm.view.conn_route_trace.core_config_op_gen == op_ctx.op_gen {
                        this.vm.view.conn_route_trace.core_detecting = false;
                        cx.notify();
                    }
                });
                return;
            };
            let still_valid = weak
                .update(cx, |this, _| this.is_proxy_config_op_valid(&op_ctx))
                .unwrap_or(false);
            if !still_valid {
                return;
            }
            let file_lbl = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "配置文件".into());
            let found = bg
                .spawn(async move { proxy_trace::detect_controller_from_config(&path) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.commit_proxy_controller_config_op(
                    &op_ctx,
                    found,
                    format!("已读取：{file_lbl}"),
                    "文件中没有可用的本机 Clash 控制器",
                    cx,
                );
            });
        });
        self.connections.trace.detect_task = Some(task);
        cx.notify();
    }

    pub(super) fn apply_controller_config(&mut self, cx: &mut Context<Self>) {
        self.cancel_pending_proxy_controller_config_op();
        let raw_addr = self
            .proxy_trace_addr_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let raw_secret = self.proxy_trace_secret_input.read(cx).value().to_string();
        let secret = (!raw_secret.is_empty()).then_some(raw_secret);
        let parsed = if raw_addr
            .get(..9)
            .is_some_and(|p| p.eq_ignore_ascii_case(r"\\.\pipe\"))
        {
            proxy_trace::ControllerEndpoint::from_named_pipe(raw_addr.clone(), secret)
                .map(|ep| (ep, raw_addr.clone()))
        } else {
            match raw_addr.parse::<std::net::SocketAddr>() {
                Ok(sa) => {
                    proxy_trace::ControllerEndpoint::new(sa, secret).map(|ep| (ep, sa.to_string()))
                }
                Err(_) => Err(proxy_trace::ControllerConfigError::InvalidAddress),
            }
        };
        match parsed {
            Ok((ep, display_addr)) => {
                self.connections.trace.endpoint = Some(ep);
                self.vm.view.conn_route_trace.core_configured_addr = Some(display_addr);
                self.vm.view.conn_route_trace.core_config_error = None;
                self.vm.view.conn_route_trace.core_config_open = false;
                self.trigger_selected_connection_route_trace(cx);
            }
            Err(proxy_trace::ControllerConfigError::InvalidAddress) => {
                self.vm.view.conn_route_trace.core_config_error = Some(
                    r"仅允许本机数值回环地址（如 127.0.0.1:9090）或本地命名管道（\\.\pipe\...）"
                        .into(),
                );
                cx.notify();
            }
            Err(proxy_trace::ControllerConfigError::InvalidSecret) => {
                self.vm.view.conn_route_trace.core_config_error =
                    Some("密钥含非法字符或首尾空白".into());
                cx.notify();
            }
        }
    }

    pub(super) fn clear_controller_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_pending_proxy_controller_config_op();
        self.connections.trace.cancel_lookup();
        self.connections.trace.endpoint = None;
        self.vm.view.conn_route_trace.core_configured_addr = None;
        self.vm.view.conn_route_trace.core_result = None;
        self.vm.view.conn_route_trace.core_loading = false;
        self.vm.view.conn_route_trace.core_config_error = None;
        self.proxy_trace_secret_input
            .update(cx, |inp, cx| inp.set_value("", window, cx));
        cx.notify();
    }
}
