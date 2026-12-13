use super::*;

#[gpui_kit::test]
fn connections_three_subviews_pause_columns_ptr_evidence_and_app_jump(
    cx: &mut TestAppContext,
) {
    use netfacet_app::state::ConnectionsSubTab;
    use netfacet_protocol::{HostGrouping, NameEvidence};

    let (handle, app) = open_netfacet(cx);

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        // 1. From Apps page, double-click first regular app row -> opens Detail panel -> click "查看网络连接"
        window.click(("nav-tab", NavTab::Apps as usize), cx);
        window.render_frame(cx);
        let first_reg = apps_regular_row_indices(&app, cx)[0];
        window.double_click(("app-row", first_reg), cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("detail-view-conns").is_some());
        window.click("detail-view-conns", cx);
        window.render_frame(cx);

        assert_eq!(app.read(cx).vm.view.active_tab, NavTab::Connections);
        assert!(app.read(cx).vm.query.connections_app_filter.is_some());
        assert!(window.try_find("conn-app-filter-chip").is_some());

        // Clear app filter chip via real click
        window.click("conn-clear-app-filter", cx);
        window.render_frame(cx);
        assert!(app.read(cx).vm.query.connections_app_filter.is_none());
        assert!(window.try_find("conn-app-filter-chip").is_none());

        // 2. Toggle pause via real click
        assert!(!app.read(cx).vm.query.connections_paused);
        window.click("conn-pause-btn", cx);
        window.render_frame(cx);
        assert!(app.read(cx).vm.query.connections_paused);
        window.click("conn-pause-btn", cx);
        window.render_frame(cx);
        assert!(!app.read(cx).vm.query.connections_paused);

        // 3. Switch to Hosts subview -> verify HostGrouping toggle + PTR vs IP evidence rows
        window.click("conn-hosts", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.query.connections_subtab, ConnectionsSubTab::Hosts);
        assert!(!app.read(cx).vm.data.hosts.is_empty());
        assert!(
            app.read(cx)
                .vm
                .data
                .hosts
                .iter()
                .any(|h| h.evidence == NameEvidence::Ptr),
            "mock hosts dataset must include distinct PTR evidence"
        );
        window.click("hosts-group-app", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.query.hosts_grouping, HostGrouping::App);
        window.click("hosts-group-host", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.query.hosts_grouping, HostGrouping::Host);

        // 4. Switch back to unified real-time Connections (merges active connections + local ports)
        // and verify pinned "app" column stays visible while optional column toggles persist.
        window.click("conn-active", cx);
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).vm.query.connections_subtab,
            ConnectionsSubTab::Active
        );
        assert!(!app.read(cx).vm.data.ports.is_empty());
        assert!(window.try_find("conn-realtime-footer").is_some());
        let rt_counts = app.read(cx).conn_active_table.read(cx).delegate().counts;
        assert!(
            rt_counts.listening >= 1 && rt_counts.established >= 1 && rt_counts.udp >= 1,
            "unified real-time table must merge active connections and local listening/bound ports"
        );

        let before_hidden = app
            .read(cx)
            .vm
            .prefs
            .conn_active_layout
            .hidden_columns
            .len();
        window.click("conn-cols-btn", cx);
        window.render_frame(cx);
        // Column 0 ("app") is pinned and must stay visible even if clicked
        window.click(("conn-col-item", 0_usize), cx);
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).vm.prefs.conn_active_layout.hidden_columns.len(),
            before_hidden
        );
        // Column 1 ("pid") is optional and must toggle hidden
        window.click(("conn-col-item", 1_usize), cx);
        window.render_frame(cx);
        let after_hidden = app
            .read(cx)
            .vm
            .prefs
            .conn_active_layout
            .hidden_columns
            .len();
        assert_eq!(after_hidden, before_hidden + 1);
    })
    .unwrap();
}

