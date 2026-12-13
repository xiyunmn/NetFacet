use serde::{Deserialize, Serialize};

use crate::{
    AppIdentity, Id, NetworkSelection, Page, PageRequest, ProcessKey, Revision, RuleFlags, Scope,
    Sort, TimeRange, TimestampMs,
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case", deny_unknown_fields)]
pub enum RuleMatch {
    Path(String),
    Msix(String),
    Exe(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RuleDraft {
    pub matcher: RuleMatch,
    pub flags: RuleFlags,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuleRow {
    pub id: Id,
    pub draft: RuleDraft,
    pub updated_ms: TimestampMs,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RulesSnapshot {
    pub revision: Revision,
    pub rows: Vec<RuleRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RulePreview {
    pub normalized: RuleDraft,
    pub duplicate_rule_id: Option<Id>,
    pub matched_apps: Vec<AppIdentity>,
    pub total_matches: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RulePatch {
    pub hide_from_ranking: Option<bool>,
    pub exclude_from_app_total: Option<bool>,
    pub is_proxy_core: Option<bool>,
    pub disable_app_capture: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Mutation {
    pub revision: Revision,
    pub affected_ids: Vec<Id>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FirewallDirection {
    Inbound,
    Outbound,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FirewallAction {
    Allow,
    Block,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FirewallProtocol {
    Any,
    Tcp,
    Udp,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case", deny_unknown_fields)]
pub enum FirewallTarget {
    Path(String),
    PackageSid(String),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PortRange {
    pub first: u16,
    pub last: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FirewallSpec {
    pub name: String,
    pub target: FirewallTarget,
    pub action: FirewallAction,
    pub direction: FirewallDirection,
    pub protocol: FirewallProtocol,
    pub local_ports: Vec<PortRange>,
    pub remote_ports: Vec<PortRange>,
    pub remote_cidrs: Vec<String>,
    /// Bitmask: Domain=1, Private=2, Public=4.
    pub profile_mask: u8,
    pub enabled: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SyncState {
    Pending,
    Applied,
    Failed,
    Drifted,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FirewallRow {
    pub id: Id,
    pub desired: FirewallSpec,
    pub actual: Option<FirewallSpec>,
    pub state: SyncState,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FirewallSnapshot {
    pub revision: Revision,
    pub management_enabled: bool,
    pub page: Page<FirewallRow>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DevicePresence {
    Seen,
    Missing,
    NetworkDisconnected,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeviceAddress {
    pub network_id: Id,
    pub mac: String,
    pub ip: String,
    pub last_seen_ms: TimestampMs,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeviceRow {
    pub id: Id,
    pub label: String,
    pub vendor: Option<String>,
    pub watched: bool,
    pub presence: DevicePresence,
    pub addresses: Vec<DeviceAddress>,
    pub first_seen_ms: TimestampMs,
    pub last_seen_ms: TimestampMs,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DevicesQuery {
    pub networks: NetworkSelection,
    pub presence: Option<DevicePresence>,
    pub search: String,
    pub sort: Vec<Sort>,
    pub page: PageRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeviceScan {
    pub adapter_id: Id,
    pub ipv4_cidr: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NotificationKind {
    LimitWarning,
    LimitExceeded,
    NewApp,
    ProxySuggestion,
    DeviceSeen,
    DeviceMissing,
    CollectionIssue,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NotificationPayload {
    Limit {
        scope: Scope,
        period: TimeRange,
        recorded_bytes: u64,
        threshold_bytes: u64,
        quality_flags: u32,
    },
    App {
        app_id: Id,
        process: Option<ProcessKey>,
    },
    ProxySuggestion {
        app_id: Id,
        suggested_match: RuleMatch,
    },
    Device {
        device_id: Id,
        presence: DevicePresence,
    },
    CollectionIssue {
        component: String,
        detail: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NotificationRow {
    pub id: Id,
    pub kind: NotificationKind,
    pub level: Level,
    pub payload: NotificationPayload,
    pub first_ms: TimestampMs,
    pub last_ms: TimestampMs,
    pub occurrences: u64,
    pub read: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct NotificationsQuery {
    pub unread_only: bool,
    pub kinds: Vec<NotificationKind>,
    pub page: PageRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum NotificationSelection {
    Ids {
        ids: Vec<Id>,
    },
    Matching {
        kinds: Vec<NotificationKind>,
        before_ms: TimestampMs,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NotificationsSnapshot {
    pub unread_count: u64,
    pub page: Page<NotificationRow>,
}
