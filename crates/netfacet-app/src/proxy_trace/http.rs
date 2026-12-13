use std::{
    io::{ErrorKind, Read, Write},
    net::{SocketAddr, TcpStream},
    time::Instant,
};

use netfacet_protocol::ProcessKey;

use super::{
    CANCEL_POLL, ControllerSnapshot, TraceCancellation, TraceStatus, TraceUnavailable,
    check_deadline, http_response, owner, unavailable,
};

pub(super) fn get_connections(
    address: SocketAddr,
    secret: Option<&str>,
    process: Option<ProcessKey>,
    cancel: &TraceCancellation,
    deadline: Instant,
) -> Result<ControllerSnapshot, TraceStatus> {
    check_deadline(cancel, deadline)?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    let mut socket = TcpStream::connect_timeout(&address, remaining).map_err(|error| {
        if error.kind() == ErrorKind::TimedOut {
            unavailable(TraceUnavailable::TimedOut)
        } else {
            unavailable(TraceUnavailable::ConnectionFailed)
        }
    })?;
    // Check the connected socket itself before sending any HTTP headers.
    if let Some(process) = process {
        let owner_matches = socket
            .local_addr()
            .ok()
            .zip(socket.peer_addr().ok())
            .filter(|(_, server)| *server == address)
            .and_then(|(client, server)| owner::tcp_pid(client, server))
            .is_some_and(|pid| owner::matches_process(pid, process));
        if !owner_matches {
            return Err(TraceStatus::NoMatch);
        }
    }
    let connection_failed = unavailable(TraceUnavailable::ConnectionFailed);
    socket
        .set_read_timeout(Some(CANCEL_POLL))
        .and_then(|()| socket.set_write_timeout(Some(CANCEL_POLL)))
        .map_err(|_| connection_failed)?;

    let request = connections_request(&address.to_string(), secret);
    let mut pending = request.as_bytes();
    while !pending.is_empty() {
        let written = transfer(cancel, deadline, || socket.write(pending))?;
        if written == 0 {
            return Err(connection_failed);
        }
        pending = &pending[written..];
    }
    let (body, at_ms) =
        http_response::read(|buffer| transfer(cancel, deadline, || socket.read(buffer)))?;
    Ok(ControllerSnapshot {
        body,
        at_ms,
        owner_matches: process.is_some(),
    })
}

pub(super) fn connections_request(host: &str, secret: Option<&str>) -> String {
    let mut request = format!("GET /connections HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n");
    if let Some(secret) = secret {
        request.push_str("Authorization: Bearer ");
        request.push_str(secret);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    request
}

fn transfer(
    cancel: &TraceCancellation,
    deadline: Instant,
    mut operation: impl FnMut() -> std::io::Result<usize>,
) -> Result<usize, TraceStatus> {
    loop {
        check_deadline(cancel, deadline)?;
        match operation() {
            Ok(count) => return Ok(count),
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) => {}
            Err(_) => return Err(unavailable(TraceUnavailable::ConnectionFailed)),
        }
    }
}