#[gpui_kit::test]
fn merged_realtime_connections_fetches_both_endpoints_and_preserves_hosts_separate(
    cx: &mut TestAppContext,
) {
    use netfacet_app::{
        pipe_client::{PipeCommand, PipeEvent},
        state::{ConnectionsSubTab},
    };
    use netfacet_protocol::{
        Hello, PROTOCOL_VERSION, Permissions, SortField,
    };

    let (handle, app, drivers) = open_live(cx);

    drivers.borrow()[0].push_event(PipeEvent::Connected(Hello {
        protocol_version: PROTOCOL_VERSION,
        service_version: "0.1.1".into(),
        service_epoch: "epoch-conn".into(),
        now_ms: 1_765_368_000_000,
        history_time_zone: "China Standard Time".into(),
        permissions: Permissions {
            read: true,
            manage_machine: true,
        },
        components: vec![],
        max_frame_bytes: 4 * 1024 * 1024,
    }));
    cx.run_until_parked();
    let _ = drivers.borrow()[0].drain_commands();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::Connections as usize), cx);
        window.render_frame(cx);

        assert_eq!(app.read(cx).vm.query.connections_subtab, ConnectionsSubTab::Active);
        assert!(window.try_find("conn-realtime-table-wrap").is_some());
        assert!(window.try_find("conn-realtime-footer").is_some());
        assert!(window.try_find("hosts-period-calendar-btn").is_none());

        let cmds = drivers.borrow()[0].drain_commands();
        assert!(
            cmds.iter().any(|c| matches!(c, PipeCommand::FetchConnections { .. })),
            "Real-time Connections tab must fetch active connections"
        );
        let ports_q = cmds
            .iter()
            .find_map(|c| match c {
                PipeCommand::FetchPorts { query, .. } => Some(query.clone()),
                _ => None,
            })
            .expect("Real-time Connections tab must also fetch local ports");
        assert!(
            ports_q.sort.iter().all(|s| matches!(
                s.field,
                SortField::LocalAddress | SortField::LocalPort | SortField::Pid | SortField::Name
            )),
            "PortsQuery sort must stay strictly within backend-accepted SortFields"
        );

        // Switching to Historical Hosts uses a distinct table container ID and date picker
        window.click("conn-hosts", cx);
        window.render_frame(cx);
        assert!(window.try_find("conn-hosts-table-wrap").is_some());
        assert!(window.try_find("hosts-period-calendar-btn").is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn connections_on_demand_route_trace_evidence(cx: &mut TestAppContext) {
    use netfacet_view_logic::pages_logic::service_supports_connection_route;

    assert!(!service_supports_connection_route("0.1.1"));
    assert!(!service_supports_connection_route("0.1.0"));
    assert!(service_supports_connection_route("0.1.2"));
    assert!(service_supports_connection_route("0.1.2-mock"));
    assert!(service_supports_connection_route("0.2.0"));

    let (handle, app) = open_netfacet(cx);

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::Connections as usize), cx);
        window.render_frame(cx);

        // Trace panel is closed by default (zero automatic per-row polling!).
        assert!(window.try_find("conn-route-trace-panel").is_none());
        assert!(window.try_find("conn-trace-btn").is_some());

        // Select a live connection row that has a real `connection_id`, then trigger on-demand trace.
        let first_conn_row = app
            .read(cx)
            .conn_active_table
            .read(cx)
            .delegate()
            .row_at(0)
            .cloned()
            .expect("DemoMock must have live connections");
        assert!(first_conn_row.connection_id.is_some());
        app.update(cx, |this, cx| {
            this.vm.view.selected_realtime_conn = Some(first_conn_row.clone());
            cx.notify();
        });
        window.render_frame(cx);

        // Still not auto-fetched merely by selecting!
        assert!(window.try_find("conn-route-trace-panel").is_none());

        // Click `连接追溯` -> opens panel and resolves system route + network path + core slot.
        window.click("conn-trace-btn", cx);
        window.render_frame(cx);
        assert!(window.try_find("conn-route-trace-panel").is_some());
        assert!(window.try_find("conn-trace-core-slot").is_some());
        let trace_route = app
            .read(cx)
            .vm
            .view
            .conn_route_trace
            .route
            .clone()
            .expect("DemoMock on-demand route trace must populate ConnectionRoute");
        assert_eq!(
            Some(trace_route.connection_id),
            first_conn_row.connection_id
        );
        assert!(
            !trace_route.network_path.is_empty(),
            "non-empty network path evidence must be populated on DemoMock connection"
        );
        assert!(window.try_find(("conn-trace-net", 0_usize)).is_some());

        // Core proxy controller config rejects non-loopback address & keeps secret memory-only.
        window.click("conn-trace-core-cfg-btn", cx);
        window.render_frame(cx);
        assert!(window.try_find("conn-trace-core-cfg-bar").is_some());
        let addr_inp = app.read(cx).proxy_trace_addr_input.clone();
        let secret_inp = app.read(cx).proxy_trace_secret_input.clone();
        addr_inp.update(cx, |inp, cx| inp.set_value("8.8.8.8:9090", window, cx));
        secret_inp.update(cx, |inp, cx| inp.set_value("mem-only-secret", window, cx));
        window.click("conn-trace-core-apply", cx);
        window.render_frame(cx);
        assert!(
            app.read(cx)
                .vm
                .view
                .conn_route_trace
                .core_config_error
                .is_some(),
            "non-loopback controller address must be rejected"
        );
        let serialized_prefs = app.read(cx).vm.prefs.to_json().unwrap();
        assert!(
            !serialized_prefs.contains("mem-only-secret"),
            "controller secret must NEVER be persisted in prefs.json"
        );

        // Switching subtab to Historical Hosts clears stale route state and closes trace panel.
        window.click("conn-hosts", cx);
        window.render_frame(cx);
        assert!(window.try_find("conn-route-trace-panel").is_none());
        assert!(app.read(cx).vm.view.conn_route_trace.route.is_none());
        assert!(!app.read(cx).vm.view.conn_route_trace.open);

        // Re-open on active connection, then switch top-level tab -> also clears stale route!
        window.click("conn-active", cx);
        window.render_frame(cx);
        app.update(cx, |this, cx| {
            this.vm.view.selected_realtime_conn = Some(first_conn_row.clone());
            cx.notify();
        });
        window.render_frame(cx);
        window.click("conn-trace-btn", cx);
        window.render_frame(cx);
        assert!(app.read(cx).vm.view.conn_route_trace.route.is_some());
        window.click(("nav-tab", NavTab::Overview as usize), cx);
        window.render_frame(cx);
        assert!(!app.read(cx).vm.view.conn_route_trace.open);
        assert!(app.read(cx).vm.view.conn_route_trace.route.is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn route_live_pipe_request_cancellation_and_stale_reply_binding(cx: &mut TestAppContext) {
    use netfacet_app::pipe_client::{PipeClientHandle, PipeCommand, PipeEvent};
    use netfacet_protocol::*;
    use std::{cell::RefCell, rc::Rc};
    let (handle, app) = open_netfacet(cx);
    let drivers = Rc::new(RefCell::new(Vec::new()));
    let callbacks = drivers.clone();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::Connections as usize), cx);
        window.render_frame(cx);
        let row = app.read(cx).conn_active_table.read(cx).delegate().row_at(0).unwrap().clone();
        app.update(cx, |this, cx| {
            this.vm.data.mode = netfacet_app::state::BackendMode::LiveService;
            this.set_pipe_factory(move |wake| {
                let (pipe, driver) = PipeClientHandle::controllable(wake);
                callbacks.borrow_mut().push(driver);
                pipe
            });
            this.start_live_backend(cx);
            this.apply_pipe_event(PipeEvent::Connected(Hello {
                protocol_version: PROTOCOL_VERSION, service_version: "0.1.2".into(),
                service_epoch: "route-epoch".into(), now_ms: 1_765_368_000_000,
                history_time_zone: "China Standard Time".into(),
                permissions: Permissions { read: true, manage_machine: false },
                components: vec![], max_frame_bytes: 4 * 1024 * 1024,
            }), cx);
            this.vm.view.selected_realtime_conn = Some(row.clone());
        });
        drivers.borrow()[0].drain_commands();
        window.render_frame(cx);
        window.click("conn-trace-btn", cx);
        let commands = drivers.borrow()[0].drain_commands();
        let (request_seq, connection_id, service_epoch) = commands.iter().find_map(|cmd| match cmd {
            PipeCommand::FetchConnectionRoute { request_seq, connection_id, service_epoch } => Some((*request_seq,*connection_id,service_epoch.clone())),
            _ => None,
        }).expect("live trace must send a wire command");
        assert!(app.read(cx).vm.view.conn_route_trace.loading);
        let result = ConnectionRoute { connection_id, as_of_ms: 123,
            status: ConnectionRouteStatus::Unverified, local_proxy: None, network_path: vec![] };
        app.update(cx, |this, cx| this.apply_pipe_event(PipeEvent::ConnectionRouteLoaded {
            request_seq: request_seq + 1, connection_id, service_epoch: service_epoch.clone(), result: Ok(result.clone()),
        },cx));
        assert!(app.read(cx).vm.view.conn_route_trace.route.is_none());
        app.update(cx, |this, cx| this.apply_pipe_event(PipeEvent::ConnectionRouteLoaded {
            request_seq, connection_id, service_epoch: service_epoch.clone(), result: Ok(result.clone()),
        },cx));
        assert_eq!(app.read(cx).vm.view.conn_route_trace.route.as_ref().unwrap().connection_id, connection_id);
        window.render_frame(cx);
        window.click("conn-trace-btn", cx);
        assert!(app.read(cx).vm.view.conn_route_trace.loading);
        drivers.borrow()[0].drain_commands();
        window.click(("nav-tab", NavTab::Overview as usize), cx);
        assert!(drivers.borrow()[0].drain_commands().iter().any(|cmd| matches!(cmd,PipeCommand::CancelConnectionRoute)));
        app.update(cx, |this, cx| this.apply_pipe_event(PipeEvent::ConnectionRouteLoaded {
            request_seq, connection_id, service_epoch, result: Ok(result),
        },cx));
        assert!(!app.read(cx).vm.view.conn_route_trace.open);
        assert!(app.read(cx).vm.view.conn_route_trace.route.is_none());
    }).unwrap();
}

