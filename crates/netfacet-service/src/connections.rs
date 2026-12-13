//! Active connection and local-port collection.
//! Live endpoint facts, independent of the process/app traffic aggregation.
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
};

use netfacet_core::detail::matches_network;
use netfacet_protocol::*;

use crate::proxy::{self, Packet, Socket, Transport as WireTransport};
use crate::storage::RequestControl;

pub(crate) mod local_tcp;

const UDP_LIFETIME_MS: i64 = 30_000;
const MAX_CONNECTIONS: usize = 100_000;
const ENDPOINT_MAX_AGE_MS: i64 = 2500;

#[derive(Debug, Clone, Default)]
pub struct EndpointOwner {
    pub process: Option<ProcessKey>,
    pub app_id: Option<Id>,
    pub proxy_core: bool,
    pub capture_disabled: bool,
}

#[derive(Debug, Clone)]
pub struct SystemEndpoint {
    pub pid: u32,
    pub owner: EndpointOwner,
    pub transport: WireTransport,
    pub local: Socket,
    pub remote: Option<Socket>,
    pub local_scope_id: u32,
    pub remote_scope_id: u32,
    pub state: ConnectionState,
}

#[derive(Debug, Clone, Default)]
pub struct EndpointTable {
    pub at_ms: i64,
    pub rows: Vec<SystemEndpoint>,
}

