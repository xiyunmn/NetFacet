//! Bounded discovery on one selected local interface. No URL fetching or IPv6 sweeping.
use crate::interfaces::{Adapter, Prefix};
use netfacet_core::management::DeviceObservation;
use netfacet_protocol::*;
use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6, UdpSocket},
    os::windows::io::AsRawSocket,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::GetLastError,
        NetworkManagement::{IpHelper::*, Ndis::IfOperStatusUp},
        Networking::{NetworkListManager::*, WinSock::*},
        System::Com::*,
    },
    core::{HRESULT, Result as WinResult},
};

pub const MAX_TARGETS: usize = 1024;
pub const MAX_CONCURRENCY: usize = 32;
pub const TARGET_TIMEOUT_MS: u32 = 500;

#[derive(Debug, Clone)]
pub struct ScanReport {
    pub network_id: Id,
    pub connected: bool,
    pub succeeded: bool,
    /// A successful explicit CIDR scan covers only its sightings, not the entire network.
    pub covers_network: bool,
    pub cancelled: bool,
    pub observations: Vec<DeviceObservation>,
    pub warnings: Vec<String>,
    pub completed_units: u64,
    pub total_units: u64,
}
#[derive(Debug, Clone)]
pub struct Neighbor {
    pub ip: IpAddr,
    pub mac: String,
    /// Stale cache entries are exposed for inspection but do not refresh last_seen.
    pub current_evidence: bool,
}

fn error(code: ErrorCode, message: impl Into<String>) -> ApiError {
    ApiError {
        code,
        message: message.into(),
        native_code: None,
        related_job_id: None,
    }
}
fn os_error(e: windows::core::Error) -> ApiError {
    ApiError {
        code: ErrorCode::OsError,
        message: format!("Network discovery Windows error {}", e.code().0),
        native_code: Some(i64::from(e.code().0)),
        related_job_id: None,
    }
}

fn on_link(ip: IpAddr, p: &Prefix) -> bool {
    match (ip, p.address) {
        (IpAddr::V4(ip), IpAddr::V4(local)) if (1..=32).contains(&p.bits) => {
            let mask = u32::MAX.checked_shl(32 - u32::from(p.bits)).unwrap_or(0);
            u32::from(ip) & mask == u32::from(local) & mask
        }
        (IpAddr::V6(ip), IpAddr::V6(local)) if (1..=128).contains(&p.bits) => {
            let mask = u128::MAX.checked_shl(128 - u32::from(p.bits)).unwrap_or(0);
            u128::from(ip) & mask == u128::from(local) & mask
        }
        _ => false,
    }
}
fn local_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v.is_private() || v.is_link_local(),
        // Global IPv6 unicast may be an on-link NDP neighbor. It is never swept;
        // the only active IPv6 destination is interface-scoped multicast.
        IpAddr::V6(v) => !v.is_unspecified() && !v.is_loopback() && !v.is_multicast(),
    }
}
fn valid_peer(adapter: &Adapter, ip: IpAddr) -> bool {
    local_address(ip)
        && !ip.is_multicast()
        && !ip.is_unspecified()
        && !ip.is_loopback()
        && adapter.prefixes.iter().any(|p| on_link(ip, p))
        && !adapter.prefixes.iter().any(|p| p.address == ip)
}