#[gpui_kit::test]
fn connections_atomic_dual_source_protocol_sort_truncation_and_path_evidence(
    cx: &mut TestAppContext,
) {
    use gpui_kit::component::table::{ColumnSort, TableDelegate as _};
    use netfacet_app::pipe_client::{PageKind, PipeClientHandle, PipeCommand, PipeEvent};
    use netfacet_app::views::connections_page::format_network_path_evidence_chip;
    use netfacet_protocol::*;
    use netfacet_view_logic::pages_logic::RealtimeConnSortField;
    use std::{cell::RefCell, rc::Rc};

    // NetworkPathEvidence display contract checks:
    let ev_no_name_no_hop = NetworkPathEvidence {
        source: NetworkPathSource::SystemRoute,
        as_of_ms: 1,
        source_address: "192.168.1.2".into(),
        destination_address: "1.1.1.1".into(),
        adapter_id: None,
        profile_id: None,
        interface_index: Some(12),
        interface_name: None,
        adapter_class: None,
        profile_name: None,
        next_hop: None,
    };
    let chip1 = format_network_path_evidence_chip(&ev_no_name_no_hop);
    assert!(chip1.2.contains("接口 #12"));
    assert!(chip1.2.contains("下一跳未报告"));
    assert!(!chip1.2.contains("默认路由"));
    assert!(!chip1.2.contains("直连"));

    let ev_unnamed_source = NetworkPathEvidence {
        source: NetworkPathSource::ObservedSourceInterface,
        interface_index: None,
        interface_name: Some("  ".into()),
        next_hop: None,
        ..ev_no_name_no_hop.clone()
    };
    let chip2 = format_network_path_evidence_chip(&ev_unnamed_source);
    assert!(chip2.2.contains("未命名接口"));
    assert!(
        !chip2.2.contains("下一跳"),
        "ObservedSourceInterface must not display next_hop unknown"
    );

    let (handle, app) = open_netfacet(cx);
    let drivers = Rc::new(RefCell::new(Vec::new()));
    let callbacks = drivers.clone();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::Connections as usize), cx);
        window.render_frame(cx);

        app.update(cx, |this, cx| {
            this.vm.data.mode = netfacet_app::state::BackendMode::LiveService;
            this.set_pipe_factory(move |wake| {
                let (pipe, driver) = PipeClientHandle::controllable(wake);
                callbacks.borrow_mut().push(driver);
                pipe
            });
            this.start_live_backend(cx);
            this.apply_pipe_event(
                PipeEvent::Connected(Hello {
                    protocol_version: PROTOCOL_VERSION,
                    service_version: "0.1.2".into(),
                    service_epoch: "conn-epoch".into(),
                    now_ms: 1_765_368_000_000,
                    history_time_zone: "China Standard Time".into(),
                    permissions: Permissions {
                        read: true,
                        manage_machine: false,
                    },
                    components: vec![],
                    max_frame_bytes: 4 * 1024 * 1024,
                }),
                cx,
            );
        });
        let cmds = drivers.borrow()[0].drain_commands();
        let conn_cmd = cmds.iter().find_map(|c| match c {
            PipeCommand::FetchConnections { query_seq, query } => Some((*query_seq, query.clone())),
            _ => None,
        });
        let port_seq = cmds.iter().find_map(|c| match c {
            PipeCommand::FetchPorts { query_seq, .. } => Some(*query_seq),
            _ => None,
        });
        let (gen1, conn_q) = conn_cmd.expect("must send FetchConnections");
        assert_eq!(
            Some(gen1),
            port_seq,
            "Connections and Ports must share the same generation seq"
        );
        assert!(
            conn_q.states.is_empty(),
            "Active wire query must keep states empty so both sources share identical filter"
        );

        // Deliver ONLY ConnectionsLoaded + staged PageLimitReached -> must NOT publish half-generation yet.
        let sample_conn = ConnectionRow {
            connection_id: 77,
            app_id: None,
            process: None,
            transport: Transport::Tcp,
            local: Endpoint {
                address: "10.0.0.2".into(),
                port: 50000,
            },
            remote: Endpoint {
                address: "1.1.1.1".into(),
                port: 443,
            },
            state: ConnectionState::Established,
            adapter_id: None,
            profile_id: None,
            observed_from_ms: 100,
            total: Amount {
                bytes: Bytes { rx: 100, tx: 50 },
                availability: Availability::Complete,
                quality_flags: 0,
            },
            host_label: None,
        };
        let duplicate = || PipeEvent::ConnectionsLoaded {
            query_seq: gen1,
            result: Ok(Page {
                snapshot_id: "duplicate".into(),
                as_of_ms: 2,
                rows: Vec::new(),
                next_cursor: None,
            }),
        };
        app.update(cx, |this, cx| {
            this.apply_pipe_event(
                PipeEvent::ConnectionsLoaded {
                    query_seq: gen1,
                    result: Ok(Page {
                        snapshot_id: "c1".into(),
                        as_of_ms: 1,
                        rows: vec![sample_conn],
                        next_cursor: None,
                    }),
                },
                cx,
            );
            this.apply_pipe_event(duplicate(), cx);
            this.apply_pipe_event(
                PipeEvent::PageLimitReached {
                    query_seq: gen1,
                    kind: PageKind::Connections,
                    retained_rows: 200,
                },
                cx,
            );
        });
        assert!(
            app.read(cx).vm.data.connections.is_empty(),
            "must stage until PortsLoaded of the same generation finishes"
        );

        // Ports fails -> publishes atomically ONCE with fresh connections, ports error, and staged truncation.
        app.update(cx, |this, cx| {
            this.apply_pipe_event(
                PipeEvent::PortsLoaded {
                    query_seq: gen1,
                    result: Err(ApiError {
                        code: ErrorCode::SourceUnavailable,
                        message: "ports unavailable".into(),
                        native_code: None,
                        related_job_id: None,
                    }),
                },
                cx,
            );
        });
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.data.connections.len(), 1);
        assert!(app.read(cx).vm.data.ports_error.is_some());
        assert_eq!(app.read(cx).vm.data.connections_truncated_rows, Some(200));
        assert!(window.try_find("conn-truncation-notice").is_some());

        // A completed generation cannot accept another half of the same snapshot.
        app.update(cx, |this, cx| {
            this.apply_pipe_event(duplicate(), cx);
        });
        assert_eq!(app.read(cx).vm.data.connections.len(), 1);

        // Client-side search and Protocol sort on Active must NOT emit extra IPC refetches,
        // and Protocol sort column must not mark State column sorted.
        drivers.borrow()[0].drain_commands();
        let search_inp = app.read(cx).conn_search_input.clone();
        search_inp.update(cx, |inp, cx| inp.set_value("1.1.1.1", window, cx));
        app.update(cx, |this, cx| {
            this.vm.query.connections_sort_field = RealtimeConnSortField::Protocol;
            this.vm.query.connections_sort_desc = false;
            this.sync_connections_tables_with_columns(cx);
        });
        window.render_frame(cx);
        let extra_cmds = drivers.borrow()[0].drain_commands();
        assert!(
            !extra_cmds.iter().any(|c| matches!(
                c,
                PipeCommand::FetchConnections { .. } | PipeCommand::FetchPorts { .. }
            )),
            "client search/sort on Active must NOT trigger extra IPC fetches"
        );

        let table = app.read(cx).conn_active_table.read(cx);
        let del = table.delegate();
        let proto_ix = del.cols.iter().position(|(c, _)| c.key == "proto").unwrap();
        let state_ix = del.cols.iter().position(|(c, _)| c.key == "state").unwrap();
        assert_eq!(del.column(proto_ix, cx).sort, Some(ColumnSort::Ascending));
        assert_eq!(del.column(state_ix, cx).sort, Some(ColumnSort::Default));
    })
    .unwrap();
}

