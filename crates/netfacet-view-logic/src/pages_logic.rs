//! Pure Rust view logic for Connections, Firewall, Devices, Notifications, and Quality/SRUM indicators.
//!
//! Zero GPUI dependency — independently unit-tested via `cargo test -p netfacet-view-logic`.

use std::collections::HashMap;

use netfacet_protocol::{
    AdapterClass, Amount, AppIdentity, AppKind, Availability, ComponentState, ConnectionRow,
    ConnectionState, DevicePresence, DeviceRow, Diagnostics, FirewallAction, FirewallDirection,
    FirewallProtocol, FirewallSpec, FirewallTarget, HostRow, Id, NameEvidence, NetworkIdentity,
    NetworkRow, NotificationKind, NotificationPayload, NotificationRow, PortKind, PortRange,
    PortRow, ProcessKey, SortField, SyncState, Transport, quality_flags,
};

use crate::{
    format::{SizeBase, fmt_size},
    history_nav::ordinal_to_ymd,
};

pub fn has_srum_coarse(flags: u32) -> bool {
    (flags & quality_flags::SRUM_COARSE) != 0
}

pub fn quality_flag_labels(flags: u32) -> Vec<&'static str> {
    let mut out = Vec::new();
    if (flags & quality_flags::SRUM_COARSE) != 0 {
        out.push("SRUM 粗粒度");
    }
    if (flags & quality_flags::ETW_LOSS) != 0 {
        out.push("ETW 存在丢包");
    }
    if (flags & quality_flags::DECODE_LOSS) != 0 {
        out.push("解码异常");
    }
    if (flags & quality_flags::COUNTER_RESET) != 0 {
        out.push("计数器重置");
    }
    if (flags & quality_flags::BOUNDARY_UNCERTAIN) != 0 {
        out.push("边界不确定");
    }
    if (flags & quality_flags::SOURCE_GAP) != 0 {
        out.push("存在采集空洞");
    }
    out
}

pub fn name_evidence_label(evidence: NameEvidence) -> &'static str {
    match evidence {
        NameEvidence::Ip => "原始 IP",
        NameEvidence::Dns => "DNS 解析",
        NameEvidence::Ptr => "PTR 反向解析",
    }
}

pub fn connection_state_label(state: ConnectionState) -> &'static str {
    match state {
        ConnectionState::Closed => "CLOSED",
        ConnectionState::Listen => "LISTEN",
        ConnectionState::SynSent => "SYN_SENT",
        ConnectionState::SynReceived => "SYN_RECV",
        ConnectionState::Established => "ESTABLISHED",
        ConnectionState::FinWait1 => "FIN_WAIT_1",
        ConnectionState::FinWait2 => "FIN_WAIT_2",
        ConnectionState::CloseWait => "CLOSE_WAIT",
        ConnectionState::Closing => "CLOSING",
        ConnectionState::LastAck => "LAST_ACK",
        ConnectionState::TimeWait => "TIME_WAIT",
        ConnectionState::DeleteTcb => "DELETE_TCB",
        ConnectionState::UdpRecent => "UDP 活跃流",
        ConnectionState::Unknown => "未知",
    }
}

pub fn port_kind_label(kind: PortKind) -> &'static str {
    match kind {
        PortKind::TcpListen => "TCP 监听",
        PortKind::UdpBound => "UDP 绑定",
    }
}

pub fn sync_state_label(state: SyncState) -> &'static str {
    match state {
        SyncState::Pending => "同步中",
        SyncState::Applied => "已应用",
        SyncState::Failed => "应用失败",
        SyncState::Drifted => "已漂移",
    }
}

pub fn firewall_action_label(action: FirewallAction) -> &'static str {
    match action {
        FirewallAction::Allow => "允许",
        FirewallAction::Block => "阻止",
    }
}

pub fn firewall_direction_label(dir: FirewallDirection) -> &'static str {
    match dir {
        FirewallDirection::Inbound => "入站",
        FirewallDirection::Outbound => "出站",
    }
}

pub fn firewall_protocol_label(proto: FirewallProtocol) -> &'static str {
    match proto {
        FirewallProtocol::Any => "全部协议",
        FirewallProtocol::Tcp => "TCP",
        FirewallProtocol::Udp => "UDP",
    }
}

pub fn profile_mask_label(mask: u8) -> String {
    let mut parts = Vec::new();
    if (mask & 1) != 0 {
        parts.push("域");
    }
    if (mask & 2) != 0 {
        parts.push("专用");
    }
    if (mask & 4) != 0 {
        parts.push("公用");
    }
    if parts.is_empty() {
        "无".to_string()
    } else {
        parts.join(" / ")
    }
}

/// Formats `Amount` bytes accurately: never fabricates `0 B` for `NoData`, `Disabled`, or `NotApplicable`.
pub fn fmt_amount_value(bytes: u64, availability: Availability, base: SizeBase) -> String {
    match availability {
        Availability::Complete | Availability::Partial => fmt_size(bytes, base),
        Availability::NoData | Availability::Disabled | Availability::NotApplicable => "—".into(),
    }
}

/// Formats a UTC unix millisecond timestamp with a UTC offset in minutes as `YYYY-MM-DD HH:MM:SS`.
pub fn fmt_local_datetime(utc_ms: i64, utc_offset_minutes: i32) -> String {
    let local_ms = utc_ms.saturating_add(i64::from(utc_offset_minutes) * 60_000);
    let day_ord = local_ms.div_euclid(86_400_000);
    let (y, m, d) = ordinal_to_ymd(day_ord);
    let secs = local_ms.rem_euclid(86_400_000) / 1000;
    let h = secs / 3600;
    let min = (secs % 3600) / 60;
    let s = secs % 60;
    format!("{y:04}-{m:02}-{d:02} {h:02}:{min:02}:{s:02}")
}

/// ProcessKey preserves Windows FILETIME precision; convert only for display.
pub fn fmt_process_start_time(filetime_ticks: i64, utc_offset_minutes: i32) -> String {
    let unix_ms = filetime_ticks.div_euclid(10_000) - 11_644_473_600_000;
    fmt_local_datetime(unix_ms, utc_offset_minutes)
}

#[test]
fn process_filetime_display_uses_windows_epoch_and_tick_units() {
    assert_eq!(fmt_process_start_time(116_444_736_000_000_000, 0), "1970-01-01 00:00:00");
    let ticks = 116_444_736_000_000_000 + 1_767_225_600_000 * 10_000;
    assert_eq!(fmt_process_start_time(ticks, 480), "2026-01-01 08:00:00");
}

/// Parses comma-separated ports or port ranges (e.g. `80, 443, 8000-8080`). Empty input -> empty vec.
pub fn parse_port_ranges(raw: &str) -> Result<Vec<PortRange>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for token in trimmed.split([',', '，', ';']) {
        let tok = token.trim();
        if tok.is_empty() {
            continue;
        }
        if let Some((a, b)) = tok.split_once('-') {
            let first: u16 = a
                .trim()
                .parse()
                .map_err(|_| format!("无效起始端口：{a}"))?;
            let last: u16 = b
                .trim()
                .parse()
                .map_err(|_| format!("无效结束端口：{b}"))?;
            if first == 0 || last == 0 || first > last {
                return Err(format!("端口区间非法：{tok}（需满足 1 <= 起始 <= 结束 <= 65535）"));
            }
            out.push(PortRange { first, last });
        } else {
            let port: u16 = tok.parse().map_err(|_| format!("无效端口：{tok}"))?;
            if port == 0 {
                return Err("端口号不能为 0".into());
            }
            out.push(PortRange {
                first: port,
                last: port,
            });
        }
    }
    Ok(out)
}

pub fn format_port_ranges(ranges: &[PortRange]) -> String {
    ranges
        .iter()
        .map(|r| {
            if r.first == r.last {
                r.first.to_string()
            } else {
                format!("{}-{}", r.first, r.last)
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Parses comma-separated remote IPv4/IPv6 addresses or CIDRs with basic structural validation.
pub fn parse_remote_cidrs(raw: &str) -> Result<Vec<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for token in trimmed.split([',', '，', ';']) {
        let tok = token.trim();
        if tok.is_empty() {
            continue;
        }
        if let Some((ip_part, prefix_part)) = tok.split_once('/') {
            let ip: std::net::IpAddr = ip_part
                .trim()
                .parse()
                .map_err(|_| format!("无效 IP 地址：{ip_part}"))?;
            let prefix: u8 = prefix_part
                .trim()
                .parse()
                .map_err(|_| format!("无效掩码长度：{prefix_part}"))?;
            let max_prefix = if ip.is_ipv4() { 32 } else { 128 };
            if prefix > max_prefix {
                return Err(format!("CIDR 掩码 /{prefix} 超出范围（最大 /{max_prefix}）"));
            }
            out.push(format!("{ip}/{prefix}"));
        } else {
            let ip: std::net::IpAddr = tok
                .parse()
                .map_err(|_| format!("无效远程 IP/CIDR：{tok}"))?;
            out.push(ip.to_string());
        }
    }
    Ok(out)
}

/// Validates Windows AppContainer Package SID syntax (`S-1-15-2-<u32>-...`), matching `netfacet-core`.
/// Rejects raw MSIX package family names so family strings are NEVER stored in `FirewallTarget::PackageSid`.
pub fn is_valid_package_sid(sid: &str) -> bool {
    let s = sid.trim();
    if !s.starts_with("S-1-15-2-") || s.len() > 256 {
        return false;
    }
    let rest = &s[9..];
    !rest.is_empty()
        && rest
            .split('-')
            .all(|part| !part.is_empty() && part.parse::<u32>().is_ok())
}

pub fn validate_firewall_spec(spec: &FirewallSpec) -> Result<(), String> {
    if spec.name.trim().is_empty() {
        return Err("防火墙规则名称不能为空".into());
    }
    match &spec.target {
        FirewallTarget::Path(p) => {
            if p.trim().is_empty() {
                return Err("目标程序路径不能为空".into());
            }
        }
        FirewallTarget::PackageSid(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Err("Store Package SID 不能为空".into());
            }
            if !is_valid_package_sid(trimmed) {
                return Err(
                    "Store Package SID 格式无效（必须为 WinAPI 派生的 S-1-15-2-... SID，禁止直接填写 MSIX 包系列名）"
                        .into(),
                );
            }
        }
    }
    if spec.profile_mask == 0 || (spec.profile_mask & !0b111) != 0 {
        return Err("至少需要选择一个网络配置文件（域 / 专用 / 公用）".into());
    }
    if spec.protocol == FirewallProtocol::Any
        && (!spec.local_ports.is_empty() || !spec.remote_ports.is_empty())
    {
        return Err("指定端口时协议必须选择 TCP 或 UDP（不能为全部协议）".into());
    }
    Ok(())
}

/// Computes local preview of known apps matched by a `FirewallTarget` using a shared
/// MSIX-family -> Package SID resolver (identical to the WinAPI derivation used on save).
pub fn preview_firewall_target_matches_with_sid<'a, F>(
    target: &FirewallTarget,
    apps: &'a [AppIdentity],
    derive_sid: F,
) -> Vec<&'a AppIdentity>
where
    F: Fn(&str) -> Option<String>,
{
    match target {
        FirewallTarget::Path(p) => {
            let pat = p.trim();
            if pat.is_empty() {
                return Vec::new();
            }
            apps.iter()
                .filter(|a| {
                    a.exe_path
                        .as_deref()
                        .is_some_and(|ep| ep.eq_ignore_ascii_case(pat))
                })
                .collect()
        }
        FirewallTarget::PackageSid(sid) => {
            let pat = sid.trim();
            if !is_valid_package_sid(pat) {
                return Vec::new();
            }
            apps.iter()
                .filter(|a| {
                    a.msix_key
                        .as_deref()
                        .and_then(&derive_sid)
                        .is_some_and(|derived| derived.eq_ignore_ascii_case(pat))
                })
                .collect()
        }
    }
}

/// Convenience preview without SID derivation (matches `Path` only; never treats raw `msix_key` as a SID).
pub fn preview_firewall_target_matches<'a>(
    target: &FirewallTarget,
    apps: &'a [AppIdentity],
) -> Vec<&'a AppIdentity> {
    preview_firewall_target_matches_with_sid(target, apps, |_| None)
}