impl EndpointTable {
    /// Reuse this same sampling instant for proxy ownership evidence.
    pub fn proxy_snapshot(
        &self,
        local_addresses: Vec<std::net::IpAddr>,
    ) -> proxy::EndpointSnapshot {
        proxy::EndpointSnapshot {
            at_ms: self.at_ms,
            local_addresses,
            endpoints: self
                .rows
                .iter()
                .map(|e| proxy::Endpoint {
                    process: e.owner.process,
                    transport: e.transport,
                    local: e.local,
                    remote: e.remote,
                    listening: e.state == ConnectionState::Listen
                        || e.transport == WireTransport::Udp,
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct FlowKey {
    pid: u32,
    process: Option<ProcessKey>,
    transport: WireTransport,
    local: Socket,
    remote: Socket,
    local_scope: u32,
    remote_scope: u32,
}

impl SystemEndpoint {
    fn key(&self) -> Option<FlowKey> {
        Some(FlowKey {
            pid: self.pid,
            process: self.owner.process,
            transport: self.transport,
            local: self.local,
            remote: self.remote?,
            local_scope: self.local_scope_id,
            remote_scope: self.remote_scope_id,
        })
    }
}

#[derive(Clone)]
struct Tracked {
    row: ConnectionRow,
    last_seen_ms: i64,
    has_bytes: bool,
    opened_ticks: Option<i64>,
    tcp_accepted: Option<bool>,
    first_data_ticks: Option<i64>,
    networks: HashSet<(Option<Id>, Option<Id>)>,
}

pub struct ConnectionTracker {
    next_id: u64,
    flows: HashMap<FlowKey, Tracked>,
    table: EndpointTable,
    zones: HashMap<FlowKey, Option<FlowKey>>,
    closed: HashMap<FlowKey, i64>,
}
impl Default for ConnectionTracker {
    fn default() -> Self {
        Self {
            next_id: 1,
            flows: HashMap::new(),
            table: EndpointTable::default(),
            zones: HashMap::new(),
            closed: HashMap::new(),
        }
    }
}

impl ConnectionTracker {
    fn insert(
        &mut self,
        key: FlowKey,
        owner: &EndpointOwner,
        state: ConnectionState,
        at: i64,
    ) -> Result<(), ApiError> {
        if self.flows.len() >= MAX_CONNECTIONS {
            return Err(error(
                ErrorCode::ResponseTooLarge,
                "Connection tracker capacity exceeded",
            ));
        }
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| error(ErrorCode::Internal, "Connection id exhausted"))?;
        self.flows.insert(
            key,
            Tracked {
                last_seen_ms: at,
                has_bytes: false,
                opened_ticks: None,
                tcp_accepted: None,
                first_data_ticks: None,
                networks: HashSet::new(),
                row: ConnectionRow {
                    connection_id: id,
                    app_id: owner.app_id,
                    process: key.process,
                    transport: if key.transport == WireTransport::Tcp {
                        Transport::Tcp
                    } else {
                        Transport::Udp
                    },
                    local: endpoint(key.local, key.local_scope),
                    remote: endpoint(key.remote, key.remote_scope),
                    state,
                    adapter_id: None,
                    profile_id: None,
                    observed_from_ms: at,
                    total: Amount {
                        bytes: Bytes::default(),
                        availability: Availability::NoData,
                        quality_flags: 0,
                    },
                    host_label: None,
                },
            },
        );
        Ok(())
    }

    /// Call after a successful all-family TCP/UDP endpoint enumeration. Failure must not
    /// be passed as an empty table: the caller reports SourceUnavailable instead.
    pub fn refresh(&mut self, table: EndpointTable) -> Result<(), ApiError> {
        if table.rows.len() > MAX_CONNECTIONS {
            return Err(error(
                ErrorCode::ResponseTooLarge,
                "Endpoint table capacity exceeded",
            ));
        }
        self.expire(table.at_ms);
        self.zones.clear();
        // Resolve all candidates before migrating any unscoped observation. Discovering a
        // second scope later in the table must not assign ambiguous bytes to the first one.
        for e in &table.rows {
            if e.transport != WireTransport::Tcp
                || matches!(e.state, ConnectionState::Listen | ConnectionState::Closed)
                || e.owner.capture_disabled
            {
                continue;
            }
            let Some(key) = e.key() else {
                continue;
            };
            let unscoped = FlowKey {
                local_scope: 0,
                remote_scope: 0,
                ..key
            };
            if self
                .closed
                .get(&unscoped)
                .is_some_and(|closed| table.at_ms <= crate::unix_packet_ms(*closed))
            {
                continue;
            }
            self.zones
                .entry(unscoped)
                .and_modify(|entry| {
                    if *entry != Some(key) {
                        *entry = None;
                    }
                })
                .or_insert(Some(key));
        }
        let mut present = HashSet::new();
        for e in &table.rows {
            if e.transport != WireTransport::Tcp
                || e.state == ConnectionState::Listen
                || e.owner.capture_disabled
            {
                continue;
            }
            let Some(key) = e.key() else {
                continue;
            };
            let unscoped = FlowKey {
                local_scope: 0,
                remote_scope: 0,
                ..key
            };
            if self
                .closed
                .get(&unscoped)
                .is_some_and(|closed| table.at_ms <= crate::unix_packet_ms(*closed))
            {
                continue;
            }
            if e.state == ConnectionState::Closed {
                self.flows.remove(&key);
                continue;
            }
            present.insert(key);
            if key != unscoped
                && !self.flows.contains_key(&key)
                && self.zones.get(&unscoped) == Some(&Some(key))
            {
                if let Some(mut flow) = self.flows.remove(&unscoped) {
                    flow.row.local = endpoint(key.local, key.local_scope);
                    flow.row.remote = endpoint(key.remote, key.remote_scope);
                    self.flows.insert(key, flow);
                }
            }
            if !self.flows.contains_key(&key) {
                self.insert(key, &e.owner, e.state, table.at_ms)?;
            }
            let flow = self.flows.get_mut(&key).expect("inserted");
            flow.row.state = e.state;
            flow.row.app_id = e.owner.app_id;
        }
        let disabled: HashSet<_> = table
            .rows
            .iter()
            .filter(|e| e.owner.capture_disabled)
            .filter_map(|e| e.owner.process)
            .collect();
        self.flows.retain(|key, flow| {
            !key.process.is_some_and(|p| disabled.contains(&p))
                && (key.transport == WireTransport::Udp
                    || present.contains(key)
                    || self.zones.get(key) == Some(&None)
                    || flow.row.observed_from_ms > table.at_ms)
        });
        self.table = table;
        Ok(())
    }

    /// A decoded ETW Send/Receive, with the exact process identity valid at its timestamp.
    /// No process lookup, DNS, socket polling, disk access, or waiting occurs here.
    pub fn observe(
        &mut self,
        packet: &Packet,
        owner: &EndpointOwner,
        adapter_id: Option<Id>,
        profile_id: Option<Id>,
        host_label: Option<&str>,
    ) -> Result<(), ApiError> {
        if owner.capture_disabled {
            self.disable_process(owner.process);
            return Ok(());
        }
        let at = crate::unix_packet_ms(packet.ticks);
        let mut key = FlowKey {
            pid: packet.pid,
            process: owner.process,
            transport: packet.transport,
            local: packet.local,
            remote: packet.remote,
            local_scope: 0,
            remote_scope: 0,
        };
        if self
            .closed
            .get(&key)
            .is_some_and(|closed| packet.ticks <= *closed)
        {
            return Ok(());
        }
        // ETW network events do not carry the IPv6 zone. Associate only if the table has
        // exactly one candidate; otherwise retain an anonymous unscoped observation.
        if let Some(Some(scoped)) = self.zones.get(&key) {
            key = *scoped;
        }
        if key.transport == WireTransport::Udp
            && self
                .flows
                .get(&key)
                .is_some_and(|f| at.saturating_sub(f.last_seen_ms) >= UDP_LIFETIME_MS)
        {
            self.flows.remove(&key);
        }
        if !self.flows.contains_key(&key) {
            self.insert(
                key,
                owner,
                if key.transport == WireTransport::Udp {
                    ConnectionState::UdpRecent
                } else {
                    ConnectionState::Unknown
                },
                at,
            )?;
        }
        let flow = self.flows.get_mut(&key).expect("inserted");
        if flow
            .opened_ticks
            .is_some_and(|opened| packet.ticks < opened)
        {
            return Ok(());
        }
        flow.networks.insert((adapter_id, profile_id));
        flow.first_data_ticks = Some(
            flow.first_data_ticks
                .map_or(packet.ticks, |first| first.min(packet.ticks)),
        );
        flow.last_seen_ms = flow.last_seen_ms.max(at);
        flow.row.observed_from_ms = flow.row.observed_from_ms.min(at);
        flow.row.app_id = owner.app_id;
        if packet.receive {
            flow.row.total.bytes.rx = flow
                .row
                .total
                .bytes
                .rx
                .saturating_add(u64::from(packet.size));
        } else {
            flow.row.total.bytes.tx = flow
                .row
                .total
                .bytes
                .tx
                .saturating_add(u64::from(packet.size));
        }
        flow.has_bytes = true;
        flow.row.total.availability = if flow.row.total.quality_flags == 0 {
            Availability::Complete
        } else {
            Availability::Partial
        };
        if flow.networks.len() > 1 {
            // One socket spanning multiple networks has no single proven network identity.
            flow.row.adapter_id = None;
            flow.row.profile_id = None;
            flow.row.total.quality_flags |= quality_flags::BOUNDARY_UNCERTAIN;
            flow.row.total.availability = Availability::Partial;
        } else if flow.row.total.quality_flags & quality_flags::BOUNDARY_UNCERTAIN == 0 {
            flow.row.adapter_id = adapter_id;
            flow.row.profile_id = profile_id;
        }
        if let Some(label) = host_label.filter(|s| s.len() <= 4096) {
            flow.row.host_label = Some(label.to_owned());
        }
        Ok(())
    }

    /// Feed validated kernel TCP Connect/Accept before bytes; every new lifecycle receives
    /// a fresh id even when its tuple is reused between two endpoint table polls.
    pub fn tcp_open(
        &mut self,
        packet: &Packet,
        owner: &EndpointOwner,
        accepted: bool,
    ) -> Result<(), ApiError> {
        if owner.capture_disabled || packet.transport != WireTransport::Tcp {
            return Ok(());
        }
        let key = FlowKey {
            pid: packet.pid,
            process: owner.process,
            transport: packet.transport,
            local: packet.local,
            remote: packet.remote,
            local_scope: 0,
            remote_scope: 0,
        };
        let at = crate::unix_packet_ms(packet.ticks);
        let actual = self.zones.get(&key).and_then(|key| *key).unwrap_or(key);
        if self
            .closed
            .get(&key)
            .is_some_and(|closed| packet.ticks <= *closed)
            || self.flows.get(&actual).is_some_and(|flow| {
                flow.opened_ticks
                    .is_some_and(|opened| packet.ticks <= opened)
            })
        {
            return Ok(());
        }
        if let Some(flow) = self.flows.get_mut(&actual) {
            if flow.opened_ticks.is_none()
                && flow
                    .first_data_ticks
                    .map_or(flow.row.observed_from_ms >= at, |first| {
                        first >= packet.ticks
                    })
            {
                flow.opened_ticks = Some(packet.ticks);
                flow.tcp_accepted = Some(accepted);
                flow.row.observed_from_ms = flow.row.observed_from_ms.min(at);
                flow.row.state = ConnectionState::Established;
                flow.row.app_id = owner.app_id;
                return Ok(());
            }
        }
        self.remove_tuple(packet, owner.process);
        self.insert(actual, owner, ConnectionState::Established, at)?;
        let flow = self.flows.get_mut(&actual).expect("inserted");
        flow.opened_ticks = Some(packet.ticks);
        flow.tcp_accepted = Some(accepted);
        Ok(())
    }
    /// Disconnect removes the live row; host/process facts stay in the durable aggregator.
    pub fn tcp_close(
        &mut self,
        packet: &Packet,
        process: Option<ProcessKey>,
    ) -> Result<(), ApiError> {
        let at = crate::unix_packet_ms(packet.ticks);
        let key = FlowKey {
            pid: packet.pid,
            process,
            transport: packet.transport,
            local: packet.local,
            remote: packet.remote,
            local_scope: 0,
            remote_scope: 0,
        };
        let actual = self.zones.get(&key).and_then(|key| *key).unwrap_or(key);
        if self.flows.get(&actual).is_some_and(|flow| {
            flow.opened_ticks
                .is_some_and(|opened| packet.ticks < opened)
        }) {
            return Ok(());
        }
        if self.closed.len() >= MAX_CONNECTIONS {
            self.closed.retain(|_, closed| {
                at.saturating_sub(crate::unix_packet_ms(*closed)) < UDP_LIFETIME_MS
            });
        }
        if self.closed.len() >= MAX_CONNECTIONS && !self.closed.contains_key(&key) {
            return Err(error(
                ErrorCode::ResponseTooLarge,
                "TCP lifecycle history capacity exceeded",
            ));
        }
        self.closed
            .entry(key)
            .and_modify(|closed| *closed = (*closed).max(packet.ticks))
            .or_insert(packet.ticks);
        self.remove_tuple(packet, process);
        Ok(())
    }
    fn remove_tuple(&mut self, p: &Packet, process: Option<ProcessKey>) {
        self.flows.retain(|k, _| {
            !(k.pid == p.pid
                && k.process == process
                && k.transport == p.transport
                && k.local == p.local
                && k.remote == p.remote)
        });
    }
    pub fn disable_process(&mut self, process: Option<ProcessKey>) {
        if let Some(p) = process {
            self.flows.retain(|k, _| k.process != Some(p));
        }
    }
    pub fn mark_quality(&mut self, flags: u32) {
        for f in self.flows.values_mut() {
            f.row.total.quality_flags |= flags;
            if f.has_bytes {
                f.row.total.availability = Availability::Partial;
            }
        }
    }
    pub fn expire(&mut self, now: i64) {
        self.closed
            .retain(|_, at| now.saturating_sub(crate::unix_packet_ms(*at)) < UDP_LIFETIME_MS);
        self.flows.retain(|k, f| {
            k.transport != WireTransport::Udp
                || now.saturating_sub(f.last_seen_ms) < UDP_LIFETIME_MS
        });
    }
    pub fn snapshot(&self) -> ConnectionSnapshot {
        ConnectionSnapshot {
            flows: self.flows.values().cloned().collect(),
            table: self.table.clone(),
        }
    }
    pub fn connection_rows(
        &self,
        query: &ConnectionsQuery,
        now: i64,
    ) -> Result<Vec<ConnectionRow>, ApiError> {
        self.snapshot().connection_rows(query, now)
    }
    pub fn port_rows(&self, query: &PortsQuery) -> Result<Vec<PortRow>, ApiError> {
        self.snapshot().port_rows(query)
    }
    pub fn as_of_ms(&self) -> i64 {
        self.table.at_ms
    }
}

/// Detached immutable evidence; filtering and sorting never lock the collection tracker.
#[derive(Clone, Default)]
pub struct ConnectionSnapshot {
    flows: Vec<Tracked>,
    table: EndpointTable,
}
#[derive(Debug)]
pub(crate) struct RouteLookup {
    pub route: ConnectionRoute,
    pub selected_app_id: Option<Id>,
    pub destination: Socket,
    pub destination_scope: u32,
}

impl ConnectionSnapshot {
    pub(crate) fn route(
        &self,
        connection_id: u64,
        now: i64,
        control: &RequestControl,
        current_flags: impl Fn(Option<Id>, Option<Id>) -> (RuleFlags, RuleFlags),
    ) -> Result<RouteLookup, ApiError> {
        control.check()?;
        let at = self.table.at_ms;
        if at <= 0 || now < at || now.saturating_sub(at) > ENDPOINT_MAX_AGE_MS {
            return Err(error(
                ErrorCode::SourceUnavailable,
                "No complete current endpoint snapshot",
            ));
        }

        let mut selected = None;
        for (index, flow) in self.flows.iter().enumerate() {
            if index % 256 == 0 {
                control.check()?;
            }
            if flow.row.connection_id == connection_id {
                selected = Some(flow);
                break;
            }
        }
        let Some(flow) = selected.filter(|flow| {
            (flow.row.transport != Transport::Udp
                || now.saturating_sub(flow.last_seen_ms) < UDP_LIFETIME_MS)
                && !current_flags(flow.row.app_id, None).0.disable_app_capture
        }) else {
            return Err(error(
                ErrorCode::QueryExpired,
                "Connection is no longer current",
            ));
        };
        let mut route = ConnectionRoute {
            connection_id,
            as_of_ms: at,
            status: ConnectionRouteStatus::Unverified,
            local_proxy: None,
            network_path: Vec::new(),
        };
        if let Some(adapter_id) = flow.row.adapter_id {
            route.network_path.push(NetworkPathEvidence {
                source: NetworkPathSource::ObservedSourceInterface,
                as_of_ms: flow.last_seen_ms,
                source_address: flow.row.local.address.clone(),
                destination_address: flow.row.remote.address.clone(),
                adapter_id: Some(adapter_id),
                profile_id: flow.row.profile_id,
                interface_index: None,
                interface_name: None,
                adapter_class: None,
                profile_name: None,
                next_hop: None,
            });
        }
        let (destination, destination_scope) = decode_endpoint(&flow.row.remote)?;
        if let (Transport::Tcp, Some(process)) = (flow.row.transport, flow.row.process) {
            let (local, local_scope) = decode_endpoint(&flow.row.local)?;
            let key = FlowKey {
                pid: process.pid,
                process: Some(process),
                transport: WireTransport::Tcp,
                local,
                remote: destination,
                local_scope,
                remote_scope: destination_scope,
            };
            self.trace_local_proxy(key, flow, &mut route, control, current_flags)?;
        }
        Ok(RouteLookup {
            route,
            selected_app_id: flow.row.app_id,
            destination,
            destination_scope,
        })
    }

    fn trace_local_proxy(
        &self,
        key: FlowKey,
        flow: &Tracked,
        route: &mut ConnectionRoute,
        control: &RequestControl,
        current_flags: impl Fn(Option<Id>, Option<Id>) -> (RuleFlags, RuleFlags),
    ) -> Result<(), ApiError> {
        let at = self.table.at_ms;
        if !route_socket(key.local, key.local_scope)
            || !route_socket(key.remote, key.remote_scope)
            || !flow_in_snapshot(flow, at)
        {
            return Ok(());
        }

        let mut subject = None;
        let mut peer = None;
        let (mut local_listener, mut remote_listener) = (None, None);
        let (mut local_listen_count, mut remote_listen_count) = (0, 0);
        for (index, row) in self.table.rows.iter().enumerate() {
            if index % 256 == 0 {
                control.check()?;
            }
            if row.transport != WireTransport::Tcp {
                continue;
            }
            if row.state == ConnectionState::Listen {
                if listener_matches(row, key.local, key.local_scope) {
                    local_listener = row.owner.process;
                    local_listen_count += 1;
                }
                if listener_matches(row, key.remote, key.remote_scope) {
                    remote_listener = row.owner.process;
                    remote_listen_count += 1;
                }
                continue;
            }
            if !route_tcp_state(row.state) {
                continue;
            }
            let Some(candidate) = row.key() else {
                continue;
            };
            let slot = if candidate.local == key.local
                && candidate.remote == key.remote
                && candidate.local_scope == key.local_scope
                && candidate.remote_scope == key.remote_scope
            {
                &mut subject
            } else if candidate.local == key.remote
                && candidate.remote == key.local
                && candidate.local_scope == key.remote_scope
                && candidate.remote_scope == key.local_scope
            {
                &mut peer
            } else {
                continue;
            };
            // Count unknown and disabled owners before filtering. A second row still
            // makes the kernel tuple ambiguous.
            if slot.replace((candidate, &row.owner)).is_some() {
                route.status = ConnectionRouteStatus::Ambiguous;
                return Ok(());
            }
        }

        let (Some((subject_key, subject_owner)), Some((peer_key, peer_owner))) = (subject, peer)
        else {
            return Ok(());
        };
        if subject_key != key
            || subject_owner.capture_disabled
            || peer_owner.capture_disabled
            || key.pid == peer_key.pid
            || peer_key.process.is_none()
        {
            return Ok(());
        }

        let mut peer_flow = None;
        for (index, candidate) in self.flows.iter().enumerate() {
            if index % 256 == 0 {
                control.check()?;
            }
            let row = &candidate.row;
            if row.process == peer_key.process
                && row.transport == Transport::Tcp
                && row.local == flow.row.remote
                && row.remote == flow.row.local
            {
                peer_flow = Some(candidate);
                break;
            }
        }
        // An ETW close or reopen can supersede either leg before IP Helper polls again.
        let Some(peer_flow) = peer_flow.filter(|flow| flow_in_snapshot(flow, at)) else {
            return Ok(());
        };

        let (subject_flags, peer_flags) = current_flags(subject_owner.app_id, peer_owner.app_id);
        if subject_flags.disable_app_capture
            || peer_flags.disable_app_capture
            || subject_flags.is_proxy_core == peer_flags.is_proxy_core
        {
            return Ok(());
        }
        struct Side<'a> {
            key: FlowKey,
            owner: &'a EndpointOwner,
            flow: &'a Tracked,
            listener: Option<ProcessKey>,
            listeners: usize,
        }
        let subject = Side {
            key,
            owner: subject_owner,
            flow,
            listener: local_listener,
            listeners: local_listen_count,
        };
        let peer = Side {
            key: peer_key,
            owner: peer_owner,
            flow: peer_flow,
            listener: remote_listener,
            listeners: remote_listen_count,
        };
        let (client, proxy) = if subject_flags.is_proxy_core {
            (peer, subject)
        } else {
            (subject, peer)
        };
        let client_process = client.key.process.expect("validated endpoint identity");
        let proxy_process = proxy.key.process.expect("validated endpoint identity");
        if proxy.flow.tcp_accepted == Some(false) || client.flow.tcp_accepted == Some(true) {
            return Ok(());
        }
        if proxy.flow.tcp_accepted != Some(true) && client.flow.tcp_accepted != Some(false) {
            // For sockets older than the collector, a unique compatible listener
            // identifies the proxy service only after both connected sockets matched.
            if proxy.listeners > 1 || client.listeners > 0 {
                route.status = ConnectionRouteStatus::Ambiguous;
                return Ok(());
            }
            if proxy.listener != Some(proxy_process) {
                return Ok(());
            }
        }
        control.check()?;
        route.status = ConnectionRouteStatus::ConfirmedLocalProxy;
        route.local_proxy = Some(LocalProxyHop {
            client: endpoint(client.key.local, client.key.local_scope),
            proxy: endpoint(proxy.key.local, proxy.key.local_scope),
            client_process,
            proxy_process,
            client_app_id: client.owner.app_id,
            proxy_app_id: proxy.owner.app_id,
        });
        Ok(())
    }

    /// Complete bounded immutable rows, ready for the central per-client 10s page cache.
    pub fn connection_rows(
        &self,
        q: &ConnectionsQuery,
        now: i64,
    ) -> Result<Vec<ConnectionRow>, ApiError> {
        if q.sort.iter().any(|s| {
            !matches!(
                s.field,
                SortField::Name
                    | SortField::RxBytes
                    | SortField::TxBytes
                    | SortField::TotalBytes
                    | SortField::Pid
                    | SortField::LocalAddress
                    | SortField::LocalPort
                    | SortField::RemoteAddress
                    | SortField::RemotePort
                    | SortField::State
                    | SortField::LastSeen
                    | SortField::Time
            )
        }) {
            return Err(error(
                ErrorCode::InvalidArgument,
                "Unsupported connection sort",
            ));
        }
        let search = q.search.to_lowercase();
        let mut rows: Vec<_> = self
            .flows
            .iter()
            .filter(|f| {
                let r = &f.row;
                (r.transport != Transport::Udp
                    || now.saturating_sub(f.last_seen_ms) < UDP_LIFETIME_MS)
                    && (q.app_ids.is_empty() || r.app_id.is_some_and(|id| q.app_ids.contains(&id)))
                    && (if f.networks.is_empty() {
                        matches_network(&q.networks, r.adapter_id, r.profile_id)
                    } else {
                        f.networks
                            .iter()
                            .any(|(a, p)| matches_network(&q.networks, *a, *p))
                    })
                    && q.transport.is_none_or(|t| t == r.transport)
                    && (q.states.is_empty() || q.states.contains(&r.state))
                    && (search.is_empty()
                        || format!(
                            "{}:{} {}:{} {} {}",
                            r.local.address,
                            r.local.port,
                            r.remote.address,
                            r.remote.port,
                            r.process.map(|p| p.pid.to_string()).unwrap_or_default(),
                            r.host_label.as_deref().unwrap_or_default()
                        )
                        .to_lowercase()
                        .contains(&search))
            })
            .map(|f| (f.row.clone(), f.last_seen_ms))
            .collect();
        rows.sort_by(|(a, at), (b, bt)| {
            for s in &q.sort {
                let order = match s.field {
                    SortField::Name => a.host_label.cmp(&b.host_label),
                    SortField::RxBytes => a.total.bytes.rx.cmp(&b.total.bytes.rx),
                    SortField::TxBytes => a.total.bytes.tx.cmp(&b.total.bytes.tx),
                    SortField::TotalBytes => a.total.bytes.total().cmp(&b.total.bytes.total()),
                    SortField::Pid => a.process.map(|p| p.pid).cmp(&b.process.map(|p| p.pid)),
                    SortField::LocalAddress => a.local.address.cmp(&b.local.address),
                    SortField::LocalPort => a.local.port.cmp(&b.local.port),
                    SortField::RemoteAddress => a.remote.address.cmp(&b.remote.address),
                    SortField::RemotePort => a.remote.port.cmp(&b.remote.port),
                    SortField::State => (a.state as u8).cmp(&(b.state as u8)),
                    SortField::LastSeen => at.cmp(bt),
                    SortField::Time => a.observed_from_ms.cmp(&b.observed_from_ms),
                    _ => unreachable!(),
                };
                let order = if s.descending { order.reverse() } else { order };
                if order != Ordering::Equal {
                    return order;
                }
            }
            a.connection_id.cmp(&b.connection_id)
        });
        Ok(rows.into_iter().map(|(r, _)| r).collect())
    }
    pub fn port_rows(&self, q: &PortsQuery) -> Result<Vec<PortRow>, ApiError> {
        if q.sort.iter().any(|s| {
            !matches!(
                s.field,
                SortField::LocalAddress | SortField::LocalPort | SortField::Pid | SortField::Name
            )
        }) {
            return Err(error(ErrorCode::InvalidArgument, "Unsupported port sort"));
        }
        let search = q.search.to_lowercase();
        let mut rows = Vec::new();
        for e in &self.table.rows {
            let kind = if e.transport == WireTransport::Udp {
                PortKind::UdpBound
            } else if e.state == ConnectionState::Listen {
                PortKind::TcpListen
            } else {
                continue;
            };
            if q.kind.is_some_and(|k| k != kind)
                || (!q.app_ids.is_empty()
                    && !e.owner.app_id.is_some_and(|id| q.app_ids.contains(&id)))
            {
                continue;
            }
            let local = endpoint(e.local, e.local_scope_id);
            if !search.is_empty()
                && !format!("{}:{} {}", local.address, local.port, e.pid)
                    .to_lowercase()
                    .contains(&search)
            {
                continue;
            }
            rows.push(PortRow {
                kind,
                local,
                pid: e.pid,
                process: e.owner.process,
                app_id: e.owner.app_id,
                confirmed_proxy: e.owner.proxy_core,
            });
        }
        rows.sort_by(|a, b| {
            for s in &q.sort {
                let order = match s.field {
                    SortField::LocalAddress | SortField::Name => {
                        a.local.address.cmp(&b.local.address)
                    }
                    SortField::LocalPort => a.local.port.cmp(&b.local.port),
                    SortField::Pid => a.pid.cmp(&b.pid),
                    _ => unreachable!(),
                };
                let order = if s.descending { order.reverse() } else { order };
                if order != Ordering::Equal {
                    return order;
                }
            }
            (a.kind as u8)
                .cmp(&(b.kind as u8))
                .then(a.local.address.cmp(&b.local.address))
                .then(a.local.port.cmp(&b.local.port))
                .then(a.pid.cmp(&b.pid))
                .then(
                    a.process
                        .map(|p| p.start_time_utc)
                        .cmp(&b.process.map(|p| p.start_time_utc)),
                )
        });
        Ok(rows)
    }
    pub fn as_of_ms(&self) -> i64 {
        self.table.at_ms
    }
}

fn flow_in_snapshot(flow: &Tracked, at: i64) -> bool {
    flow.row.observed_from_ms <= at
        && flow
            .opened_ticks
            .is_none_or(|ticks| crate::unix_packet_ms(ticks) < at)
}

fn route_socket(socket: Socket, scope: u32) -> bool {
    socket.port != 0
        && !socket.address.is_unspecified()
        && !socket.address.is_multicast()
        && !matches!(socket.address, std::net::IpAddr::V6(ip) if ip.is_unicast_link_local() && scope == 0)
}

fn route_tcp_state(state: ConnectionState) -> bool {
    matches!(
        state,
        ConnectionState::Established
            | ConnectionState::FinWait1
            | ConnectionState::FinWait2
            | ConnectionState::CloseWait
            | ConnectionState::Closing
            | ConnectionState::LastAck
    )
}

fn listener_matches(row: &SystemEndpoint, socket: Socket, scope: u32) -> bool {
    row.local.port == socket.port
        && ((row.local.address == socket.address && row.local_scope_id == scope)
            || (row.local.address.is_unspecified()
                && row.local.address.is_ipv4() == socket.address.is_ipv4()
                && (row.local_scope_id == 0 || row.local_scope_id == scope)))
}

fn error(code: ErrorCode, message: &str) -> ApiError {
    ApiError {
        code,
        message: message.into(),
        native_code: None,
        related_job_id: None,
    }
}
fn endpoint(socket: Socket, scope: u32) -> netfacet_protocol::Endpoint {
    netfacet_protocol::Endpoint {
        address: if scope != 0 && socket.address.is_ipv6() {
            format!("{}%{scope}", socket.address)
        } else {
            socket.address.to_string()
        },
        port: socket.port,
    }
}

fn decode_endpoint(endpoint: &netfacet_protocol::Endpoint) -> Result<(Socket, u32), ApiError> {
    let invalid = || error(ErrorCode::Internal, "Invalid tracked endpoint");
    let (address, scope) = if let Some((address, zone)) = endpoint.address.rsplit_once('%') {
        (address, zone.parse().map_err(|_| invalid())?)
    } else {
        (endpoint.address.as_str(), 0)
    };
    let address = address.parse().map_err(|_| invalid())?;
    Ok((
        Socket {
            address,
            port: endpoint.port,
        },
        scope,
    ))
}

pub fn tcp_state(raw: u32) -> ConnectionState {
    match raw {
        1 => ConnectionState::Closed,
        2 => ConnectionState::Listen,
        3 => ConnectionState::SynSent,
        4 => ConnectionState::SynReceived,
        5 => ConnectionState::Established,
        6 => ConnectionState::FinWait1,
        7 => ConnectionState::FinWait2,
        8 => ConnectionState::CloseWait,
        9 => ConnectionState::Closing,
        10 => ConnectionState::LastAck,
        11 => ConnectionState::TimeWait,
        12 => ConnectionState::DeleteTcb,
        _ => ConnectionState::Unknown,
    }
}

/// Read-only IP Helper enumeration. Unknown and shared owners are retained as distinct rows.
pub fn enumerate(
    mut owner: impl FnMut(u32) -> EndpointOwner,
    at_ms: i64,
) -> windows::core::Result<EndpointTable> {
    use windows::Win32::{Foundation::*, NetworkManagement::IpHelper::*, Networking::WinSock::*};
    let mut table = EndpointTable {
        at_ms,
        rows: Vec::new(),
    };
    for family in [AF_INET, AF_INET6] {
        for tcp in [true, false] {
            let query = |buffer, size: &mut u32| unsafe {
                if tcp {
                    GetExtendedTcpTable(
                        buffer,
                        size,
                        false,
                        family.0 as u32,
                        TCP_TABLE_OWNER_PID_ALL,
                        0,
                    )
                } else {
                    GetExtendedUdpTable(
                        buffer,
                        size,
                        false,
                        family.0 as u32,
                        UDP_TABLE_OWNER_PID,
                        0,
                    )
                }
            };
            let mut needed = 0;
            let first = query(None, &mut needed);
            if first != 0 && first != ERROR_INSUFFICIENT_BUFFER.0 {
                return Err(windows::core::Error::from_hresult(crate::win::hresult(
                    first,
                )));
            }
            if needed > 32 * 1024 * 1024 || needed < 4 {
                return Err(windows::core::Error::from_hresult(crate::win::hresult(
                    ERROR_INVALID_DATA.0,
                )));
            }
            let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
            let code = query(Some(buffer.as_mut_ptr().cast()), &mut needed);
            if code != 0 {
                return Err(windows::core::Error::from_hresult(crate::win::hresult(
                    code,
                )));
            }
            if needed as usize > buffer.len() * 8 {
                return Err(crate::security::denied());
            }
            let count = unsafe { *buffer.as_ptr().cast::<u32>() } as usize;
            if count > MAX_CONNECTIONS || table.rows.len() + count > MAX_CONNECTIONS {
                return Err(windows::core::Error::from_hresult(crate::win::hresult(
                    ERROR_NOT_ENOUGH_MEMORY.0,
                )));
            }
            macro_rules! read {
                ($table:ty,$row:ty,$convert:expr) => {{
                    let offset = std::mem::offset_of!($table, table);
                    if offset + count * std::mem::size_of::<$row>() > needed as usize {
                        return Err(crate::security::denied());
                    }
                    let rows = unsafe {
                        std::slice::from_raw_parts(
                            buffer.as_ptr().cast::<u8>().add(offset).cast::<$row>(),
                            count,
                        )
                    };
                    for r in rows {
                        table.rows.push(($convert)(r, owner(r.dwOwningPid)));
                    }
                }};
            }
            if tcp && family == AF_INET {
                read!(
                    MIB_TCPTABLE_OWNER_PID,
                    MIB_TCPROW_OWNER_PID,
                    |r: &MIB_TCPROW_OWNER_PID, owner| SystemEndpoint {
                        pid: r.dwOwningPid,
                        owner,
                        transport: WireTransport::Tcp,
                        local: Socket {
                            address: proxy::v4(r.dwLocalAddr),
                            port: u16::from_be(r.dwLocalPort as u16)
                        },
                        remote: (r.dwState != 2).then_some(Socket {
                            address: proxy::v4(r.dwRemoteAddr),
                            port: u16::from_be(r.dwRemotePort as u16)
                        }),
                        local_scope_id: 0,
                        remote_scope_id: 0,
                        state: tcp_state(r.dwState),
                    }
                );
            } else if tcp {
                read!(
                    MIB_TCP6TABLE_OWNER_PID,
                    MIB_TCP6ROW_OWNER_PID,
                    |r: &MIB_TCP6ROW_OWNER_PID, owner| SystemEndpoint {
                        pid: r.dwOwningPid,
                        owner,
                        transport: WireTransport::Tcp,
                        local: Socket {
                            address: proxy::v6(r.ucLocalAddr),
                            port: u16::from_be(r.dwLocalPort as u16)
                        },
                        remote: (r.dwState != 2).then_some(Socket {
                            address: proxy::v6(r.ucRemoteAddr),
                            port: u16::from_be(r.dwRemotePort as u16)
                        }),
                        local_scope_id: r.dwLocalScopeId,
                        remote_scope_id: r.dwRemoteScopeId,
                        state: tcp_state(r.dwState),
                    }
                );
            } else if family == AF_INET {
                read!(
                    MIB_UDPTABLE_OWNER_PID,
                    MIB_UDPROW_OWNER_PID,
                    |r: &MIB_UDPROW_OWNER_PID, owner| SystemEndpoint {
                        pid: r.dwOwningPid,
                        owner,
                        transport: WireTransport::Udp,
                        local: Socket {
                            address: proxy::v4(r.dwLocalAddr),
                            port: u16::from_be(r.dwLocalPort as u16)
                        },
                        remote: None,
                        local_scope_id: 0,
                        remote_scope_id: 0,
                        state: ConnectionState::Unknown,
                    }
                );
            } else {
                read!(
                    MIB_UDP6TABLE_OWNER_PID,
                    MIB_UDP6ROW_OWNER_PID,
                    |r: &MIB_UDP6ROW_OWNER_PID, owner| SystemEndpoint {
                        pid: r.dwOwningPid,
                        owner,
                        transport: WireTransport::Udp,
                        local: Socket {
                            address: proxy::v6(r.ucLocalAddr),
                            port: u16::from_be(r.dwLocalPort as u16)
                        },
                        remote: None,
                        local_scope_id: r.dwLocalScopeId,
                        remote_scope_id: 0,
                        state: ConnectionState::Unknown,
                    }
                );
            }
        }
    }
    Ok(table)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn owner(tick: i64) -> EndpointOwner {
        EndpointOwner {
            process: Some(ProcessKey {
                pid: 8,
                start_time_utc: tick,
            }),
            app_id: Some(2),
            ..Default::default()
        }
    }
    fn packet(at: i64, transport: WireTransport) -> Packet {
        Packet {
            ticks: 116_444_736_000_000_000 + at * 10_000,
            pid: 8,
            size: 37,
            receive: true,
            transport,
            local: Socket {
                address: "192.0.2.2".parse().unwrap(),
                port: 50001,
            },
            remote: Socket {
                address: "192.0.2.3".parse().unwrap(),
                port: 443,
            },
        }
    }
    fn query() -> ConnectionsQuery {
        ConnectionsQuery {
            app_ids: vec![],
            networks: NetworkSelection::AllEligible {},
            transport: None,
            states: vec![],
            search: String::new(),
            sort: vec![Sort {
                field: SortField::TotalBytes,
                descending: true,
            }],
            page: PageRequest {
                limit: 1,
                cursor: None,
            },
        }
    }
    fn ports() -> PortsQuery {
        PortsQuery {
            app_ids: vec![],
            kind: None,
            search: String::new(),
            sort: vec![],
            page: PageRequest {
                limit: 1,
                cursor: None,
            },
        }
    }
    fn endpoint(owner: EndpointOwner, p: &Packet, state: ConnectionState) -> SystemEndpoint {
        SystemEndpoint {
            pid: p.pid,
            owner,
            transport: p.transport,
            local: p.local,
            remote: Some(p.remote),
            local_scope_id: 0,
            remote_scope_id: 0,
            state,
        }
    }

    fn proxy_pair(client_address: &str, proxy_address: &str) -> [SystemEndpoint; 3] {
        let mut client_packet = packet(100, WireTransport::Tcp);
        client_packet.local.address = client_address.parse().unwrap();
        client_packet.remote.address = proxy_address.parse().unwrap();
        client_packet.remote.port = 7890;
        let client = endpoint(owner(1), &client_packet, ConnectionState::Established);
        let proxy_packet = Packet {
            pid: 9,
            local: client_packet.remote,
            remote: client_packet.local,
            ..client_packet
        };
        let proxy = endpoint(
            EndpointOwner {
                process: Some(ProcessKey {
                    pid: 9,
                    start_time_utc: 2,
                }),
                app_id: Some(3),
                proxy_core: true,
                capture_disabled: false,
            },
            &proxy_packet,
            ConnectionState::Established,
        );
        let listener = SystemEndpoint {
            local: Socket {
                address: if proxy.local.address.is_ipv4() {
                    "0.0.0.0".parse().unwrap()
                } else {
                    "::".parse().unwrap()
                },
                port: proxy.local.port,
            },
            remote: None,
            state: ConnectionState::Listen,
            ..proxy.clone()
        };
        [client, proxy, listener]
    }

    fn proxy_flags(a: Option<Id>, b: Option<Id>) -> (RuleFlags, RuleFlags) {
        let flags = |id| RuleFlags {
            is_proxy_core: id == Some(3),
            ..RuleFlags::default()
        };
        (flags(a), flags(b))
    }

    fn refresh_route(tracker: &mut ConnectionTracker, at_ms: i64, rows: Vec<SystemEndpoint>) {
        tracker.refresh(EndpointTable { at_ms, rows }).unwrap();
    }

    fn endpoint_id(tracker: &ConnectionTracker, row: &SystemEndpoint) -> u64 {
        tracker.flows[&row.key().unwrap()].row.connection_id
    }

    fn route_at(
        tracker: &ConnectionTracker,
        id: u64,
        now: i64,
    ) -> Result<ConnectionRoute, ApiError> {
        tracker
            .snapshot()
            .route(id, now, &RequestControl::default(), proxy_flags)
            .map(|r| r.route)
    }

    #[test]
    fn route_confirms_both_loopback_legs_and_leaves_the_same_process_upstream_unverified() {
        let [client, proxy, listener] = proxy_pair("127.0.0.1", "127.0.0.1");
        let upstream = SystemEndpoint {
            local: Socket {
                address: "192.0.2.5".parse().unwrap(),
                port: 53211,
            },
            remote: Some(Socket {
                address: "203.0.113.7".parse().unwrap(),
                port: 443,
            }),
            ..proxy.clone()
        };
        let mut tracker = ConnectionTracker::default();
        refresh_route(
            &mut tracker,
            100,
            vec![client.clone(), proxy.clone(), listener, upstream.clone()],
        );
        let client_route = route_at(&tracker, endpoint_id(&tracker, &client), 100).unwrap();
        let proxy_route = route_at(&tracker, endpoint_id(&tracker, &proxy), 100).unwrap();
        assert_eq!(
            client_route.status,
            ConnectionRouteStatus::ConfirmedLocalProxy
        );
        assert_eq!(
            proxy_route.status,
            ConnectionRouteStatus::ConfirmedLocalProxy
        );
        assert_eq!(client_route.local_proxy, proxy_route.local_proxy);
        assert!(client_route.network_path.is_empty());
        let hop = client_route.local_proxy.unwrap();
        assert_eq!(hop.client.port, 50001);
        assert_eq!(hop.proxy.port, 7890);
        assert_eq!(hop.client.address, "127.0.0.1");
        assert_eq!(hop.proxy.address, "127.0.0.1");
        assert_eq!(Some(hop.client_process), client.owner.process);
        assert_eq!(Some(hop.proxy_process), proxy.owner.process);

        let upstream_route = route_at(&tracker, endpoint_id(&tracker, &upstream), 100).unwrap();
        assert_eq!(upstream_route.status, ConnectionRouteStatus::Unverified);
        assert!(upstream_route.local_proxy.is_none());
    }

    #[test]
    fn route_rejects_listener_only_unknown_peer_and_ambiguous_exact_tuple() {
        let [client, proxy, listener] = proxy_pair("127.0.0.1", "127.0.0.1");
        let mut tracker = ConnectionTracker::default();
        refresh_route(&mut tracker, 100, vec![client.clone(), listener.clone()]);
        let id = endpoint_id(&tracker, &client);
        assert_eq!(
            route_at(&tracker, id, 100).unwrap().status,
            ConnectionRouteStatus::Unverified
        );

        let mut unknown = proxy.clone();
        unknown.pid = 10;
        unknown.owner = EndpointOwner::default();
        refresh_route(
            &mut tracker,
            110,
            vec![client.clone(), unknown.clone(), listener.clone()],
        );
        assert_eq!(
            route_at(&tracker, id, 110).unwrap().status,
            ConnectionRouteStatus::Unverified
        );
        refresh_route(
            &mut tracker,
            120,
            vec![client.clone(), proxy.clone(), unknown, listener.clone()],
        );
        let route = route_at(&tracker, id, 120).unwrap();
        assert_eq!(route.status, ConnectionRouteStatus::Ambiguous);
        assert!(route.local_proxy.is_none());

        let mut shared_listener = listener.clone();
        shared_listener.pid = client.pid;
        shared_listener.owner = client.owner.clone();
        refresh_route(
            &mut tracker,
            130,
            vec![client, proxy, listener, shared_listener],
        );
        assert_eq!(
            route_at(&tracker, id, 130).unwrap().status,
            ConnectionRouteStatus::Ambiguous
        );
    }

    #[test]
    fn route_requires_matching_ipv6_scopes_in_both_directions() {
        let [mut client, mut proxy, listener] = proxy_pair("fe80::1234", "fe80::2345");
        client.local_scope_id = 7;
        client.remote_scope_id = 7;
        proxy.local_scope_id = 7;
        proxy.remote_scope_id = 8;
        let mut tracker = ConnectionTracker::default();
        refresh_route(
            &mut tracker,
            100,
            vec![client.clone(), proxy.clone(), listener.clone()],
        );
        let id = endpoint_id(&tracker, &client);
        assert_eq!(
            route_at(&tracker, id, 100).unwrap().status,
            ConnectionRouteStatus::Unverified
        );
        proxy.remote_scope_id = 7;
        let mut other_interface = proxy.clone();
        other_interface.local_scope_id = 8;
        other_interface.remote_scope_id = 8;
        refresh_route(
            &mut tracker,
            110,
            vec![client, proxy, listener, other_interface],
        );
        let hop = route_at(&tracker, id, 110).unwrap().local_proxy.unwrap();
        assert_eq!(hop.client.address, "fe80::1234%7");
        assert_eq!(hop.proxy.address, "fe80::2345%7");
    }

    #[test]
    fn route_uses_known_accept_direction_and_rejects_proxy_initiated_connections() {
        let [client, proxy, listener] = proxy_pair("127.0.0.1", "127.0.0.1");
        let mut tracker = ConnectionTracker::default();
        let mut open = packet(99, WireTransport::Tcp);
        open.pid = proxy.pid;
        open.local = proxy.local;
        open.remote = proxy.remote.unwrap();
        tracker.tcp_open(&open, &proxy.owner, true).unwrap();
        refresh_route(&mut tracker, 100, vec![client.clone(), proxy.clone()]);
        let id = endpoint_id(&tracker, &client);
        assert!(route_at(&tracker, id, 100).unwrap().local_proxy.is_some());

        open.ticks = packet(101, WireTransport::Tcp).ticks;
        tracker.tcp_open(&open, &proxy.owner, false).unwrap();
        // The replacement must wait for a new sample even if the reverse tuple is identical.
        assert!(route_at(&tracker, id, 101).unwrap().local_proxy.is_none());
        refresh_route(&mut tracker, 110, vec![client, proxy, listener]);
        assert!(route_at(&tracker, id, 110).unwrap().local_proxy.is_none());
    }

    #[test]
    fn route_distinguishes_expired_connection_from_unavailable_endpoints_and_pid_reuse() {
        let [mut client, proxy, listener] = proxy_pair("127.0.0.1", "127.0.0.1");
        let mut tracker = ConnectionTracker::default();
        refresh_route(
            &mut tracker,
            100,
            vec![client.clone(), proxy.clone(), listener.clone()],
        );
        let id = endpoint_id(&tracker, &client);
        assert_eq!(
            route_at(&tracker, id, 100 + ENDPOINT_MAX_AGE_MS + 1)
                .unwrap_err()
                .code,
            ErrorCode::SourceUnavailable
        );

        refresh_route(&mut tracker, 110, vec![proxy.clone(), listener.clone()]);
        assert_eq!(
            route_at(&tracker, id, 110).unwrap_err().code,
            ErrorCode::QueryExpired
        );
        client.owner.process.as_mut().unwrap().start_time_utc += 1;
        refresh_route(&mut tracker, 120, vec![client.clone(), proxy, listener]);
        assert_eq!(
            route_at(&tracker, id, 120).unwrap_err().code,
            ErrorCode::QueryExpired
        );
        let current_id = endpoint_id(&tracker, &client);
        let hop = route_at(&tracker, current_id, 120)
            .unwrap()
            .local_proxy
            .unwrap();
        assert_eq!(Some(hop.client_process), client.owner.process);
    }

    #[test]
    fn route_respects_stop_capture_cancellation_and_the_existing_endpoint_budget() {
        let [client, proxy, listener] = proxy_pair("127.0.0.1", "127.0.0.1");
        let mut tracker = ConnectionTracker::default();
        refresh_route(&mut tracker, 100, vec![client.clone(), proxy, listener]);
        let id = endpoint_id(&tracker, &client);
        let snapshot = tracker.snapshot();
        let route = snapshot
            .route(id, 100, &RequestControl::default(), |a, b| {
                let (a_flags, mut b_flags) = proxy_flags(a, b);
                b_flags.disable_app_capture = b == Some(3);
                (a_flags, b_flags)
            })
            .unwrap()
            .route;
        assert_eq!(route.status, ConnectionRouteStatus::Unverified);
        assert!(route.local_proxy.is_none());
        let stopped = snapshot
            .route(id, 100, &RequestControl::default(), |a, b| {
                let (mut a_flags, b_flags) = proxy_flags(a, b);
                a_flags.disable_app_capture = a == Some(2);
                (a_flags, b_flags)
            })
            .unwrap_err();
        assert_eq!(stopped.code, ErrorCode::QueryExpired);

        let control = RequestControl::default();
        let cancelled = snapshot
            .route(id, 100, &control, |a, b| {
                control.cancel().unwrap();
                proxy_flags(a, b)
            })
            .unwrap_err();
        assert_eq!(cancelled.code, ErrorCode::Cancelled);

        let oversized = tracker
            .refresh(EndpointTable {
                at_ms: 101,
                rows: vec![client; MAX_CONNECTIONS + 1],
            })
            .unwrap_err();
        assert_eq!(oversized.code, ErrorCode::ResponseTooLarge);
        assert_eq!(tracker.as_of_ms(), 100);
    }

    #[test]
    fn udp_route_reports_only_the_observed_source_interface() {
        let mut tracker = ConnectionTracker::default();
        refresh_route(&mut tracker, 100, vec![]);
        let p = packet(100, WireTransport::Udp);
        tracker
            .observe(&p, &owner(1), Some(41), Some(42), None)
            .unwrap();
        let id = tracker.flows.values().next().unwrap().row.connection_id;
        let route = route_at(&tracker, id, 100).unwrap();
        assert_eq!(route.status, ConnectionRouteStatus::Unverified);
        assert!(route.local_proxy.is_none());
        let [path] = route.network_path.as_slice() else {
            panic!("expected one path")
        };
        assert_eq!(path.source, NetworkPathSource::ObservedSourceInterface);
        assert_eq!(path.source_address, p.local.address.to_string());
        assert_eq!(path.destination_address, p.remote.address.to_string());
        assert_eq!(path.adapter_id, Some(41));
        assert_eq!(path.profile_id, Some(42));
        assert_eq!(path.next_hop, None);
    }

    #[test]
    fn unique_ipv6_scope_enrichment_preserves_bytes_identity_and_frozen_snapshot() {
        let mut tracker = ConnectionTracker::default();
        let owner = owner(1);
        let mut p = packet(100, WireTransport::Tcp);
        p.local.address = "fe80::1".parse().unwrap();
        p.remote.address = "fe80::2".parse().unwrap();
        tracker
            .tcp_open(&packet_for_ticks(p, 90), &owner, false)
            .unwrap();
        tracker.observe(&p, &owner, Some(7), Some(8), None).unwrap();
        let frozen = tracker.snapshot();
        let original = frozen.connection_rows(&query(), 100).unwrap().remove(0);
        let mut scoped = endpoint(owner.clone(), &p, ConnectionState::Established);
        scoped.local_scope_id = 7;
        scoped.remote_scope_id = 7;
        tracker
            .refresh(EndpointTable {
                at_ms: 110,
                rows: vec![scoped],
            })
            .unwrap();
        let enriched = tracker.connection_rows(&query(), 110).unwrap().remove(0);
        assert_eq!(enriched.connection_id, original.connection_id);
        assert_eq!(enriched.total.bytes, original.total.bytes);
        assert!(enriched.local.address.ends_with("%7"));
        tracker
            .observe(&packet_for_ticks(p, 120), &owner, Some(7), Some(8), None)
            .unwrap();
        assert_eq!(
            tracker.connection_rows(&query(), 120).unwrap()[0]
                .total
                .bytes
                .rx,
            74
        );
        assert_eq!(
            frozen.connection_rows(&query(), 120).unwrap()[0]
                .total
                .bytes
                .rx,
            37
        );
    }
    fn packet_for_ticks(mut packet: Packet, at_ms: i64) -> Packet {
        packet.ticks = 116_444_736_000_000_000 + at_ms * 10_000;
        packet
    }
    #[test]
    fn delayed_connect_enriches_existing_flow_but_later_reuse_resets_it() {
        let mut tracker = ConnectionTracker::default();
        let owner = owner(1);
        tracker
            .observe(&packet(110, WireTransport::Tcp), &owner, None, None, None)
            .unwrap();
        let id = tracker.connection_rows(&query(), 110).unwrap()[0].connection_id;
        tracker
            .tcp_open(&packet(100, WireTransport::Tcp), &owner, false)
            .unwrap();
        let row = tracker.connection_rows(&query(), 110).unwrap().remove(0);
        assert_eq!(row.connection_id, id);
        assert_eq!(row.total.bytes.rx, 37);
        assert_eq!(row.observed_from_ms, 100);
        tracker
            .tcp_open(&packet(120, WireTransport::Tcp), &owner, false)
            .unwrap();
        let row = tracker.connection_rows(&query(), 120).unwrap().remove(0);
        assert_ne!(row.connection_id, id);
        assert_eq!(row.total.bytes.total(), 0);
    }

    #[test]
    fn tuple_and_pid_reuse_get_new_ids_without_inherited_bytes() {
        let mut t = ConnectionTracker::default();
        let old = owner(1);
        let p = packet(1000, WireTransport::Tcp);
        t.refresh(EndpointTable {
            at_ms: 900,
            rows: vec![endpoint(old.clone(), &p, ConnectionState::CloseWait)],
        })
        .unwrap();
        let initial = t.connection_rows(&query(), 1000).unwrap();
        assert_eq!(initial[0].observed_from_ms, 900);
        assert_eq!(initial[0].total.availability, Availability::NoData);
        t.observe(&p, &old, None, None, None).unwrap();
        let first = t.connection_rows(&query(), 1000).unwrap();
        assert_eq!(first[0].total.bytes.rx, 37);
        assert_eq!(first[0].state, ConnectionState::CloseWait);
        t.tcp_close(&p, old.process).unwrap();
        assert!(t.connection_rows(&query(), 1000).unwrap().is_empty());
        let later = packet(1100, WireTransport::Tcp);
        t.tcp_open(&later, &old, false).unwrap();
        let second = t.connection_rows(&query(), 1100).unwrap();
        assert!(second[0].connection_id > first[0].connection_id);
        assert_eq!(second[0].total.bytes.total(), 0);
        assert_eq!(second[0].observed_from_ms, 1100);
        let new = owner(2);
        t.refresh(EndpointTable {
            at_ms: 1200,
            rows: vec![endpoint(new.clone(), &later, ConnectionState::Established)],
        })
        .unwrap();
        let third = t.connection_rows(&query(), 1200).unwrap();
        assert_eq!(third.len(), 1);
        assert!(third[0].connection_id > second[0].connection_id);
        assert_eq!(third[0].process, new.process);
        assert_eq!(third[0].total.bytes.total(), 0);
        // Previously returned snapshots are immutable even after subsequent bytes.
        t.observe(&packet(1300, WireTransport::Tcp), &new, None, None, None)
            .unwrap();
        assert_eq!(third[0].total.bytes.total(), 0);
    }
    #[test]
    fn same_millisecond_tuple_reuse_rejects_late_old_lifecycle_and_bytes() {
        let mut t = ConnectionTracker::default();
        let o = owner(1);
        let mut p = packet(1000, WireTransport::Tcp);
        t.tcp_open(&p, &o, false).unwrap();
        let old = t.connection_rows(&query(), 1000).unwrap()[0].connection_id;
        p.ticks += 1;
        t.tcp_close(&p, o.process).unwrap();
        // An older table and a delayed packet from the closed flow cannot resurrect it.
        t.refresh(EndpointTable {
            at_ms: 999,
            rows: vec![endpoint(o.clone(), &p, ConnectionState::Established)],
        })
        .unwrap();
        t.observe(&packet(1000, WireTransport::Tcp), &o, None, None, None)
            .unwrap();
        assert!(t.connection_rows(&query(), 1000).unwrap().is_empty());
        p.ticks += 1;
        t.tcp_open(&p, &o, false).unwrap();
        let current = t.connection_rows(&query(), 1000).unwrap()[0].connection_id;
        assert!(current > old);
        let mut late = p;
        late.ticks -= 1;
        t.tcp_close(&late, o.process).unwrap();
        t.observe(&late, &o, None, None, None).unwrap();
        let rows = t.connection_rows(&query(), 1000).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].connection_id, current);
        assert_eq!(rows[0].total.bytes.total(), 0);
    }
    #[test]
    fn udp_remote_flow_requires_real_event_and_expires_at_thirty_seconds() {
        let mut t = ConnectionTracker::default();
        let p = packet(10, WireTransport::Udp);
        let mut binding = endpoint(owner(1), &p, ConnectionState::Unknown);
        binding.remote = None;
        t.refresh(EndpointTable {
            at_ms: 0,
            rows: vec![binding],
        })
        .unwrap();
        assert!(t.connection_rows(&query(), 0).unwrap().is_empty());
        assert_eq!(t.port_rows(&ports()).unwrap()[0].kind, PortKind::UdpBound);
        t.observe(&p, &owner(1), Some(1), Some(2), None).unwrap();
        let first = t.connection_rows(&query(), 30_009).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].state, ConnectionState::UdpRecent);
        assert!(t.connection_rows(&query(), 30_010).unwrap().is_empty());
        t.observe(
            &packet(30_010, WireTransport::Udp),
            &owner(1),
            None,
            None,
            None,
        )
        .unwrap();
        let second = t.connection_rows(&query(), 30_010).unwrap();
        assert!(second[0].connection_id > first[0].connection_id);
        assert_eq!(second[0].total.bytes.rx, 37);
    }
    #[test]
    fn port_bindings_preserve_shared_unknown_owners_and_exclude_established_tcp() {
        let mut t = ConnectionTracker::default();
        let p = packet(1000, WireTransport::Tcp);
        let mut listen = endpoint(owner(1), &p, ConnectionState::Listen);
        listen.remote = None;
        let mut shared = listen.clone();
        shared.pid = 0;
        shared.owner = EndpointOwner::default();
        let established = endpoint(
            owner(1),
            &packet(1000, WireTransport::Tcp),
            ConnectionState::Established,
        );
        let mut udp = listen.clone();
        udp.transport = WireTransport::Udp;
        udp.state = ConnectionState::Unknown;
        t.refresh(EndpointTable {
            at_ms: 1000,
            rows: vec![listen, shared, established, udp],
        })
        .unwrap();
        let rows = t.port_rows(&ports()).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(
            rows.iter()
                .filter(|r| r.kind == PortKind::TcpListen)
                .count(),
            2
        );
        assert!(rows.iter().any(|r| r.pid == 0 && r.process.is_none()));
        assert_eq!(t.connection_rows(&query(), 1000).unwrap().len(), 1);
        for raw in 1..=12 {
            assert_ne!(tcp_state(raw), ConnectionState::Unknown);
        }
    }
    #[test]
    fn disabled_process_drops_connections_and_keeps_its_port_binding() {
        let mut t = ConnectionTracker::default();
        let p = packet(1000, WireTransport::Udp);
        let mut o = owner(1);
        t.observe(&p, &o, None, None, None).unwrap();
        o.capture_disabled = true;
        let mut binding = endpoint(o.clone(), &p, ConnectionState::Unknown);
        binding.remote = None;
        t.refresh(EndpointTable {
            at_ms: 1001,
            rows: vec![binding],
        })
        .unwrap();
        assert!(t.connection_rows(&query(), 1001).unwrap().is_empty());
        assert_eq!(t.port_rows(&ports()).unwrap().len(), 1);
        t.observe(&packet(1002, WireTransport::Udp), &o, None, None, None)
            .unwrap();
        assert!(t.connection_rows(&query(), 1002).unwrap().is_empty());
    }
    #[test]
    fn readonly_all_family_endpoint_enumeration_keeps_raw_pids() {
        let table = enumerate(|_| EndpointOwner::default(), 1234).unwrap();
        assert_eq!(table.at_ms, 1234);
        assert!(table.rows.iter().all(|r| r.owner.process.is_none()));
        assert!(
            table
                .rows
                .iter()
                .filter(|r| r.transport == WireTransport::Udp)
                .all(|r| r.remote.is_none())
        );
    }
}
