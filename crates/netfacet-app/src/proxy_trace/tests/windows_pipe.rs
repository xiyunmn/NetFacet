use std::{
    fs::File,
    io::{BufRead, BufReader, Write},
    os::windows::io::{AsRawHandle, FromRawHandle},
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
};

use windows::{
    Win32::{
        Foundation::{ERROR_NO_DATA, ERROR_PIPE_CONNECTED, HANDLE},
        Storage::FileSystem::{
            FILE_FLAG_FIRST_PIPE_INSTANCE, FlushFileBuffers, PIPE_ACCESS_DUPLEX,
        },
        System::Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_TYPE_BYTE, PIPE_WAIT,
        },
    },
    core::PCWSTR,
};

use super::*;

static NEXT_PIPE: AtomicUsize = AtomicUsize::new(0);

fn mock(
    secret: Option<&'static str>,
    respond: impl FnOnce(&mut File) + Send + 'static,
) -> (ControllerEndpoint, thread::JoinHandle<()>) {
    listen(secret, move |server| {
        let mut request = String::new();
        let mut reader = BufReader::new(&mut *server);
        loop {
            let start = request.len();
            assert_ne!(reader.read_line(&mut request).unwrap(), 0);
            if &request[start..] == "\r\n" {
                break;
            }
        }
        assert!(request.starts_with("GET /connections HTTP/1.1\r\n"));
        assert!(request.contains("\r\nHost: localhost\r\n"));
        match secret {
            Some(secret) => {
                assert!(request.contains(&format!("\r\nAuthorization: Bearer {secret}\r\n")))
            }
            None => assert!(!request.contains("Authorization:")),
        }
        respond(server);
    })
}

fn listen(
    secret: Option<&'static str>,
    respond: impl FnOnce(&mut File) + Send + 'static,
) -> (ControllerEndpoint, thread::JoinHandle<()>) {
    let name = format!(
        r"\\.\pipe\NetFacetTraceTest-{}-{}",
        std::process::id(),
        NEXT_PIPE.fetch_add(1, Ordering::Relaxed)
    );
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR(wide.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            8192,
            8192,
            0,
            None,
        )
    };
    assert!(!handle.is_invalid());
    let mut server = unsafe { File::from_raw_handle(handle.0) };
    let join = thread::spawn(move || {
        let handle = HANDLE(server.as_raw_handle());
        if let Err(error) = unsafe { ConnectNamedPipe(handle, None) } {
            assert!(
                error.code() == ERROR_PIPE_CONNECTED.to_hresult()
                    || error.code() == ERROR_NO_DATA.to_hresult(),
                "{error:?}"
            );
        }
        respond(&mut server);
        // Make the peer consume queued bytes before the server end is closed.
        // A client that already returned may have closed its end first.
        let _ = unsafe { FlushFileBuffers(handle) };
    });
    let endpoint = ControllerEndpoint::from_named_pipe(name, secret.map(str::to_owned)).unwrap();
    (endpoint, join)
}

fn sample_snapshot(request: TraceRequest) -> String {
    let mut record = test_record();
    record["start"] = json!(
        Timestamp::from_millisecond(request.observed_from_ms - 1)
            .unwrap()
            .to_string()
    );
    json!({"connections": [record]}).to_string()
}

fn run_fixture(respond: impl FnOnce(&mut File) + Send + 'static) -> TraceStatus {
    let (endpoint, server) = mock(None, respond);
    let result = trace_connection(&endpoint, live_request(), &TraceCancellation::default());
    server.join().unwrap();
    result.status
}

#[test]
fn fragmented_chunked_response_matches_and_preserves_evidence() {
    let request = live_request();
    let body = sample_snapshot(request);
    let (endpoint, server) = mock(Some("pipe-test-secret"), move |pipe| {
        for part in [
            "HTTP/1.1 200 OK\r",
            "\nTransfer-Enc",
            "oding: chunked\r\nTrailer: X-Trace\r\n\r",
            "\n",
        ] {
            pipe.write_all(part.as_bytes()).unwrap();
            thread::sleep(Duration::from_millis(5));
        }
        for chunk in body.as_bytes().chunks(64) {
            write!(pipe, "{:x};example=value\r", chunk.len()).unwrap();
            pipe.write_all(b"\n").unwrap();
            let (head, tail) = chunk.split_at(chunk.len() / 2);
            pipe.write_all(head).unwrap();
            thread::sleep(Duration::from_millis(5));
            pipe.write_all(tail).unwrap();
            pipe.write_all(b"\r\n").unwrap();
        }
        pipe.write_all(b"0\r\nX-Trace: yes\r\n\r\n").unwrap();
    });
    let result = trace_connection(&endpoint, request, &TraceCancellation::default());
    server.join().unwrap();
    assert_eq!(result.status, TraceStatus::Matched);
    assert_eq!(
        result.evidence.unwrap().target.domain.as_deref(),
        Some("example.test")
    );
}