/// Pure planning: a caller cannot widen the actual connected adapter's on-link range.
pub fn ipv4_targets(
    adapter: &Adapter,
    cidr: Option<&str>,
) -> Result<Vec<(Ipv4Addr, Ipv4Addr)>, ApiError> {
    let prefixes: Vec<_> = adapter
        .prefixes
        .iter()
        .filter_map(|p| match p.address {
            IpAddr::V4(ip) if local_address(p.address) && p.bits > 0 && p.bits <= 32 => {
                Some((ip, p.bits))
            }
            _ => None,
        })
        .collect();
    let ranges: Vec<_> = if let Some(cidr) = cidr {
        let (ip, bits) = cidr.split_once('/').ok_or_else(|| {
            error(
                ErrorCode::InvalidArgument,
                "IPv4 CIDR requires a prefix length",
            )
        })?;
        let ip: Ipv4Addr = ip
            .parse()
            .map_err(|_| error(ErrorCode::InvalidArgument, "Invalid IPv4 scan CIDR"))?;
        let bits: u8 = bits
            .parse()
            .map_err(|_| error(ErrorCode::InvalidArgument, "Invalid IPv4 scan prefix"))?;
        if bits == 0 || bits > 32 || !local_address(IpAddr::V4(ip)) {
            return Err(error(
                ErrorCode::InvalidArgument,
                "Scan range must be local IPv4",
            ));
        }
        let source = prefixes
            .iter()
            .find(|(source, local_bits)| {
                bits >= *local_bits && {
                    let mask = u32::MAX
                        .checked_shl(32 - u32::from(*local_bits))
                        .unwrap_or(0);
                    u32::from(ip) & mask == u32::from(*source) & mask
                }
            })
            .ok_or_else(|| {
                error(
                    ErrorCode::InvalidArgument,
                    "Scan CIDR is outside the selected interface's on-link network",
                )
            })?
            .0;
        vec![(source, ip, bits)]
    } else {
        prefixes
            .iter()
            .map(|(ip, bits)| (*ip, *ip, *bits))
            .collect()
    };
    let mut targets = Vec::new();
    let mut unique = HashSet::new();
    for (source, ip, bits) in ranges {
        let mask = u32::MAX.checked_shl(32 - u32::from(bits)).unwrap_or(0);
        let first = u32::from(ip) & mask;
        let count = 1u64 << (32 - u32::from(bits));
        if count > MAX_TARGETS as u64 + 2 {
            return Err(error(
                ErrorCode::RangeTooLarge,
                "Scan range exceeds 1024 addresses; select a smaller CIDR",
            ));
        }
        for offset in 0..count {
            if bits < 31 && (offset == 0 || offset == count - 1) {
                continue;
            }
            let destination = Ipv4Addr::from(first + offset as u32);
            if !local_address(IpAddr::V4(destination))
                || adapter
                    .prefixes
                    .iter()
                    .any(|p| p.address == IpAddr::V4(destination))
            {
                continue;
            }
            if unique.insert(destination) {
                targets.push((source, destination));
            }
            if targets.len() > MAX_TARGETS {
                return Err(error(
                    ErrorCode::RangeTooLarge,
                    "Scan range exceeds 1024 addresses; select a smaller CIDR",
                ));
            }
        }
    }
    Ok(targets)
}

/// Read-only ARP/NDP enumeration; no probing is performed by this function.
pub fn neighbors(adapter: &Adapter) -> Result<Vec<Neighbor>, ApiError> {
    let mut table = std::ptr::null_mut();
    unsafe {
        GetIpNetTable2(AF_UNSPEC, &mut table)
            .ok()
            .map_err(os_error)?;
    }
    struct Table(*mut std::ffi::c_void);
    impl Drop for Table {
        fn drop(&mut self) {
            unsafe {
                FreeMibTable(self.0);
            }
        }
    }
    let _table = Table(table.cast());
    let rows = unsafe {
        std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize)
    };
    let mut result = Vec::new();
    for row in rows {
        if row.InterfaceIndex != adapter.index
            || unsafe { row.InterfaceLuid.Value } != adapter.luid
            || row.PhysicalAddressLength != 6
            || row.PhysicalAddress[0] & 1 != 0
            || row.PhysicalAddress[..6].iter().all(|v| *v == 0)
            || row.State == NlnsIncomplete
            || row.State == NlnsUnreachable
        {
            continue;
        }
        let ip = unsafe {
            match row.Address.si_family {
                AF_INET => crate::proxy::v4(row.Address.Ipv4.sin_addr.S_un.S_addr),
                AF_INET6 => crate::proxy::v6(row.Address.Ipv6.sin6_addr.u.Byte),
                _ => continue,
            }
        };
        if !valid_peer(adapter, ip) {
            continue;
        }
        result.push(Neighbor {
            ip,
            mac: row.PhysicalAddress[..6]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .join(":"),
            current_evidence: row.State == NlnsReachable,
        });
    }
    Ok(result)
}

