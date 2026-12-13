use serde::{Deserialize, Serialize};

use crate::{ApiError, Direction, NetworkSelection, Revision, Scope, TimeRange, TimestampMs, TrafficFilter};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CollectionSettings {
    pub etw_enabled: bool,
    pub interfaces_enabled: bool,
    pub dns_enabled: bool,
    pub sample_interval_ms: u32,
    pub proxy_suggestions: bool,
}

impl Default for CollectionSettings {
    fn default() -> Self {
        Self {
            etw_enabled: true,
            interfaces_enabled: true,
            dns_enabled: false,
            sample_interval_ms: 1000,
            proxy_suggestions: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct StorageSettings {
    pub retention_days: Option<u16>,
}

impl Default for StorageSettings {
    fn default() -> Self {
        Self {
            retention_days: Some(365),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LimitsSettings {
    pub traffic: TrafficFilter,
    pub daily_bytes: Option<u64>,
    pub monthly_bytes: Option<u64>,
    pub month_reset_day: u8,
    pub warning_percent: u8,
}

impl Default for LimitsSettings {
    fn default() -> Self {
        Self {
            traffic: TrafficFilter {
                scope: Scope::Physical,
                networks: NetworkSelection::AllEligible {},
                app_ids: Vec::new(),
                direction: Direction::Total,
            },
            daily_bytes: None,
            monthly_bytes: None,
            month_reset_day: 1,
            warning_percent: 80,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DiscoverySettings {
    pub enabled: bool,
    pub scan_interval_minutes: u16,
    pub missing_after_minutes: u16,
    pub quiet_on_public: bool,
    pub arp_ndp: bool,
    pub mdns: bool,
    pub netbios: bool,
    pub ssdp: bool,
}

impl Default for DiscoverySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            scan_interval_minutes: 5,
            missing_after_minutes: 15,
            quiet_on_public: true,
            arp_ndp: true,
            mdns: false,
            netbios: false,
            ssdp: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct NotificationSettings {
    pub new_app: bool,
    pub merge_processes: bool,
    pub proxy_suggestion: bool,
    pub device_changes: bool,
    pub watched_devices_only: bool,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            new_app: false,
            merge_processes: true,
            proxy_suggestion: true,
            device_changes: false,
            watched_devices_only: true,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SettingsDomain {
    Collection,
    Storage,
    Limits,
    Discovery,
    Notifications,
    All,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "domain", content = "value", rename_all = "snake_case", deny_unknown_fields)]
pub enum SettingsSection {
    Collection(CollectionSettings),
    Storage(StorageSettings),
    Limits(LimitsSettings),
    Discovery(DiscoverySettings),
    Notifications(NotificationSettings),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SettingsSnapshot {
    pub revision: Revision,
    pub history_time_zone: String,
    pub collection: CollectionSettings,
    pub storage: StorageSettings,
    pub limits: LimitsSettings,
    pub discovery: DiscoverySettings,
    pub notifications: NotificationSettings,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    DeviceScan,
    SrumImport,
    HistoryExport,
    Backup,
    Restore,
    DiagnosticsExport,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct JobAccepted {
    pub job_id: u64,
    pub kind: JobKind,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct JobStatus {
    pub job_id: u64,
    pub kind: JobKind,
    pub state: JobState,
    pub completed_units: u64,
    pub total_units: Option<u64>,
    pub artifact_id: Option<String>,
    pub error: Option<ApiError>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SrumStatus {
    pub state: JobState,
    pub job_id: Option<u64>,
    pub last_run_ms: Option<TimestampMs>,
    pub imported_range: Option<TimeRange>,
    pub cutoff_ms: Option<TimestampMs>,
    pub imported_rows: u64,
    pub skipped_rows: u64,
    pub error: Option<ApiError>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ComponentState {
    Running,
    Disabled,
    Unavailable,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ComponentStatus {
    pub name: String,
    pub state: ComponentState,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Diagnostics {
    pub now_ms: TimestampMs,
    pub service_epoch: String,
    pub uptime_ms: u64,
    pub components: Vec<ComponentStatus>,
    pub etw_events_per_sec: f64,
    pub etw_events_lost: u64,
    pub etw_realtime_buffers_lost: u64,
    pub etw_log_buffers_lost: u64,
    pub user_queue_dropped_events: u64,
    pub dropped_events: u64,
    pub decode_errors: u64,
    pub queue_depth: u32,
    pub queue_high_water: u32,
    pub max_consumer_lag_ms: u64,
    pub etw_buffer_count: u32,
    pub etw_free_buffers: u32,
    pub sample_interval_ms: u32,
    pub ring_points: u32,
    pub nominal_ring_capacity: u32,
    pub retained_from_ms: Option<TimestampMs>,
    pub ring_bytes: u64,
    pub ring_evictions: u64,
    pub subscriber_count: u32,
    pub ipc_dropped_frames: u64,
    pub storage_pending_bytes: u64,
    pub last_commit_ms: Option<TimestampMs>,
    pub wal_bytes: u64,
    pub storage_gaps: Vec<TimeRange>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactChunk {
    pub artifact_id: String,
    pub name: String,
    pub total_bytes: u64,
    pub offset: u64,
    pub data: Vec<u8>,
    pub eof: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UploadProgress {
    pub upload_id: String,
    pub next_offset: u64,
}
