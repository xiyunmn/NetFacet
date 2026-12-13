use crate::{
    framing, live,
    runtime::Shared,
    security::{self, ClientIdentity, Descriptor},
    win::*,
};
use netfacet_protocol::*;
use std::{
    collections::{HashMap, HashSet},
    io,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::*,
        Storage::FileSystem::*,
        System::{IO::*, Pipes::*, Threading::*},
    },
    core::Result,
};

pub const NAME: &str = "\\\\.\\pipe\\NetFacet";
const MAX_CONNECTIONS: u32 = 16;
static CONNECTION: AtomicU64 = AtomicU64::new(1);

fn instance(first: bool) -> Result<Handle> {
    let sd = Descriptor::new(security::PIPE_SDDL)?;
    let sa = sd.attributes();
    let name = wide(NAME);
    let flags = PIPE_ACCESS_DUPLEX
        | FILE_FLAG_OVERLAPPED
        | if first {
            FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            FILE_FLAGS_AND_ATTRIBUTES(0)
        };
    let h = unsafe {
        CreateNamedPipeW(
            pcw(&name),
            flags,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            MAX_CONNECTIONS,
            64 * 1024,
            64 * 1024,
            0,
            Some(&sa),
        )
    };
    if h.is_invalid() {
        return Err(windows::core::Error::from_thread());
    }
    Ok(Handle(h))
}
fn event() -> Result<Handle> {
    Ok(Handle(unsafe { CreateEventW(None, true, false, None)? }))
}
fn complete(handle: HANDLE, overlapped: &mut OVERLAPPED, timeout: Duration) -> io::Result<u32> {
    let mut transferred = 0;
    match unsafe {
        GetOverlappedResultEx(
            handle,
            overlapped,
            &mut transferred,
            timeout.as_millis().min(u32::MAX as u128) as u32,
            false,
        )
    } {
        Ok(()) => Ok(transferred),
        Err(e) => {
            // OVERLAPPED and its buffer stay alive until cancelled I/O has actually completed.
            unsafe {
                let _ = CancelIoEx(handle, Some(overlapped));
                let _ = GetOverlappedResult(handle, overlapped, &mut transferred, true);
            }
            if e.code().0 & 0xffff == WAIT_TIMEOUT.0 as i32 {
                Err(io::Error::new(io::ErrorKind::TimedOut, "Pipe I/O deadline"))
            } else {
                Err(io_error(e))
            }
        }
    }
}
fn read_part(handle: HANDLE, buffer: &mut [u8], timeout: Duration) -> io::Result<usize> {
    let event = event().map_err(io_error)?;
    let mut ov = OVERLAPPED {
        hEvent: event.0,
        ..Default::default()
    };
    let mut bytes = 0;
    match unsafe { ReadFile(handle, Some(buffer), Some(&mut bytes), Some(&mut ov)) } {
        Ok(()) => Ok(bytes as usize),
        Err(e) if e.code().0 & 0xffff == ERROR_IO_PENDING.0 as i32 => {
            complete(handle, &mut ov, timeout).map(|n| n as usize)
        }
        Err(e) => Err(io_error(e)),
    }
}
fn read_exact(handle: HANDLE, mut buffer: &mut [u8], deadline: Instant) -> io::Result<()> {
    while !buffer.is_empty() {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "Half-frame deadline"))?;
        let n = read_part(handle, buffer, remaining)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buffer = &mut buffer[n..];
    }
    Ok(())
}
// While idle, a completed dispatch can interrupt the first-byte wait. Once a
// frame starts, its remaining reads keep the usual half-frame deadline.
fn read_header_byte(handle: HANDLE, byte: &mut [u8], response_ready: HANDLE) -> io::Result<usize> {
    let ready = event().map_err(io_error)?;
    let mut ov = OVERLAPPED {
        hEvent: ready.0,
        ..Default::default()
    };
    let mut bytes = 0;
    match unsafe { ReadFile(handle, Some(byte), Some(&mut bytes), Some(&mut ov)) } {
        Ok(()) => return Ok(bytes as usize),
        Err(e) if e.code().0 & 0xffff == ERROR_IO_PENDING.0 as i32 => {}
        Err(e) => return Err(io_error(e)),
    }
    let wait = unsafe { WaitForMultipleObjects(&[ready.0, response_ready], false, 50) };
    let wait_error = (wait == WAIT_FAILED).then(windows::core::Error::from_thread);
    if wait != WAIT_OBJECT_0 {
        // Cancellation can race a client write. Harvest the operation, including
        // any byte Windows has already read, before returning to the response loop.
        unsafe {
            let _ = CancelIoEx(handle, Some(&ov));
        }
    }
    let result = unsafe { GetOverlappedResult(handle, &ov, &mut bytes, true) };
    if let Some(error) = wait_error {
        return Err(io_error(error));
    }
    match result {
        Ok(()) => Ok(bytes as usize),
        Err(e)
            if e.code().0 & 0xffff == ERROR_OPERATION_ABORTED.0 as i32
                && wait != WAIT_OBJECT_0 =>
        {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Pipe idle wait interrupted",
            ))
        }
        Err(e) => Err(io_error(e)),
    }
}
fn read_frame(handle: HANDLE, first: bool, response_ready: HANDLE) -> io::Result<Option<Vec<u8>>> {
    let mut header = [0u8; 4];
    let start = Instant::now();
    let first_byte = if first {
        read_part(handle, &mut header[..1], Duration::from_secs(5))
    } else {
        read_header_byte(handle, &mut header[..1], response_ready)
    };
    match first_byte {
        Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::TimedOut && !first => return Ok(None),
        Err(e) => return Err(e),
    }
    let deadline = if first {
        start + Duration::from_secs(5)
    } else {
        Instant::now() + Duration::from_secs(10)
    };
    read_exact(handle, &mut header[1..], deadline)?;
    let length = framing::payload_length(header)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Invalid frame length"))?;
    let mut payload = vec![0; length];
    read_exact(handle, &mut payload, deadline)?;
    Ok(Some(payload))
}
fn write_frame(handle: HANDLE, frame: &[u8]) -> io::Result<()> {
    write_frame_until(handle, frame, Instant::now() + Duration::from_secs(10))
}
fn write_frame_until(handle: HANDLE, mut frame: &[u8], deadline: Instant) -> io::Result<()> {
    while !frame.is_empty() {
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "Slow pipe reader"));
        }
        let event = event().map_err(io_error)?;
        let mut ov = OVERLAPPED {
            hEvent: event.0,
            ..Default::default()
        };
        let mut n = 0;
        match unsafe { WriteFile(handle, Some(frame), Some(&mut n), Some(&mut ov)) } {
            Ok(()) => {}
            Err(e) if e.code().0 & 0xffff == ERROR_IO_PENDING.0 as i32 => {
                n = complete(
                    handle,
                    &mut ov,
                    // Even if the deadline elapsed during submission, complete(0) must
                    // cancel and reap pending I/O before ov and frame leave this scope.
                    deadline.saturating_duration_since(Instant::now()),
                )?;
            }
            Err(e) => return Err(io_error(e)),
        }
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        frame = &frame[n as usize..];
    }
    Ok(())
}

