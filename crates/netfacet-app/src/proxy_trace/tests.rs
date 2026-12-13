use serde_json::{Value, json};

use super::*;

const FIRST_MS: i64 = 1_767_225_600_000; // 2026-01-01 00:00:00 UTC

fn test_request(source: &str, transport: Transport, peer: TracePeer) -> TraceRequest {
    TraceRequest {
        request_id: 42,
        source: source.parse().unwrap(),
        transport,
        observed_from_ms: FIRST_MS,
        snapshot_at_ms: FIRST_MS + 1_000,
        peer,
    }
}

fn test_record() -> Value {
    json!({
        "id": "example-core-id",
        "metadata": {
            "network": "tcp", "sourceIP": "127.0.0.1", "sourcePort": "52101",
            "inboundIP": "127.0.0.1", "inboundPort": "7890",
            "host": "example.test", "destinationIP": "192.0.2.10", "destinationPort": 443,
            "remoteDestination": "203.0.113.9:8443", "process": "app.exe",
            "processPath": "C:\\Example\\app.exe"
        },
        "start": "2026-01-01T08:00:00.250123456+08:00",
        "rule": "DomainSuffix", "rulePayload": "example.test",
        "chains": ["selected outbound", "proxy group"]
    })
}

fn local_proxy_request() -> TraceRequest {
    test_request(
        "127.0.0.1:52101",
        Transport::Tcp,
        TracePeer::LocalProxy("127.0.0.1:7890".parse().unwrap()),
    )
}

fn test_match(connections: Value, request: TraceRequest) -> Result<TraceEvidence, TraceStatus> {
    let body = serde_json::to_vec(&json!({"connections": connections})).unwrap();
    match_snapshot(&body, request, request.snapshot_at_ms + 50, false)
}

#[test]
fn extracts_core_fields_in_original_order() {
    let result = test_match(json!([test_record()]), local_proxy_request()).unwrap();
    assert_eq!(result.started_at_ms, FIRST_MS + 250);
    assert_eq!(result.snapshot_at_ms, FIRST_MS + 1_050);
    assert_eq!(result.target.domain.as_deref(), Some("example.test"));
    assert_eq!(result.target.ip, Some("192.0.2.10".parse().unwrap()));
    assert_eq!(result.target.port, Some(443));
    assert_eq!(result.chains, ["selected outbound", "proxy group"]);
    assert_eq!(result.rule.as_deref(), Some("DomainSuffix"));
    assert_eq!(result.rule_payload.as_deref(), Some("example.test"));
    assert_eq!(result.source_process.as_deref(), Some("app.exe"));
    assert_eq!(
        result.source_process_path.as_deref(),
        Some("C:\\Example\\app.exe")
    );
}

#[test]
fn clash_rs_destination_suffix_requires_its_independent_asn_field() {
    let mut record = test_record();
    record["metadata"]["destinationIP"] = json!("192.0.2.10(AS64496)");
    record["metadata"]["asn"] = json!("AS64496");
    let mut request = local_proxy_request();
    request.peer = TracePeer::Destination("192.0.2.10:443".parse().unwrap());
    assert_eq!(
        test_match(json!([record.clone()]), request)
            .unwrap()
            .target
            .ip,
        Some("192.0.2.10".parse().unwrap())
    );
    record["metadata"]["asn"] = json!("AS64497");
    assert_eq!(
        test_match(json!([record.clone()]), request),
        Err(TraceStatus::NoMatch)
    );
    record["metadata"]["asn"] = Value::Null;
    assert_eq!(
        test_match(json!([record.clone()]), request),
        Err(TraceStatus::NoMatch)
    );
    record["metadata"]["asn"] = json!(64496);
    assert_eq!(
        test_match(json!([record.clone()]), request),
        Err(TraceStatus::NoMatch)
    );
    record["metadata"]["destinationIP"] = json!("192.0.2.10(unrelated)");
    record["metadata"]["asn"] = json!("unrelated");
    assert_eq!(
        test_match(json!([record]), request),
        Err(TraceStatus::NoMatch)
    );
}

