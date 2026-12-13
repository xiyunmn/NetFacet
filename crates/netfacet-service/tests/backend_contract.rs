//! Compare public service entry points with the in-process demo backend.
//! No pipe, collector, persistent database or Runtime is started.
use netfacet_protocol::*;
use netfacet_service::{dispatch, framing};
use netfacet_view_logic::mock_backend::MockBackend;

fn message(request: Request) -> ClientMessage {
    ClientMessage {
        protocol_version: PROTOCOL_VERSION,
        request_id: 42,
        request,
    }
}

fn admit(msg: &ClientMessage, manage_machine: bool) -> Result<Request, ErrorCode> {
    let decoded = framing::decode(&serde_json::to_vec(msg).unwrap()).map_err(|e| e.code)?;
    dispatch::authorize(
        &decoded.request,
        &Permissions {
            read: true,
            manage_machine,
        },
    )
    .map_err(|e| e.code)?;
    dispatch::validate_boundary(&decoded.request).map_err(|e| e.code)?;
    Ok(decoded.request)
}

fn send(mock: &mut MockBackend, msg: ClientMessage) -> Result<Reply, ErrorCode> {
    let id = msg.request_id;
    let ServerMessage::Response {
        protocol_version,
        request_id,
        outcome,
    } = mock.handle(msg)
    else {
        panic!("expected a response")
    };
    assert_eq!((protocol_version, request_id), (PROTOCOL_VERSION, id));
    match outcome {
        Outcome::Ok(reply) => Ok(reply),
        Outcome::Error(e) => Err(e.code),
    }
}

fn check_admission(msg: ClientMessage, admin: bool, expected: Result<(), ErrorCode>) {
    let service = admit(&msg, admin).map(|_| ());
    let mock = send(&mut MockBackend::new(admin), msg.clone()).map(|_| ());
    assert_eq!(service, expected, "service: {msg:?}");
    assert_eq!(mock, expected, "mock: {msg:?}");
}

#[test]
fn read_only_clients_can_read_but_cannot_change_machine_state() {
    for request in [
        Request::RulesList,
        Request::SettingsGet,
        Request::DiagnosticsSnapshot,
    ] {
        check_admission(message(request), false, Ok(()));
    }
    for request in [
        Request::SettingsRetryStorage,
        Request::StorageBackup,
        Request::SrumImport,
        Request::DevicesRemove { ids: vec![1] },
        Request::RulesDelete {
            ids: vec![1],
            expected_revision: 0,
        },
        Request::FirewallDisableAll {
            expected_revision: 0,
        },
    ] {
        check_admission(message(request), false, Err(ErrorCode::PermissionDenied));
    }
    check_admission(message(Request::SettingsRetryStorage), true, Ok(()));
}

#[test]
fn malformed_input_is_rejected_before_authorization() {
    let mut msg = message(Request::StorageBackup);
    msg.protocol_version += 1;
    check_admission(msg, false, Err(ErrorCode::UnsupportedVersion));
    let mut msg = message(Request::StorageBackup);
    msg.request_id = 0;
    check_admission(msg, false, Err(ErrorCode::InvalidArgument));
    for ids in [vec![0], vec![-1], vec![1; MAX_BATCH_IDS + 1]] {
        check_admission(
            message(Request::DevicesRemove { ids }),
            false,
            Err(ErrorCode::InvalidArgument),
        );
    }
}

#[test]
fn device_merge_checks_permissions_before_operation_parameters() {
    let invalid = message(Request::DevicesMerge {
        keep_id: 1,
        remove_ids: vec![1],
    });
    check_admission(invalid.clone(), false, Err(ErrorCode::PermissionDenied));
    check_admission(invalid, true, Err(ErrorCode::InvalidArgument));
}

fn page(limit: u16) -> PageRequest {
    PageRequest {
        limit,
        cursor: None,
    }
}

#[test]
fn page_limits_and_release_handles_are_bounded() {
    for page in [
        page(0),
        page(MAX_PAGE_LIMIT + 1),
        PageRequest {
            cursor: Some("x".repeat(257)),
            ..page(1)
        },
    ] {
        for request in [
            Request::NetworksList { page: page.clone() },
            Request::FirewallList { page },
        ] {
            check_admission(message(request), false, Err(ErrorCode::InvalidArgument));
        }
    }
    check_admission(
        message(Request::NetworksList {
            page: page(MAX_PAGE_LIMIT),
        }),
        false,
        Ok(()),
    );
    for target in [
        PaginationTarget::Memory {
            snapshot_id: String::new(),
        },
        PaginationTarget::History {
            query_id: "x".repeat(129),
        },
    ] {
        check_admission(
            message(Request::PaginationRelease { target }),
            false,
            Err(ErrorCode::InvalidArgument),
        );
    }
}