#[cfg(test)]
mod write_tests {
    use super::*;

    #[test]
    fn expired_write_deadline_does_not_submit_io() {
        let error = write_frame_until(INVALID_HANDLE_VALUE, &[1], Instant::now()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    fn pipe_pair() -> (Handle, Handle) {
        let name = wide(&format!(
            "\\\\.\\pipe\\NetFacet-write-test-{}-{}",
            std::process::id(),
            CONNECTION.fetch_add(1, Ordering::Relaxed)
        ));
        let server = Handle(unsafe {
            CreateNamedPipeW(
                pcw(&name),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                4096,
                4096,
                0,
                None,
            )
        });
        assert!(!server.0.is_invalid());
        let client = Handle(unsafe {
            CreateFileW(
                pcw(&name),
                security::CLIENT_ACCESS,
                FILE_SHARE_MODE(0),
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            )
            .unwrap()
        });
        (server, client)
    }

    #[test]
    fn stalled_write_timeout_reaps_pending_io() {
        let (server, _client) = pipe_pair();
        // The client deliberately never reads.
        let payload = vec![0u8; 1024 * 1024];
        let error = write_frame_until(
            server.0,
            &payload,
            Instant::now() + Duration::from_millis(20),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        // No submitted operation may outlive the local OVERLAPPED or borrowed payload.
        let cancel = unsafe { CancelIoEx(server.0, None) }.unwrap_err();
        assert_eq!(cancel.code().0 & 0xffff, ERROR_NOT_FOUND.0 as i32);
    }

    #[test]
    fn response_wakeup_reaps_idle_read_and_preserves_incoming_frame() {
        let (server, client) = pipe_pair();
        let ready = Handle(unsafe { CreateEventW(None, false, true, None).unwrap() });
        assert!(read_frame(server.0, false, ready.0).unwrap().is_none());
        assert_eq!(unsafe { WaitForSingleObject(ready.0, 0) }, WAIT_TIMEOUT);
        let cancel = unsafe { CancelIoEx(server.0, None) }.unwrap_err();
        assert_eq!(cancel.code().0 & 0xffff, ERROR_NOT_FOUND.0 as i32);

        unsafe { SetEvent(ready.0).unwrap() };
        write_frame(client.0, &[3, 0, 0, 0, 1, 2, 3]).unwrap();
        assert_eq!(
            read_frame(server.0, false, ready.0).unwrap(),
            Some(vec![1, 2, 3]),
        );
    }
}
pub struct Server {
    first: Option<Handle>,
    trusted_app: PathBuf,
}
impl Server {
    pub fn new(trusted_app: PathBuf) -> Result<Self> {
        Ok(Self {
            first: Some(instance(true)?),
            trusted_app,
        })
    }
    pub fn run(&mut self, shared: Arc<Shared>) -> Result<()> {
        let mut clients = Vec::<std::thread::JoinHandle<()>>::new();
        let mut listener = self.first.take().expect("first pipe instance");
        while !shared.stop.load(Ordering::Acquire) {
            let connected = event()?;
            let mut ov = OVERLAPPED {
                hEvent: connected.0,
                ..Default::default()
            };
            match unsafe { ConnectNamedPipe(listener.0, Some(&mut ov)) } {
                Ok(()) => {}
                Err(e) if e.code().0 & 0xffff == ERROR_PIPE_CONNECTED.0 as i32 => {}
                Err(e) if e.code().0 & 0xffff == ERROR_IO_PENDING.0 as i32 => loop {
                    let wait = unsafe { WaitForSingleObject(connected.0, 100) };
                    if wait == WAIT_OBJECT_0 {
                        let mut n = 0;
                        unsafe {
                            GetOverlappedResult(listener.0, &ov, &mut n, false)?;
                        }
                        break;
                    }
                    if shared.stop.load(Ordering::Acquire) {
                        unsafe {
                            let _ = CancelIoEx(listener.0, Some(&ov));
                            let mut n = 0;
                            let _ = GetOverlappedResult(listener.0, &ov, &mut n, true);
                        }
                        break;
                    }
                },
                Err(e) => return Err(e),
            }
            if shared.stop.load(Ordering::Acquire) {
                break;
            }
            clients.retain(|t| !t.is_finished());
            if clients.len() >= (MAX_CONNECTIONS as usize - 2) {
                unsafe {
                    let _ = DisconnectNamedPipe(listener.0);
                }
                continue;
            }
            // Keep an owned server instance alive throughout replacement to prevent pipe-name squatting.
            let next = instance(false)?;
            let handle = std::mem::replace(&mut listener, next);
            let trusted = self.trusted_app.clone();
            let s = shared.clone();
            clients.retain(|t| !t.is_finished());
            clients.push(std::thread::spawn(move || {
                let owner = CONNECTION.fetch_add(1, Ordering::Relaxed);
                if let Err(e) = client(&handle, &trusted, &s, owner) {
                    crate::service::log(&format!("Pipe connection {owner} closed: {e}"));
                }
                s.release(owner);
                unsafe {
                    let _ = DisconnectNamedPipe(handle.0);
                }
            }));
        }
        for client in clients {
            if client.join().is_err() {
                crate::service::log("Pipe connection thread panicked");
            }
        }
        Ok(())
    }
}
fn respond(
    handle: HANDLE,
    id: u64,
    outcome: std::result::Result<Reply, ApiError>,
) -> io::Result<()> {
    let message = ServerMessage::Response {
        protocol_version: PROTOCOL_VERSION,
        request_id: id,
        outcome: match outcome {
            Ok(reply) => Outcome::Ok(reply),
            Err(e) => Outcome::Error(e),
        },
    };
    let frame = match framing::encode(&message) {
        Ok(frame) => frame,
        Err(e) => framing::encode(&ServerMessage::Response {
            protocol_version: PROTOCOL_VERSION,
            request_id: id,
            outcome: Outcome::Error(e),
        })
        .expect("small response"),
    };
    write_frame(handle, &frame)
}
fn client(
    handle: &Handle,
    trusted: &std::path::Path,
    shared: &Arc<Shared>,
    owner: u64,
) -> io::Result<()> {
    let identity = ClientIdentity::open(handle.0, trusted).map_err(io_error)?;
    std::thread::scope(|scope| {
        let (work_tx, work_rx) =
            mpsc::sync_channel::<(u64, Request, Permissions, crate::storage::RequestControl)>(16);
        let work_rx = Arc::new(Mutex::new(work_rx));
        let (response_tx, response_rx) = mpsc::sync_channel(16);
        let response_ready = Arc::new(Handle(
            unsafe { CreateEventW(None, false, false, None) }.map_err(io_error)?,
        ));
        let mut pending = PendingRequests(HashMap::new());
        for _ in 0..4 {
            let queue = work_rx.clone();
            let responses = response_tx.clone();
            let response_event = response_ready.clone();
            let shared = shared.clone();
            scope.spawn(move || {
                loop {
                    let work = queue.lock().unwrap().recv();
                    let Ok((id, request, permissions, control)) = work else {
                        break;
                    };
                    let result = crate::dispatch::execute(
                        &shared,
                        owner,
                        request,
                        &permissions,
                        control.clone(),
                    );
                    let result = control.check().and_then(|()| result);
                    control.finish();
                    if responses.send((id, result)).is_err() {
                        break;
                    }
                    unsafe {
                        let _ = SetEvent(response_event.0);
                    }
                }
            });
        }
        drop(response_tx);
        let mut watch = false;
        let mut last_notifications = 0;
        let mut notification_reply: Option<(
            u64,
            mpsc::Receiver<std::result::Result<(u64, Option<Id>), ApiError>>,
        )> = None;
        let mut hello = false;
        let mut ids = HashSet::with_capacity(128);
        let mut subscription: Option<Arc<std::sync::Mutex<live::Subscription>>> = None;
        while !shared.stop.load(Ordering::Acquire) {
            while let Ok((id, result)) = response_rx.try_recv() {
                pending.0.remove(&id);
                respond(handle.0, id, result)?;
            }
            if watch {
                if let Some((version, rx)) = &notification_reply {
                    if let Ok(result) = rx.try_recv() {
                        if let Ok((unread_count, last_id)) = result {
                            let frame = framing::encode(&ServerMessage::NotificationsChanged {
                                protocol_version: PROTOCOL_VERSION,
                                unread_count,
                                last_id,
                            })
                            .map_err(|e| io::Error::other(e.message))?;
                            write_frame(handle.0, &frame)?;
                            last_notifications = *version;
                        }
                        notification_reply = None;
                    }
                }
                let version = shared.storage.notification_version.load(Ordering::Acquire);
                if version != last_notifications && notification_reply.is_none() {
                    let (tx, rx) = mpsc::sync_channel(1);
                    if shared
                        .storage
                        .commands
                        .try_send(crate::storage::Command::NotificationSummary(tx))
                        .is_ok()
                    {
                        notification_reply = Some((version, rx));
                    }
                }
            }
            if let Some(sub) = &subscription {
                for _ in 0..8 {
                    let frame = sub.lock().unwrap().pop();
                    let Some(frame) = frame else {
                        break;
                    };
                    write_frame(handle.0, &frame)?;
                }
            }
            let Some(payload) = read_frame(handle.0, !hello, response_ready.0)? else {
                continue;
            };
            let message = match framing::decode(&payload) {
                Ok(m) => m,
                Err(e) => {
                    // Syntactically valid envelopes retain their request ID; invalid wire shells close.
                    let value: serde_json::Value =
                        serde_json::from_slice(&payload).map_err(|_| {
                            io::Error::new(io::ErrorKind::InvalidData, "Malformed JSON")
                        })?;
                    let Some(id) = value.get("request_id").and_then(|v| v.as_u64()) else {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "Missing request ID",
                        ));
                    };
                    respond(handle.0, id, Err(e))?;
                    if !hello {
                        return Ok(());
                    }
                    continue;
                }
            };
            // Retain every ID within a session; bounded sessions require reconnect after 65536 requests.
            if ids.len() >= 65536 {
                respond(
                    handle.0,
                    message.request_id,
                    Err(framing::error(
                        ErrorCode::Busy,
                        "Request ID history is full; reconnect",
                    )),
                )?;
                return Ok(());
            }
            if !ids.insert(message.request_id) {
                respond(
                    handle.0,
                    message.request_id,
                    Err(framing::error(
                        ErrorCode::InvalidArgument,
                        "Duplicate request ID",
                    )),
                )?;
                continue;
            }
            let permissions = identity.permissions(handle.0).map_err(io_error)?;
            if !hello && !matches!(message.request, Request::Hello { .. }) {
                respond(
                    handle.0,
                    message.request_id,
                    Err(framing::error(
                        ErrorCode::InvalidArgument,
                        "First request must be hello",
                    )),
                )?;
                return Ok(());
            }
            if let Err(e) = crate::dispatch::authorize(&message.request, &permissions) {
                respond(handle.0, message.request_id, Err(e))?;
                continue;
            }
            match message.request {
                Request::Cancel { request_id } => {
                    let result = pending
                        .0
                        .get(&request_id)
                        .ok_or_else(|| {
                            framing::error(
                                ErrorCode::NotFound,
                                "No pending request owned by this connection",
                            )
                        })
                        .and_then(|c| c.cancel())
                        .map(|()| Reply::Ack);
                    respond(handle.0, message.request_id, result)?;
                }
                Request::NotificationsWatch { enabled } => {
                    watch = enabled;
                    last_notifications = 0;
                    notification_reply = None;
                    respond(handle.0, message.request_id, Ok(Reply::Ack))?;
                }
                Request::Hello { .. } if hello => respond(
                    handle.0,
                    message.request_id,
                    Err(framing::error(
                        ErrorCode::Conflict,
                        "Hello has already completed",
                    )),
                )?,
                Request::LiveSubscribe(query) => {
                    if subscription.is_some() {
                        respond(
                            handle.0,
                            message.request_id,
                            Err(framing::error(
                                ErrorCode::Conflict,
                                "Unsubscribe before changing live filters",
                            )),
                        )?;
                        continue;
                    }
                    if let Err(e) = shared.validate_networks(&query.traffic) {
                        respond(handle.0, message.request_id, Err(e))?;
                        continue;
                    }
                    let ring = shared.ring.lock().unwrap();
                    let epoch = shared.epoch();
                    let rules_guard = shared.rules.read().unwrap();
                    let rules = rules_guard.clone();
                    let id = shared.next_subscription.fetch_add(1, Ordering::Relaxed);
                    let now = now_ms();
                    let cutoff = now - i64::from(query.window_seconds) * 1000;
                    let snapshot = ring.snapshot_detailed_between(cutoff, now);
                    let next = ring.latest().map_or(1, |s| s.seq + 1);
                    let sub = Arc::new(std::sync::Mutex::new(live::Subscription::new(
                        id,
                        query.clone(),
                        rules.revision(),
                        epoch.clone(),
                    )));
                    sub.lock().unwrap().after_bootstrap(next);
                    shared
                        .subscribers
                        .lock()
                        .unwrap()
                        .insert(owner, sub.clone());
                    drop(rules_guard);
                    // Bootstrap is a fixed Arc snapshot; newly published frames enter the bounded live queue.
                    let accepted = LiveAccepted {
                        subscription_id: id,
                        stream_epoch: epoch.clone(),
                        next_seq: next,
                        sample_interval_ms: shared
                            .settings
                            .read()
                            .unwrap()
                            .collection
                            .sample_interval_ms,
                        retained_from_ms: ring.retained_from_ms().unwrap_or(now),
                        rule_revision: rules.revision(),
                    };
                    drop(ring);
                    respond(handle.0, message.request_id, Ok(Reply::Live(accepted)))?;
                    // Bound each bootstrap block by encoded size; only one block is resident on the wire.
                    let mut chunk = Vec::new();
                    let mut bytes = 0;
                    let bootstrap_deadline = Instant::now() + Duration::from_secs(10);
                    for (sample, dimensions) in snapshot {
                        if Instant::now() >= bootstrap_deadline {
                            return Err(io::Error::new(
                                io::ErrorKind::TimedOut,
                                "Live bootstrap deadline exceeded",
                            ));
                        }
                        if !sub.lock().unwrap().active || shared.stop.load(Ordering::Acquire) {
                            break;
                        }
                        let sample = live::filter_sample(&sample, &dimensions, &query, &rules);
                        let size = serde_json::to_vec(&sample).map_err(io::Error::other)?.len();
                        if size > MAX_FRAME_BYTES as usize / 2 {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "Live sample exceeds bootstrap block limit",
                            ));
                        }
                        if !chunk.is_empty() && bytes + size > 512 * 1024 {
                            send_live(
                                handle.0,
                                id,
                                &epoch,
                                LiveEvent::Bootstrap {
                                    samples: std::mem::take(&mut chunk),
                                    complete: false,
                                },
                                bootstrap_deadline,
                            )?;
                            bytes = 0;
                        }
                        bytes += size;
                        chunk.push(sample);
                    }
                    if sub.lock().unwrap().active {
                        send_live(
                            handle.0,
                            id,
                            &epoch,
                            LiveEvent::Bootstrap {
                                samples: chunk,
                                complete: true,
                            },
                            bootstrap_deadline,
                        )?;
                    }
                    subscription = Some(sub);
                }
                Request::LiveUnsubscribe { subscription_id } => {
                    let current = subscription
                        .as_ref()
                        .is_some_and(|s| s.lock().unwrap().id == subscription_id);
                    if current {
                        shared.subscribers.lock().unwrap().remove(&owner);
                        subscription = None;
                        respond(handle.0, message.request_id, Ok(Reply::Ack))?;
                    } else {
                        respond(
                            handle.0,
                            message.request_id,
                            Err(framing::error(
                                ErrorCode::NotFound,
                                "Subscription is not owned by this connection",
                            )),
                        )?;
                    }
                }
                request => {
                    if matches!(request, Request::Hello { .. }) {
                        let result = crate::dispatch::execute(
                            shared,
                            owner,
                            request,
                            &permissions,
                            Default::default(),
                        );
                        if result.is_ok() {
                            hello = true;
                        }
                        respond(handle.0, message.request_id, result)?;
                    } else if pending.0.len() >= 16 {
                        respond(
                            handle.0,
                            message.request_id,
                            Err(framing::error(
                                ErrorCode::Busy,
                                "At most sixteen unfinished requests per connection",
                            )),
                        )?;
                    } else {
                        let mut control = crate::storage::RequestControl::default();
                        control.epoch = Some(shared.epoch());
                        match work_tx.try_send((
                            message.request_id,
                            request,
                            permissions,
                            control.clone(),
                        )) {
                            Ok(()) => {
                                pending.0.insert(message.request_id, control);
                            }
                            Err(_) => respond(
                                handle.0,
                                message.request_id,
                                Err(framing::error(
                                    ErrorCode::Busy,
                                    "Connection request queue full",
                                )),
                            )?,
                        }
                    }
                }
            }
        }
        Ok(())
    })
}
struct PendingRequests(HashMap<u64, crate::storage::RequestControl>);
impl Drop for PendingRequests {
    fn drop(&mut self) {
        for control in self.0.values() {
            let _ = control.cancel();
        }
    }
}
fn send_live(
    handle: HANDLE,
    id: u64,
    epoch: &str,
    event: LiveEvent,
    deadline: Instant,
) -> io::Result<()> {
    let frame = framing::encode(&ServerMessage::Live {
        protocol_version: PROTOCOL_VERSION,
        subscription_id: id,
        stream_epoch: epoch.into(),
        event,
    })
    .map_err(|e| io::Error::other(e.message))?;
    write_frame_until(handle, &frame, deadline)
}