#[test]
fn verified_serializer_fixtures_use_the_product_matcher() {
    // Synthetic examples transcribed from the fixed upstream serializers named in the file.
    let corpus: Value =
        serde_json::from_str(include_str!("fixtures/clash-connections.synthetic.json")).unwrap();
    let cases = corpus["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 17);
    for case in cases {
        let system = &case["system"];
        let socket = |name: &str| {
            SocketAddr::new(
                system[name][0].as_str().unwrap().parse().unwrap(),
                system[name][1].as_u64().unwrap() as u16,
            )
        };
        let peer = socket("peer");
        let request = TraceRequest {
            request_id: 1,
            source: socket("source"),
            transport: if system["network"] == "tcp" {
                Transport::Tcp
            } else {
                Transport::Udp
            },
            observed_from_ms: system["observed_from_ms"].as_i64().unwrap(),
            snapshot_at_ms: system["snapshot_at_ms"].as_i64().unwrap(),
            peer: if system["peer_kind"] == "local_proxy" {
                TracePeer::LocalProxy(peer)
            } else {
                TracePeer::Destination(peer)
            },
        };
        let outcome = request
            .check_snapshot_at(system["now_ms"].as_i64().unwrap())
            .and_then(|_| {
                match_snapshot(
                    &serde_json::to_vec(&case["response"]).unwrap(),
                    request,
                    system["response_at_ms"].as_i64().unwrap(),
                    system["owner_matches"].as_bool().unwrap(),
                )
            });
        let expected = case
            .get("expected_with_verified_asn_normalization")
            .unwrap_or(&case["expected"])
            .as_str()
            .unwrap();
        match expected {
            "matched" => assert!(outcome.is_ok(), "{}: {outcome:?}", case["id"]),
            "no_match" => assert_eq!(outcome, Err(TraceStatus::NoMatch), "{}", case["id"]),
            "ambiguous" => assert_eq!(outcome, Err(TraceStatus::Ambiguous), "{}", case["id"]),
            "stale_snapshot" => {
                assert_eq!(outcome, Err(TraceStatus::StaleSnapshot), "{}", case["id"])
            }
            other => panic!("unknown fixture expectation {other}"),
        }
    }
}

#[test]
fn matches_ipv6_udp_only_with_exact_source_and_destination() {
    let request = test_request(
        "[2001:db8::1]:52101",
        Transport::Udp,
        TracePeer::Destination("[2001:db8::2]:53".parse().unwrap()),
    );
    let record = json!({
        "metadata": {
            "network": "udp", "sourceIP": "2001:0DB8:0:0::1", "sourcePort": 52101,
            "destinationIP": "2001:db8::2", "destinationPort": "53", "host": "",
            "processPath": "app.exe (1000)"
        },
        "start": "2026-01-01T00:00:00.75Z", "chains": ["dns-tunnel", "selector"],
        "rule": "final", "rulePayload": ""
    });
    let mut other_port = record.clone();
    other_port["metadata"]["destinationPort"] = json!(5353);
    let mut other_protocol = record.clone();
    other_protocol["metadata"]["network"] = json!("tcp");
    let mut other_ip = record.clone();
    other_ip["metadata"]["sourceIP"] = json!("2001:db8::3");
    assert_eq!(
        test_match(
            json!([other_port.clone(), other_protocol.clone(), other_ip.clone()]),
            request
        ),
        Err(TraceStatus::NoMatch)
    );
    let evidence = test_match(
        json!([other_port, other_protocol, other_ip, record]),
        request,
    )
    .unwrap();
    assert_eq!(evidence.target.port, Some(53));
    assert_eq!(evidence.target.domain, None);
    assert_eq!(evidence.rule.as_deref(), Some("final"));
    assert_eq!(evidence.rule_payload, None);
    assert_eq!(evidence.source_process, None);
    assert_eq!(
        evidence.source_process_path.as_deref(),
        Some("app.exe (1000)")
    );
}

#[test]
fn checks_mapped_ipv4_and_never_ignores_ipv6_scope() {
    let mut record = test_record();
    record["metadata"]["sourceIP"] = json!("::ffff:127.0.0.1");
    assert!(test_match(json!([record.clone()]), local_proxy_request()).is_ok());
    let mut request = local_proxy_request();
    request.source = "[fe80::ab%12]:52101".parse().unwrap();
    record["metadata"]["sourceIP"] = json!("fe80::ab");
    assert_eq!(
        test_match(json!([record.clone()]), request),
        Err(TraceStatus::NoMatch)
    );
    record["metadata"]["sourceIP"] = json!("fe80::ab%12");
    assert!(test_match(json!([record]), request).is_ok());
}

#[test]
fn accepts_existing_connections_but_rejects_future_records_and_inbound_conflicts() {
    let mut before = test_record();
    before["start"] = json!("2025-12-31T23:59:59Z");
    let mut after = test_record();
    after["start"] = json!("2026-01-01T00:00:01.010Z");
    let mut wrong_inbound = test_record();
    wrong_inbound["metadata"]["inboundPort"] = json!(7891);
    assert_eq!(
        test_match(
            json!([after.clone(), wrong_inbound.clone()]),
            local_proxy_request()
        ),
        Err(TraceStatus::NoMatch)
    );
    assert!(test_match(json!([before.clone()]), local_proxy_request()).is_ok());
    assert!(
        test_match(
            json!([after, wrong_inbound, test_record()]),
            local_proxy_request()
        )
        .is_ok()
    );
    assert_eq!(
        test_match(json!([before, test_record()]), local_proxy_request()),
        Err(TraceStatus::Ambiguous)
    );
}

#[test]
fn duplicate_or_unverifiable_competing_records_are_ambiguous() {
    let request = local_proxy_request();
    assert_eq!(
        test_match(json!([test_record(), test_record()]), request),
        Err(TraceStatus::Ambiguous)
    );
    let mut missing_time = test_record();
    missing_time["start"] = Value::Null;
    assert_eq!(
        test_match(json!([missing_time.clone()]), request),
        Err(TraceStatus::NoMatch)
    );
    assert_eq!(
        test_match(json!([test_record(), missing_time]), request),
        Err(TraceStatus::Ambiguous)
    );
}

#[test]
fn accepts_absent_optional_fields_but_requires_source_and_direct_destination() {
    let request = local_proxy_request();
    let record = json!({
        "metadata": {
            "network": "tcp", "sourceIP": "127.0.0.1", "sourcePort": 52101,
            "inboundIP": "127.0.0.1", "inboundPort": 7890
        },
        "start": "2026-01-01T00:00:00Z", "chains": null
    });
    let result = test_match(json!([{}, record.clone()]), request).unwrap();
    assert_eq!(
        result.target,
        TraceTarget {
            domain: None,
            ip: None,
            port: None
        }
    );
    assert_eq!(result.source_process, None);
    assert_eq!(result.source_process_path, None);
    assert!(result.chains.is_empty());
    let direct = TraceRequest {
        peer: TracePeer::Destination("192.0.2.10:443".parse().unwrap()),
        ..request
    };
    assert_eq!(
        test_match(json!([record]), direct),
        Err(TraceStatus::NoMatch)
    );
    assert_eq!(test_match(Value::Null, request), Err(TraceStatus::NoMatch));
    assert_eq!(
        match_snapshot(b"{}", request, request.snapshot_at_ms, false),
        Err(unavailable(TraceUnavailable::InvalidResponse))
    );
    assert_eq!(
        test_match(json!(vec![json!({}); MAX_CONNECTIONS + 1]), request),
        Err(unavailable(TraceUnavailable::ResponseTooLarge))
    );
}

#[test]
fn missing_inbound_endpoint_requires_owner_evidence() {
    let request = local_proxy_request();
    let mut record = test_record();
    record["metadata"]
        .as_object_mut()
        .unwrap()
        .remove("inboundIP");
    record["metadata"]
        .as_object_mut()
        .unwrap()
        .remove("inboundPort");
    assert_eq!(
        test_match(json!([record.clone()]), request),
        Err(TraceStatus::NoMatch)
    );
    assert_eq!(
        test_match(json!([test_record(), record.clone()]), request),
        Err(TraceStatus::Ambiguous)
    );

    // Even verified ownership cannot override an explicit disagreement.
    record["metadata"]["inboundPort"] = json!(7891);
    let body = serde_json::to_vec(&json!({"connections": [record]})).unwrap();
    assert_eq!(
        match_snapshot(&body, request, request.snapshot_at_ms, true),
        Err(TraceStatus::NoMatch)
    );
}

#[test]
fn verified_owner_accepts_missing_inbound_placeholders_but_not_malformed_values() {
    let request = local_proxy_request();
    let mut record = test_record();
    for (ip, port, matches) in [
        (json!(""), json!("0"), true),
        (json!("0.0.0.0"), json!(0), true),
        (Value::Null, Value::Null, true),
        (json!("unparseable"), json!(7890), false),
        (json!("127.0.0.1"), json!("unparseable"), false),
    ] {
        record["metadata"]["inboundIP"] = ip;
        record["metadata"]["inboundPort"] = port;
        let body = serde_json::to_vec(&json!({"connections": [record]})).unwrap();
        let result = match_snapshot(&body, request, request.snapshot_at_ms, true);
        if matches {
            assert!(result.is_ok(), "{result:?}");
        } else {
            assert_eq!(result, Err(TraceStatus::NoMatch));
        }
    }
}

#[test]
fn endpoint_requires_numeric_loopback_and_redacts_secret() {
    for address in [
        "192.0.2.7:9090",
        "[fe80::1]:9090",
        "[::1%2]:9090",
        "127.0.0.1:0",
    ] {
        assert_eq!(
            ControllerEndpoint::new(address.parse().unwrap(), None).unwrap_err(),
            ControllerConfigError::InvalidAddress
        );
    }
    let address = "[::1]:9090".parse().unwrap();
    assert_eq!(
        ControllerEndpoint::new(address, Some("x\r\nother: yes".into())).unwrap_err(),
        ControllerConfigError::InvalidSecret
    );
    let endpoint = ControllerEndpoint::new(address, Some("example-test-secret".into())).unwrap();
    assert!(!format!("{endpoint:?}").contains("example-test-secret"));
}

#[cfg(windows)]
fn live_request() -> TraceRequest {
    let now = Timestamp::now().as_millisecond();
    TraceRequest {
        observed_from_ms: now - 1000,
        snapshot_at_ms: now,
        ..local_proxy_request()
    }
}

#[cfg(windows)]
fn current_process_key() -> ProcessKey {
    let handle = unsafe { windows::Win32::System::Threading::GetCurrentProcess() };
    let (start_time_utc, exit) = crate::pipe_client::win_pipe::process_times(handle).unwrap();
    assert!(exit.is_none());
    ProcessKey {
        pid: std::process::id(),
        start_time_utc,
    }
}

#[cfg(windows)]
fn sing_box_snapshot(request: TraceRequest) -> String {
    let mut record = test_record();
    record["start"] = json!(
        Timestamp::from_millisecond(request.observed_from_ms - 1)
            .unwrap()
            .to_string()
    );
    let metadata = record["metadata"].as_object_mut().unwrap();
    metadata.remove("inboundIP");
    metadata.remove("inboundPort");
    json!({"connections": [record]}).to_string()
}

#[cfg(windows)]
fn controller_owner_cases() -> [(Option<ProcessKey>, TraceStatus); 4] {
    let owner = current_process_key();
    [
        (None, TraceStatus::NoMatch),
        (
            Some(ProcessKey {
                pid: owner.pid.wrapping_add(1),
                ..owner
            }),
            TraceStatus::NoMatch,
        ),
        (
            Some(ProcessKey {
                start_time_utc: owner.start_time_utc - 1,
                ..owner
            }),
            TraceStatus::NoMatch,
        ),
        (Some(owner), TraceStatus::Matched),
    ]
}

#[cfg(windows)]
mod windows_pipe;

#[cfg(windows)]
mod windows_http {
    use std::{
        io::{BufRead, BufReader, Write},
        net::{TcpListener, TcpStream},
        sync::mpsc,
        thread,
    };

    use super::*;

    fn mock(
        bind: SocketAddr,
        respond: impl FnOnce(TcpStream, String) + Send + 'static,
    ) -> (SocketAddr, thread::JoinHandle<()>) {
        listen(bind, move |socket| {
            let request = read_request(&socket);
            assert!(request.starts_with("GET /connections HTTP/1.1\r\n"));
            respond(socket, request);
        })
    }

    fn listen(
        bind: SocketAddr,
        respond: impl FnOnce(TcpStream) + Send + 'static,
    ) -> (SocketAddr, thread::JoinHandle<()>) {
        let listener = TcpListener::bind(bind).unwrap();
        let address = listener.local_addr().unwrap();
        let join = thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(4)))
                .unwrap();
            respond(socket);
        });
        (address, join)
    }

    fn read_request(socket: &TcpStream) -> String {
        let mut reader = BufReader::new(socket);
        let mut request = String::new();
        loop {
            let start = request.len();
            let read = reader.read_line(&mut request).unwrap();
            if read == 0 || &request[start..] == "\r\n" {
                return request;
            }
        }
    }

    fn v4() -> SocketAddr {
        "127.0.0.1:0".parse().unwrap()
    }

    #[test]
    fn tcp_controller_owner_requires_exact_connected_socket_and_process_epoch() {
        for (full_inbound, direct) in [(false, false), (true, false), (false, true)] {
            for (process, expected) in controller_owner_cases() {
                for bind in [v4(), "[::1]:0".parse().unwrap()] {
                    let mut request = live_request();
                    let mut body: Value =
                        serde_json::from_str(&sing_box_snapshot(request)).unwrap();
                    if full_inbound {
                        let TracePeer::LocalProxy(peer) = request.peer else {
                            unreachable!()
                        };
                        body["connections"][0]["metadata"]["inboundIP"] =
                            json!(peer.ip().to_string());
                        body["connections"][0]["metadata"]["inboundPort"] = json!(peer.port());
                    }
                    let body = body.to_string();
                    if direct {
                        request.peer = TracePeer::Destination("192.0.2.10:443".parse().unwrap());
                    }
                    let expected = if (full_inbound || direct) && process.is_none() {
                        TraceStatus::Matched
                    } else {
                        expected
                    };
                    let blocked = process.is_some() && expected == TraceStatus::NoMatch;
                    let (release, hold) = mpsc::channel();
                    let (address, server) = listen(bind, move |mut socket| {
                        let headers = read_request(&socket);
                        if blocked {
                            assert!(headers.is_empty(), "owner mismatch must send no request");
                            return;
                        }
                        assert!(
                            headers.contains("\r\nAuthorization: Bearer owner-test-secret\r\n")
                        );
                        write!(
                            socket,
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        )
                        .unwrap();
                        let _ = hold.recv_timeout(Duration::from_secs(4));
                    });
                    let mut endpoint =
                        ControllerEndpoint::new(address, Some("owner-test-secret".into())).unwrap();
                    if let Some(process) = process {
                        endpoint = endpoint.with_expected_process(process);
                    }
                    let result =
                        trace_connection(&endpoint, request, &TraceCancellation::default());
                    let _ = release.send(());
                    server.join().unwrap();
                    assert_eq!(result.status, expected, "controller address family {bind}");
                }
            }
        }
    }

    fn status_response(response: &'static [u8]) -> TraceStatus {
        let (address, join) = mock(v4(), |mut socket, _| socket.write_all(response).unwrap());
        let endpoint = ControllerEndpoint::new(address, None).unwrap();
        let result = trace_connection(&endpoint, live_request(), &TraceCancellation::default());
        join.join().unwrap();
        assert_eq!(result.request_id, 42);
        assert_eq!(result.source, TraceSource::ClashController);
        assert!(result.evidence.is_none());
        result.status
    }

    #[test]
    fn fetches_chunked_snapshot_and_authorizes_ipv4_and_ipv6() {
        for bind in [v4(), "[::1]:0".parse().unwrap()] {
            let request = live_request();
            let mut record = test_record();
            record["start"] = json!(
                Timestamp::from_millisecond(request.snapshot_at_ms - 1)
                    .unwrap()
                    .to_string()
            );
            let (address, join) = mock(bind, move |mut socket, headers| {
                assert!(
                    headers
                        .lines()
                        .any(|line| line == "Authorization: Bearer local-test-secret")
                );
                let body = json!({"connections": [record]}).to_string();
                write!(socket, "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n", body.len()).unwrap();
            });
            let endpoint =
                ControllerEndpoint::new(address, Some("local-test-secret".into())).unwrap();
            let result = trace_connection(&endpoint, request, &TraceCancellation::default());
            assert_eq!(result.status, TraceStatus::Matched);
            assert_eq!(
                result.evidence.unwrap().target.domain.as_deref(),
                Some("example.test")
            );
            join.join().unwrap();
        }
    }

    #[test]
    fn maps_http_statuses_and_bounds_declared_body() {
        for (response, expected) in [
            (&b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=local\r\nContent-Length: 0\r\n\r\n"[..], unavailable(TraceUnavailable::Unauthorized)),
            (&b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n"[..], TraceStatus::Unsupported),
            (&b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n"[..], unavailable(TraceUnavailable::HttpStatus(503))),
            (&b"HTTP/1.1 200 OK\r\nContent-Length: 4194305\r\n\r\n"[..], unavailable(TraceUnavailable::ResponseTooLarge)),
        ] {
            assert_eq!(status_response(response), expected);
        }
    }

    #[test]
    fn bounds_streaming_body_without_content_length() {
        let (address, join) = mock(v4(), |mut socket, _| {
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n",
                MAX_BODY_BYTES + 1
            )
            .unwrap();
        });
        let endpoint = ControllerEndpoint::new(address, None).unwrap();
        let result = trace_connection(&endpoint, live_request(), &TraceCancellation::default());
        assert_eq!(
            result.status,
            unavailable(TraceUnavailable::ResponseTooLarge)
        );
        join.join().unwrap();
    }

    #[test]
    fn blocks_redirect_even_to_another_local_listener() {
        let redirect = TcpListener::bind(v4()).unwrap();
        redirect.set_nonblocking(true).unwrap();
        let target = redirect.local_addr().unwrap();
        let (address, join) = mock(v4(), move |mut socket, _| {
            write!(socket, "HTTP/1.1 302 Found\r\nLocation: http://{target}/connections?token=do-not-follow\r\nContent-Length: 0\r\n\r\n").unwrap();
        });
        let endpoint = ControllerEndpoint::new(address, Some("local-test-secret".into())).unwrap();
        let result = trace_connection(&endpoint, live_request(), &TraceCancellation::default());
        assert_eq!(
            result.status,
            unavailable(TraceUnavailable::RedirectBlocked)
        );
        assert!(
            matches!(redirect.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
        );
        join.join().unwrap();
    }

    #[test]
    fn enforces_deadline_with_response_body_pending() {
        let (release, hold) = mpsc::channel();
        let (address, join) = mock(v4(), move |mut socket, _| {
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{")
                .unwrap();
            let _ = hold.recv_timeout(Duration::from_secs(5));
        });
        let endpoint = ControllerEndpoint::new(address, None).unwrap();
        let started = Instant::now();
        let result = trace_connection(&endpoint, live_request(), &TraceCancellation::default());
        assert_eq!(result.status, unavailable(TraceUnavailable::TimedOut));
        assert!(started.elapsed() < REQUEST_TIMEOUT + Duration::from_secs(1));
        release.send(()).unwrap();
        join.join().unwrap();
    }

    #[test]
    fn cancels_waiting_request_and_preserves_request_id() {
        let cancel = TraceCancellation::default();
        let cancel_from_mock = cancel.clone();
        let (release, hold) = mpsc::channel();
        let (address, join) = mock(v4(), move |_, _| {
            cancel_from_mock.cancel();
            let _ = hold.recv_timeout(Duration::from_secs(5));
        });
        let endpoint = ControllerEndpoint::new(address, None).unwrap();
        let started = Instant::now();
        let result = trace_connection(&endpoint, live_request(), &cancel);
        assert_eq!(result.status, TraceStatus::Cancelled);
        assert_eq!(result.request_id, 42);
        assert!(result.evidence.is_none());
        assert!(started.elapsed() < Duration::from_secs(1));
        release.send(()).unwrap();
        join.join().unwrap();
    }

    #[test]
    fn rejects_stale_system_snapshot_before_opening_controller() {
        let listener = TcpListener::bind(v4()).unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = ControllerEndpoint::new(listener.local_addr().unwrap(), None).unwrap();
        let result = trace_connection(
            &endpoint,
            local_proxy_request(),
            &TraceCancellation::default(),
        );
        assert_eq!(result.status, TraceStatus::StaleSnapshot);
        assert!(
            matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
        );
    }
}