#[gpui_kit::test]
fn controller_config_op_rejects_late_callback_after_apply_reopen_or_epoch_change(
    cx: &mut TestAppContext,
) {
    use netfacet_app::proxy_trace::ControllerEndpoint;
    use std::net::SocketAddr;

    let (handle, app) = open_netfacet(cx);
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::Connections as usize), cx);
        window.render_frame(cx);

        let row0 = app
            .read(cx)
            .conn_active_table
            .read(cx)
            .delegate()
            .row_at(0)
            .unwrap()
            .clone();
        let ep_auto =
            ControllerEndpoint::new("127.0.0.1:9090".parse::<SocketAddr>().unwrap(), None).unwrap();

        // Open trace panel + controller config popover and start async detect op.
        let op1 = app.update(cx, |this, _| {
            this.vm.view.selected_realtime_conn = Some(row0.clone());
            this.vm.view.selected_realtime_conn_epoch = Some("mock-epoch-1".into());
            this.vm.view.conn_route_trace.open = true;
            this.vm.view.conn_route_trace.core_config_open = true;
            this.begin_proxy_controller_config_op()
        });

        // 1. User manually applies config (cancels old op generation): late detect MUST be rejected!
        app.update(cx, |this, cx| {
            this.cancel_pending_proxy_controller_config_op();
            this.vm.view.conn_route_trace.core_configured_addr = Some("127.0.0.1:9097".into());
            let committed = this.commit_proxy_controller_config_op(
                &op1,
                Some(ep_auto.clone()),
                "已检测：本机已知位置".into(),
                "err",
                cx,
            );
            assert!(!committed, "late detect after manual apply must be rejected");
            assert_eq!(
                this.vm.view.conn_route_trace.core_configured_addr.as_deref(),
                Some("127.0.0.1:9097")
            );
        });

        // 2. Start op2, close & reopen panel (bumping generation), late op2 MUST be rejected.
        let op2 = app.update(cx, |this, _| {
            this.vm.view.conn_route_trace.core_config_open = true;
            this.begin_proxy_controller_config_op()
        });
        app.update(cx, |this, cx| {
            this.cancel_pending_proxy_controller_config_op();
            this.vm.view.conn_route_trace.core_config_open = false;
            this.vm.view.conn_route_trace.core_config_open = true;
            assert!(!this.commit_proxy_controller_config_op(
                &op2,
                Some(ep_auto.clone()),
                "已检测".into(),
                "err",
                cx,
            ));
        });

        // 3. Valid in-context op3 commits cleanly.
        let op3 = app.update(cx, |this, _| this.begin_proxy_controller_config_op());
        app.update(cx, |this, cx| {
            assert!(this.commit_proxy_controller_config_op(
                &op3,
                Some(ep_auto),
                "已读取：config.yaml".into(),
                "err",
                cx,
            ));
            assert_eq!(
                this.vm.view.conn_route_trace.core_configured_addr.as_deref(),
                Some("已读取：config.yaml")
            );
        });
    })
    .unwrap();
}
