use serde::{Deserialize, Serialize};

use crate::{Id, Revision, TimestampMs};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TimeRange {
    pub start_ms: TimestampMs,
    pub end_ms: TimestampMs,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(deny_unknown_fields)]
pub struct ProcessKey {
    pub pid: u32,
    /// Full 100ns Windows FILETIME tick precision since 1601-01-01 UTC.
    pub start_time_utc: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum RowKey {
    App(Id),
    Process(ProcessKey),
    Interface(Id),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    App,
    Physical,
    Proxy,
    Lan,
    Virtual,
    Unattributed,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Total,
    Download,
    Upload,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DataSource {
    Captured,
    Srum,
    CapturedWithSrumBeforeInstall,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    Complete,
    Partial,
    NoData,
    Disabled,
    NotApplicable,
}

pub mod quality_flags {
    pub const ETW_LOSS: u32 = 1 << 0;
    pub const DECODE_LOSS: u32 = 1 << 1;
    pub const COUNTER_RESET: u32 = 1 << 2;
    pub const BOUNDARY_UNCERTAIN: u32 = 1 << 3;
    pub const SOURCE_GAP: u32 = 1 << 4;
    pub const SRUM_COARSE: u32 = 1 << 5;
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Bytes {
    pub rx: u64,
    pub tx: u64,
}

impl Bytes {
    pub fn total(self) -> u64 {
        self.rx.saturating_add(self.tx)
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
pub struct Rates {
    pub rx_bytes_per_sec: f64,
    pub tx_bytes_per_sec: f64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Amount {
    pub bytes: Bytes,
    pub availability: Availability,
    pub quality_flags: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum NetworkSelection {
    AllEligible {},
    Selected { ids: Vec<Id>, include_unknown: bool },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TrafficFilter {
    pub scope: Scope,
    pub networks: NetworkSelection,
    pub app_ids: Vec<Id>,
    pub direction: Direction,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PageRequest {
    pub limit: u16,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PaginationTarget {
    Memory { snapshot_id: String },
    History { query_id: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Page<T> {
    pub snapshot_id: String,
    pub as_of_ms: TimestampMs,
    pub rows: Vec<T>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Sort {
    pub field: SortField,
    pub descending: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SortField {
    Name,
    RxBytes,
    TxBytes,
    TotalBytes,
    RxRate,
    TxRate,
    Pid,
    LocalAddress,
    LocalPort,
    RemoteAddress,
    RemotePort,
    State,
    LastSeen,
    Time,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AppKind {
    Desktop,
    Store,
    Service,
    Background,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppIdentity {
    pub id: Id,
    pub display_name: String,
    pub exe_path: Option<String>,
    pub msix_key: Option<String>,
    pub kind: AppKind,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RuleFlags {
    pub hide_from_ranking: bool,
    pub exclude_from_app_total: bool,
    pub is_proxy_core: bool,
    pub disable_app_capture: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct EffectiveRule {
    pub rule_id: Option<Id>,
    pub revision: Revision,
    pub flags: RuleFlags,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AdapterClass {
    Physical,
    Virtual,
    Loopback,
    Filter,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NetworkIdentity {
    Profile {
        profile_guid: String,
        ssid_bytes: Option<Vec<u8>>,
    },
    Adapter {
        interface_guid: String,
        class: AdapterClass,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NetworkRow {
    pub id: Id,
    pub name: String,
    pub identity: NetworkIdentity,
    pub connected: bool,
    pub removed: bool,
    pub linked_ids: Vec<Id>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AppSegment {
    All,
    ActiveLastFiveSeconds,
    ProxyCore,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AppGrouping {
    App,
    Process,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AppStateFilter {
    pub hidden: Option<bool>,
    pub excluded: Option<bool>,
    pub capture_disabled: Option<bool>,
    pub running: Option<bool>,
    pub has_connections: Option<bool>,
    pub kinds: Vec<AppKind>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AppsQuery {
    pub traffic: TrafficFilter,
    pub segment: AppSegment,
    pub grouping: AppGrouping,
    pub states: AppStateFilter,
    pub search: String,
    pub totals_range: TimeRange,
    pub sort: Vec<Sort>,
    pub page: PageRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AppRow {
    pub key: RowKey,
    pub app: AppIdentity,
    pub rule: EffectiveRule,
    pub running_processes: u32,
    pub connections: u32,
    pub active_last_five_seconds: bool,
    pub rate: Option<Rates>,
    pub rate_state: Availability,
    pub total: Amount,
    pub total_share: Option<f64>,
    pub rank_share: Option<f64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DailyHours {
    pub from_hour: u8,
    pub to_hour: u8,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Grain {
    Auto,
    Hour,
    Day,
    Week,
    Month,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HistoryView {
    Trend,
    Composition,
    Calendar,
    Details,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GroupBy {
    App,
    Host,
    Interface,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WeekStart {
    Monday,
    Sunday,
    Saturday,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HistoryQuery {
    pub traffic: TrafficFilter,
    pub range: TimeRange,
    pub daily_hours: Option<DailyHours>,
    pub source: DataSource,
    pub view: HistoryView,
    pub grain: Grain,
    pub group_by: GroupBy,
    pub week_start: WeekStart,
    pub top_n: Option<u16>,
    pub sort: Vec<Sort>,
    pub page: PageRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum GroupKey {
    App(Id),
    Interface(Id),
    Host(String),
    Unknown,
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HistoryRow {
    pub interval: TimeRange,
    pub local_label: String,
    pub utc_offset_minutes: i32,
    pub key: Option<GroupKey>,
    pub label: Option<String>,
    pub amount: Amount,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HistorySummary {
    pub net: Amount,
    pub captured: Amount,
    pub srum: Amount,
    pub excluded_bytes: Bytes,
    pub hidden_bytes: Bytes,
    pub covered_ms: u64,
    pub requested_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HistoryResult {
    pub query_id: String,
    pub rule_revision: Revision,
    pub time_zone: String,
    pub effective_windows: Vec<TimeRange>,
    pub resolved_grain: Grain,
    pub summary: HistorySummary,
    pub page: Page<HistoryRow>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    Tcp,
    Udp,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Endpoint {
    pub address: String,
    pub port: u16,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    Closed,
    Listen,
    SynSent,
    SynReceived,
    Established,
    FinWait1,
    FinWait2,
    CloseWait,
    Closing,
    LastAck,
    TimeWait,
    DeleteTcb,
    UdpRecent,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ConnectionsQuery {
    pub app_ids: Vec<Id>,
    pub networks: NetworkSelection,
    pub transport: Option<Transport>,
    pub states: Vec<ConnectionState>,
    pub search: String,
    pub sort: Vec<Sort>,
    pub page: PageRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConnectionRow {
    pub connection_id: u64,
    pub app_id: Option<Id>,
    pub process: Option<ProcessKey>,
    pub transport: Transport,
    pub local: Endpoint,
    pub remote: Endpoint,
    pub state: ConnectionState,
    pub adapter_id: Option<Id>,
    pub profile_id: Option<Id>,
    pub observed_from_ms: TimestampMs,
    pub total: Amount,
    pub host_label: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionRouteStatus {
    ConfirmedLocalProxy,
    Unverified,
    Ambiguous,
}

/// Bounded evidence for a selected live connection.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConnectionRoute {
    pub connection_id: u64,
    /// Timestamp of the endpoint snapshot used for local peer evidence.
    pub as_of_ms: TimestampMs,
    pub status: ConnectionRouteStatus,
    /// Confirmed local TCP peers. This hop gives no upstream association.
    pub local_proxy: Option<LocalProxyHop>,
    #[serde(default)]
    pub network_path: Vec<NetworkPathEvidence>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NetworkPathSource {
    /// The connection's observed source address belonged to this interface.
    ObservedSourceInterface,
    /// The service's Windows routing table at lookup time.
    SystemRoute,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NetworkPathEvidence {
    pub source: NetworkPathSource,
    pub as_of_ms: TimestampMs,
    pub source_address: String,
    pub destination_address: String,
    pub adapter_id: Option<Id>,
    pub profile_id: Option<Id>,
    pub interface_index: Option<u32>,
    pub interface_name: Option<String>,
    pub adapter_class: Option<AdapterClass>,
    pub profile_name: Option<String>,
    /// IP next hop from the system route. An on-link route may have no next hop.
    pub next_hop: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LocalProxyHop {
    pub client: Endpoint,
    pub proxy: Endpoint,
    pub client_process: ProcessKey,
    pub proxy_process: ProcessKey,
    pub client_app_id: Option<Id>,
    pub proxy_app_id: Option<Id>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HostGrouping {
    App,
    Host,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HostsQuery {
    pub traffic: TrafficFilter,
    pub range: TimeRange,
    pub daily_hours: Option<DailyHours>,
    pub grouping: HostGrouping,
    pub search: String,
    pub sort: Vec<Sort>,
    pub page: PageRequest,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NameEvidence {
    Ip,
    Dns,
    Ptr,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostRow {
    pub app_id: Option<Id>,
    pub host: String,
    pub remote_ips: Vec<String>,
    pub evidence: NameEvidence,
    pub total: Amount,
    pub first_seen_ms: TimestampMs,
    pub last_seen_ms: TimestampMs,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PortKind {
    TcpListen,
    UdpBound,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PortsQuery {
    pub app_ids: Vec<Id>,
    pub kind: Option<PortKind>,
    pub search: String,
    pub sort: Vec<Sort>,
    pub page: PageRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PortRow {
    pub kind: PortKind,
    pub local: Endpoint,
    pub pid: u32,
    pub process: Option<ProcessKey>,
    pub app_id: Option<Id>,
    pub confirmed_proxy: bool,
}
