//! C11: Golden JSON round-trip, unknown-field rejection, and FILETIME 64-bit precision checks.

use netfacet_protocol::*;

#[test]
fn c11_golden_hello_request_wire_match() {
    let raw = r#"{"protocol_version":1,"request_id":1,"request":{"method":"hello","params":{"client_version":"0.1.0"}}}"#;
    let parsed: ClientMessage = serde_json::from_str(raw).expect("valid hello wire json");
    assert_eq!(parsed.protocol_version, PROTOCOL_VERSION);
    assert_eq!(parsed.request_id, 1);
    assert_eq!(
        parsed.request,
        Request::Hello {
            client_version: "0.1.0".into()
        }
    );
    let roundtrip = serde_json::to_string(&parsed).unwrap();
    let reparsed: ClientMessage = serde_json::from_str(&roundtrip).unwrap();
    assert_eq!(parsed, reparsed);
}

#[test]
fn connection_route_preserves_named_endpoints_and_network_evidence_sources() {
    let request =
        r#"{"method":"connections.route","params":{"connection_id":7,"service_epoch":"test"}}"#;
    assert_eq!(
        serde_json::from_str::<Request>(request).unwrap(),
        Request::ConnectionRoute {
            connection_id: 7,
            service_epoch: "test".into()
        }
    );
    let raw = r#"{"kind":"connection_route","data":{"connection_id":7,"as_of_ms":120,"status":"confirmed_local_proxy","local_proxy":{"client":{"address":"fe80::1%12","port":50001},"proxy":{"address":"fe80::2%12","port":7890},"client_process":{"pid":31,"start_time_utc":134150208001234567},"proxy_process":{"pid":40,"start_time_utc":134150208001234568},"client_app_id":8,"proxy_app_id":9},"network_path":[{"source":"observed_source_interface","as_of_ms":121,"source_address":"fe80::1%12","destination_address":"fe80::2%12","adapter_id":14,"profile_id":null,"interface_index":12,"interface_name":"Tunnel","adapter_class":"virtual","profile_name":null,"next_hop":null}]}}"#;
    let reply: Reply = serde_json::from_str(raw).unwrap();
    assert_eq!(
        serde_json::to_value(&reply).unwrap(),
        serde_json::from_str::<serde_json::Value>(raw).unwrap()
    );
    let Reply::ConnectionRoute(route) = reply else {
        panic!("expected a connection route");
    };
    let hop = route.local_proxy.unwrap();
    assert_eq!(hop.client.port, 50001);
    assert_eq!(hop.proxy.port, 7890);
    assert_eq!(
        route.network_path[0].source,
        NetworkPathSource::ObservedSourceInterface
    );
}

#[test]
fn c11_golden_live_subscribe_and_reply_match() {
    let req_raw = r#"{"protocol_version":1,"request_id":2,"request":{"method":"live.subscribe","params":{"traffic":{"scope":"app","networks":{"mode":"all_eligible"},"app_ids":[],"direction":"total"},"window_seconds":60,"include_per_app":true,"include_per_network":false,"overlay_proxy":true}}}"#;
    let req: ClientMessage = serde_json::from_str(req_raw).expect("valid live.subscribe wire json");
    assert_eq!(req.request_id, 2);

    let resp_raw = r#"{"type":"response","protocol_version":1,"request_id":2,"outcome":{"status":"ok","body":{"kind":"live","data":{"subscription_id":1,"stream_epoch":"service-epoch-1","next_seq":101,"sample_interval_ms":1000,"retained_from_ms":1796851200000,"rule_revision":3}}}}"#;
    let resp: ServerMessage = serde_json::from_str(resp_raw).expect("valid live reply wire json");
    match resp {
        ServerMessage::Response {
            protocol_version,
            request_id,
            outcome: Outcome::Ok(Reply::Live(acc)),
        } => {
            assert_eq!(protocol_version, 1);
            assert_eq!(request_id, 2);
            assert_eq!(acc.subscription_id, 1);
            assert_eq!(acc.next_seq, 101);
            assert_eq!(acc.rule_revision, 3);
        }
        other => panic!("unexpected server message: {other:?}"),
    }
}

#[test]
fn c11_rejects_unknown_fields_on_request_boundaries() {
    let bad_outer =
        r#"{"protocol_version":1,"request_id":1,"extra":true,"request":{"method":"settings.get"}}"#;
    assert!(serde_json::from_str::<ClientMessage>(bad_outer).is_err());

    let bad_patch = r#"{"hide_from_ranking":true,"bogus":1}"#;
    assert!(serde_json::from_str::<RulePatch>(bad_patch).is_err());

    let bad_net = r#"{"mode":"all_eligible","ids":[1]}"#;
    assert!(serde_json::from_str::<NetworkSelection>(bad_net).is_err());
}

#[test]
fn c11_preserves_full_64bit_filetime_precision() {
    // 100ns FILETIME tick in 2026 (> 2^53 safe JS float integer!)
    let exact_tick: i64 = 134_150_208_001_234_567;
    let pk = ProcessKey {
        pid: 4128,
        start_time_utc: exact_tick,
    };
    let json = serde_json::to_string(&pk).unwrap();
    let decoded: ProcessKey = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded.start_time_utc, exact_tick);
}

#[test]
fn c11_unit_methods_roundtrip_cleanly() {
    for method in [
        "rules.list",
        "settings.get",
        "settings.retry_storage",
        "srum.import",
        "srum.status",
        "diagnostics.snapshot",
        "diagnostics.export",
        "storage.backup",
    ] {
        let raw =
            format!(r#"{{"protocol_version":1,"request_id":9,"request":{{"method":"{method}"}}}}"#);
        let msg: ClientMessage =
            serde_json::from_str(&raw).unwrap_or_else(|e| panic!("failed {method}: {e}"));
        let again = serde_json::to_string(&msg).unwrap();
        let parsed: ClientMessage = serde_json::from_str(&again).unwrap();
        assert_eq!(msg, parsed);
    }
}