pub fn filter_and_sort_connections(
    rows: &[ConnectionRow],
    app_names: &HashMap<Id, String>,
    app_filter: Option<Id>,
    transport: Option<Transport>,
    state_filter: Option<ConnectionState>,
    search: &str,
    sort_field: SortField,
    sort_desc: bool,
) -> Vec<ConnectionRow> {
    let kw = search.trim().to_ascii_lowercase();
    let mut out: Vec<ConnectionRow> = rows
        .iter()
        .filter(|r| {
            if let Some(aid) = app_filter {
                if r.app_id != Some(aid) {
                    return false;
                }
            }
            if let Some(t) = transport {
                if r.transport != t {
                    return false;
                }
            }
            if let Some(st) = state_filter {
                if r.state != st {
                    return false;
                }
            }
            if !kw.is_empty() {
                let app_name = r
                    .app_id
                    .and_then(|id| app_names.get(&id))
                    .map(String::as_str)
                    .unwrap_or("");
                let hay = format!(
                    "{} {}:{} {}:{} {} {}",
                    app_name,
                    r.local.address,
                    r.local.port,
                    r.remote.address,
                    r.remote.port,
                    r.host_label.as_deref().unwrap_or(""),
                    connection_state_label(r.state)
                )
                .to_ascii_lowercase();
                if !hay.contains(&kw) {
                    return false;
                }
            }
            true
        })
        .cloned()
        .collect();

    out.sort_by(|a, b| {
        let ord = match sort_field {
            SortField::Name => {
                let an = a
                    .app_id
                    .and_then(|id| app_names.get(&id))
                    .map(String::as_str)
                    .unwrap_or("");
                let bn = b
                    .app_id
                    .and_then(|id| app_names.get(&id))
                    .map(String::as_str)
                    .unwrap_or("");
                an.to_ascii_lowercase().cmp(&bn.to_ascii_lowercase())
            }
            SortField::LocalAddress => a.local.address.cmp(&b.local.address),
            SortField::LocalPort => a.local.port.cmp(&b.local.port),
            SortField::RemoteAddress => a.remote.address.cmp(&b.remote.address),
            SortField::RemotePort => a.remote.port.cmp(&b.remote.port),
            SortField::State => connection_state_label(a.state).cmp(connection_state_label(b.state)),
            SortField::RxBytes => a.total.bytes.rx.cmp(&b.total.bytes.rx),
            SortField::TxBytes => a.total.bytes.tx.cmp(&b.total.bytes.tx),
            SortField::Time => a.observed_from_ms.cmp(&b.observed_from_ms),
            _ => a.total.bytes.total().cmp(&b.total.bytes.total()),
        };
        if sort_desc { ord.reverse() } else { ord }
            .then_with(|| a.connection_id.cmp(&b.connection_id))
    });
    out
}

pub fn filter_and_sort_hosts(
    rows: &[HostRow],
    app_names: &HashMap<Id, String>,
    app_filter: Option<Id>,
    search: &str,
    sort_field: SortField,
    sort_desc: bool,
) -> Vec<HostRow> {
    let kw = search.trim().to_ascii_lowercase();
    let mut out: Vec<HostRow> = rows
        .iter()
        .filter(|r| {
            if let Some(aid) = app_filter {
                if r.app_id != Some(aid) {
                    return false;
                }
            }
            if !kw.is_empty() {
                let app_name = r
                    .app_id
                    .and_then(|id| app_names.get(&id))
                    .map(String::as_str)
                    .unwrap_or("");
                let hay = format!(
                    "{} {} {} {}",
                    r.host,
                    app_name,
                    r.remote_ips.join(" "),
                    name_evidence_label(r.evidence)
                )
                .to_ascii_lowercase();
                if !hay.contains(&kw) {
                    return false;
                }
            }
            true
        })
        .cloned()
        .collect();

    out.sort_by(|a, b| {
        let ord = match sort_field {
            SortField::Name => a.host.to_ascii_lowercase().cmp(&b.host.to_ascii_lowercase()),
            SortField::RxBytes => a.total.bytes.rx.cmp(&b.total.bytes.rx),
            SortField::TxBytes => a.total.bytes.tx.cmp(&b.total.bytes.tx),
            SortField::LastSeen => a.last_seen_ms.cmp(&b.last_seen_ms),
            _ => a.total.bytes.total().cmp(&b.total.bytes.total()),
        };
        if sort_desc { ord.reverse() } else { ord }.then_with(|| a.host.cmp(&b.host))
    });
    out
}

pub fn filter_and_sort_ports(
    rows: &[PortRow],
    app_names: &HashMap<Id, String>,
    app_filter: Option<Id>,
    kind_filter: Option<PortKind>,
    search: &str,
    sort_field: SortField,
    sort_desc: bool,
) -> Vec<PortRow> {
    let kw = search.trim().to_ascii_lowercase();
    let mut out: Vec<PortRow> = rows
        .iter()
        .filter(|r| {
            if let Some(aid) = app_filter {
                if r.app_id != Some(aid) {
                    return false;
                }
            }
            if let Some(k) = kind_filter {
                if r.kind != k {
                    return false;
                }
            }
            if !kw.is_empty() {
                let app_name = r
                    .app_id
                    .and_then(|id| app_names.get(&id))
                    .map(String::as_str)
                    .unwrap_or("");
                let hay = format!(
                    "{} {}:{} {} {}",
                    app_name,
                    r.local.address,
                    r.local.port,
                    r.pid,
                    port_kind_label(r.kind)
                )
                .to_ascii_lowercase();
                if !hay.contains(&kw) {
                    return false;
                }
            }
            true
        })
        .cloned()
        .collect();

    out.sort_by(|a, b| {
        let ord = match sort_field {
            SortField::Name => {
                let an = a
                    .app_id
                    .and_then(|id| app_names.get(&id))
                    .map(String::as_str)
                    .unwrap_or("");
                let bn = b
                    .app_id
                    .and_then(|id| app_names.get(&id))
                    .map(String::as_str)
                    .unwrap_or("");
                an.to_ascii_lowercase().cmp(&bn.to_ascii_lowercase())
            }
            SortField::LocalAddress => a.local.address.cmp(&b.local.address),
            SortField::Pid => a.pid.cmp(&b.pid),
            SortField::State => port_kind_label(a.kind).cmp(port_kind_label(b.kind)),
            _ => a.local.port.cmp(&b.local.port),
        };
        if sort_desc { ord.reverse() } else { ord }.then_with(|| a.local.port.cmp(&b.local.port))
    });
    out
}

pub fn filter_and_sort_devices(
    rows: &[DeviceRow],
    presence: Option<DevicePresence>,
    network_id: Option<Id>,
    search: &str,
    sort_field: SortField,
    sort_desc: bool,
) -> Vec<DeviceRow> {
    let kw = search.trim().to_ascii_lowercase();
    let mut out: Vec<DeviceRow> = rows
        .iter()
        .filter(|d| {
            if let Some(p) = presence {
                if d.presence != p {
                    return false;
                }
            }
            if let Some(nid) = network_id {
                if !d.addresses.iter().any(|a| a.network_id == nid) {
                    return false;
                }
            }
            if !kw.is_empty() {
                let ips: Vec<&str> = d.addresses.iter().map(|a| a.ip.as_str()).collect();
                let macs: Vec<&str> = d.addresses.iter().map(|a| a.mac.as_str()).collect();
                let hay = format!(
                    "{} {} {} {}",
                    d.label,
                    d.vendor.as_deref().unwrap_or(""),
                    ips.join(" "),
                    macs.join(" ")
                )
                .to_ascii_lowercase();
                if !hay.contains(&kw) {
                    return false;
                }
            }
            true
        })
        .cloned()
        .collect();

    out.sort_by(|a, b| {
        let presence_rank = |p: DevicePresence| match p {
            DevicePresence::Seen => 0u8,
            DevicePresence::Missing => 1,
            DevicePresence::NetworkDisconnected => 2,
        };
        let ord = match sort_field {
            SortField::Name => a.label.to_ascii_lowercase().cmp(&b.label.to_ascii_lowercase()),
            SortField::LastSeen => a.last_seen_ms.cmp(&b.last_seen_ms),
            _ => presence_rank(a.presence)
                .cmp(&presence_rank(b.presence))
                .then_with(|| b.watched.cmp(&a.watched))
                .then_with(|| b.last_seen_ms.cmp(&a.last_seen_ms)),
        };
        if sort_desc { ord.reverse() } else { ord }.then_with(|| a.id.cmp(&b.id))
    });
    out
}

pub fn validate_device_merge(keep_id: Id, remove_ids: &[Id]) -> Result<(), String> {
    if remove_ids.is_empty() {
        return Err("请至少选择一台待合并设备".into());
    }
    if remove_ids.contains(&keep_id) {
        return Err("主设备不能同时出现在待合并列表中".into());
    }
    Ok(())
}

/// Result of resolving the user's selected network filter into concrete connected scan adapter(s).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanAdapterResolution {
    Single(NetworkRow),
    Multiple(Vec<NetworkRow>),
    DisconnectedSelected(String),
    NoConnectedAdapterForProfile(String),
    NoConnectedAdapter,
}

fn is_scannable_connected_adapter(n: &NetworkRow) -> bool {
    n.connected
        && matches!(
            n.identity,
            NetworkIdentity::Adapter {
                class: AdapterClass::Physical | AdapterClass::Unknown,
                ..
            }
        )
}