fn interface_connected(adapter: &Adapter) -> WinResult<bool> {
    let mut row = MIB_IF_ROW2 {
        InterfaceIndex: adapter.index,
        ..Default::default()
    };
    unsafe {
        GetIfEntry2(&mut row).ok()?;
    }
    Ok(row.OperStatus == IfOperStatusUp && unsafe { row.InterfaceLuid.Value } == adapter.luid)
}
fn network_status(adapter: &Adapter) -> WinResult<(bool, bool)> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
    }
    struct Com;
    impl Drop for Com {
        fn drop(&mut self) {
            unsafe {
                CoUninitialize();
            }
        }
    }
    let _com = Com;
    let manager: INetworkListManager =
        unsafe { CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL)? };
    let connections = unsafe { manager.GetNetworkConnections()? };
    let interface_guid = match &adapter.network.identity {
        NetworkIdentity::Adapter { interface_guid, .. } => interface_guid,
        _ => return Ok((false, true)),
    };
    loop {
        let mut items = [None];
        let mut count = 0;
        unsafe {
            connections.Next(&mut items, Some(&mut count))?;
        }
        if count == 0 {
            break;
        }
        let connection = items[0].take().expect("network connection");
        if format!("{:?}", unsafe { connection.GetAdapterId()? }) == *interface_guid {
            let network = unsafe { connection.GetNetwork()? };
            let category = unsafe { network.GetCategory()? };
            let same_profile = if let Some(profile) = &adapter.profile {
                match &profile.identity {
                    NetworkIdentity::Profile { profile_guid, .. } => {
                        format!("{:?}", unsafe { network.GetNetworkId()? }) == *profile_guid
                    }
                    _ => false,
                }
            } else {
                true
            };
            return Ok((
                same_profile && unsafe { network.IsConnected()? }.as_bool(),
                category != NLM_NETWORK_CATEGORY_PRIVATE
                    && category != NLM_NETWORK_CATEGORY_DOMAIN_AUTHENTICATED,
            ));
        }
    }
    Ok((adapter.profile.is_none(), true))
}