#[test]
fn content_length_finishes_while_the_pipe_is_still_open() {
    let request = live_request();
    let body = sample_snapshot(request);
    let (release, hold) = mpsc::channel();
    let (endpoint, server) = mock(None, move |pipe| {
        write!(
            pipe,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let _ = hold.recv_timeout(Duration::from_secs(4));
    });
    let result = trace_connection(&endpoint, request, &TraceCancellation::default());
    release.send(()).unwrap();
    server.join().unwrap();
    assert_eq!(result.status, TraceStatus::Matched);
}

#[test]
fn pipe_controller_owner_requires_exact_process_epoch() {
    for (process, expected) in controller_owner_cases() {
        let request = live_request();
        let body = sing_box_snapshot(request);
        let secret = Some("pipe-owner-test-secret");
        let (mut endpoint, server) = if process.is_some() && expected == TraceStatus::NoMatch {
            listen(secret, |pipe| {
                let mut request = String::new();
                assert_eq!(BufReader::new(pipe).read_line(&mut request).unwrap(), 0);
            })
        } else {
            mock(secret, move |pipe| {
                write!(
                    pipe,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            })
        };
        if let Some(process) = process {
            endpoint = endpoint.with_expected_process(process);
        }
        let result = trace_connection(&endpoint, request, &TraceCancellation::default());
        server.join().unwrap();
        assert_eq!(result.status, expected);
    }
}

#[test]
fn accepts_close_delimited_body() {
    let body = sample_snapshot(live_request());
    let status = run_fixture(move |pipe| {
        write!(pipe, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{body}").unwrap();
    });
    assert_eq!(status, TraceStatus::Matched);
}

#[test]
fn rejects_early_disconnect_and_malformed_framing() {
    for response in [
        &b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{"[..],
        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nTransfer-Encoding: chunked\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n12\r\n{",
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\na\r\n0\r\n",
        b"HTTP/1.1 200 OK\r\nIncomplete: field",
    ] {
        let status = run_fixture(move |pipe| pipe.write_all(response).unwrap());
        assert_eq!(status, unavailable(TraceUnavailable::InvalidResponse));
    }
}

#[test]
fn caps_response_headers_body_and_records() {
    let too_large = unavailable(TraceUnavailable::ResponseTooLarge);
    for response in [
        format!(
            "HTTP/1.1 200 OK\r\nX-Large: {}\r\n\r\n",
            "x".repeat(MAX_HEADER_BYTES)
        ),
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY_BYTES + 1
        ),
        format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n",
            MAX_BODY_BYTES + 1
        ),
    ] {
        let status = run_fixture(move |pipe| {
            let _ = pipe.write_all(response.as_bytes());
        });
        assert_eq!(status, too_large);
    }
    let status = run_fixture(|pipe| {
        pipe.write_all(b"HTTP/1.0 200 OK\r\n\r\n").unwrap();
        let _ = pipe.write_all(&vec![b' '; MAX_BODY_BYTES + 1]);
    });
    assert_eq!(status, too_large);

    let status = run_fixture(|pipe| {
        let body = json!({"connections": vec![json!({}); MAX_CONNECTIONS + 1]}).to_string();
        write!(
            pipe,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    assert_eq!(status, too_large);
}

#[test]
fn maps_redirects_and_authentication_failures() {
    for (status, expected) in [
        (302, unavailable(TraceUnavailable::RedirectBlocked)),
        (401, unavailable(TraceUnavailable::Unauthorized)),
        (404, TraceStatus::Unsupported),
        (500, unavailable(TraceUnavailable::HttpStatus(500))),
    ] {
        assert_eq!(
            run_fixture(move |pipe| {
                write!(pipe, "HTTP/1.1 {status} Test\r\nContent-Length: 0\r\n\r\n").unwrap();
            }),
            expected
        );
    }
}

#[test]
fn cancels_a_pending_read_and_reaps_the_operation() {
    let cancel = TraceCancellation::default();
    let trigger = cancel.clone();
    let (release, hold) = mpsc::channel();
    let (cancelled_at, when) = mpsc::channel();
    let (endpoint, server) = mock(None, move |pipe| {
        pipe.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{")
            .unwrap();
        thread::sleep(Duration::from_millis(60));
        cancelled_at.send(Instant::now()).unwrap();
        trigger.cancel();
        let _ = hold.recv_timeout(Duration::from_secs(4));
    });
    let result = trace_connection(&endpoint, live_request(), &cancel);
    let after = Instant::now();
    let when = when.recv_timeout(Duration::from_secs(1)).unwrap();
    release.send(()).unwrap();
    server.join().unwrap();
    assert!(after.duration_since(when) < Duration::from_millis(250));
    assert_eq!(result.status, TraceStatus::Cancelled);
    assert_eq!(result.request_id, 42);
    assert!(result.evidence.is_none());
}

#[test]
fn times_out_a_pending_read_and_reaps_the_operation() {
    let (release, hold) = mpsc::channel();
    let (endpoint, server) = mock(None, move |pipe| {
        pipe.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{")
            .unwrap();
        let _ = hold.recv_timeout(Duration::from_secs(4));
    });
    let start = Instant::now();
    let result = trace_connection(&endpoint, live_request(), &TraceCancellation::default());
    let duration = start.elapsed();
    release.send(()).unwrap();
    server.join().unwrap();
    assert!(duration >= REQUEST_TIMEOUT && duration < REQUEST_TIMEOUT + Duration::from_millis(750));
    assert_eq!(result.status, unavailable(TraceUnavailable::TimedOut));
}

#[test]
fn validates_and_redacts_named_pipe_endpoints() {
    for path in [
        r"\\some-host\pipe\name",
        r"\\localhost\pipe\name",
        r"\\?\pipe\name",
        r"\\.\C:\name",
        r"C:\pipe\name",
        r"\\.\pipe\",
        r"\\.\pipe\..",
        r"\\.\pipe\.",
        r"\\.\pipe\folder\..\name",
        r"\\.\pipe\folder/name",
        r"\\.\pipe\name:stream",
        "\\\\.\\pipe\\name\0suffix",
        "\\\\.\\pipe\\name\n",
    ] {
        assert_eq!(
            ControllerEndpoint::from_named_pipe(path, None).unwrap_err(),
            ControllerConfigError::InvalidAddress
        );
    }
    assert!(
        ControllerEndpoint::from_named_pipe(format!(r"\\.\pipe\{}", "x".repeat(249)), None)
            .is_err()
    );
    assert_eq!(
        ControllerEndpoint::from_named_pipe(r"\\.\pipe\test", Some("x\r\nHeader: test".into()))
            .unwrap_err(),
        ControllerConfigError::InvalidSecret
    );
    let endpoint = ControllerEndpoint::from_named_pipe(
        r"\\.\PIPE\private-test-name",
        Some("private-test-secret".into()),
    )
    .unwrap();
    let debug = format!("{endpoint:?}");
    assert!(!debug.contains("private-test-name"));
    assert!(!debug.contains("private-test-secret"));
}

#[test]
fn loads_only_controller_settings_from_yaml() {
    let yaml = br#"external-controller: '127.0.0.1:9090'
external-controller-pipe: &controller "\\\\.\\pipe\\NetFacetTest"
secret: 'test#secret'
unrelated: [*controller, {external-controller-pipe: other}]
"#;
    let endpoint = controller_config::parse(&yaml[..]).unwrap();
    assert!(matches!(endpoint.address, ControllerAddress::NamedPipe(_)));
    assert!(endpoint.secret.is_none());
    for (yaml, expected) in [
        (
            "{external-controller: 'localhost:9090', secret: null}",
            "127.0.0.1:9090",
        ),
        ("external-controller: '0.0.0.0:9080'", "127.0.0.1:9080"),
        ("external-controller: '[::]:9080'", "[::1]:9080"),
        ("external-controller: ':9091'", "127.0.0.1:9091"),
    ] {
        let endpoint = controller_config::parse(yaml.as_bytes()).unwrap();
        assert!(
            matches!(endpoint.address, ControllerAddress::Tcp(address) if address == expected.parse().unwrap())
        );
        assert!(endpoint.secret.is_none());
    }
}

#[test]
fn rejects_invalid_or_ambiguous_config_files_without_connecting() {
    for yaml in [
        "external-controller: '192.0.2.1:9090'",
        "external-controller: [127.0.0.1:9090]",
        "external-controller: '127.0.0.1:0'",
        "external-controller: ''\nexternal-controller-pipe: ''\nsecret: ''",
        "external-controller: 127.0.0.1:9090\nexternal-controller: 127.0.0.1:9091",
        "external-controller: 127.0.0.1:9090\nsecret: {a: b}",
        "external-controller: 127.0.0.1:9090\nsecret: |\n  first\n  second\n",
        "external-controller: 127.0.0.1:9090\n---\nexternal-controller: 127.0.0.1:9091",
        "proxies: [{external-controller: '127.0.0.1:9090'}]",
    ] {
        assert!(controller_config::parse(yaml.as_bytes()).is_none());
    }
    let oversized = vec![b' '; 4 * 1024 * 1024 + 1];
    assert!(controller_config::parse(&oversized[..]).is_none());
    assert!(detect_controller_from_config(Path::new(r"\\server\share\config.yaml")).is_none());
    assert!(detect_controller_from_config(Path::new(r"\\.\pipe\config.yaml")).is_none());
}