/// Resolves `selected_network_id` (which may be a `Profile` or an `Adapter` or `None`) into
/// connected `Adapter` candidate(s). NEVER passes a `Profile` ID directly as `DeviceScan.adapter_id`.
pub fn resolve_scan_adapter_candidates(
    networks: &[NetworkRow],
    selected_network_id: Option<Id>,
) -> ScanAdapterResolution {
    if let Some(nid) = selected_network_id {
        let Some(selected) = networks.iter().find(|n| n.id == nid) else {
            return ScanAdapterResolution::NoConnectedAdapter;
        };
        match &selected.identity {
            NetworkIdentity::Adapter { .. } => {
                if selected.connected {
                    return ScanAdapterResolution::Single(selected.clone());
                }
                return ScanAdapterResolution::DisconnectedSelected(selected.name.clone());
            }
            NetworkIdentity::Profile { .. } => {
                let mut linked: Vec<NetworkRow> = networks
                    .iter()
                    .filter(|cand| {
                        cand.connected
                            && matches!(cand.identity, NetworkIdentity::Adapter { .. })
                            && (selected.linked_ids.contains(&cand.id)
                                || cand.linked_ids.contains(&selected.id))
                    })
                    .cloned()
                    .collect();
                linked.sort_by_key(|n| n.id);
                linked.dedup_by_key(|n| n.id);
                return match linked.len() {
                    0 => ScanAdapterResolution::NoConnectedAdapterForProfile(selected.name.clone()),
                    1 => ScanAdapterResolution::Single(linked.remove(0)),
                    _ => ScanAdapterResolution::Multiple(linked),
                };
            }
        }
    }

    let mut connected_phys: Vec<NetworkRow> = networks
        .iter()
        .filter(|n| is_scannable_connected_adapter(n))
        .cloned()
        .collect();
    connected_phys.sort_by_key(|n| n.id);
    match connected_phys.len() {
        0 => ScanAdapterResolution::NoConnectedAdapter,
        1 => ScanAdapterResolution::Single(connected_phys.remove(0)),
        _ => ScanAdapterResolution::Multiple(connected_phys),
    }
}

fn is_local_ipv4(ip: std::net::Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_private()
        || ip.is_link_local()
        || (o[0] == 100 && (o[1] & 0b1100_0000) == 64) // RFC 6598 CGNAT
}

/// Validates optional `DeviceScan.ipv4_cidr` input.
/// - Empty -> `Ok(None)` (service scans the adapter's on-link prefix if <= 1024 targets).
/// - Non-empty -> must be local IPv4 CIDR with prefix in `22..=32` (<= 1024 host addresses);
///   wider prefixes such as `/16` explicitly ask the user to narrow the CIDR range.
pub fn validate_scan_ipv4_cidr(raw: &str) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let Some((ip_part, prefix_part)) = trimmed.split_once('/') else {
        return Err("扫描 CIDR 必须包含前缀长度（例如 192.168.1.0/24）".into());
    };
    let ip: std::net::Ipv4Addr = ip_part
        .trim()
        .parse()
        .map_err(|_| format!("无效的 IPv4 地址：{ip_part}"))?;
    let bits: u8 = prefix_part
        .trim()
        .parse()
        .map_err(|_| format!("无效的 CIDR 前缀长度：{prefix_part}"))?;
    if bits == 0 || bits > 32 {
        return Err(format!("IPv4 CIDR 前缀 /{bits} 超出有效范围（1~32）"));
    }
    if !is_local_ipv4(ip) {
        return Err(format!(
            "扫描网段 {ip}/{bits} 必须为本地局域网 IPv4 地址（如 192.168.x.x / 10.x.x.x / 172.16.x.x）"
        ));
    }
    let host_span = 1u64 << (32 - u32::from(bits));
    if host_span > 1026 {
        return Err(format!(
            "扫描范围 /{bits}（约 {host_span} 个地址）超过单次 1024 台上限，请缩小 CIDR 范围（例如 /24 或 /22）"
        ));
    }
    let mask = u32::MAX.checked_shl(32 - u32::from(bits)).unwrap_or(0);
    let network_ip = std::net::Ipv4Addr::from(u32::from(ip) & mask);
    Ok(Some(format!("{network_ip}/{bits}")))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotificationNavTarget {
    App { app_id: Id },
    ProxyRuleSuggestion { app_id: Id },
    Device { device_id: Id },
    HistoryLimits,
    AdvancedDiagnostics,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormattedNotification {
    pub title: String,
    pub summary: String,
    pub detail: String,
    pub kind_label: &'static str,
    pub nav_target: NotificationNavTarget,
}

pub fn notification_kind_label(kind: NotificationKind) -> &'static str {
    match kind {
        NotificationKind::LimitWarning => "配额预警",
        NotificationKind::LimitExceeded => "配额超限",
        NotificationKind::NewApp => "新应用联网",
        NotificationKind::ProxySuggestion => "代理核心建议",
        NotificationKind::DeviceSeen => "设备上线",
        NotificationKind::DeviceMissing => "设备离线",
        NotificationKind::CollectionIssue => "采集异常",
    }
}

pub fn format_notification(
    row: &NotificationRow,
    app_names: &HashMap<Id, String>,
    device_names: &HashMap<Id, String>,
    size_base: SizeBase,
) -> FormattedNotification {
    let kind_label = notification_kind_label(row.kind);
    let occ_suffix = if row.occurrences > 1 {
        format!("（已合并 {} 次同类事件）", row.occurrences)
    } else {
        String::new()
    };

    match &row.payload {
        NotificationPayload::Limit {
            scope,
            recorded_bytes,
            threshold_bytes,
            quality_flags,
            ..
        } => {
            let scope_lbl = match scope {
                netfacet_protocol::Scope::App => "应用流量",
                netfacet_protocol::Scope::Physical => "物理接口流量",
                netfacet_protocol::Scope::Proxy => "代理核心流量",
                netfacet_protocol::Scope::Lan => "局域网流量",
                netfacet_protocol::Scope::Virtual => "虚拟接口流量",
                netfacet_protocol::Scope::Unattributed => "未归属流量",
            };
            let title = format!("{kind_label} · {scope_lbl}{occ_suffix}");
            let summary = format!(
                "已用 {} / 阈值 {}",
                fmt_size(*recorded_bytes, size_base),
                fmt_size(*threshold_bytes, size_base)
            );
            let q = quality_flag_labels(*quality_flags);
            let detail = if q.is_empty() {
                format!("{summary}。点击跳转至历史统计或限额设置查看详情。")
            } else {
                format!("{summary}。质量提示：{}。", q.join("、"))
            };
            FormattedNotification {
                title,
                summary,
                detail,
                kind_label,
                nav_target: NotificationNavTarget::HistoryLimits,
            }
        }
        NotificationPayload::App { app_id, process } => {
            let name = app_names
                .get(app_id)
                .cloned()
                .unwrap_or_else(|| format!("应用 #{app_id}"));
            let pid_text = process
                .map(|p| format!("（PID {}）", p.pid))
                .unwrap_or_default();
            FormattedNotification {
                title: format!("新应用首次联网：{name}{occ_suffix}"),
                summary: format!("检测到 {name}{pid_text} 首次产生网络活动"),
                detail: format!(
                    "应用：{name}{pid_text}。点击可跳转至应用流量页并打开详情面板，查看通信主机或配置规则。"
                ),
                kind_label,
                nav_target: NotificationNavTarget::App { app_id: *app_id },
            }
        }
        NotificationPayload::ProxySuggestion {
            app_id,
            suggested_match,
        } => {
            let name = app_names
                .get(app_id)
                .cloned()
                .unwrap_or_else(|| format!("应用 #{app_id}"));
            let match_text = match suggested_match {
                netfacet_protocol::RuleMatch::Path(p) => format!("完整路径 {p}"),
                netfacet_protocol::RuleMatch::Msix(m) => format!("MSIX 包 {m}"),
                netfacet_protocol::RuleMatch::Exe(e) => format!("EXE 名称 {e}"),
            };
            FormattedNotification {
                title: format!("疑似代理核心：{name}{occ_suffix}"),
                summary: format!("建议按 {match_text} 标记为代理核心，避免与原始应用重复统计"),
                detail: format!(
                    "检测到 {name} 具有本地代理监听与转发特征（推荐匹配：{match_text}）。点击可打开规则编辑器确认并应用。"
                ),
                kind_label,
                nav_target: NotificationNavTarget::ProxyRuleSuggestion { app_id: *app_id },
            }
        }
        NotificationPayload::Device {
            device_id,
            presence,
        } => {
            let name = device_names
                .get(device_id)
                .cloned()
                .unwrap_or_else(|| format!("设备 #{device_id}"));
            let state = match presence {
                DevicePresence::Seen => "已上线 / 在局域网中被发现",
                DevicePresence::Missing => "已离线 / 超过未发现阈值",
                DevicePresence::NetworkDisconnected => "所在网络已断开",
            };
            FormattedNotification {
                title: format!("{kind_label}：{name}{occ_suffix}"),
                summary: format!("{name} {state}"),
                detail: format!("局域网设备 {name} 当前状态：{state}。点击可跳转至局域网设备页查看地址历史。"),
                kind_label,
                nav_target: NotificationNavTarget::Device {
                    device_id: *device_id,
                },
            }
        }
        NotificationPayload::CollectionIssue { component, detail } => FormattedNotification {
            title: format!("采集组件异常：{component}{occ_suffix}"),
            summary: detail.clone(),
            detail: format!("组件 {component} 报告异常：{detail}。点击可跳转至高级运行诊断页排查。"),
            kind_label,
            nav_target: NotificationNavTarget::AdvancedDiagnostics,
        },
    }
}

// ============================================================================
// Unified Real-Time Connections + Local Ports (Compact Table Logic)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RealtimeStateTone {
    Listen,
    Established,
    UdpActive,
    UdpBound,
    Transition,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RealtimeStateFilter {
    #[default]
    All,
    Connected,
    Listening,
    Udp,
}

/// Independent sort key for the unified Real-Time Connections & Ports table so the Protocol column
/// (`transport` + IPv4/IPv6 family) never collides with or shares sort state with the State column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RealtimeConnSortField {
    Name,
    Pid,
    Protocol,
    LocalAddress,
    LocalPort,
    RemoteAddress,
    RemotePort,
    #[default]
    State,
    RxBytes,
    TxBytes,
    TotalBytes,
    Time,
}