/// Call on a job thread, not the storage writer. Jobs owns the per-adapter exclusivity guard.
pub fn scan(
    adapter: &Adapter,
    request: &DeviceScan,
    settings: &DiscoverySettings,
    cancel: &AtomicBool,
    progress: impl Fn(u64, u64) + Sync,
) -> Result<ScanReport, ApiError> {
    let started = Instant::now();
    if request.adapter_id != adapter.network.id {
        return Err(error(
            ErrorCode::InvalidArgument,
            "Scan adapter identity mismatch",
        ));
    }
    if !settings.enabled {
        return Err(error(
            ErrorCode::InvalidArgument,
            "Device discovery is disabled",
        ));
    }
    let network_id = adapter
        .profile
        .as_ref()
        .map_or(adapter.network.id, |p| p.id);
    let mut report = ScanReport {
        network_id,
        connected: false,
        succeeded: false,
        covers_network: request.ipv4_cidr.is_none(),
        cancelled: false,
        observations: vec![],
        warnings: vec![],
        completed_units: 0,
        total_units: 0,
    };
    if !adapter.network.connected || !interface_connected(adapter).map_err(os_error)? {
        return Ok(report);
    }
    report.connected = true;
    let planned = if settings.arp_ndp || request.ipv4_cidr.is_some() {
        ipv4_targets(adapter, request.ipv4_cidr.as_deref())?
    } else {
        vec![]
    };
    let selected_ips: HashSet<_> = planned.iter().map(|(_, ip)| IpAddr::V4(*ip)).collect();
    let targets = if settings.arp_ndp { planned } else { vec![] };
    let public = match network_status(adapter) {
        Ok((false, _)) => {
            report.connected = false;
            return Ok(report);
        }
        Ok((true, public)) => public,
        Err(e) => {
            report.warnings.push(format!(
                "Network identity/category unavailable ({}); scan cannot establish Missing",
                e.code().0
            ));
            true
        }
    };
    let quiet = settings.quiet_on_public && public;
    let protocols = [
        (settings.mdns, Discovery::Mdns),
        (settings.netbios, Discovery::Netbios),
        (settings.ssdp, Discovery::Ssdp),
    ];
    report.total_units = targets.len() as u64
        + protocols
            .iter()
            .filter(|(enabled, _)| *enabled && !quiet)
            .count() as u64;
    progress(0, report.total_units);
    let completed = AtomicU64::new(0);
    let next = AtomicUsize::new(0);
    let probe_errors = Mutex::new(Vec::<String>::new());
    let progress_lock = Mutex::new(());
    if !targets.is_empty() {
        std::thread::scope(|scope| {
            for _ in 0..MAX_CONCURRENCY.min(targets.len()) {
                let targets = &targets;
                let next = &next;
                let completed = &completed;
                let errors = &probe_errors;
                let progress = &progress;
                let progress_lock = &progress_lock;
                let total = report.total_units;
                scope.spawn(move || {
                    let handle = match unsafe { IcmpCreateFile() } {
                        Ok(h) => h,
                        Err(e) => {
                            errors
                                .lock()
                                .unwrap()
                                .push(format!("ICMP initialization {}", e.code().0));
                            return;
                        }
                    };
                    struct Icmp(windows::Win32::Foundation::HANDLE);
                    impl Drop for Icmp {
                        fn drop(&mut self) {
                            unsafe {
                                let _ = IcmpCloseHandle(self.0);
                            }
                        }
                    }
                    let _handle = Icmp(handle);
                    let mut reply = [0u64; 128];
                    loop {
                        if cancel.load(Ordering::Acquire) {
                            break;
                        }
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some((source, destination)) = targets.get(i) else {
                            break;
                        };
                        if let Err(e) =
                            probe_on_link(adapter.index, handle, *source, *destination, &mut reply)
                        {
                            errors
                                .lock()
                                .unwrap()
                                .push(format!("ICMP probe {}", e.code().0));
                            break;
                        }
                        completed.fetch_add(1, Ordering::AcqRel);
                        let _guard = progress_lock.lock().unwrap();
                        progress(completed.load(Ordering::Acquire), total);
                    }
                });
            }
        });
    }
    let mut hints: HashMap<IpAddr, Option<String>> = HashMap::new();
    for (enabled, kind) in protocols {
        if !enabled || quiet || cancel.load(Ordering::Acquire) {
            continue;
        }
        match discover(adapter, kind, cancel) {
            Ok(found) => {
                for (ip, label) in found {
                    if valid_peer(adapter, ip) {
                        let previous = hints.entry(ip).or_default();
                        if previous.is_none() {
                            *previous = label;
                        }
                    }
                }
            }
            Err(e) => report
                .warnings
                .push(format!("{} discovery: {e}", kind.name())),
        }
        let done = completed.fetch_add(1, Ordering::AcqRel) + 1;
        progress(done, report.total_units);
    }
    report.warnings.extend(probe_errors.into_inner().unwrap());
    // Refresh the interface state after all network calls. Disconnects never mark peers Missing.
    report.connected = interface_connected(adapter).map_err(os_error)?;
    if report.connected {
        match network_status(adapter) {
            Ok((same, _)) => report.connected = same,
            Err(e) => report.warnings.push(format!(
                "Network identity confirmation failed ({})",
                e.code().0
            )),
        }
    }
    report.cancelled = cancel.load(Ordering::Acquire);
    if report.connected {
        for neighbor in neighbors(adapter)? {
            if (request.ipv4_cidr.is_none() || selected_ips.contains(&neighbor.ip))
                && ((settings.arp_ndp && neighbor.current_evidence)
                    || hints.contains_key(&neighbor.ip))
            {
                report.observations.push(DeviceObservation {
                    mac: neighbor.mac,
                    ip: neighbor.ip.to_string(),
                    label: hints.remove(&neighbor.ip).flatten(),
                });
            }
        }
    }
    report.completed_units = completed.load(Ordering::Acquire);
    let time_budget = Duration::from_millis(
        (targets.len().div_ceil(MAX_CONCURRENCY) as u64
            + protocols
                .iter()
                .filter(|(enabled, _)| *enabled && !quiet)
                .count() as u64)
            * u64::from(TARGET_TIMEOUT_MS)
            + 2500,
    );
    if started.elapsed() > time_budget {
        report.warnings.push("Scan exceeded its active time budget (sleep or network stall); Missing is not inferred".into());
    }
    report.succeeded = report.connected
        && !report.cancelled
        && report.warnings.is_empty()
        && report.completed_units == report.total_units
        && (settings.arp_ndp || protocols.iter().any(|(enabled, _)| *enabled && !quiet));
    Ok(report)
}

