use crate::{
    dispatch, framing, live,
    proxy::{self, *},
};
use netfacet_core::{aggregate::LocalLeg, ring::AppNetworkAmount, rules::RuleSet};
use netfacet_protocol::*;

fn request(request: Request) -> Vec<u8> {
    serde_json::to_vec(&ClientMessage {
        protocol_version: 1,
        request_id: 1,
        request,
    })
    .unwrap()
}
fn query() -> LiveSubscribe {
    LiveSubscribe {
        traffic: TrafficFilter {
            scope: Scope::App,
            networks: NetworkSelection::AllEligible {},
            app_ids: vec![],
            direction: Direction::Total,
        },
        window_seconds: 3600,
        include_per_app: true,
        include_per_network: true,
        overlay_proxy: false,
    }
}
fn sample(seq: u64) -> LiveSample {
    LiveSample {
        seq,
        start_ms: 1000,
        ts_ms: 2000,
        elapsed_ms: 1000,
        scope_rates: vec![ScopeRate {
            scope: Scope::App,
            amount: Amount {
                bytes: Bytes { rx: 5, tx: 7 },
                availability: Availability::Complete,
                quality_flags: 0,
            },
            rate: None,
        }],
        per_app_rates: vec![],
        per_network_rates: vec![],
    }
}
#[test]
fn frame_limits_and_strict_wire() {
    assert!(framing::payload_length(0u32.to_le_bytes()).is_err());
    assert_eq!(
        framing::payload_length(MAX_FRAME_BYTES.to_le_bytes()).unwrap(),
        4 * 1024 * 1024
    );
    assert!(framing::payload_length((MAX_FRAME_BYTES + 1).to_le_bytes()).is_err());
    assert!(framing::decode(br#"{"protocol_version":1,"request_id":1,"request":{"method":"hello","params":{"client_version":"a","unexpected":true}}}"#).is_err());
    let mut message: serde_json::Value = serde_json::from_slice(&request(Request::Hello {
        client_version: "a".into(),
    }))
    .unwrap();
    message["protocol_version"] = 2.into();
    assert_eq!(
        framing::decode(&serde_json::to_vec(&message).unwrap())
            .unwrap_err()
            .code,
        ErrorCode::UnsupportedVersion
    );
    assert!(framing::decode(&[0xff]).is_err());
    let nested = format!("{}0{}", "[".repeat(33), "]".repeat(33));
    assert!(framing::decode(nested.as_bytes()).is_err());
    assert!(
        framing::decode(&request(Request::Hello {
            client_version: "[[[{}]]]\\\"".into()
        }))
        .is_ok()
    );
}
#[test]
fn query_boundary_rejects_invalid_filter_and_limits() {
    let mut q = query();
    q.window_seconds = 3601;
    assert!(framing::decode(&request(Request::LiveSubscribe(q))).is_err());
    let mut q = query();
    q.traffic.scope = Scope::Physical;
    q.traffic.app_ids = vec![1];
    assert!(framing::decode(&request(Request::LiveSubscribe(q))).is_err());
    assert!(
        framing::decode(&request(Request::NetworksList {
            page: PageRequest {
                limit: 501,
                cursor: None
            }
        }))
        .is_err()
    );
    assert!(
        framing::decode(&request(Request::ArtifactsRead {
            artifact_id: "x".into(),
            offset: 0,
            max_bytes: 65 * 1024
        }))
        .is_err()
    );
}
#[test]
fn ordinary_token_cannot_mutate_machine() {
    let ordinary = Permissions {
        read: true,
        manage_machine: false,
    };
    for r in [
        Request::StorageBackup,
        Request::SrumImport,
        Request::SettingsRetryStorage,
        Request::FirewallDisableAll {
            expected_revision: 0,
        },
        Request::RulesDelete {
            ids: vec![1],
            expected_revision: 0,
        },
    ] {
        assert_eq!(
            dispatch::authorize(&r, &ordinary).unwrap_err().code,
            ErrorCode::PermissionDenied
        );
    }
    assert!(dispatch::authorize(&Request::RulesList, &ordinary).is_ok());
    assert!(dispatch::authorize(&Request::DiagnosticsSnapshot, &ordinary).is_ok());
}
fn key(pid: u32) -> ProcessKey {
    ProcessKey {
        pid,
        start_time_utc: 132_000_000_000_000_001,
    }
}
fn socket(address: &str, port: u16) -> Socket {
    Socket {
        address: address.parse().unwrap(),
        port,
    }
}
fn packet(transport: proxy::Transport, remote: Socket) -> Packet {
    Packet {
        ticks: (2000 + 11_644_473_600_000) * 10_000,
        pid: 10,
        size: 100,
        receive: false,
        transport,
        local: socket("127.0.0.1", 50000),
        remote,
    }
}
#[test]
fn proxy_requires_current_local_reverse_socket_and_unique_udp_owner() {
    let mut rules = RuleSet::new([AppIdentity {
        id: 7,
        display_name: "Mihomo".into(),
        exe_path: Some(r"C:\Apps\mihomo.exe".into()),
        msix_key: None,
        kind: AppKind::Desktop,
    }]);
    let p = packet(proxy::Transport::Tcp, socket("127.0.0.1", 7890));
    let endpoint = proxy::Endpoint {
        process: Some(key(20)),
        transport: proxy::Transport::Tcp,
        local: p.remote,
        remote: Some(p.local),
        listening: false,
    };
    let client_endpoint = proxy::Endpoint {
        process: Some(key(p.pid)),
        local: p.local,
        remote: Some(p.remote),
        ..endpoint.clone()
    };
    let listener = proxy::Endpoint {
        remote: None,
        listening: true,
        ..endpoint.clone()
    };
    let mut snapshot = EndpointSnapshot {
        at_ms: 2000,
        endpoints: vec![endpoint.clone(), client_endpoint.clone(), listener.clone()],
        local_addresses: vec![],
    };
    let proxy_core = |owner| owner == key(20) && rules.flags(7).is_proxy_core;
    assert_eq!(
        snapshot.classify(&p, Some(key(10)), proxy_core),
        LocalLeg::ConfirmedApplication
    );
    assert_eq!(
        snapshot.classify(&p, Some(key(10)), |_| false),
        LocalLeg::OtherLoopback
    );
    let server_leg = Packet {
        pid: 20,
        local: p.remote,
        remote: p.local,
        ..p
    };
    assert_eq!(
        snapshot.classify(&server_leg, Some(key(20)), proxy_core),
        LocalLeg::ProxyServer
    );
    snapshot.endpoints.pop();
    assert_eq!(
        snapshot.classify(&p, Some(key(10)), proxy_core),
        LocalLeg::Unresolved
    );
    snapshot.endpoints.push(listener.clone());
    snapshot.endpoints[0].remote = Some(socket("127.0.0.1", 50001));
    assert_eq!(
        snapshot.classify(&p, Some(key(10)), proxy_core),
        LocalLeg::Unresolved
    );
    snapshot.endpoints[0].local = socket("0.0.0.0", 7890);
    snapshot.endpoints[0].listening = true;
    let remote = packet(proxy::Transport::Tcp, socket("8.8.8.8", 7890));
    assert_eq!(
        snapshot.classify(&remote, Some(key(10)), proxy_core),
        LocalLeg::Remote
    );
    let udp = packet(proxy::Transport::Udp, p.remote);
    snapshot.endpoints[0].transport = proxy::Transport::Udp;
    assert_eq!(
        snapshot.classify(&udp, Some(key(10)), proxy_core),
        LocalLeg::ConfirmedApplication
    );
    snapshot.endpoints.push(snapshot.endpoints[0].clone());
    assert_eq!(
        snapshot.classify(&udp, Some(key(10)), proxy_core),
        LocalLeg::Unresolved
    );
    snapshot.at_ms = 0;
    assert_eq!(
        snapshot.classify(&p, Some(key(10)), proxy_core),
        LocalLeg::Unresolved
    );

    snapshot.at_ms = 2000;
    snapshot.endpoints = vec![endpoint, client_endpoint, listener];
    rules
        .upsert(
            None,
            RuleDraft {
                matcher: RuleMatch::Exe("mihomo.exe".into()),
                flags: RuleFlags::default(),
            },
            0,
            0,
        )
        .unwrap();
    assert_eq!(
        snapshot.classify(&p, Some(key(10)), |owner| {
            owner == key(20) && rules.flags(7).is_proxy_core
        }),
        LocalLeg::OtherLoopback
    );
}
#[test]
fn network_union_does_not_duplicate_bytes() {
    let mut q = query();
    q.traffic.networks = NetworkSelection::Selected {
        ids: vec![1, 2],
        include_unknown: false,
    };
    let d = AppNetworkAmount {
        app_id: Some(7),
        adapter_id: Some(1),
        profile_id: Some(2),
        scope: Scope::App,
        amount: Amount {
            bytes: Bytes { rx: 5, tx: 7 },
            availability: Availability::Complete,
            quality_flags: 0,
        },
    };
    let output = live::filter_sample(&sample(1), &[d], &q, &RuleSet::default());
    assert_eq!(output.scope_rates[0].amount.bytes, Bytes { rx: 5, tx: 7 });
}
#[test]
fn live_builtin_proxy_reprojects_app_net_without_changing_detail_or_overlay() {
    let mut rules = RuleSet::new([AppIdentity {
        id: 7,
        display_name: "Mihomo".into(),
        exe_path: Some("C:\\Apps\\mihomo.exe".into()),
        msix_key: None,
        kind: AppKind::Desktop,
    }]);
    let app_fact = AppNetworkAmount {
        app_id: Some(7),
        adapter_id: None,
        profile_id: None,
        scope: Scope::App,
        amount: Amount {
            bytes: Bytes { rx: 70, tx: 0 },
            availability: Availability::Complete,
            quality_flags: 0,
        },
    };
    let dimensions = [
        app_fact.clone(),
        AppNetworkAmount {
            scope: Scope::Proxy,
            ..app_fact.clone()
        },
        AppNetworkAmount {
            app_id: None,
            ..app_fact
        },
    ];
    let mut q = query();
    q.overlay_proxy = true;
    let frame = sample(1);
    assert_eq!(
        live::filter_sample(&frame, &dimensions, &q, &rules).scope_rates[0]
            .amount
            .bytes
            .rx,
        70
    );
    rules
        .patch_apps(
            &[7],
            &RulePatch {
                is_proxy_core: Some(false),
                ..RulePatch::default()
            },
            0,
            0,
        )
        .unwrap();
    assert_eq!(
        live::filter_sample(&frame, &dimensions, &q, &rules).scope_rates[0]
            .amount
            .bytes
            .rx,
        140
    );
    let id = rules.snapshot().rows[0].id;
    rules.delete(&[id], rules.revision()).unwrap();

    let net = live::filter_sample(&frame, &dimensions, &q, &rules);
    assert_eq!(net.scope_rates[0].amount.bytes.rx, 70);
    assert_eq!(net.scope_rates[1].amount.bytes.rx, 70);
    assert_eq!(net.per_app_rates.len(), 1);
    assert_eq!(net.per_app_rates[0].scope, Scope::Proxy);

    q.traffic.app_ids = vec![7];
    let detail = live::filter_sample(&frame, &dimensions, &q, &rules);
    assert_eq!(detail.scope_rates[0].amount.bytes.rx, 70);
    assert_eq!(detail.per_app_rates[0].scope, Scope::App);
}
#[test]
fn slow_subscriber_discards_queue_and_requires_resubscribe() {
    let mut sub = live::Subscription::new(1, query(), 0, "epoch".into());
    for seq in 1..=8 {
        assert_eq!(sub.push(sample(seq)), 0);
    }
    assert_eq!(sub.push(sample(9)), 9);
    assert!(!sub.active);
    let frame = sub.pop().unwrap();
    let msg: ServerMessage = serde_json::from_slice(&frame[4..]).unwrap();
    assert!(matches!(
        msg,
        ServerMessage::Live {
            event: LiveEvent::Gap {
                first_missing_seq: 1,
                last_missing_seq: 9,
                reason: GapReason::SlowClient
            },
            ..
        }
    ));
    assert!(sub.pop().is_none());
    assert_eq!(sub.push(sample(10)), 0);
    assert!(sub.pop().is_none());
}
#[test]
fn bootstrap_cutoff_rejects_a_publisher_frame_already_in_the_snapshot() {
    let mut sub = live::Subscription::new(1, query(), 0, "epoch".into());
    sub.after_bootstrap(43);
    let rules = RuleSet::default();
    let sleep = |seq| LiveEvent::Gap {
        first_missing_seq: seq,
        last_missing_seq: seq,
        reason: GapReason::Sleep,
    };
    assert_eq!(sub.publish(&sample(42), &[], &[sleep(42)], &rules), 0);
    assert!(sub.pop().is_none());
    assert_eq!(sub.publish(&sample(43), &[], &[sleep(43)], &rules), 0);
    assert_eq!(sub.push(sample(43)), 0);
    let frame = sub.pop().unwrap();
    let message: ServerMessage = serde_json::from_slice(&frame[4..]).unwrap();
    assert!(matches!(message, ServerMessage::Live { event, .. } if event == sleep(43)));
    let frame = sub.pop().unwrap();
    let message: ServerMessage = serde_json::from_slice(&frame[4..]).unwrap();
    assert!(matches!(
        message,
        ServerMessage::Live {
            event: LiveEvent::Frame {
                sample: LiveSample { seq: 43, .. }
            },
            ..
        }
    ));
    assert!(sub.pop().is_none());
}

#[test]
fn slow_subscriber_gap_range_counts_samples_without_coverage_notices() {
    let mut sub = live::Subscription::new(1, query(), 0, "epoch".into());
    sub.after_bootstrap(10);
    sub.event(LiveEvent::Gap {
        first_missing_seq: 2,
        last_missing_seq: 2,
        reason: GapReason::MemoryLimit,
    });
    for seq in 10..17 {
        assert_eq!(sub.push(sample(seq)), 0);
    }
    assert_eq!(sub.push(sample(17)), 8);
    let frame = sub.pop().unwrap();
    let message: ServerMessage = serde_json::from_slice(&frame[4..]).unwrap();
    assert!(matches!(
        message,
        ServerMessage::Live {
            event: LiveEvent::Gap {
                first_missing_seq: 10,
                last_missing_seq: 17,
                reason: GapReason::SlowClient,
            },
            ..
        }
    ));
}
#[test]
fn udp_proxy_binding_must_be_unique_across_all_and_unresolved_owners() {
    let packet = packet(proxy::Transport::Udp, socket("127.0.0.1", 7890));
    let proxy = proxy::Endpoint {
        process: Some(key(20)),
        transport: proxy::Transport::Udp,
        local: socket("0.0.0.0", 7890),
        remote: None,
        listening: true,
    };
    let mut snapshot = EndpointSnapshot {
        at_ms: 2000,
        endpoints: vec![proxy.clone()],
        local_addresses: vec![],
    };
    let proxy_core = |owner| owner == key(20);
    assert_eq!(
        snapshot.classify(&packet, Some(key(10)), proxy_core),
        LocalLeg::ConfirmedApplication
    );
    for owner in [Some(key(30)), None] {
        snapshot.endpoints = vec![
            proxy.clone(),
            proxy::Endpoint {
                process: owner,
                ..proxy.clone()
            },
        ];
        assert_eq!(
            snapshot.classify(&packet, Some(key(10)), proxy_core),
            LocalLeg::Unresolved
        );
    }
    snapshot.endpoints = vec![proxy::Endpoint {
        process: None,
        ..proxy
    }];
    assert_eq!(
        snapshot.classify(&packet, Some(key(10)), proxy_core),
        LocalLeg::Unresolved
    );
}
#[cfg(windows)]
#[test]
fn pipe_acl_denies_network_and_interactive_cannot_create_instance() {
    use windows::Win32::{Security::Authorization::*, Security::*};
    let descriptor = crate::security::Descriptor::new(crate::security::PIPE_SDDL).unwrap();
    let mut present = windows::core::BOOL::default();
    let mut defaulted = windows::core::BOOL::default();
    let mut acl = std::ptr::null_mut();
    unsafe {
        GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut acl, &mut defaulted).unwrap();
    }
    assert!(present.as_bool());
    assert!(!acl.is_null());
    assert_eq!(unsafe { (*acl).AceCount }, 4);
    let mut raw = std::ptr::null_mut();
    unsafe {
        GetAce(acl, 0, &mut raw).unwrap();
    }
    assert_eq!(unsafe { (*raw.cast::<ACE_HEADER>()).AceType }, 1); // deny ACE precedes allows
    unsafe {
        GetAce(acl, 3, &mut raw).unwrap();
    }
    let mask = unsafe { (*raw.cast::<ACCESS_ALLOWED_ACE>()).Mask };
    assert_eq!(mask, crate::security::CLIENT_ACCESS);
    assert_eq!(mask & 4, 0);
    let _ = SE_FILE_OBJECT;
}
#[cfg(windows)]
#[test]
fn storage_settings_are_durable_and_keep_global_revision() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "netfacet-service-test-{}-{}.db",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ));
    let (store, ready, join) =
        crate::storage::Storage::start(path.clone(), "China Standard Time".into());
    let initial = ready.recv().unwrap().unwrap();
    assert_eq!(initial.settings.revision, 0);
    let settings = CollectionSettings {
        etw_enabled: false,
        interfaces_enabled: false,
        sample_interval_ms: 500,
        ..CollectionSettings::default()
    };
    let result = store
        .request(
            1,
            Request::SettingsUpdate {
                section: SettingsSection::Collection(settings.clone()),
                expected_revision: 0,
            },
            0,
        )
        .unwrap();
    assert!(matches!(
        result,
        Reply::Settings(SettingsSnapshot { revision: 1, .. })
    ));
    assert_eq!(
        store
            .request(
                1,
                Request::SettingsUpdate {
                    section: SettingsSection::Collection(settings.clone()),
                    expected_revision: 0
                },
                0
            )
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    store.commands.send(crate::storage::Command::Stop).unwrap();
    join.join().unwrap();
    let (store, ready, join) = crate::storage::Storage::start(path.clone(), "UTC".into());
    let seed = ready.recv().unwrap().unwrap();
    assert_eq!(seed.settings.collection, settings);
    assert_eq!(seed.settings.revision, 1);
    assert_eq!(seed.settings.history_time_zone, "China Standard Time");
    store.commands.send(crate::storage::Command::Stop).unwrap();
    join.join().unwrap();
    std::fs::remove_file(path).unwrap();
}