impl From<SortField> for RealtimeConnSortField {
    fn from(field: SortField) -> Self {
        match field {
            SortField::Name => Self::Name,
            SortField::Pid => Self::Pid,
            SortField::LocalAddress => Self::LocalAddress,
            SortField::LocalPort => Self::LocalPort,
            SortField::RemoteAddress => Self::RemoteAddress,
            SortField::RemotePort => Self::RemotePort,
            SortField::State => Self::State,
            SortField::RxBytes => Self::RxBytes,
            SortField::TxBytes => Self::TxBytes,
            SortField::TotalBytes => Self::TotalBytes,
            SortField::Time => Self::Time,
            _ => Self::State,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RealtimeConnectionRow {
    pub row_id: String,
    /// Authoritative live connection ID from `connections.live` (`None` for listen-only `PortRow`s).
    pub connection_id: Option<u64>,
    pub app_id: Option<Id>,
    pub app_name: String,
    pub exe_path: Option<String>,
    pub app_kind: Option<AppKind>,
    pub pid: Option<u32>,
    pub process: Option<ProcessKey>,
    pub transport: Transport,
    pub is_ipv6: bool,
    pub local_addr: String,
    pub local_port: u16,
    pub remote_addr: Option<String>,
    pub remote_port: Option<u16>,
    pub state_label: &'static str,
    pub state_raw: &'static str,
    pub state_tone: RealtimeStateTone,
    pub state_sort_rank: u8,
    pub confirmed_proxy: bool,
    pub host_label: Option<String>,
    pub total: Option<Amount>,
    pub observed_from_ms: Option<i64>,
}

impl RealtimeConnectionRow {
    /// Stable within-epoch row identity used to relocate table selection across refreshes,
    /// sorting, and TCP state transitions without conflating distinct connections or ports.
    pub fn matches_stable_selection(&self, other: &Self) -> bool {
        match (self.connection_id, other.connection_id) {
            (Some(a), Some(b)) => {
                a == b
                    && self.process == other.process
                    && self.transport == other.transport
                    && self.local_port == other.local_port
                    && self.remote_port == other.remote_port
                    && normalize_ip_key(&self.local_addr) == normalize_ip_key(&other.local_addr)
                    && self.remote_addr.as_deref().map(normalize_ip_key)
                        == other.remote_addr.as_deref().map(normalize_ip_key)
            }
            (None, None) => self.row_id == other.row_id,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RealtimeConnectionCounts {
    pub total: usize,
    pub listening: usize,
    pub established: usize,
    pub udp: usize,
}

fn is_ipv6_addr(addr: &str) -> bool {
    addr.contains(':')
}

fn normalize_ip_key(addr: &str) -> String {
    addr.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase()
}

fn resolve_realtime_app_meta(
    app_id: Option<Id>,
    pid: Option<u32>,
    apps: &HashMap<Id, AppIdentity>,
) -> (String, Option<String>, Option<AppKind>) {
    if let Some(id) = app_id {
        if let Some(app) = apps.get(&id) {
            return (app.display_name.clone(), app.exe_path.clone(), Some(app.kind));
        }
    }
    let fallback = match pid {
        Some(4) => "System".to_string(),
        Some(0) => "System Idle".to_string(),
        Some(p) => format!("PID {p}"),
        None => "未知进程".to_string(),
    };
    (fallback, None, None)
}

fn realtime_state_meta(
    transport: Transport,
    state: ConnectionState,
) -> (&'static str, &'static str, RealtimeStateTone, u8) {
    match (transport, state) {
        (Transport::Tcp, ConnectionState::Listen) => ("监听", "LISTEN", RealtimeStateTone::Listen, 1),
        (Transport::Tcp, ConnectionState::Established) => {
            ("已连接", "ESTABLISHED", RealtimeStateTone::Established, 0)
        }
        (Transport::Tcp, ConnectionState::SynSent) => {
            ("连接中", "SYN_SENT", RealtimeStateTone::Transition, 4)
        }
        (Transport::Tcp, ConnectionState::SynReceived) => {
            ("握手中", "SYN_RECV", RealtimeStateTone::Transition, 4)
        }
        (Transport::Tcp, ConnectionState::FinWait1) => {
            ("半关闭", "FIN_WAIT_1", RealtimeStateTone::Transition, 5)
        }
        (Transport::Tcp, ConnectionState::FinWait2) => {
            ("半关闭", "FIN_WAIT_2", RealtimeStateTone::Transition, 5)
        }
        (Transport::Tcp, ConnectionState::CloseWait) => {
            ("等待关闭", "CLOSE_WAIT", RealtimeStateTone::Transition, 5)
        }
        (Transport::Tcp, ConnectionState::Closing) => {
            ("正在关闭", "CLOSING", RealtimeStateTone::Transition, 5)
        }
        (Transport::Tcp, ConnectionState::LastAck) => {
            ("最后确认", "LAST_ACK", RealtimeStateTone::Transition, 5)
        }
        (Transport::Tcp, ConnectionState::TimeWait) => {
            ("等待回收", "TIME_WAIT", RealtimeStateTone::Transition, 6)
        }
        (Transport::Tcp, ConnectionState::Closed | ConnectionState::DeleteTcb) => {
            ("已关闭", "CLOSED", RealtimeStateTone::Closed, 7)
        }
        (Transport::Udp, ConnectionState::UdpRecent) => {
            ("UDP 活跃", "UDP_RECENT", RealtimeStateTone::UdpActive, 2)
        }
        (Transport::Udp, _) => ("UDP 绑定", "UDP_BOUND", RealtimeStateTone::UdpBound, 3),
        (_, ConnectionState::UdpRecent) => {
            ("UDP 活跃", "UDP_RECENT", RealtimeStateTone::UdpActive, 2)
        }
        (_, ConnectionState::Unknown) => ("未知", "UNKNOWN", RealtimeStateTone::Closed, 8),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum RealtimeDedupKind {
    TcpListen,
    UdpBound,
    Flow(u8, u8),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct RealtimeDedupKey {
    kind: RealtimeDedupKind,
    /// Uses `(pid, Some(start_time_utc))` when `ProcessKey` is available so PID reuse
    /// NEVER merges two distinct processes into one row.
    proc_key: Option<(u32, Option<i64>)>,
    local_addr: String,
    local_port: u16,
    remote_addr: Option<String>,
    remote_port: Option<u16>,
}

/// Merges real-time `connections.live` (`ConnectionRow`) and `ports.local` (`PortRow`) snapshots
/// into a single unified real-time endpoint table with PID-reuse-safe deduplication.
///
/// Strictly operates on real endpoint rows — never mixes historical hosts or fabricates traffic.
pub fn merge_realtime_connections(
    connections: &[ConnectionRow],
    ports: &[PortRow],
    apps: &HashMap<Id, AppIdentity>,
) -> Vec<RealtimeConnectionRow> {
    let mut index_by_key: HashMap<RealtimeDedupKey, usize> =
        HashMap::with_capacity(connections.len() + ports.len());
    let mut rows: Vec<RealtimeConnectionRow> = Vec::with_capacity(connections.len() + ports.len());

    // 1. Ingest live connections (`connections.live`)
    for c in connections {
        let pid = c.process.map(|p| p.pid);
        let proc_key = c.process.map(|p| (p.pid, Some(p.start_time_utc)));
        let (app_name, exe_path, app_kind) = resolve_realtime_app_meta(c.app_id, pid, apps);
        let is_listen = c.transport == Transport::Tcp && c.state == ConnectionState::Listen;
        let (remote_addr, remote_port) = if is_listen {
            (None, None)
        } else {
            (Some(c.remote.address.clone()), Some(c.remote.port))
        };
        let is_ipv6 = is_ipv6_addr(&c.local.address)
            || remote_addr.as_deref().is_some_and(is_ipv6_addr);
        let (state_label, state_raw, state_tone, state_sort_rank) =
            realtime_state_meta(c.transport, c.state);
        let dedup_key = RealtimeDedupKey {
            kind: if is_listen {
                RealtimeDedupKind::TcpListen
            } else {
                RealtimeDedupKind::Flow(c.transport as u8, c.state as u8)
            },
            proc_key,
            local_addr: normalize_ip_key(&c.local.address),
            local_port: c.local.port,
            remote_addr: remote_addr.as_deref().map(normalize_ip_key),
            remote_port,
        };
        let row_id = format!(
            "conn:{}:{}:{}:{}:{}:{}",
            c.connection_id,
            pid.unwrap_or(0),
            c.process.map(|p| p.start_time_utc).unwrap_or(0),
            c.local.port,
            remote_port.unwrap_or(0),
            state_raw
        );
        let candidate = RealtimeConnectionRow {
            row_id,
            connection_id: Some(c.connection_id),
            app_id: c.app_id,
            app_name,
            exe_path,
            app_kind,
            pid,
            process: c.process,
            transport: c.transport,
            is_ipv6,
            local_addr: c.local.address.clone(),
            local_port: c.local.port,
            remote_addr,
            remote_port,
            state_label,
            state_raw,
            state_tone,
            state_sort_rank,
            confirmed_proxy: false,
            host_label: c.host_label.clone(),
            total: Some(c.total),
            observed_from_ms: Some(c.observed_from_ms),
        };
        if let Some(&existing_ix) = index_by_key.get(&dedup_key) {
            let existing = &mut rows[existing_ix];
            let cand_bytes = candidate.total.map(|t| t.bytes.total()).unwrap_or(0);
            let exist_bytes = existing.total.map(|t| t.bytes.total()).unwrap_or(0);
            if cand_bytes > exist_bytes {
                existing.total = candidate.total;
            }
            if existing.host_label.is_none() && candidate.host_label.is_some() {
                existing.host_label = candidate.host_label;
            }
            if existing.app_id.is_none() && candidate.app_id.is_some() {
                existing.app_id = candidate.app_id;
                existing.app_name = candidate.app_name;
                existing.exe_path = candidate.exe_path;
                existing.app_kind = candidate.app_kind;
            }
        } else {
            let ix = rows.len();
            index_by_key.insert(dedup_key, ix);
            rows.push(candidate);
        }
    }

    // 2. Ingest local listening/bound ports (`ports.local`)
    for p in ports {
        let proc_key = p
            .process
            .map(|pk| (pk.pid, Some(pk.start_time_utc)))
            .or(Some((p.pid, None)));
        let (transport, kind, state_label, state_raw, state_tone, state_sort_rank) = match p.kind {
            PortKind::TcpListen => (
                Transport::Tcp,
                RealtimeDedupKind::TcpListen,
                "监听",
                "LISTEN",
                RealtimeStateTone::Listen,
                1,
            ),
            PortKind::UdpBound => (
                Transport::Udp,
                RealtimeDedupKind::UdpBound,
                "UDP 绑定",
                "UDP_BOUND",
                RealtimeStateTone::UdpBound,
                3,
            ),
        };
        let dedup_key = RealtimeDedupKey {
            kind,
            proc_key,
            local_addr: normalize_ip_key(&p.local.address),
            local_port: p.local.port,
            remote_addr: None,
            remote_port: None,
        };
        let (app_name, exe_path, app_kind) = resolve_realtime_app_meta(p.app_id, Some(p.pid), apps);
        if let Some(&existing_ix) = index_by_key.get(&dedup_key) {
            let existing = &mut rows[existing_ix];
            existing.confirmed_proxy |= p.confirmed_proxy;
            if existing.app_id.is_none() && p.app_id.is_some() {
                existing.app_id = p.app_id;
                existing.app_name = app_name;
                existing.exe_path = exe_path;
                existing.app_kind = app_kind;
            }
            continue;
        }
        let is_ipv6 = is_ipv6_addr(&p.local.address);
        let row_id = format!(
            "port:{}:{}:{}:{}:{}",
            state_raw,
            p.pid,
            p.process.map(|pk| pk.start_time_utc).unwrap_or(0),
            normalize_ip_key(&p.local.address),
            p.local.port
        );
        let ix = rows.len();
        index_by_key.insert(dedup_key, ix);
        rows.push(RealtimeConnectionRow {
            row_id,
            connection_id: None,
            app_id: p.app_id,
            app_name,
            exe_path,
            app_kind,
            pid: Some(p.pid),
            process: p.process,
            transport,
            is_ipv6,
            local_addr: p.local.address.clone(),
            local_port: p.local.port,
            remote_addr: None,
            remote_port: None,
            state_label,
            state_raw,
            state_tone,
            state_sort_rank,
            confirmed_proxy: p.confirmed_proxy,
            host_label: None,
            total: None,
            observed_from_ms: None,
        });
    }

    rows
}

/// Returns `true` only when the connected service version is `>= 0.1.2` and therefore
/// supports on-demand `connections.route` queries. Legacy services `< 0.1.2` must not be queried.
pub fn service_supports_connection_route(service_version: &str) -> bool {
    let core = service_version
        .trim()
        .trim_start_matches(['v', 'V'])
        .split(['-', '+'])
        .next()
        .unwrap_or("");
    let mut parts = core.split('.');
    let Some(major) = parts.next().and_then(|s| s.parse::<u32>().ok()) else {
        return false;
    };
    let minor = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    (major, minor, patch) >= (0, 1, 2)
}

/// Filters and deterministically sorts unified real-time connection/port rows, returning both
/// the visible rows and exact summary counts (`listening`, `established`, `udp`).
#[allow(clippy::too_many_arguments)]
pub fn filter_and_sort_realtime_connections(
    rows: &[RealtimeConnectionRow],
    app_filter: Option<Id>,
    transport: Option<Transport>,
    state_filter: RealtimeStateFilter,
    search: &str,
    sort_field: SortField,
    sort_desc: bool,
) -> (Vec<RealtimeConnectionRow>, RealtimeConnectionCounts) {
    filter_and_sort_realtime_connections_by(
        rows,
        app_filter,
        transport,
        state_filter,
        search,
        RealtimeConnSortField::from(sort_field),
        sort_desc,
    )
}

/// Filters and deterministically sorts unified real-time connection/port rows using the dedicated
/// `RealtimeConnSortField` (giving Protocol an independent transport/address-family sort key).
#[allow(clippy::too_many_arguments)]
pub fn filter_and_sort_realtime_connections_by(
    rows: &[RealtimeConnectionRow],
    app_filter: Option<Id>,
    transport: Option<Transport>,
    state_filter: RealtimeStateFilter,
    search: &str,
    sort_field: RealtimeConnSortField,
    sort_desc: bool,
) -> (Vec<RealtimeConnectionRow>, RealtimeConnectionCounts) {
    let kw = search.trim().to_ascii_lowercase();
    let mut out: Vec<RealtimeConnectionRow> = rows
        .iter()
        .filter(|r| {
            if let Some(aid) = app_filter {
                if r.app_id != Some(aid) {
                    return false;
                }
            }
            if let Some(t) = transport {
                if r.transport != t {
                    return false;
                }
            }
            match state_filter {
                RealtimeStateFilter::All => {}
                RealtimeStateFilter::Connected => {
                    if !matches!(
                        r.state_tone,
                        RealtimeStateTone::Established | RealtimeStateTone::UdpActive
                    ) {
                        return false;
                    }
                }
                RealtimeStateFilter::Listening => {
                    if !matches!(
                        r.state_tone,
                        RealtimeStateTone::Listen | RealtimeStateTone::UdpBound
                    ) {
                        return false;
                    }
                }
                RealtimeStateFilter::Udp => {
                    if r.transport != Transport::Udp {
                        return false;
                    }
                }
            }
            if !kw.is_empty() {
                let proto = match (r.transport, r.is_ipv6) {
                    (Transport::Tcp, true) => "tcp ipv6 v6",
                    (Transport::Tcp, false) => "tcp ipv4",
                    (Transport::Udp, true) => "udp ipv6 v6",
                    (Transport::Udp, false) => "udp ipv4",
                };
                let pid_str = r.pid.map(|p| p.to_string()).unwrap_or_default();
                let r_port = r.remote_port.map(|p| p.to_string()).unwrap_or_default();
                let hay = format!(
                    "{} {} {} {} {}:{} {}:{} {} {} {}",
                    r.app_name,
                    r.exe_path.as_deref().unwrap_or(""),
                    pid_str,
                    proto,
                    r.local_addr,
                    r.local_port,
                    r.remote_addr.as_deref().unwrap_or(""),
                    r_port,
                    r.host_label.as_deref().unwrap_or(""),
                    r.state_label,
                    r.state_raw,
                )
                .to_ascii_lowercase();
                if !hay.contains(&kw) {
                    return false;
                }
            }
            true
        })
        .cloned()
        .collect();

    out.sort_by(|a, b| {
        let ord = match sort_field {
            RealtimeConnSortField::Name => a
                .app_name
                .to_ascii_lowercase()
                .cmp(&b.app_name.to_ascii_lowercase()),
            RealtimeConnSortField::Pid => a.pid.unwrap_or(0).cmp(&b.pid.unwrap_or(0)),
            RealtimeConnSortField::Protocol => (a.transport as u8)
                .cmp(&(b.transport as u8))
                .then_with(|| a.is_ipv6.cmp(&b.is_ipv6)),
            RealtimeConnSortField::LocalAddress => a.local_addr.cmp(&b.local_addr),
            RealtimeConnSortField::LocalPort => a.local_port.cmp(&b.local_port),
            RealtimeConnSortField::RemoteAddress => a
                .remote_addr
                .as_deref()
                .unwrap_or("")
                .cmp(b.remote_addr.as_deref().unwrap_or("")),
            RealtimeConnSortField::RemotePort => {
                a.remote_port.unwrap_or(0).cmp(&b.remote_port.unwrap_or(0))
            }
            RealtimeConnSortField::State => a.state_sort_rank.cmp(&b.state_sort_rank),
            RealtimeConnSortField::RxBytes => a
                .total
                .map(|t| t.bytes.rx)
                .unwrap_or(0)
                .cmp(&b.total.map(|t| t.bytes.rx).unwrap_or(0)),
            RealtimeConnSortField::TxBytes => a
                .total
                .map(|t| t.bytes.tx)
                .unwrap_or(0)
                .cmp(&b.total.map(|t| t.bytes.tx).unwrap_or(0)),
            RealtimeConnSortField::TotalBytes => a
                .total
                .map(|t| t.bytes.total())
                .unwrap_or(0)
                .cmp(&b.total.map(|t| t.bytes.total()).unwrap_or(0)),
            RealtimeConnSortField::Time => a
                .observed_from_ms
                .unwrap_or(0)
                .cmp(&b.observed_from_ms.unwrap_or(0)),
        };
        let primary = if sort_desc { ord.reverse() } else { ord };
        primary
            .then_with(|| a.state_sort_rank.cmp(&b.state_sort_rank))
            .then_with(|| a.app_name.to_ascii_lowercase().cmp(&b.app_name.to_ascii_lowercase()))
            .then_with(|| a.local_port.cmp(&b.local_port))
            .then_with(|| a.remote_port.unwrap_or(0).cmp(&b.remote_port.unwrap_or(0)))
            .then_with(|| a.pid.unwrap_or(0).cmp(&b.pid.unwrap_or(0)))
            .then_with(|| a.row_id.cmp(&b.row_id))
    });

    let mut counts = RealtimeConnectionCounts {
        total: out.len(),
        ..Default::default()
    };
    for r in &out {
        match r.state_tone {
            RealtimeStateTone::Listen => counts.listening += 1,
            RealtimeStateTone::Established => counts.established += 1,
            RealtimeStateTone::UdpActive | RealtimeStateTone::UdpBound => counts.udp += 1,
            _ => {
                if r.transport == Transport::Udp {
                    counts.udp += 1;
                }
            }
        }
    }
    (out, counts)
}

// ============================================================================
// Diagnostics Concise Chinese Health Summary + Raw Report Formatter
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticsHealthLevel {
    Healthy,
    Attention,
    Degraded,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticAnomalyItem {
    pub component_raw: String,
    pub component_zh: String,
    pub severity: DiagnosticsHealthLevel,
    pub summary_zh: String,
    pub raw_detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticComponentDisplay {
    pub raw_name: String,
    pub label_zh: String,
    pub state: ComponentState,
    pub state_zh: &'static str,
    pub summary_zh: Option<String>,
    pub raw_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticsSummary {
    pub health: DiagnosticsHealthLevel,
    pub headline_zh: String,
    pub running_count: usize,
    pub disabled_count: usize,
    pub unavailable_count: usize,
    pub failed_count: usize,
    pub total_dropped_events: u64,
    pub has_storage_warning: bool,
    pub anomalies: Vec<DiagnosticAnomalyItem>,
    pub components: Vec<DiagnosticComponentDisplay>,
}

pub fn component_name_zh(raw: &str) -> &'static str {
    match raw {
        "etw" => "ETW 网络抓包",
        "interfaces" => "网卡接口统计",
        "process_events" => "进程事件追踪",
        "processes" => "进程快照识别",
        "endpoints" => "连接与端口表",
        "connection_detail" => "连接详情关联",
        "storage" => "本地数据库存储",
        "storage_writer" => "异步存储写入",
        "identity_storage" => "应用身份存储",
        "ring" => "实时环形缓冲",
        "sampler_queue" => "采样快照队列",
        "network_identity" => "网络身份识别",
        "network_profiles" => "网络配置文件",
        "dns" => "DNS 名称解析",
        "dns_ptr" => "PTR 反向解析",
        "firewall" => "防火墙规则同步",
        "devices" => "局域网设备扫描",
        "artifacts" => "导出产物管理",
        "timezone" => "历史时区服务",
        "srum" => "SRUM 历史导入",
        "ipc" => "命名管道服务",
        _ => "服务组件",
    }
}

pub fn component_state_zh(state: ComponentState) -> &'static str {
    match state {
        ComponentState::Running => "运行中",
        ComponentState::Disabled => "已关闭",
        ComponentState::Unavailable => "不可用",
        ComponentState::Failed => "异常",
    }
}

fn is_explicit_snapshot_fallback(raw_name: &str, err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    (raw_name == "process_events" && lower.contains("periodic handle snapshots remain authoritative"))
        || lower.contains("改用后台限速 ptr")
        || lower.contains("snapshots remain authoritative")
}

fn summarize_component_issue_zh(
    raw_name: &str,
    state: ComponentState,
    raw_error: Option<&str>,
) -> (DiagnosticsHealthLevel, String) {
    if let Some(err) = raw_error {
        let lower = err.to_ascii_lowercase();
        if raw_name == "process_events"
            && (lower.contains("queue full")
                || lower.contains("periodic handle snapshots remain authoritative"))
        {
            return (
                DiagnosticsHealthLevel::Attention,
                "进程事件队列曾满，已由周期快照兜底，不影响正常流量统计".into(),
            );
        }
        if raw_name == "dns" && (lower.contains("ttl") || lower.contains("ptr")) {
            return (
                DiagnosticsHealthLevel::Attention,
                "本机 DNS 缓存证据受限，已自动回退为后台限速 PTR 解析".into(),
            );
        }
        if raw_name == "sampler_queue" && lower.contains("queue full") {
            return (
                DiagnosticsHealthLevel::Degraded,
                "采样快照积压，部分连接可能暂时无法归属到应用。完整快照送达后自动恢复。".into(),
            );
        }
        if raw_name == "identity_storage" && (lower.contains("deadline") || lower.contains("queue full")) {
            return (
                DiagnosticsHealthLevel::Degraded,
                "进程和网卡信息写入滞后，部分流量可能暂时无法归属。".into(),
            );
        }
        if lower.contains("queue full") {
            return (
                DiagnosticsHealthLevel::Degraded,
                "事件处理队列曾满载，建议展开详细数据查看队列与丢包指标".into(),
            );
        }
        if lower.contains("access is denied") || lower.contains("permission") {
            return (
                DiagnosticsHealthLevel::Degraded,
                "系统权限受限，无法访问该采集接口".into(),
            );
        }
        if lower.contains("disk") || lower.contains("sqlite") || lower.contains("wal") {
            return (
                DiagnosticsHealthLevel::Degraded,
                "本地数据库读写异常，请检查磁盘空间或尝试重试写入".into(),
            );
        }
    }
    match state {
        ComponentState::Failed => (
            DiagnosticsHealthLevel::Degraded,
            "组件报告运行异常（可在详细数据中查看原始错误）".into(),
        ),
        ComponentState::Unavailable => (
            DiagnosticsHealthLevel::Attention,
            "当前系统环境暂不支持或未就绪，相关辅助能力已降级".into(),
        ),
        ComponentState::Running => (
            DiagnosticsHealthLevel::Attention,
            "组件运行中但附带告警信息（可展开查看原始详情）".into(),
        ),
        ComponentState::Disabled => (DiagnosticsHealthLevel::Healthy, "已在设置中关闭".into()),
    }
}

pub fn summarize_diagnostics(diag: &Diagnostics, size_base: SizeBase) -> DiagnosticsSummary {
    let mut running_count = 0usize;
    let mut disabled_count = 0usize;
    let mut unavailable_count = 0usize;
    let mut failed_count = 0usize;
    let mut anomalies = Vec::new();
    let mut components = Vec::with_capacity(diag.components.len());

    for comp in &diag.components {
        match comp.state {
            ComponentState::Running => running_count += 1,
            ComponentState::Disabled => disabled_count += 1,
            ComponentState::Unavailable => unavailable_count += 1,
            ComponentState::Failed => failed_count += 1,
        }
        let label_zh = component_name_zh(&comp.name).to_string();
        let state_zh = component_state_zh(comp.state);
        let needs_attention = matches!(
            comp.state,
            ComponentState::Failed | ComponentState::Unavailable
        ) || (comp.state == ComponentState::Running && comp.last_error.is_some());

        let summary_zh = if needs_attention {
            let (sev, zh) =
                summarize_component_issue_zh(&comp.name, comp.state, comp.last_error.as_deref());
            anomalies.push(DiagnosticAnomalyItem {
                component_raw: comp.name.clone(),
                component_zh: label_zh.clone(),
                severity: sev,
                summary_zh: zh.clone(),
                raw_detail: comp
                    .last_error
                    .clone()
                    .unwrap_or_else(|| format!("state={:?}", comp.state)),
            });
            Some(zh)
        } else {
            None
        };

        components.push(DiagnosticComponentDisplay {
            raw_name: comp.name.clone(),
            label_zh,
            state: comp.state,
            state_zh,
            summary_zh,
            raw_error: comp.last_error.clone(),
        });
    }

    let total_dropped_events = diag
        .dropped_events
        .max(diag.etw_events_lost.saturating_add(diag.user_queue_dropped_events));
    if total_dropped_events > 0 {
        anomalies.push(DiagnosticAnomalyItem {
            component_raw: "etw_drop".into(),
            component_zh: "采集事件丢包".into(),
            severity: DiagnosticsHealthLevel::Degraded,
            summary_zh: format!(
                "累计丢弃 {} 条事件（ETW {} / 队列 {}），对应时段已标示不完整",
                total_dropped_events, diag.etw_events_lost, diag.user_queue_dropped_events
            ),
            raw_detail: format!(
                "dropped_events={}, etw_events_lost={}, user_queue_dropped_events={}, etw_realtime_buffers_lost={}",
                diag.dropped_events,
                diag.etw_events_lost,
                diag.user_queue_dropped_events,
                diag.etw_realtime_buffers_lost
            ),
        });
    }
    if diag.decode_errors > 0 {
        anomalies.push(DiagnosticAnomalyItem {
            component_raw: "decode_errors".into(),
            component_zh: "事件解码异常".into(),
            severity: DiagnosticsHealthLevel::Attention,
            summary_zh: format!("存在 {} 条无法解码的底层事件记录", diag.decode_errors),
            raw_detail: format!("decode_errors={}", diag.decode_errors),
        });
    }
    if diag.ipc_dropped_frames > 0 {
        anomalies.push(DiagnosticAnomalyItem {
            component_raw: "ipc".into(),
            component_zh: "实时推送通道".into(),
            severity: DiagnosticsHealthLevel::Attention,
            summary_zh: format!("前端慢消费导致 {} 帧实时推送被跳过", diag.ipc_dropped_frames),
            raw_detail: format!("ipc_dropped_frames={}", diag.ipc_dropped_frames),
        });
    }
    let has_storage_warning = !diag.storage_gaps.is_empty() || diag.storage_pending_bytes > 64 * 1024 * 1024;
    if !diag.storage_gaps.is_empty() {
        anomalies.push(DiagnosticAnomalyItem {
            component_raw: "storage_gaps".into(),
            component_zh: "历史存储空洞".into(),
            severity: DiagnosticsHealthLevel::Degraded,
            summary_zh: format!("检测到 {} 段历史落盘空洞，可尝试点击「重试写入」", diag.storage_gaps.len()),
            raw_detail: format!(
                "storage_gaps={}, storage_pending_bytes={}, wal_bytes={}",
                diag.storage_gaps.len(),
                diag.storage_pending_bytes,
                diag.wal_bytes
            ),
        });
    } else if diag.storage_pending_bytes > 64 * 1024 * 1024 {
        anomalies.push(DiagnosticAnomalyItem {
            component_raw: "storage_pending".into(),
            component_zh: "待落盘数据积压".into(),
            severity: DiagnosticsHealthLevel::Attention,
            summary_zh: format!(
                "待写入数据较多（{}），后台正在继续落盘",
                fmt_size(diag.storage_pending_bytes, size_base)
            ),
            raw_detail: format!(
                "storage_pending_bytes={}, wal_bytes={}",
                diag.storage_pending_bytes, diag.wal_bytes
            ),
        });
    }

    let has_hard_degraded = anomalies
        .iter()
        .any(|a| a.severity == DiagnosticsHealthLevel::Degraded)
        || diag.components.iter().any(|c| {
            c.state == ComponentState::Failed
                && !c
                    .last_error
                    .as_deref()
                    .is_some_and(|e| is_explicit_snapshot_fallback(&c.name, e))
        });

    let (health, headline_zh) = if has_hard_degraded {
        (
            DiagnosticsHealthLevel::Degraded,
            format!("检测到 {} 项异常", anomalies.iter()
                .filter(|item| item.severity == DiagnosticsHealthLevel::Degraded).count().max(1)),
        )
    } else if !anomalies.is_empty() {
        (
            DiagnosticsHealthLevel::Attention,
            format!("服务运行中 · {} 项需关注", anomalies.len()),
        )
    } else {
        (
            DiagnosticsHealthLevel::Healthy,
            "服务运行正常 · 采集与存储健康".into(),
        )
    };

    DiagnosticsSummary {
        health,
        headline_zh,
        running_count,
        disabled_count,
        unavailable_count,
        failed_count,
        total_dropped_events,
        has_storage_warning,
        anomalies,
        components,
    }
}

/// Formats complete raw diagnostics metrics and component errors as plain text for clipboard copy
/// or issue troubleshooting (preserves every raw English field and error verbatim).
pub fn format_diagnostics_raw_report(diag: &Diagnostics, size_base: SizeBase) -> String {
    let mut lines = Vec::with_capacity(24 + diag.components.len());
    lines.push(format!("NetFacet Service Diagnostics (epoch={})", diag.service_epoch));
    lines.push(format!(
        "uptime_ms={} sample_interval_ms={} subscriber_count={}",
        diag.uptime_ms, diag.sample_interval_ms, diag.subscriber_count
    ));
    lines.push(format!(
        "etw_events_per_sec={:.1} dropped_events={} etw_events_lost={} user_queue_dropped_events={} decode_errors={}",
        diag.etw_events_per_sec,
        diag.dropped_events,
        diag.etw_events_lost,
        diag.user_queue_dropped_events,
        diag.decode_errors
    ));
    lines.push(format!(
        "etw_realtime_buffers_lost={} etw_log_buffers_lost={} etw_buffers={}/{} queue_depth={} queue_high_water={} max_consumer_lag_ms={}",
        diag.etw_realtime_buffers_lost,
        diag.etw_log_buffers_lost,
        diag.etw_free_buffers,
        diag.etw_buffer_count,
        diag.queue_depth,
        diag.queue_high_water,
        diag.max_consumer_lag_ms
    ));
    lines.push(format!(
        "ring_points={}/{} ring_bytes={} ({}) ring_evictions={} ipc_dropped_frames={}",
        diag.ring_points,
        diag.nominal_ring_capacity,
        diag.ring_bytes,
        fmt_size(diag.ring_bytes, size_base),
        diag.ring_evictions,
        diag.ipc_dropped_frames
    ));
    lines.push(format!(
        "wal_bytes={} ({}) storage_pending_bytes={} ({}) last_commit_ms={:?} storage_gaps={}",
        diag.wal_bytes,
        fmt_size(diag.wal_bytes, size_base),
        diag.storage_pending_bytes,
        fmt_size(diag.storage_pending_bytes, size_base),
        diag.last_commit_ms,
        diag.storage_gaps.len()
    ));
    lines.push("components:".into());
    for c in &diag.components {
        match &c.last_error {
            Some(err) => lines.push(format!("  - {} ({}): {:?} | {}", c.name, component_name_zh(&c.name), c.state, err)),
            None => lines.push(format!("  - {} ({}): {:?}", c.name, component_name_zh(&c.name), c.state)),
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use netfacet_protocol::{Amount, Bytes, Endpoint, Level, RuleMatch};

    #[test]
    fn port_ranges_and_cidrs_parse_and_reject_invalid() {
        let parsed = parse_port_ranges("80, 443, 8000-8080").unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(format_port_ranges(&parsed), "80, 443, 8000-8080");
        assert!(parse_port_ranges("8080-8000").is_err());
        assert!(parse_port_ranges("0").is_err());

        let cidrs = parse_remote_cidrs("192.168.1.0/24, 10.0.0.1, 2001:db8::/32").unwrap();
        assert_eq!(cidrs, vec!["192.168.1.0/24", "10.0.0.1", "2001:db8::/32"]);
        assert!(parse_remote_cidrs("192.168.1.0/33").is_err());
        assert!(parse_remote_cidrs("not-an-ip").is_err());
    }

    #[test]
    fn firewall_validation_rejects_ports_with_any_protocol() {
        let spec = FirewallSpec {
            name: "test".into(),
            target: FirewallTarget::Path(r"C:\app.exe".into()),
            action: FirewallAction::Block,
            direction: FirewallDirection::Outbound,
            protocol: FirewallProtocol::Any,
            local_ports: vec![PortRange {
                first: 443,
                last: 443,
            }],
            remote_ports: vec![],
            remote_cidrs: vec![],
            profile_mask: 0b111,
            enabled: true,
        };
        assert!(validate_firewall_spec(&spec).is_err());
    }

    #[test]
    fn amount_formatting_preserves_nodata_distinct_from_zero() {
        assert_eq!(
            fmt_amount_value(0, Availability::Complete, SizeBase::Iec1024),
            "0 B"
        );
        assert_eq!(
            fmt_amount_value(0, Availability::NoData, SizeBase::Iec1024),
            "—"
        );
        assert_eq!(
            fmt_amount_value(1024, Availability::Disabled, SizeBase::Iec1024),
            "—"
        );
    }

    #[test]
    fn ptr_evidence_label_never_impersonates_dns() {
        assert_eq!(name_evidence_label(NameEvidence::Ptr), "PTR 反向解析");
        assert_eq!(name_evidence_label(NameEvidence::Dns), "DNS 解析");
        assert_eq!(name_evidence_label(NameEvidence::Ip), "原始 IP");
    }

    #[test]
    fn connections_and_hosts_filter_and_sort_accurately() {
        let mut names = HashMap::new();
        names.insert(1, "Chrome".to_string());
        names.insert(2, "Steam".to_string());
        let rows = vec![
            ConnectionRow {
                connection_id: 1,
                app_id: Some(1),
                process: None,
                transport: Transport::Tcp,
                local: Endpoint {
                    address: "192.168.1.10".into(),
                    port: 50000,
                },
                remote: Endpoint {
                    address: "1.1.1.1".into(),
                    port: 443,
                },
                state: ConnectionState::Established,
                adapter_id: None,
                profile_id: None,
                observed_from_ms: 1000,
                total: Amount {
                    bytes: Bytes { rx: 500, tx: 100 },
                    availability: Availability::Complete,
                    quality_flags: 0,
                },
                host_label: Some("one.one.one.one".into()),
            },
            ConnectionRow {
                connection_id: 2,
                app_id: Some(2),
                process: None,
                transport: Transport::Udp,
                local: Endpoint {
                    address: "192.168.1.10".into(),
                    port: 27015,
                },
                remote: Endpoint {
                    address: "8.8.8.8".into(),
                    port: 27015,
                },
                state: ConnectionState::UdpRecent,
                adapter_id: None,
                profile_id: None,
                observed_from_ms: 2000,
                total: Amount {
                    bytes: Bytes { rx: 2000, tx: 400 },
                    availability: Availability::Complete,
                    quality_flags: 0,
                },
                host_label: None,
            },
        ];
        let udp_only = filter_and_sort_connections(
            &rows,
            &names,
            None,
            Some(Transport::Udp),
            None,
            "",
            SortField::TotalBytes,
            true,
        );
        assert_eq!(udp_only.len(), 1);
        assert_eq!(udp_only[0].connection_id, 2);

        let by_total = filter_and_sort_connections(
            &rows,
            &names,
            None,
            None,
            None,
            "",
            SortField::TotalBytes,
            true,
        );
        assert_eq!(by_total[0].connection_id, 2);
        assert_eq!(by_total[1].connection_id, 1);
    }

    #[test]
    fn notification_formatting_covers_proxy_suggestion_and_occurrences() {
        let mut apps = HashMap::new();
        apps.insert(2, "Mihomo".to_string());
        let row = NotificationRow {
            id: 1,
            kind: NotificationKind::ProxySuggestion,
            level: Level::Info,
            payload: NotificationPayload::ProxySuggestion {
                app_id: 2,
                suggested_match: RuleMatch::Exe("mihomo.exe".into()),
            },
            first_ms: 1000,
            last_ms: 5000,
            occurrences: 4,
            read: false,
        };
        let fmt = format_notification(&row, &apps, &HashMap::new(), SizeBase::Iec1024);
        assert!(fmt.title.contains("Mihomo"));
        assert!(fmt.title.contains("4 次"));
        assert_eq!(
            fmt.nav_target,
            NotificationNavTarget::ProxyRuleSuggestion { app_id: 2 }
        );
    }

    #[test]
    fn package_sid_validation_rejects_raw_msix_family_and_shares_derivation_for_preview() {
        assert!(is_valid_package_sid(
            "S-1-15-2-123456-789012-345678-901234-567890-123456-789012"
        ));
        assert!(!is_valid_package_sid(
            "Microsoft.WindowsTerminal_8wekyb3d8bbwe"
        ));
        assert!(!is_valid_package_sid("S-1-15-2-"));
        assert!(!is_valid_package_sid("S-1-15-2-abc"));

        let bad_spec = FirewallSpec {
            name: "Block Terminal".into(),
            target: FirewallTarget::PackageSid("Microsoft.WindowsTerminal_8wekyb3d8bbwe".into()),
            action: FirewallAction::Block,
            direction: FirewallDirection::Outbound,
            protocol: FirewallProtocol::Any,
            local_ports: vec![],
            remote_ports: vec![],
            remote_cidrs: vec![],
            profile_mask: 0b111,
            enabled: true,
        };
        assert!(validate_firewall_spec(&bad_spec).is_err());

        let apps = vec![AppIdentity {
            id: 7,
            display_name: "Windows Terminal".into(),
            exe_path: None,
            msix_key: Some("Microsoft.WindowsTerminal_8wekyb3d8bbwe".into()),
            kind: netfacet_protocol::AppKind::Store,
        }];
        // Raw family MUST NOT match in preview
        assert!(
            preview_firewall_target_matches(
                &FirewallTarget::PackageSid("Microsoft.WindowsTerminal_8wekyb3d8bbwe".into()),
                &apps
            )
            .is_empty()
        );
        // Shared derivation matches derived S-1-15-2-... SID
        let derived = "S-1-15-2-111-222-333-444-555-666-777";
        let matched = preview_firewall_target_matches_with_sid(
            &FirewallTarget::PackageSid(derived.into()),
            &apps,
            |fam| {
                (fam == "Microsoft.WindowsTerminal_8wekyb3d8bbwe")
                    .then(|| derived.to_string())
            },
        );
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].id, 7);
    }

    #[test]
    fn device_scan_resolves_profile_linked_adapters_and_validates_cidr_limits() {
        let nets = vec![
            NetworkRow {
                id: 10,
                name: "Home_5G".into(),
                identity: NetworkIdentity::Profile {
                    profile_guid: "{p1}".into(),
                    ssid_bytes: None,
                },
                connected: true,
                removed: false,
                linked_ids: vec![11],
            },
            NetworkRow {
                id: 11,
                name: "Intel Wi-Fi 6E".into(),
                identity: NetworkIdentity::Adapter {
                    interface_guid: "{a1}".into(),
                    class: AdapterClass::Physical,
                },
                connected: true,
                removed: false,
                linked_ids: vec![10],
            },
            NetworkRow {
                id: 12,
                name: "Realtek 2.5GbE".into(),
                identity: NetworkIdentity::Adapter {
                    interface_guid: "{a2}".into(),
                    class: AdapterClass::Physical,
                },
                connected: true,
                removed: false,
                linked_ids: vec![20],
            },
            NetworkRow {
                id: 20,
                name: "Office_Dual".into(),
                identity: NetworkIdentity::Profile {
                    profile_guid: "{p2}".into(),
                    ssid_bytes: None,
                },
                connected: true,
                removed: false,
                linked_ids: vec![11, 12],
            },
        ];

        // Selecting Profile 10 resolves to linked connected Adapter 11 (NOT Profile ID 10!)
        assert_eq!(
            resolve_scan_adapter_candidates(&nets, Some(10)),
            ScanAdapterResolution::Single(nets[1].clone())
        );

        // Selecting Profile 20 linked to 2 connected adapters returns Multiple for explicit user choice
        match resolve_scan_adapter_candidates(&nets, Some(20)) {
            ScanAdapterResolution::Multiple(cands) => {
                assert_eq!(cands.iter().map(|c| c.id).collect::<Vec<_>>(), vec![11, 12]);
            }
            other => panic!("expected Multiple candidates, got {other:?}"),
        }

        // CIDR validation accepts empty / /24 / /22 and rejects /16 asking to narrow range
        assert_eq!(validate_scan_ipv4_cidr("").unwrap(), None);
        assert_eq!(
            validate_scan_ipv4_cidr("192.168.1.55/24").unwrap(),
            Some("192.168.1.0/24".into())
        );
        assert_eq!(
            validate_scan_ipv4_cidr("10.0.4.1/22").unwrap(),
            Some("10.0.4.0/22".into())
        );
        let wide_err = validate_scan_ipv4_cidr("10.0.0.0/16").unwrap_err();
        assert!(wide_err.contains("1024") && wide_err.contains("缩小"));
        assert!(validate_scan_ipv4_cidr("8.8.8.0/24").is_err());
    }

    #[test]
    fn realtime_connections_merge_dedup_pid_reuse_ipv6_and_sort() {
        let mut apps = HashMap::new();
        apps.insert(
            1,
            AppIdentity {
                id: 1,
                display_name: "Chrome".into(),
                exe_path: Some(r"C:\Chrome\chrome.exe".into()),
                msix_key: None,
                kind: AppKind::Desktop,
            },
        );
        apps.insert(
            2,
            AppIdentity {
                id: 2,
                display_name: "Mihomo".into(),
                exe_path: Some(r"D:\mihomo.exe".into()),
                msix_key: None,
                kind: AppKind::Background,
            },
        );

        let conns = vec![
            ConnectionRow {
                connection_id: 10,
                app_id: Some(1),
                process: Some(ProcessKey {
                    pid: 5000,
                    start_time_utc: 1000,
                }),
                transport: Transport::Tcp,
                local: Endpoint {
                    address: "::1".into(),
                    port: 54000,
                },
                remote: Endpoint {
                    address: "::1".into(),
                    port: 7890,
                },
                state: ConnectionState::Established,
                adapter_id: None,
                profile_id: None,
                observed_from_ms: 100,
                total: Amount {
                    bytes: Bytes { rx: 500, tx: 100 },
                    availability: Availability::Complete,
                    quality_flags: 0,
                },
                host_label: None,
            },
            // Same PID 5000 reused by a NEW process with different start_time_utc -> MUST NOT merge!
            ConnectionRow {
                connection_id: 11,
                app_id: Some(1),
                process: Some(ProcessKey {
                    pid: 5000,
                    start_time_utc: 2000,
                }),
                transport: Transport::Tcp,
                local: Endpoint {
                    address: "::1".into(),
                    port: 54000,
                },
                remote: Endpoint {
                    address: "::1".into(),
                    port: 7890,
                },
                state: ConnectionState::Established,
                adapter_id: None,
                profile_id: None,
                observed_from_ms: 200,
                total: Amount {
                    bytes: Bytes { rx: 200, tx: 50 },
                    availability: Availability::Complete,
                    quality_flags: 0,
                },
                host_label: None,
            },
            // Overlapping TCP Listen row in connections + ports -> MUST deduplicate and inherit confirmed_proxy!
            ConnectionRow {
                connection_id: 12,
                app_id: Some(2),
                process: Some(ProcessKey {
                    pid: 2042,
                    start_time_utc: 999,
                }),
                transport: Transport::Tcp,
                local: Endpoint {
                    address: "127.0.0.1".into(),
                    port: 7890,
                },
                remote: Endpoint {
                    address: "0.0.0.0".into(),
                    port: 0,
                },
                state: ConnectionState::Listen,
                adapter_id: None,
                profile_id: None,
                observed_from_ms: 50,
                total: Amount {
                    bytes: Bytes::default(),
                    availability: Availability::NoData,
                    quality_flags: 0,
                },
                host_label: None,
            },
            ConnectionRow {
                connection_id: 13,
                app_id: Some(1),
                process: Some(ProcessKey {
                    pid: 1234,
                    start_time_utc: 777,
                }),
                transport: Transport::Udp,
                local: Endpoint {
                    address: "192.168.1.5".into(),
                    port: 53000,
                },
                remote: Endpoint {
                    address: "8.8.8.8".into(),
                    port: 443,
                },
                state: ConnectionState::UdpRecent,
                adapter_id: None,
                profile_id: None,
                observed_from_ms: 300,
                total: Amount {
                    bytes: Bytes { rx: 1000, tx: 300 },
                    availability: Availability::Complete,
                    quality_flags: 0,
                },
                host_label: Some("dns.google".into()),
            },
        ];

        let ports = vec![
            PortRow {
                kind: PortKind::TcpListen,
                local: Endpoint {
                    address: "127.0.0.1".into(),
                    port: 7890,
                },
                pid: 2042,
                process: Some(ProcessKey {
                    pid: 2042,
                    start_time_utc: 999,
                }),
                app_id: Some(2),
                confirmed_proxy: true,
            },
            PortRow {
                kind: PortKind::UdpBound,
                local: Endpoint {
                    address: "0.0.0.0".into(),
                    port: 53000,
                },
                pid: 1234,
                process: Some(ProcessKey {
                    pid: 1234,
                    start_time_utc: 777,
                }),
                app_id: Some(1),
                confirmed_proxy: false,
            },
        ];

        let merged = merge_realtime_connections(&conns, &ports, &apps);
        // 2 distinct PID-reused TCP Established + 1 deduped TCP Listen + 1 UDP active + 1 UDP bound = 5
        assert_eq!(merged.len(), 5);
        let listen = merged
            .iter()
            .find(|r| r.state_tone == RealtimeStateTone::Listen)
            .unwrap();
        assert!(listen.confirmed_proxy);
        assert_eq!(listen.remote_addr, None);
        assert_eq!(listen.remote_port, None);
        assert_eq!(listen.state_label, "监听");

        // IPv6 detection & search by "v6"
        let (v6_rows, v6_counts) = filter_and_sort_realtime_connections(
            &merged,
            None,
            None,
            RealtimeStateFilter::All,
            "v6",
            SortField::Pid,
            false,
        );
        assert_eq!(v6_rows.len(), 2);
        assert!(v6_rows.iter().all(|r| r.is_ipv6));
        assert_eq!(v6_counts.established, 2);

        // State filter + counts
        let (all_rows, counts) = filter_and_sort_realtime_connections(
            &merged,
            None,
            None,
            RealtimeStateFilter::All,
            "",
            SortField::LocalPort,
            false,
        );
        assert_eq!(all_rows.len(), 5);
        assert_eq!(counts.listening, 1);
        assert_eq!(counts.established, 2);
        assert_eq!(counts.udp, 2);
        assert_eq!(all_rows[0].local_port, 7890);
    }

    #[test]
    fn diagnostics_summary_translates_known_fallback_and_preserves_raw_errors() {
        let diag = Diagnostics {
            now_ms: 1_796_890_000_000,
            service_epoch: "epoch-1".into(),
            uptime_ms: 60_000,
            components: vec![
                netfacet_protocol::ComponentStatus {
                    name: "etw".into(),
                    state: ComponentState::Running,
                    last_error: None,
                },
                netfacet_protocol::ComponentStatus {
                    name: "process_events".into(),
                    state: ComponentState::Failed,
                    last_error: Some(
                        "Process refresh queue full; periodic handle snapshots remain authoritative"
                            .into(),
                    ),
                },
                netfacet_protocol::ComponentStatus {
                    name: "devices".into(),
                    state: ComponentState::Disabled,
                    last_error: None,
                },
            ],
            etw_events_per_sec: 1200.0,
            etw_events_lost: 0,
            etw_realtime_buffers_lost: 0,
            etw_log_buffers_lost: 0,
            user_queue_dropped_events: 0,
            dropped_events: 0,
            decode_errors: 0,
            queue_depth: 0,
            queue_high_water: 16,
            max_consumer_lag_ms: 2,
            etw_buffer_count: 64,
            etw_free_buffers: 64,
            sample_interval_ms: 1000,
            ring_points: 60,
            nominal_ring_capacity: 3600,
            retained_from_ms: Some(1_796_889_940_000),
            ring_bytes: 65536,
            ring_evictions: 0,
            subscriber_count: 1,
            ipc_dropped_frames: 0,
            storage_pending_bytes: 0,
            last_commit_ms: Some(1_796_889_999_000),
            wal_bytes: 4096,
            storage_gaps: vec![],
        };

        let summary = summarize_diagnostics(&diag, SizeBase::Si1000);
        assert_eq!(summary.health, DiagnosticsHealthLevel::Attention);
        assert_eq!(summary.running_count, 1);
        assert_eq!(summary.disabled_count, 1);
        assert_eq!(summary.anomalies.len(), 1);
        assert!(summary.anomalies[0].summary_zh.contains("周期快照兜底"));
        assert!(summary.anomalies[0]
            .raw_detail
            .contains("Process refresh queue full"));

        let raw = format_diagnostics_raw_report(&diag, SizeBase::Si1000);
        assert!(raw.contains("process_events"));
        assert!(raw.contains("periodic handle snapshots remain authoritative"));
        assert!(raw.contains("etw_events_per_sec=1200.0"));
    }

    #[test]
    fn p2_6_protocol_sort_independent_of_state_and_p1_stable_selection_detects_id_reuse() {
        let pk_a = ProcessKey {
            pid: 100,
            start_time_utc: 1000,
        };
        let pk_b = ProcessKey {
            pid: 200,
            start_time_utc: 2000,
        };
        let conns = vec![
            ConnectionRow {
                connection_id: 1,
                app_id: Some(1),
                process: Some(pk_a),
                transport: Transport::Udp,
                local: Endpoint {
                    address: "2001:db8::1".into(),
                    port: 5000,
                },
                remote: Endpoint {
                    address: "2001:4860:4860::8888".into(),
                    port: 443,
                },
                state: ConnectionState::Established,
                adapter_id: None,
                profile_id: None,
                observed_from_ms: 10,
                total: Amount {
                    bytes: Bytes { rx: 10, tx: 10 },
                    availability: Availability::Complete,
                    quality_flags: 0,
                },
                host_label: None,
            },
            ConnectionRow {
                connection_id: 2,
                app_id: Some(1),
                process: Some(pk_a),
                transport: Transport::Tcp,
                local: Endpoint {
                    address: "192.168.1.2".into(),
                    port: 5001,
                },
                remote: Endpoint {
                    address: "1.1.1.1".into(),
                    port: 443,
                },
                state: ConnectionState::TimeWait,
                adapter_id: None,
                profile_id: None,
                observed_from_ms: 20,
                total: Amount {
                    bytes: Bytes { rx: 20, tx: 20 },
                    availability: Availability::Complete,
                    quality_flags: 0,
                },
                host_label: None,
            },
            ConnectionRow {
                connection_id: 3,
                app_id: Some(2),
                process: Some(pk_b),
                transport: Transport::Tcp,
                local: Endpoint {
                    address: "fe80::1".into(),
                    port: 5002,
                },
                remote: Endpoint {
                    address: "2606:4700:4700::1111".into(),
                    port: 443,
                },
                state: ConnectionState::Established,
                adapter_id: None,
                profile_id: None,
                observed_from_ms: 30,
                total: Amount {
                    bytes: Bytes { rx: 30, tx: 30 },
                    availability: Availability::Complete,
                    quality_flags: 0,
                },
                host_label: None,
            },
            ConnectionRow {
                connection_id: 4,
                app_id: Some(2),
                process: Some(pk_b),
                transport: Transport::Udp,
                local: Endpoint {
                    address: "192.168.1.2".into(),
                    port: 5003,
                },
                remote: Endpoint {
                    address: "8.8.8.8".into(),
                    port: 53,
                },
                state: ConnectionState::CloseWait,
                adapter_id: None,
                profile_id: None,
                observed_from_ms: 40,
                total: Amount {
                    bytes: Bytes { rx: 40, tx: 40 },
                    availability: Availability::Complete,
                    quality_flags: 0,
                },
                host_label: None,
            },
        ];
        let mut names = HashMap::new();
        names.insert(
            1,
            AppIdentity {
                id: 1,
                display_name: "Alpha".into(),
                exe_path: None,
                msix_key: None,
                kind: AppKind::Desktop,
            },
        );
        names.insert(
            2,
            AppIdentity {
                id: 2,
                display_name: "Beta".into(),
                exe_path: None,
                msix_key: None,
                kind: AppKind::Desktop,
            },
        );
        let merged = merge_realtime_connections(&conns, &[], &names);

        // Protocol ascending: TCP (IPv4) -> TCPv6 -> UDP (IPv4) -> UDPv6, ignoring State rank.
        let (proto_asc, _) = filter_and_sort_realtime_connections_by(
            &merged,
            None,
            None,
            RealtimeStateFilter::All,
            "",
            RealtimeConnSortField::Protocol,
            false,
        );
        let protos: Vec<(Transport, bool)> =
            proto_asc.iter().map(|r| (r.transport, r.is_ipv6)).collect();
        assert_eq!(
            protos,
            vec![
                (Transport::Tcp, false),
                (Transport::Tcp, true),
                (Transport::Udp, false),
                (Transport::Udp, true),
            ]
        );

        // State ascending orders Established before CloseWait / TimeWait (distinct from Protocol).
        let (state_asc, _) = filter_and_sort_realtime_connections_by(
            &merged,
            None,
            None,
            RealtimeStateFilter::All,
            "",
            RealtimeConnSortField::State,
            false,
        );
        assert_eq!(state_asc[0].state_tone, RealtimeStateTone::Established);
        assert_ne!(
            state_asc.iter().map(|r| r.connection_id).collect::<Vec<_>>(),
            proto_asc.iter().map(|r| r.connection_id).collect::<Vec<_>>()
        );

        // Stable selection matches same connection after bytes/host/state update,
        // but rejects reused connection_id with a different process or endpoint tuple.
        let original = proto_asc[0].clone();
        let mut updated_same = original.clone();
        updated_same.host_label = Some("one.one.one.one".into());
        updated_same.state_label = "已建立";
        assert!(original.matches_stable_selection(&updated_same));

        let mut reused_id_diff_proc = original.clone();
        reused_id_diff_proc.process = Some(pk_b);
        assert!(!original.matches_stable_selection(&reused_id_diff_proc));
    }
}