fn probe_on_link(
    index: u32,
    handle: windows::Win32::Foundation::HANDLE,
    source: Ipv4Addr,
    destination: Ipv4Addr,
    reply: &mut [u64],
) -> WinResult<()> {
    let mut src = SOCKADDR_INET::default();
    let mut dst = SOCKADDR_INET::default();
    src.Ipv4 = SOCKADDR_IN {
        sin_family: AF_INET,
        sin_addr: IN_ADDR {
            S_un: IN_ADDR_0 {
                S_addr: u32::from_ne_bytes(source.octets()),
            },
        },
        ..Default::default()
    };
    dst.Ipv4 = SOCKADDR_IN {
        sin_family: AF_INET,
        sin_addr: IN_ADDR {
            S_un: IN_ADDR_0 {
                S_addr: u32::from_ne_bytes(destination.octets()),
            },
        },
        ..Default::default()
    };
    let mut route = MIB_IPFORWARD_ROW2::default();
    let mut best_source = SOCKADDR_INET::default();
    unsafe {
        GetBestRoute2(
            None,
            index,
            Some(&src),
            &dst,
            0,
            &mut route,
            &mut best_source,
        )
        .ok()?;
    }
    if route.InterfaceIndex != index || unsafe { route.NextHop.Ipv4.sin_addr.S_un.S_addr } != 0 {
        return Err(windows::core::Error::from_hresult(HRESULT(
            0x80070057u32 as i32,
        )));
    }
    let options = IP_OPTION_INFORMATION {
        Ttl: 1,
        ..Default::default()
    };
    let data = b"NetFacet";
    let count = unsafe {
        IcmpSendEcho2Ex(
            handle,
            None,
            None,
            None,
            u32::from_ne_bytes(source.octets()),
            u32::from_ne_bytes(destination.octets()),
            data.as_ptr().cast(),
            data.len() as u16,
            Some(&options),
            reply.as_mut_ptr().cast(),
            std::mem::size_of_val(reply) as u32,
            TARGET_TIMEOUT_MS,
        )
    };
    if count == 0 {
        let status = unsafe { GetLastError() }.0;
        if !matches!(
            status,
            IP_REQ_TIMED_OUT
                | IP_DEST_HOST_UNREACHABLE
                | IP_DEST_NET_UNREACHABLE
                | IP_DEST_PROT_UNREACHABLE
                | IP_DEST_PORT_UNREACHABLE
                | IP_TTL_EXPIRED_TRANSIT
                | IP_TTL_EXPIRED_REASSEM
        ) {
            return Err(windows::core::Error::from_hresult(
                HRESULT::from_components(1, 7, status),
            ));
        }
    } else {
        let status = unsafe { (*(reply.as_ptr().cast::<ICMP_ECHO_REPLY>())).Status };
        if !matches!(
            status,
            IP_SUCCESS
                | IP_REQ_TIMED_OUT
                | IP_DEST_HOST_UNREACHABLE
                | IP_DEST_NET_UNREACHABLE
                | IP_DEST_PROT_UNREACHABLE
                | IP_DEST_PORT_UNREACHABLE
                | IP_TTL_EXPIRED_TRANSIT
                | IP_TTL_EXPIRED_REASSEM
        ) {
            return Err(windows::core::Error::from_hresult(
                HRESULT::from_components(1, 7, status),
            ));
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Discovery {
    Mdns,
    Netbios,
    Ssdp,
}
impl Discovery {
    fn name(self) -> &'static str {
        match self {
            Self::Mdns => "mDNS",
            Self::Netbios => "NetBIOS",
            Self::Ssdp => "SSDP",
        }
    }
}

fn bind_socket(address: IpAddr, index: u32) -> std::io::Result<UdpSocket> {
    let bind = match address {
        IpAddr::V4(ip) => SocketAddr::from((ip, 0)),
        IpAddr::V6(ip) => SocketAddr::V6(SocketAddrV6::new(ip, 0, 0, index)),
    };
    let socket = UdpSocket::bind(bind)?;
    socket.set_read_timeout(Some(Duration::from_millis(50)))?;
    let value = if address.is_ipv4() {
        index.to_be()
    } else {
        index
    };
    let (level, option) = if address.is_ipv4() {
        (IPPROTO_IP.0, IP_UNICAST_IF)
    } else {
        (IPPROTO_IPV6.0, IPV6_UNICAST_IF)
    };
    let bytes = value.to_ne_bytes();
    socket_option(&socket, level, option, &bytes)?;
    Ok(socket)
}

fn discover(
    adapter: &Adapter,
    kind: Discovery,
    cancel: &AtomicBool,
) -> std::io::Result<HashMap<IpAddr, Option<String>>> {
    let mut sockets = Vec::new();
    let mut families = HashSet::new();
    for prefix in &adapter.prefixes {
        if !local_address(prefix.address) || !families.insert(prefix.address.is_ipv4()) {
            continue;
        }
        if matches!(kind, Discovery::Netbios) && prefix.address.is_ipv6() {
            continue;
        }
        let socket = bind_socket(prefix.address, adapter.index)?;
        let (destination, packet) = match (kind, prefix.address) {
            (Discovery::Mdns, IpAddr::V4(ip)) => {
                socket_option(&socket, IPPROTO_IP.0, IP_MULTICAST_IF, &ip.octets())?;
                socket.set_multicast_ttl_v4(1)?;
                (
                    SocketAddr::from((Ipv4Addr::new(224, 0, 0, 251), 5353)),
                    mdns_query(),
                )
            }
            (Discovery::Ssdp, IpAddr::V4(ip)) => {
                socket_option(&socket, IPPROTO_IP.0, IP_MULTICAST_IF, &ip.octets())?;
                socket.set_multicast_ttl_v4(1)?;
                (SocketAddr::from((Ipv4Addr::new(239,255,255,250),1900)),b"M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 1\r\nST: ssdp:all\r\n\r\n".to_vec())
            }
            (Discovery::Netbios, IpAddr::V4(ip)) => {
                if prefix.bits >= 31 {
                    continue;
                }
                socket.set_broadcast(true)?;
                let mask = u32::MAX
                    .checked_shl(32 - u32::from(prefix.bits))
                    .unwrap_or(0);
                (
                    SocketAddr::from((Ipv4Addr::from(u32::from(ip) | !mask), 137)),
                    netbios_query(),
                )
            }
            (kind, IpAddr::V6(_)) => {
                let interface = adapter.index.to_ne_bytes();
                let hops = 1u32.to_ne_bytes();
                socket_option(&socket, IPPROTO_IPV6.0, IPV6_MULTICAST_IF, &interface)?;
                socket_option(&socket, IPPROTO_IPV6.0, IPV6_MULTICAST_HOPS, &hops)?;
                let (group, port, packet) = if matches!(kind, Discovery::Mdns) {
                    ("ff02::fb", 5353, mdns_query())
                } else {
                    ("ff02::c",1900,b"M-SEARCH * HTTP/1.1\r\nHOST: [ff02::c]:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 1\r\nST: ssdp:all\r\n\r\n".to_vec())
                };
                (
                    SocketAddr::V6(SocketAddrV6::new(
                        group.parse::<Ipv6Addr>().unwrap(),
                        port,
                        0,
                        adapter.index,
                    )),
                    packet,
                )
            }
        };
        socket.send_to(&packet, destination)?;
        sockets.push(socket);
    }
    let deadline = Instant::now() + Duration::from_millis(500);
    let mut found = HashMap::new();
    let mut buffer = [0u8; 8192];
    let mut packets = 0;
    while Instant::now() < deadline
        && !cancel.load(Ordering::Acquire)
        && packets < 256
        && !sockets.is_empty()
    {
        for socket in &sockets {
            if Instant::now() >= deadline || cancel.load(Ordering::Acquire) {
                break;
            }
            match socket.recv_from(&mut buffer) {
                Ok((len, peer)) => {
                    packets += 1;
                    if !valid_peer(adapter, peer.ip()) {
                        continue;
                    }
                    let bytes = &buffer[..len];
                    let label = match kind {
                        Discovery::Mdns if peer.port() == 5353 => match mdns_response(bytes) {
                            Some(label) => label,
                            None => continue,
                        },
                        Discovery::Netbios if peer.port() == 137 => match netbios_response(bytes) {
                            Some(label) => label,
                            None => continue,
                        },
                        Discovery::Ssdp if peer.port() == 1900 => {
                            let Ok(text) = std::str::from_utf8(bytes) else {
                                continue;
                            };
                            if !text.starts_with("HTTP/1.1 200") || !text.contains("\r\n\r\n") {
                                continue;
                            }
                            // LOCATION is deliberately never fetched. Source address is the evidence.
                            None
                        }
                        _ => continue,
                    };
                    found.entry(peer.ip()).or_insert(label);
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(found)
}

fn socket_option(socket: &UdpSocket, level: i32, option: i32, value: &[u8]) -> std::io::Result<()> {
    if unsafe {
        setsockopt(
            SOCKET(socket.as_raw_socket() as usize),
            level,
            option,
            Some(value),
        )
    } == SOCKET_ERROR
    {
        Err(std::io::Error::from_raw_os_error(
            unsafe { WSAGetLastError() }.0,
        ))
    } else {
        Ok(())
    }
}

fn mdns_query() -> Vec<u8> {
    let mut packet = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in ["_services", "_dns-sd", "_udp", "local"] {
        packet.push(label.len() as u8);
        packet.extend_from_slice(label.as_bytes());
    }
    packet.extend_from_slice(&[0, 0, 12, 0x80, 1]);
    packet
}
fn dns_name(bytes: &[u8], offset: &mut usize) -> Option<String> {
    let mut cursor = *offset;
    let mut jumped = false;
    let mut labels = Vec::new();
    let mut visited = HashSet::new();
    for _ in 0..64 {
        if !visited.insert(cursor) {
            return None;
        }
        let size = *bytes.get(cursor)?;
        cursor += 1;
        if size & 0xc0 == 0xc0 {
            let low = *bytes.get(cursor)?;
            cursor += 1;
            if !jumped {
                *offset = cursor;
                jumped = true;
            }
            cursor = (usize::from(size & 0x3f) << 8) | usize::from(low);
            continue;
        }
        if size & 0xc0 != 0 {
            return None;
        }
        if size == 0 {
            if !jumped {
                *offset = cursor;
            }
            let value = labels.join(".");
            return (value.len() <= 253).then_some(value);
        }
        let label = std::str::from_utf8(bytes.get(cursor..cursor + usize::from(size))?).ok()?;
        if label.chars().any(char::is_control) {
            return None;
        }
        labels.push(label.to_owned());
        cursor += usize::from(size);
    }
    None
}
fn be16(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_be_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}
fn mdns_response(bytes: &[u8]) -> Option<Option<String>> {
    if bytes.len() < 12 || bytes[2] & 0x80 == 0 || bytes[3] & 15 != 0 {
        return None;
    }
    let questions = be16(bytes, 4)?;
    let records =
        u32::from(be16(bytes, 6)?) + u32::from(be16(bytes, 8)?) + u32::from(be16(bytes, 10)?);
    if questions > 64 || records > 128 || records == 0 {
        return None;
    }
    let mut offset = 12;
    let mut label = None;
    for _ in 0..questions {
        dns_name(bytes, &mut offset)?;
        offset = offset.checked_add(4)?;
        bytes.get(..offset)?;
    }
    for _ in 0..records {
        let name = dns_name(bytes, &mut offset)?;
        let kind = be16(bytes, offset)?;
        let length = usize::from(be16(bytes, offset + 8)?);
        offset += 10;
        let end = offset.checked_add(length)?;
        bytes.get(offset..end)?;
        let candidate = match kind {
            1 | 28 => Some(name),
            12 => {
                let mut p = offset;
                let name = dns_name(bytes, &mut p)?;
                if p > end {
                    return None;
                }
                Some(name)
            }
            33 if length >= 7 => {
                let mut p = offset + 6;
                let name = dns_name(bytes, &mut p)?;
                if p > end {
                    return None;
                }
                Some(name)
            }
            _ => None,
        };
        if let Some(candidate) = candidate.filter(|s| s.ends_with(".local") && !s.starts_with('_'))
        {
            let short = candidate
                .split("._")
                .next()
                .unwrap_or(&candidate)
                .trim_end_matches(".local");
            if !short.is_empty() && short.len() <= 256 {
                label = Some(short.to_owned());
            }
        }
        offset = end;
    }
    Some(label)
}
fn netbios_query() -> Vec<u8> {
    let mut p = vec![0x4e, 0x53, 0, 0x10, 0, 1, 0, 0, 0, 0, 0, 0, 32];
    let mut name = [0u8; 16];
    name[0] = b'*';
    for b in name {
        p.push(b'A' + (b >> 4));
        p.push(b'A' + (b & 15));
    }
    p.extend_from_slice(&[0, 0, 0x21, 0, 1]);
    p
}
fn netbios_response(bytes: &[u8]) -> Option<Option<String>> {
    if bytes.len() < 12 || bytes[..2] != [0x4e, 0x53] || bytes[2] & 0x80 == 0 || bytes[3] & 15 != 0
    {
        return None;
    }
    let questions = be16(bytes, 4)?;
    let answers = be16(bytes, 6)?;
    if questions > 16 || answers == 0 || answers > 32 {
        return None;
    }
    let mut offset = 12;
    for _ in 0..questions {
        dns_name(bytes, &mut offset)?;
        offset += 4;
        bytes.get(..offset)?;
    }
    for _ in 0..answers {
        dns_name(bytes, &mut offset)?;
        let kind = be16(bytes, offset)?;
        let length = usize::from(be16(bytes, offset + 8)?);
        offset += 10;
        let end = offset.checked_add(length)?;
        let data = bytes.get(offset..end)?;
        if kind == 0x21 {
            let count = usize::from(*data.first()?);
            if count > 64 || data.len() < 1 + count * 18 + 6 {
                return None;
            }
            for name in data[1..1 + count * 18].chunks_exact(18) {
                if name[15] == 0 && name[16] & 0x80 == 0 {
                    let label = std::str::from_utf8(&name[..15]).ok()?.trim();
                    if !label.is_empty() && !label.chars().any(char::is_control) {
                        return Some(Some(label.into()));
                    }
                }
            }
            return Some(None);
        }
        offset = end;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    fn adapter() -> Adapter {
        Adapter {
            network: NetworkRow {
                id: 1,
                name: "test".into(),
                identity: NetworkIdentity::Adapter {
                    interface_guid: "test".into(),
                    class: AdapterClass::Physical,
                },
                connected: true,
                removed: false,
                linked_ids: vec![],
            },
            profile: None,
            luid: 0,
            index: 1,
            octets: Bytes::default(),
            prefixes: vec![Prefix {
                address: "192.168.1.7".parse().unwrap(),
                bits: 24,
            }],
        }
    }
    #[test]
    fn plans_only_selected_on_link_private_range() {
        let a = adapter();
        assert_eq!(ipv4_targets(&a, None).unwrap().len(), 253);
        assert!(ipv4_targets(&a, Some("192.168.2.0/24")).is_err());
        assert!(ipv4_targets(&a, Some("8.8.8.8/32")).is_err());
        assert_eq!(
            ipv4_targets(&a, Some("192.168.1.128/25")).unwrap().len(),
            126
        );
        let mut large = a;
        large.prefixes[0].bits = 16;
        assert_eq!(
            ipv4_targets(&large, None).unwrap_err().code,
            ErrorCode::RangeTooLarge
        );
    }
    #[test]
    fn malformed_discovery_packets_are_bounded() {
        let cyclic = [0xc0, 0];
        let mut offset = 0;
        assert!(dns_name(&cyclic, &mut offset).is_none());
        assert!(mdns_response(&[0; 12]).is_none());
        assert!(netbios_response(&[0; 12]).is_none());
    }
    #[test]
    fn real_wire_layouts_produce_names_without_fetching_external_metadata() {
        let mut mdns = vec![
            0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0, 4, b'h', b'o', b's', b't', 5, b'l', b'o', b'c',
            b'a', b'l', 0,
        ];
        mdns.extend_from_slice(&[0, 1, 0, 1, 0, 0, 0, 120, 0, 4, 192, 168, 1, 2]);
        assert_eq!(mdns_response(&mdns), Some(Some("host".into())));
        let mut netbios = vec![
            0x4e, 0x53, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0x21, 0, 1, 0, 0, 0, 60, 0, 25, 1,
        ];
        netbios.extend_from_slice(b"LAPTOP         ");
        netbios.extend_from_slice(&[0, 0, 0, 2, 0, 0, 0, 0, 1]);
        assert_eq!(netbios_response(&netbios), Some(Some("LAPTOP".into())));
        netbios.pop();
        assert!(netbios_response(&netbios).is_none());
    }
    #[test]
    fn real_neighbor_enumeration_is_read_only() {
        let snapshot = crate::interfaces::sample().unwrap();
        let mut adapters = 0;
        let mut rows = 0;
        for a in snapshot.adapters.iter().filter(|a| a.network.connected) {
            adapters += 1;
            rows += neighbors(a).unwrap().len();
        }
        eprintln!(
            "Read-only GetIpNetTable2: {adapters} connected adapters, {rows} eligible ARP/NDP neighbors"
        );
    }
}
