//! NetFacet IPC Protocol v1.
//!
//! Single shared contract between `netfacet-service`, `netfacet-core`, and `netfacet-app`.
//! Depends strictly on `serde` and `std`; wire framing is `u32` LE payload length + UTF-8 JSON.

pub mod live;
pub mod proxy_catalog;
pub mod query;
pub mod rules;
pub mod settings;
pub mod validation;

pub use live::*;
pub use query::*;
pub use rules::*;
pub use settings::*;

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u16 = 1;
pub const MAX_FRAME_BYTES: u32 = 4 * 1024 * 1024;
pub const MAX_PAGE_LIMIT: u16 = 500;
pub const MAX_RULE_COUNT: usize = 1000;
pub const MAX_BATCH_IDS: usize = 500;
pub const MAX_ARTIFACT_CHUNK_BYTES: u32 = 64 * 1024;

pub type Id = i64;
pub type TimestampMs = i64;
pub type Revision = u64;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ClientMessage {
    pub protocol_version: u16,
    pub request_id: u64,
    pub request: Request,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "method", content = "params", deny_unknown_fields)]
pub enum Request {
    #[serde(rename = "hello")]
    Hello { client_version: String },
    #[serde(rename = "request.cancel")]
    Cancel { request_id: u64 },
    /// Service 0.1.2 and later. Releases an unfinished cursor for this connection.
    #[serde(rename = "pagination.release")]
    PaginationRelease { target: PaginationTarget },
    #[serde(rename = "networks.list")]
    NetworksList { page: PageRequest },
    #[serde(rename = "live.subscribe")]
    LiveSubscribe(LiveSubscribe),
    #[serde(rename = "live.unsubscribe")]
    LiveUnsubscribe { subscription_id: u64 },
    #[serde(rename = "apps.list")]
    AppsList(AppsQuery),
    #[serde(rename = "history.query")]
    HistoryQuery(HistoryQuery),
    #[serde(rename = "history.export")]
    HistoryExport {
        query_id: String,
        columns: Vec<String>,
    },
    #[serde(rename = "connections.live")]
    ConnectionsLive(ConnectionsQuery),
    #[serde(rename = "connections.route")]
    ConnectionRoute {
        connection_id: u64,
        service_epoch: String,
    },
    #[serde(rename = "hosts.history")]
    HostsHistory(HostsQuery),
    #[serde(rename = "ports.local")]
    PortsLocal(PortsQuery),
    #[serde(rename = "rules.list")]
    RulesList,
    #[serde(rename = "rules.preview")]
    RulesPreview { id: Option<Id>, draft: RuleDraft },
    #[serde(rename = "rules.upsert")]
    RulesUpsert {
        id: Option<Id>,
        draft: RuleDraft,
        expected_revision: Revision,
    },
    #[serde(rename = "rules.delete")]
    RulesDelete {
        ids: Vec<Id>,
        expected_revision: Revision,
    },
    #[serde(rename = "rules.patch_apps")]
    RulesPatchApps {
        app_ids: Vec<Id>,
        patch: RulePatch,
        expected_revision: Revision,
    },
    #[serde(rename = "firewall.list")]
    FirewallList { page: PageRequest },
    #[serde(rename = "firewall.upsert")]
    FirewallUpsert {
        id: Option<Id>,
        spec: FirewallSpec,
        expected_revision: Revision,
    },
    #[serde(rename = "firewall.delete")]
    FirewallDelete {
        ids: Vec<Id>,
        expected_revision: Revision,
    },
    #[serde(rename = "firewall.set_enabled")]
    FirewallSetEnabled {
        ids: Vec<Id>,
        enabled: bool,
        expected_revision: Revision,
    },
    #[serde(rename = "firewall.set_management")]
    FirewallSetManagement {
        enabled: bool,
        expected_revision: Revision,
    },
    #[serde(rename = "firewall.disable_all")]
    FirewallDisableAll { expected_revision: Revision },
    #[serde(rename = "firewall.delete_all")]
    FirewallDeleteAll { expected_revision: Revision },
    #[serde(rename = "devices.list")]
    DevicesList(DevicesQuery),
    #[serde(rename = "devices.scan")]
    DevicesScan(DeviceScan),
    #[serde(rename = "devices.update")]
    DevicesUpdate {
        id: Id,
        label: String,
        watched: bool,
    },
    #[serde(rename = "devices.remove")]
    DevicesRemove { ids: Vec<Id> },
    #[serde(rename = "devices.merge")]
    DevicesMerge { keep_id: Id, remove_ids: Vec<Id> },
    #[serde(rename = "notifications.list")]
    NotificationsList(NotificationsQuery),
    #[serde(rename = "notifications.mark_read")]
    NotificationsMarkRead {
        selection: NotificationSelection,
        read: bool,
    },
    #[serde(rename = "notifications.dismiss")]
    NotificationsDismiss { selection: NotificationSelection },
    #[serde(rename = "notifications.watch")]
    NotificationsWatch { enabled: bool },
    #[serde(rename = "settings.get")]
    SettingsGet,
    #[serde(rename = "settings.update")]
    SettingsUpdate {
        section: SettingsSection,
        expected_revision: Revision,
    },
    #[serde(rename = "settings.reset")]
    SettingsReset {
        domain: SettingsDomain,
        expected_revision: Revision,
    },
    #[serde(rename = "settings.retry_storage")]
    SettingsRetryStorage,
    #[serde(rename = "srum.import")]
    SrumImport,
    #[serde(rename = "srum.status")]
    SrumStatus,
    #[serde(rename = "jobs.get")]
    JobsGet { job_id: u64 },
    #[serde(rename = "jobs.cancel")]
    JobsCancel { job_id: u64 },
    #[serde(rename = "diagnostics.snapshot")]
    DiagnosticsSnapshot,
    #[serde(rename = "diagnostics.export")]
    DiagnosticsExport,
    #[serde(rename = "storage.backup")]
    StorageBackup,
    #[serde(rename = "storage.restore_begin")]
    StorageRestoreBegin { size_bytes: u64 },
    #[serde(rename = "storage.restore_write")]
    StorageRestoreWrite {
        upload_id: String,
        offset: u64,
        data: Vec<u8>,
    },
    #[serde(rename = "storage.restore_commit")]
    StorageRestoreCommit { upload_id: String },
    #[serde(rename = "artifacts.read")]
    ArtifactsRead {
        artifact_id: String,
        offset: u64,
        max_bytes: u32,
    },
    #[serde(rename = "artifacts.release")]
    ArtifactsRelease { artifact_id: String },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    UnsupportedVersion,
    InvalidArgument,
    PermissionDenied,
    UntrustedClient,
    NotFound,
    Conflict,
    Busy,
    Cancelled,
    QueryExpired,
    ResponseTooLarge,
    InvalidNetworkForScope,
    UnsupportedSourceForScope,
    PrecisionUnavailable,
    NoMsixIdentity,
    SourceUnavailable,
    UnsupportedSrumSchema,
    RangeTooLarge,
    StorageUnavailable,
    OsError,
    Internal,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApiError {
    pub code: ErrorCode,
    pub message: String,
    pub native_code: Option<i64>,
    pub related_job_id: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Permissions {
    pub read: bool,
    pub manage_machine: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Hello {
    pub protocol_version: u16,
    pub service_version: String,
    pub service_epoch: String,
    pub now_ms: TimestampMs,
    pub history_time_zone: String,
    pub permissions: Permissions,
    pub max_frame_bytes: u32,
    pub components: Vec<ComponentStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum Reply {
    Hello(Hello),
    Ack,
    Networks(Page<NetworkRow>),
    Live(LiveAccepted),
    Apps(Page<AppRow>),
    History(HistoryResult),
    Connections(Page<ConnectionRow>),
    ConnectionRoute(ConnectionRoute),
    Hosts(Page<HostRow>),
    Ports(Page<PortRow>),
    Rules(RulesSnapshot),
    RulePreview(RulePreview),
    Mutation(Mutation),
    Firewall(FirewallSnapshot),
    Devices(Page<DeviceRow>),
    Notifications(NotificationsSnapshot),
    Settings(SettingsSnapshot),
    Job(JobAccepted),
    JobStatus(JobStatus),
    Srum(SrumStatus),
    Diagnostics(Diagnostics),
    Artifact(ArtifactChunk),
    Upload(UploadProgress),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "status", content = "body", rename_all = "snake_case")]
pub enum Outcome {
    Ok(Reply),
    Error(ApiError),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    Response {
        protocol_version: u16,
        request_id: u64,
        outcome: Outcome,
    },
    Live {
        protocol_version: u16,
        subscription_id: u64,
        stream_epoch: String,
        event: LiveEvent,
    },
    NotificationsChanged {
        protocol_version: u16,
        unread_count: u64,
        last_id: Option<Id>,
    },
}