fn traffic(scope: Scope) -> TrafficFilter {
    TrafficFilter {
        scope,
        networks: NetworkSelection::AllEligible {},
        app_ids: vec![],
        direction: Direction::Total,
    }
}

#[test]
fn app_query_bounds_search_bytes_and_sort_fields() {
    let mut query = AppsQuery {
        traffic: traffic(Scope::App),
        segment: AppSegment::All,
        grouping: AppGrouping::App,
        states: AppStateFilter::default(),
        search: "é".repeat(512),
        totals_range: TimeRange {
            start_ms: 0,
            end_ms: 7_200_000,
        },
        sort: vec![
            Sort {
                field: SortField::Name,
                descending: false
            };
            8
        ],
        page: page(MAX_PAGE_LIMIT),
    };
    check_admission(message(Request::AppsList(query.clone())), false, Ok(()));
    query.search.push('x');
    let invalid = Err(ErrorCode::InvalidArgument);
    check_admission(message(Request::AppsList(query.clone())), false, invalid);
    query.search.clear();
    query.sort.push(query.sort[0]);
    check_admission(message(Request::AppsList(query)), false, invalid);
}

#[test]
fn live_window_overlay_and_application_scope_are_checked() {
    let live = LiveSubscribe {
        traffic: traffic(Scope::App),
        window_seconds: 3600,
        include_per_app: true,
        include_per_network: false,
        overlay_proxy: true,
    };
    check_admission(message(Request::LiveSubscribe(live.clone())), false, Ok(()));
    for invalid in [
        LiveSubscribe {
            window_seconds: 0,
            ..live.clone()
        },
        LiveSubscribe {
            window_seconds: 3601,
            ..live.clone()
        },
        LiveSubscribe {
            traffic: traffic(Scope::Proxy),
            ..live.clone()
        },
        LiveSubscribe {
            traffic: TrafficFilter {
                app_ids: vec![1],
                ..traffic(Scope::Unattributed)
            },
            overlay_proxy: false,
            ..live
        },
    ] {
        check_admission(
            message(Request::LiveSubscribe(invalid)),
            false,
            Err(ErrorCode::InvalidArgument),
        );
    }
}

#[cfg(windows)]
#[test]
fn live_connections_filter_the_same_snapshot_by_network_process_and_state() {
    use netfacet_service::{
        connections::{ConnectionTracker, EndpointOwner},
        proxy,
    };

    let mut tracker = ConnectionTracker::default();
    for (pid, adapter, profile) in [(4123, Some(11), Some(10)), (4124, None, None)] {
        let packet = proxy::Packet {
            ticks: 116_444_736_000_000_000,
            pid,
            size: 10,
            receive: true,
            transport: proxy::Transport::Udp,
            local: proxy::Socket {
                address: [192, 0, 2, 1].into(),
                port: 53000,
            },
            remote: proxy::Socket {
                address: [192, 0, 2, 2].into(),
                port: 53,
            },
        };
        let owner = EndpointOwner {
            process: Some(ProcessKey {
                pid,
                start_time_utc: packet.ticks - 1,
            }),
            app_id: Some(1),
            ..Default::default()
        };
        tracker
            .observe(&packet, &owner, adapter, profile, None)
            .unwrap();
    }
    let snapshot = tracker.snapshot();
    let base = ConnectionsQuery {
        app_ids: vec![1],
        networks: NetworkSelection::AllEligible {},
        transport: Some(Transport::Udp),
        states: vec![ConnectionState::UdpRecent],
        search: String::new(),
        sort: vec![],
        page: page(50),
    };
    let mut mock = MockBackend::new(false);
    mock.connections = snapshot.connection_rows(&base, 0).unwrap();
    assert_eq!(mock.connections.len(), 2);
    let selected = |ids, include_unknown| NetworkSelection::Selected {
        ids,
        include_unknown,
    };
    for query in [
        ConnectionsQuery {
            networks: selected(vec![10], false),
            ..base.clone()
        },
        ConnectionsQuery {
            networks: selected(vec![11], false),
            ..base.clone()
        },
        ConnectionsQuery {
            networks: selected(vec![], true),
            ..base.clone()
        },
        ConnectionsQuery {
            search: "4124".into(),
            ..base.clone()
        },
        ConnectionsQuery {
            transport: Some(Transport::Tcp),
            ..base.clone()
        },
        ConnectionsQuery {
            states: vec![ConnectionState::Established],
            ..base.clone()
        },
        ConnectionsQuery {
            app_ids: vec![2],
            ..base
        },
    ] {
        let msg = message(Request::ConnectionsLive(query));
        let Request::ConnectionsLive(query) = admit(&msg, false).unwrap() else {
            unreachable!()
        };
        let expected = snapshot.connection_rows(&query, 0).unwrap();
        let Reply::Connections(actual) = send(&mut mock, msg).unwrap() else {
            panic!("expected connections")
        };
        assert_eq!(actual.rows, expected, "{query:?}");
    }
}
