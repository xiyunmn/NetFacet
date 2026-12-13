//! On-demand controller evidence for a connection already observed by NetFacet.

use std::{
    fmt,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV6},
    str::FromStr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use jiff::Timestamp;
use netfacet_protocol::{ProcessKey, Transport};
use serde::{Deserialize, Deserializer, de};

#[cfg(windows)]
mod controller_config;
#[cfg(windows)]
mod http;
#[cfg(windows)]
mod http_response;
#[cfg(windows)]
mod owner;
#[cfg(windows)]
mod pipe;
#[cfg(test)]
mod tests;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_SNAPSHOT_AGE_MS: i64 = 2500;
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_HEADER_BYTES: usize = 32 * 1024;
const MAX_CONNECTIONS: usize = 8192;
const CANCEL_POLL: Duration = Duration::from_millis(25);
const PIPE_PREFIX: &str = r"\\.\pipe\";

/// A user-selected local Clash-compatible controller. The secret stays in memory.
#[derive(Clone)]
pub struct ControllerEndpoint {
    address: ControllerAddress,
    secret: Option<String>,
    expected_process: Option<ProcessKey>,
}

#[derive(Clone)]
enum ControllerAddress {
    Tcp(SocketAddr),
    NamedPipe(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControllerConfigError {
    InvalidAddress,
    InvalidSecret,
}

impl ControllerEndpoint {
    pub fn new(address: SocketAddr, secret: Option<String>) -> Result<Self, ControllerConfigError> {
        if !address.ip().is_loopback()
            || address.port() == 0
            || matches!(address, SocketAddr::V6(addr) if addr.scope_id() != 0 || addr.flowinfo() != 0)
        {
            return Err(ControllerConfigError::InvalidAddress);
        }
        Self::with_secret(ControllerAddress::Tcp(address), secret)
    }

    /// Only paths in the local Windows named-pipe namespace are accepted.
    pub fn from_named_pipe(
        path: impl Into<String>,
        secret: Option<String>,
    ) -> Result<Self, ControllerConfigError> {
        let path = path.into();
        let name = path
            .get(..PIPE_PREFIX.len())
            .filter(|prefix| prefix.eq_ignore_ascii_case(PIPE_PREFIX))
            .map(|_| &path[PIPE_PREFIX.len()..])
            .ok_or(ControllerConfigError::InvalidAddress)?;
        if name.is_empty()
            || matches!(name, "." | "..")
            || name.trim() != name
            || path.encode_utf16().count() > 256
            || name
                .chars()
                .any(|ch| ch.is_control() || r#"\/:<>"|?*"#.contains(ch))
        {
            return Err(ControllerConfigError::InvalidAddress);
        }
        Self::with_secret(ControllerAddress::NamedPipe(path), secret)
    }

    /// Bind the endpoint for one trace to the proxy process observed by NetFacet.
    /// The controller connection's Windows owner is checked during the request.
    pub fn with_expected_process(mut self, process: ProcessKey) -> Self {
        self.expected_process = Some(process);
        self
    }

    fn with_secret(
        address: ControllerAddress,
        secret: Option<String>,
    ) -> Result<Self, ControllerConfigError> {
        let secret = secret.filter(|secret| !secret.is_empty());
        if secret.as_ref().is_some_and(|secret| {
            secret.len() > 4096
                || secret.trim() != secret
                || !secret
                    .bytes()
                    .all(|byte| byte.is_ascii_graphic() || byte == b' ')
        }) {
            return Err(ControllerConfigError::InvalidSecret);
        }
        Ok(Self {
            address,
            secret,
            expected_process: None,
        })
    }
}

impl fmt::Debug for ControllerEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("ControllerEndpoint");
        match &self.address {
            ControllerAddress::Tcp(address) => debug.field("address", address),
            ControllerAddress::NamedPipe(_) => debug.field("transport", &"local named pipe"),
        };
        debug.finish_non_exhaustive()
    }
}

/// Read the current user's known FlClash configuration on demand, without connecting.
pub fn detect_flclash_controller() -> Option<ControllerEndpoint> {
    #[cfg(windows)]
    {
        let root = std::path::PathBuf::from(std::env::var_os("APPDATA")?);
        controller_config::detect_flclash(&root.join("com.follow").join("clash"))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Read controller settings from a local Clash-compatible YAML or sing-box JSON configuration.
/// Call on a background executor. Discovery does not open the controller.
pub fn detect_controller_from_config(path: &std::path::Path) -> Option<ControllerEndpoint> {
    #[cfg(windows)]
    {
        controller_config::detect(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TracePeer {
    /// The system independently confirmed the peer of the source TCP socket.
    LocalProxy(SocketAddr),
    /// The controller must also report this exact destination for a match.
    Destination(SocketAddr),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TraceRequest {
    pub request_id: u64,
    pub source: SocketAddr,
    pub transport: Transport,
    /// First observation of the selected connection in this service epoch.
    pub observed_from_ms: i64,
    /// Timestamp of the live system snapshot that confirmed the connection.
    pub snapshot_at_ms: i64,
    pub peer: TracePeer,
}

#[derive(Clone, Default)]
pub struct TraceCancellation(Arc<AtomicBool>);

impl TraceCancellation {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraceSource {
    ClashController,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraceUnavailable {
    ConnectionFailed,
    Unauthorized,
    RedirectBlocked,
    TimedOut,
    ResponseTooLarge,
    InvalidResponse,
    HttpStatus(u16),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraceStatus {
    Matched,
    NoMatch,
    Ambiguous,
    Unsupported,
    StaleSnapshot,
    Cancelled,
    Unavailable(TraceUnavailable),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceTarget {
    pub domain: Option<String>,
    pub ip: Option<IpAddr>,
    pub port: Option<u16>,
}

/// What the selected controller reported. The system socket endpoints remain separate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceEvidence {
    /// Time the response headers for the controller snapshot were received.
    pub snapshot_at_ms: i64,
    /// Time the controller started tracking this record.
    pub started_at_ms: i64,
    pub target: TraceTarget,
    pub rule: Option<String>,
    pub rule_payload: Option<String>,
    /// Labels in the controller's original order, which may include selector groups.
    pub chains: Vec<String>,
    pub source_process: Option<String>,
    pub source_process_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceResult {
    pub request_id: u64,
    pub source: TraceSource,
    pub status: TraceStatus,
    pub evidence: Option<TraceEvidence>,
}

/// Run on a background executor. Compare the returned ID and current selection before applying it.
pub fn trace_connection(
    endpoint: &ControllerEndpoint,
    request: TraceRequest,
    cancel: &TraceCancellation,
) -> TraceResult {
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let outcome = trace(endpoint, request, cancel, deadline);
    let (status, evidence) = if cancel.is_cancelled() {
        (TraceStatus::Cancelled, None)
    } else {
        match outcome {
            Ok(evidence) => (TraceStatus::Matched, Some(evidence)),
            Err(status) => (status, None),
        }
    };
    TraceResult {
        request_id: request.request_id,
        source: TraceSource::ClashController,
        status,
        evidence,
    }
}

#[cfg(windows)]
fn trace(
    endpoint: &ControllerEndpoint,
    request: TraceRequest,
    cancel: &TraceCancellation,
    deadline: Instant,
) -> Result<TraceEvidence, TraceStatus> {
    check_deadline(cancel, deadline)?;
    request.check_snapshot()?;
    let snapshot = endpoint.get_connections(cancel, deadline)?;
    let result = match_snapshot(
        &snapshot.body,
        request,
        snapshot.at_ms,
        snapshot.owner_matches,
    );
    check_deadline(cancel, deadline)?;
    request.check_snapshot()?;
    result
}

#[cfg(windows)]
struct ControllerSnapshot {
    body: Vec<u8>,
    at_ms: i64,
    owner_matches: bool,
}

#[cfg(windows)]
impl ControllerEndpoint {
    fn get_connections(
        &self,
        cancel: &TraceCancellation,
        deadline: Instant,
    ) -> Result<ControllerSnapshot, TraceStatus> {
        let secret = self.secret.as_deref();
        let process = self.expected_process;
        match &self.address {
            ControllerAddress::Tcp(address) => {
                http::get_connections(*address, secret, process, cancel, deadline)
            }
            ControllerAddress::NamedPipe(path) => {
                pipe::get_connections(path, secret, process, cancel, deadline)
            }
        }
    }
}

#[cfg(windows)]
fn check_http_status(status: u16) -> Result<(), TraceStatus> {
    match status {
        200 => Ok(()),
        401 | 403 => Err(unavailable(TraceUnavailable::Unauthorized)),
        300..=399 => Err(unavailable(TraceUnavailable::RedirectBlocked)),
        404 | 405 | 501 => Err(TraceStatus::Unsupported),
        100..=599 => Err(unavailable(TraceUnavailable::HttpStatus(status))),
        _ => Err(unavailable(TraceUnavailable::InvalidResponse)),
    }
}

#[cfg(not(windows))]
fn trace(
    _: &ControllerEndpoint,
    _: TraceRequest,
    _: &TraceCancellation,
    _: Instant,
) -> Result<TraceEvidence, TraceStatus> {
    Err(TraceStatus::Unsupported)
}

fn unavailable(reason: TraceUnavailable) -> TraceStatus {
    TraceStatus::Unavailable(reason)
}

fn check_deadline(cancel: &TraceCancellation, deadline: Instant) -> Result<(), TraceStatus> {
    if cancel.is_cancelled() {
        return Err(TraceStatus::Cancelled);
    }
    if Instant::now() >= deadline {
        return Err(unavailable(TraceUnavailable::TimedOut));
    }
    Ok(())
}

impl TraceRequest {
    #[cfg(windows)]
    fn check_snapshot(self) -> Result<(), TraceStatus> {
        self.check_snapshot_at(Timestamp::now().as_millisecond())
    }

    fn check_snapshot_at(self, now: i64) -> Result<(), TraceStatus> {
        if self.observed_from_ms <= 0
            || self.observed_from_ms > self.snapshot_at_ms
            || !(0..=MAX_SNAPSHOT_AGE_MS).contains(&now.saturating_sub(self.snapshot_at_ms))
        {
            return Err(TraceStatus::StaleSnapshot);
        }
        if self.source.port() == 0
            || self.source.ip().is_unspecified()
            || match self.peer {
                TracePeer::LocalProxy(peer) => {
                    self.transport != Transport::Tcp
                        || peer.port() == 0
                        || peer.ip().is_unspecified()
                }
                TracePeer::Destination(peer) => peer.port() == 0 || peer.ip().is_unspecified(),
            }
        {
            return Err(TraceStatus::Unsupported);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Snapshot {
    #[serde(deserialize_with = "Connections::deserialize")]
    connections: Connections,
}

enum Connections {
    Records(Vec<Connection>),
    TooMany,
}

impl<'de> Deserialize<'de> for Connections {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl<'de> de::Visitor<'de> for Visitor {
            type Value = Connections;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a controller connection array or null")
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(Connections::Records(Vec::new()))
            }

            fn visit_some<D: Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                deserializer.deserialize_seq(self)
            }

            fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut records = Vec::new();
                while records.len() < MAX_CONNECTIONS {
                    match seq.next_element()? {
                        Some(record) => records.push(record),
                        None => return Ok(Connections::Records(records)),
                    }
                }
                if seq.next_element::<de::IgnoredAny>()?.is_none() {
                    return Ok(Connections::Records(records));
                }
                // Consume the remaining JSON without allocating additional connection records.
                while seq.next_element::<de::IgnoredAny>()?.is_some() {}
                Ok(Connections::TooMany)
            }
        }

        deserializer.deserialize_option(Visitor)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Connection {
    metadata: Option<Metadata>,
    start: Option<String>,
    chains: Option<Vec<String>>,
    rule: Option<String>,
    rule_payload: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Metadata {
    network: Option<String>,
    #[serde(rename = "sourceIP")]
    source_ip: Option<String>,
    source_port: Option<Port>,
    #[serde(rename = "destinationIP")]
    destination_ip: Option<String>,
    destination_port: Option<Port>,
    asn: Option<serde_json::Value>,
    #[serde(rename = "inboundIP")]
    inbound_ip: Option<String>,
    inbound_port: Option<Port>,
    host: Option<String>,
    process: Option<String>,
    process_path: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Port {
    Number(u16),
    String(String),
}

impl Port {
    fn number(&self) -> Option<u16> {
        match self {
            Self::Number(n) => Some(*n),
            Self::String(s) if s.is_empty() => Some(0),
            Self::String(s) => s.parse().ok(),
        }
    }

    fn value(&self) -> Option<u16> {
        self.number().filter(|&port| port != 0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ScopedIp {
    ip: IpAddr,
    scope: u32,
}

impl ScopedIp {
    fn from_socket(addr: SocketAddr) -> Self {
        match addr {
            SocketAddr::V4(addr) => Self {
                ip: (*addr.ip()).into(),
                scope: 0,
            },
            SocketAddr::V6(addr) => Self::from_v6(addr),
        }
    }

    fn from_v6(addr: SocketAddrV6) -> Self {
        Self {
            ip: addr
                .ip()
                .to_ipv4_mapped()
                .map_or(IpAddr::V6(*addr.ip()), IpAddr::V4),
            scope: addr.scope_id(),
        }
    }

    fn parse(text: Option<&str>) -> Option<Self> {
        let address = Self::parse_address(text?)?;
        (!address.ip.is_unspecified()).then_some(address)
    }

    fn parse_address(text: &str) -> Option<Self> {
        Some(match Ipv4Addr::from_str(text) {
            Ok(ip) => Self {
                ip: ip.into(),
                scope: 0,
            },
            Err(_) => Self::from_v6(format!("[{text}]:0").parse().ok()?),
        })
    }
}

impl Metadata {
    fn destination_address(&self) -> Option<ScopedIp> {
        let text = self.destination_ip.as_deref()?;
        if let Some(ip) = ScopedIp::parse(Some(text)) {
            return Some(ip);
        }
        // Clash-rs appends its separately reported ASN to the display address.
        // Strip only that exact, independently supplied suffix, never arbitrary text.
        let asn = self.asn.as_ref()?.as_str()?;
        let number = asn.strip_prefix("AS")?;
        if !number.bytes().all(|byte| byte.is_ascii_digit()) || number.parse::<u32>().is_err() {
            return None;
        }
        let (address, suffix) = text.strip_suffix(')')?.rsplit_once('(')?;
        (suffix == asn)
            .then(|| ScopedIp::parse(Some(address)))
            .flatten()
    }

    fn matches_source(&self, request: TraceRequest) -> bool {
        let network = match request.transport {
            Transport::Tcp => "tcp",
            Transport::Udp => "udp",
        };
        self.network
            .as_ref()
            .is_some_and(|s| s.eq_ignore_ascii_case(network))
            && self.source_port.as_ref().and_then(Port::value) == Some(request.source.port())
            && ScopedIp::parse(self.source_ip.as_deref())
                == Some(ScopedIp::from_socket(request.source))
    }

    /// `None` means an endpoint needed for correlation could not be verified.
    fn matches_peer(&self, peer: TracePeer, owner_matches: bool) -> Option<bool> {
        let (expected, ip, port, required) = match peer {
            TracePeer::LocalProxy(expected) => {
                let reported_ip = self.inbound_ip.as_deref().filter(|text| !text.is_empty());
                let ip = reported_ip.and_then(ScopedIp::parse_address);
                let port = self.inbound_port.as_ref().and_then(Port::number);
                // A core may omit an inbound field, but malformed data cannot
                // stand in for an omitted field even when the owner is verified.
                let malformed = reported_ip.is_some() && ip.is_none()
                    || self.inbound_port.is_some() && port.is_none();
                (
                    expected,
                    ip.filter(|address| !address.ip.is_unspecified()),
                    port.filter(|&port| port != 0),
                    !owner_matches || malformed,
                )
            }
            TracePeer::Destination(expected) => (
                expected,
                self.destination_address(),
                self.destination_port.as_ref().and_then(Port::value),
                true,
            ),
        };
        if ip.is_some_and(|ip| ip != ScopedIp::from_socket(expected))
            || port.is_some_and(|port| port != expected.port())
        {
            return Some(false);
        }
        if required && (ip.is_none() || port.is_none()) {
            return None;
        }
        Some(true)
    }
}

fn match_snapshot(
    body: &[u8],
    request: TraceRequest,
    snapshot_at_ms: i64,
    owner_matches: bool,
) -> Result<TraceEvidence, TraceStatus> {
    if snapshot_at_ms < request.snapshot_at_ms {
        return Err(TraceStatus::StaleSnapshot);
    }
    let snapshot: Snapshot =
        serde_json::from_slice(body).map_err(|_| unavailable(TraceUnavailable::InvalidResponse))?;
    let Connections::Records(records) = snapshot.connections else {
        return Err(unavailable(TraceUnavailable::ResponseTooLarge));
    };
    let mut candidate = None;
    let mut incomplete = false;
    for record in records {
        let Some(metadata) = record
            .metadata
            .as_ref()
            .filter(|m| m.matches_source(request))
        else {
            continue;
        };
        let peer_matches = metadata.matches_peer(request.peer, owner_matches);
        if peer_matches == Some(false) {
            continue;
        }
        let started = record
            .start
            .as_deref()
            .and_then(|start| start.parse::<Timestamp>().ok())
            .map(|start| start.as_millisecond());
        // The sampler can first discover an already-established connection. Its
        // first-observed timestamp is not the socket's creation time. A record
        // may therefore predate observation, but must exist at the live snapshot.
        if started.is_some_and(|start| start <= 0 || start > request.snapshot_at_ms) {
            continue;
        }
        let (Some(true), Some(started_at_ms)) = (peer_matches, started) else {
            incomplete = true;
            continue;
        };
        if candidate.is_some() {
            return Err(TraceStatus::Ambiguous);
        }
        candidate = Some((record, started_at_ms));
    }

    let (record, started_at_ms) = candidate.ok_or(TraceStatus::NoMatch)?;
    if incomplete {
        return Err(TraceStatus::Ambiguous);
    }
    let metadata = record.metadata.expect("candidate has matching metadata");
    let destination_ip = metadata.destination_address().map(|ip| ip.ip);
    Ok(TraceEvidence {
        snapshot_at_ms,
        started_at_ms,
        target: TraceTarget {
            domain: nonempty(metadata.host),
            ip: destination_ip,
            port: metadata.destination_port.as_ref().and_then(Port::value),
        },
        rule: nonempty(record.rule),
        rule_payload: nonempty(record.rule_payload),
        chains: record.chains.unwrap_or_default(),
        source_process: nonempty(metadata.process),
        source_process_path: nonempty(metadata.process_path),
    })
}

fn nonempty(value: Option<String>) -> Option<String> {
    value.filter(|s| !s.is_empty())
}
