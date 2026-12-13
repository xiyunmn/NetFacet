//! Real Windows Named Pipe IPC client (`\\.\pipe\NetFacet`) with pre-data SCM/ACL server
//! verification, bounded 4 MiB framing, typed `netfacet-protocol` messages, live sequence/gap
//! tracking, and non-blocking overlapped background I/O.
//!
//! No generic transport framework; no dependency on `netfacet-service` or `netfacet-core`.

use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    task::{Context as TaskContext, Poll, Waker},
    thread::JoinHandle,
    time::Duration,
};

use netfacet_protocol::*;

pub const PIPE_NAME: &str = r"\\.\pipe\NetFacet";
pub const SERVICE_NAME: &str = "NetFacetService";
/// Client access mask paired with the service pipe ACL.
/// Excludes `FILE_CREATE_PIPE_INSTANCE` (0x4); never uses `GENERIC_WRITE`.
pub const CLIENT_ACCESS: u32 = 0x0012_0083;
pub const MAX_PENDING_EVENTS: usize = 256;
pub const MAX_IN_FLIGHT_REQUESTS: usize = 16;
pub const MAX_PAGINATION_PAGES: usize = 32;
const SESSION_REQUEST_LIMIT: u64 = 65_000;

/// Zero-polling wake primitive allowing OS worker/tray threads to wake either a GPUI async task
/// or a lightweight blocking background watcher thread.
#[derive(Default)]
pub struct WakeSignal {
    state: Mutex<(bool, Option<Waker>)>,
    cv: std::sync::Condvar,
}

impl WakeSignal {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn notify(&self) {
        let mut guard = self.state.lock().unwrap();
        guard.0 = true;
        self.cv.notify_all();
        if let Some(waker) = guard.1.take() {
            drop(guard);
            waker.wake();
        }
    }

    pub fn wait(self: &Arc<Self>) -> WakeFuture {
        WakeFuture {
            signal: Arc::clone(self),
        }
    }

    pub fn wait_blocking_timeout(&self, timeout: Duration) {
        let mut guard = self.state.lock().unwrap();
        if !guard.0 {
            let (g, _) = self.cv.wait_timeout(guard, timeout).unwrap();
            guard = g;
        }
        guard.0 = false;
    }
}

pub struct WakeFuture {
    signal: Arc<WakeSignal>,
}

impl Future for WakeFuture {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<()> {
        let mut guard = self.signal.state.lock().unwrap();
        if guard.0 {
            guard.0 = false;
            Poll::Ready(())
        } else {
            guard.1 = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisconnectReason {
    ServiceUnavailable,
    ServerVerificationFailed,
    UnsupportedVersion,
    PermissionDenied,
    ProtocolError,
    IoError,
}

impl DisconnectReason {
    pub fn label(self) -> &'static str {
        match self {
            Self::ServiceUnavailable => "服务未运行或未安装",
            Self::ServerVerificationFailed => "服务身份校验未通过",
            Self::UnsupportedVersion => "协议版本不匹配",
            Self::PermissionDenied => "访问被拒绝",
            Self::ProtocolError => "协议帧错误",
            Self::IoError => "管道连接中断",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceSessionInfo {
    pub service_version: String,
    pub service_epoch: String,
    pub history_time_zone: String,
    pub permissions: Permissions,
    pub components: Vec<ComponentStatus>,
    pub live_subscription_id: Option<u64>,
    pub live_bootstrapping: bool,
    pub live_sample_interval_ms: u32,
    pub live_retained_from_ms: Option<TimestampMs>,
    pub live_gap_notice: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceConnectionState {
    DemoMode,
    Connecting,
    Connected(ServiceSessionInfo),
    Disconnected {
        reason: DisconnectReason,
        detail: String,
    },
}

impl ServiceConnectionState {
    pub fn is_connected(&self) -> bool {
        matches!(self, Self::Connected(_))
    }

    pub fn is_demo(&self) -> bool {
        matches!(self, Self::DemoMode)
    }

    pub fn can_manage_machine(&self) -> bool {
        match self {
            Self::DemoMode => true,
            Self::Connected(info) => info.permissions.manage_machine,
            _ => false,
        }
    }
}

/// Pure wire framing helpers (enforcing 1..=4 MiB length and strict protocol version check).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    FrameLength(String),
    UnsupportedVersion(u16),
    MalformedJson(String),
}

pub fn parse_frame_length(header: [u8; 4]) -> Result<usize, DecodeError> {
    let len = u32::from_le_bytes(header);
    if len == 0 || len > MAX_FRAME_BYTES {
        return Err(DecodeError::FrameLength(format!(
            "Frame length {len} outside 1..={MAX_FRAME_BYTES}"
        )));
    }
    Ok(len as usize)
}

pub fn encode_frame(message: &ClientMessage) -> Result<Vec<u8>, String> {
    let payload = serde_json::to_vec(message).map_err(|e| format!("序列化客户端请求失败：{e}"))?;
    if payload.is_empty() || payload.len() > MAX_FRAME_BYTES as usize {
        return Err(format!(
            "客户端请求帧大小 {} 超出 4 MiB 上限",
            payload.len()
        ));
    }
    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(&payload);
    Ok(frame)
}

pub fn decode_server_message(payload: &[u8]) -> Result<ServerMessage, DecodeError> {
    if payload.is_empty() || payload.len() > MAX_FRAME_BYTES as usize {
        return Err(DecodeError::FrameLength(format!(
            "Payload length {} outside 1..={MAX_FRAME_BYTES}",
            payload.len()
        )));
    }
    let msg: ServerMessage = serde_json::from_slice(payload)
        .map_err(|e| DecodeError::MalformedJson(format!("解析服务端消息失败：{e}")))?;
    let ver = match &msg {
        ServerMessage::Response {
            protocol_version, ..
        }
        | ServerMessage::Live {
            protocol_version, ..
        }
        | ServerMessage::NotificationsChanged {
            protocol_version, ..
        } => *protocol_version,
    };
    if ver != PROTOCOL_VERSION {
        return Err(DecodeError::UnsupportedVersion(ver));
    }
    Ok(msg)
}

/// Windows EXE path canonicalization matching `netfacet-core::identity::normalize_path`
/// without pulling `netfacet-core` into the frontend.
pub fn normalize_windows_exe_path(path: &str) -> Result<String, &'static str> {
    let mut path = path.replace('/', "\\");
    if path
        .get(..8)
        .is_some_and(|s| s.eq_ignore_ascii_case("\\\\?\\UNC\\"))
    {
        path = format!("\\\\{}", &path[8..]);
    } else if let Some(rest) = path.strip_prefix("\\\\?\\") {
        path = rest.into();
    }
    let absolute = (path.as_bytes().get(1) == Some(&b':')
        && path.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && path.as_bytes().get(2) == Some(&b'\\'))
        || path.starts_with("\\\\");
    if !absolute
        || path
            .chars()
            .any(|c| c.is_control() || "*?<>|\"".contains(c))
    {
        return Err("expected resolved absolute EXE path without wildcards");
    }
    let parts: Vec<_> = path.split('\\').filter(|s| !s.is_empty()).collect();
    if parts
        .iter()
        .any(|s| *s == "." || *s == ".." || s.ends_with([' ', '.']))
    {
        return Err("path must already be resolved");
    }
    if path.starts_with("\\\\") && parts.len() < 3 {
        return Err("UNC path needs server, share and EXE");
    }
    if parts
        .iter()
        .enumerate()
        .any(|(i, s)| s.contains(':') && !(i == 0 && s.len() == 2 && s.ends_with(':')))
    {
        return Err("path must not contain alternate data streams");
    }
    let exe = parts.last().copied().unwrap_or_default();
    if exe.len() <= 4
        || !exe.to_ascii_lowercase().ends_with(".exe")
        || exe
            .chars()
            .any(|c| c.is_control() || "\\/:*?<>|\"".contains(c))
        || exe.ends_with([' ', '.'])
    {
        return Err("expected EXE filename");
    }
    let prefix = if path.starts_with("\\\\") { "\\\\" } else { "" };
    Ok(format!("{prefix}{}", parts.join("\\")).to_lowercase())
}

/// Tracks active live subscription `next_seq`, bootstrap state, and gap/invalidation detection.
#[derive(Debug, Clone)]
pub struct LiveSeqTracker {
    pub subscription_id: u64,
    pub stream_epoch: String,
    pub expected_next_seq: u64,
    pub bootstrapping: bool,
    bootstrap_last_seq: Option<u64>,
    pub sample_interval_ms: u32,
    pub retained_from_ms: TimestampMs,
    pub rule_revision: Revision,
    pub query: LiveSubscribe,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SeqOutcome {
    BootstrapChunk {
        samples: Vec<LiveSample>,
        complete: bool,
    },
    Frame(LiveSample),
    LocalGapDetected {
        first_missing: u64,
        last_missing: u64,
    },
    ServerGap {
        first_missing: u64,
        last_missing: u64,
        reason: GapReason,
        resubscribe: bool,
    },
    Invalidated {
        rule_revision: Revision,
    },
    IgnoreStale,
}

impl LiveSeqTracker {
    pub fn from_accepted(accepted: &LiveAccepted, query: LiveSubscribe) -> Self {
        Self {
            subscription_id: accepted.subscription_id,
            stream_epoch: accepted.stream_epoch.clone(),
            expected_next_seq: accepted.next_seq,
            bootstrapping: true,
            bootstrap_last_seq: None,
            sample_interval_ms: accepted.sample_interval_ms,
            retained_from_ms: accepted.retained_from_ms,
            rule_revision: accepted.rule_revision,
            query,
        }
    }

    pub fn on_event(
        &mut self,
        subscription_id: u64,
        stream_epoch: &str,
        event: LiveEvent,
    ) -> SeqOutcome {
        if subscription_id != self.subscription_id || stream_epoch != self.stream_epoch {
            return SeqOutcome::IgnoreStale;
        }
        match event {
            LiveEvent::Bootstrap {
                mut samples,
                complete,
            } => {
                if !self.bootstrapping {
                    return SeqOutcome::IgnoreStale;
                }
                samples.retain(|sample| {
                    if sample.seq >= self.expected_next_seq
                        || self
                            .bootstrap_last_seq
                            .is_some_and(|last| sample.seq <= last)
                    {
                        return false;
                    }
                    self.bootstrap_last_seq = Some(sample.seq);
                    true
                });
                self.bootstrapping = !complete;
                SeqOutcome::BootstrapChunk { samples, complete }
            }
            LiveEvent::Frame { sample } => {
                if self.bootstrapping || sample.seq < self.expected_next_seq {
                    return SeqOutcome::IgnoreStale;
                }
                if sample.seq > self.expected_next_seq {
                    let first_missing = self.expected_next_seq;
                    let last_missing = sample.seq - 1;
                    self.expected_next_seq = sample.seq.saturating_add(1);
                    return SeqOutcome::LocalGapDetected {
                        first_missing,
                        last_missing,
                    };
                }
                self.expected_next_seq = sample.seq.saturating_add(1);
                SeqOutcome::Frame(sample)
            }
            LiveEvent::Gap {
                first_missing_seq,
                last_missing_seq,
                reason,
            } => {
                let resubscribe = matches!(reason, GapReason::SlowClient);
                // Temporal gaps still carry a sample with a missing rate. Memory-limit notices
                // refer to evicted history. Neither consumes a sequence in the live stream.
                if resubscribe && last_missing_seq >= self.expected_next_seq {
                    self.expected_next_seq = last_missing_seq.saturating_add(1);
                }
                SeqOutcome::ServerGap {
                    first_missing: first_missing_seq,
                    last_missing: last_missing_seq,
                    reason,
                    resubscribe,
                }
            }
            LiveEvent::Invalidated { rule_revision } => {
                self.rule_revision = rule_revision;
                SeqOutcome::Invalidated { rule_revision }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobPurpose {
    DeviceScan,
    SrumImport,
    HistoryExport,
    DiagnosticsExport,
    Backup,
    Restore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MutationKind {
    RuleUpsert,
    RuleDelete,
    RulePatchApps,
    FirewallUpsert,
    FirewallDelete,
    FirewallSetEnabled,
    FirewallSetManagement,
    FirewallDisableAll,
    FirewallDeleteAll,
}

/// Commands sent from GPUI UI thread to the background pipe I/O worker.
#[derive(Debug, Clone)]
pub enum PipeCommand {
    Connect,
    SetWindowActive(bool),
    SubscribeLive(LiveSubscribe),
    UnsubscribeLive,
    FetchNetworks,
    FetchApps {
        query_seq: u64,
        query: AppsQuery,
    },
    FetchRules,
    PreviewRule {
        id: Option<Id>,
        draft: RuleDraft,
    },
    UpsertRule {
        id: Option<Id>,
        draft: RuleDraft,
        expected_revision: Revision,
    },
    DeleteRules {
        ids: Vec<Id>,
        expected_revision: Revision,
    },
    PatchAppsRule {
        app_ids: Vec<Id>,
        patch: RulePatch,
        expected_revision: Revision,
    },
    FetchConnections {
        query_seq: u64,
        query: ConnectionsQuery,
    },
    FetchConnectionRoute {
        request_seq: u64,
        connection_id: u64,
        service_epoch: String,
    },
    CancelConnectionRoute,
    FetchHosts {
        query_seq: u64,
        for_detail: bool,
        query: HostsQuery,
    },
    FetchPorts {
        query_seq: u64,
        query: PortsQuery,
    },
    FetchFirewall {
        query_seq: u64,
    },
    UpsertFirewall {
        id: Option<Id>,
        spec: FirewallSpec,
        expected_revision: Revision,
    },
    DeleteFirewall {
        ids: Vec<Id>,
        expected_revision: Revision,
    },
    SetFirewallEnabled {
        ids: Vec<Id>,
        enabled: bool,
        expected_revision: Revision,
    },
    SetFirewallManagement {
        enabled: bool,
        expected_revision: Revision,
    },
    DisableAllFirewall {
        expected_revision: Revision,
    },
    DeleteAllFirewall {
        expected_revision: Revision,
    },
    FetchDevices {
        query_seq: u64,
        query: DevicesQuery,
    },
    StartDeviceScan(DeviceScan),
    UpdateDevice {
        id: Id,
        label: String,
        watched: bool,
    },
    RemoveDevices {
        ids: Vec<Id>,
    },
    MergeDevices {
        keep_id: Id,
        remove_ids: Vec<Id>,
    },
    FetchNotifications {
        query_seq: u64,
        query: NotificationsQuery,
    },
    MarkNotificationsRead {
        selection: NotificationSelection,
        read: bool,
    },
    DismissNotifications {
        selection: NotificationSelection,
    },
    WatchNotifications {
        enabled: bool,
    },
    FetchDiagnostics,
    FetchSettings,
    UpdateSettings {
        section: SettingsSection,
        expected_revision: Revision,
    },
    ResetSettings {
        domain: SettingsDomain,
        expected_revision: Revision,
    },
    RetryStorage,
    FetchSrumStatus,
    StartSrumImport,
    StartHistoryExport {
        query_id: String,
        columns: Vec<String>,
    },
    StartDiagnosticsExport,
    StartStorageBackup,
    PollJob {
        job_id: u64,
    },
    CancelJob {
        job_id: u64,
    },
    DownloadArtifact {
        artifact_id: String,
        dest_path: std::path::PathBuf,
    },
    UploadRestore {
        src_path: std::path::PathBuf,
    },
    FetchHistoryBundle {
        query_seq: u64,
        for_overview: bool,
        trend: HistoryQuery,
        composition: Option<HistoryQuery>,
        calendar: Option<HistoryQuery>,
    },
    Shutdown,
}

/// Typed events delivered from the background pipe I/O worker to the GPUI UI thread.
#[derive(Debug, Clone)]
pub enum PipeEvent {
    Connecting,
    Connected(Hello),
    Disconnected {
        reason: DisconnectReason,
        detail: String,
    },
    LiveAccepted {
        accepted: LiveAccepted,
        query: LiveSubscribe,
        scope: Scope,
        overlay_proxy: bool,
    },
    LiveBootstrap {
        subscription_id: u64,
        stream_epoch: String,
        samples: Vec<LiveSample>,
        complete: bool,
        scope: Scope,
        overlay_proxy: bool,
    },
    LiveFrame {
        subscription_id: u64,
        stream_epoch: String,
        sample: LiveSample,
        scope: Scope,
        overlay_proxy: bool,
    },
    LiveGap {
        first_missing: u64,
        last_missing: u64,
        reason_text: String,
    },
    LiveInvalidated {
        rule_revision: Revision,
    },
    LiveError(ApiError),
    NetworksLoaded(Result<Page<NetworkRow>, ApiError>),
    AppsLoaded {
        query_seq: u64,
        result: Result<Page<AppRow>, ApiError>,
    },
    ConnectionsLoaded {
        query_seq: u64,
        result: Result<Page<ConnectionRow>, ApiError>,
    },
    ConnectionRouteLoaded {
        request_seq: u64,
        connection_id: u64,
        service_epoch: String,
        result: Result<ConnectionRoute, ApiError>,
    },
    HostsLoaded {
        query_seq: u64,
        for_detail: bool,
        result: Result<Page<HostRow>, ApiError>,
    },
    PortsLoaded {
        query_seq: u64,
        result: Result<Page<PortRow>, ApiError>,
    },
    FirewallLoaded {
        query_seq: u64,
        result: Result<FirewallSnapshot, ApiError>,
    },
    DevicesLoaded {
        query_seq: u64,
        result: Result<Page<DeviceRow>, ApiError>,
    },
    NotificationsLoaded {
        query_seq: u64,
        result: Result<NotificationsSnapshot, ApiError>,
    },
    /// Follows the successful load of a bounded prefix for the same query.
    PageLimitReached {
        query_seq: u64,
        kind: PageKind,
        retained_rows: usize,
    },
    NotificationsChanged {
        unread_count: u64,
        last_id: Option<Id>,
    },
    RulesLoaded(Result<RulesSnapshot, ApiError>),
    RulePreviewLoaded(Result<RulePreview, ApiError>),
    DiagnosticsLoaded(Result<Diagnostics, ApiError>),
    SettingsLoaded(Result<SettingsSnapshot, ApiError>),
    SettingsUpdated(Result<SettingsSnapshot, ApiError>),
    SrumStatusLoaded(Result<SrumStatus, ApiError>),
    HistoryPartLoaded {
        query_seq: u64,
        for_overview: bool,
        part: HistoryPartKind,
        result: Result<HistoryResult, ApiError>,
    },
    RulesPatched(Result<Mutation, ApiError>),
    MutationFinished {
        kind: MutationKind,
        result: Result<Mutation, ApiError>,
    },
    DeviceActionFinished {
        action: &'static str,
        result: Result<(), ApiError>,
    },
    NotificationActionFinished {
        action: &'static str,
        result: Result<(), ApiError>,
    },
    StorageRetried(Result<(), ApiError>),
    JobAccepted {
        purpose: JobPurpose,
        result: Result<JobAccepted, ApiError>,
    },
    JobStatusLoaded {
        job_id: u64,
        result: Result<JobStatus, ApiError>,
    },
    JobCancelled {
        job_id: u64,
        result: Result<(), ApiError>,
    },
    ArtifactDownloadFinished {
        artifact_id: String,
        dest_path: std::path::PathBuf,
        result: Result<u64, String>,
    },
    RestoreUploadProgress {
        sent_bytes: u64,
        total_bytes: u64,
    },
    RestoreCommitted(Result<JobAccepted, String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PageKind {
    Apps,
    Connections,
    Hosts,
    DetailHosts,
    Ports,
    Firewall,
    Devices,
    Notifications,
}

impl PageKind {
    fn limit_event<T>(self, query_seq: u64, page: &mut Page<T>) -> Option<PipeEvent> {
        page.next_cursor
            .take()
            .map(|_| PipeEvent::PageLimitReached {
                query_seq,
                kind: self,
                retained_rows: page.rows.len(),
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryPartKind {
    Trend,
    Composition,
    Calendar,
}

/// Pure wire action emitted by `LiveSyncState` to reconcile local intent with the single server subscription.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveWireCommand {
    SendSubscribe(LiveSubscribe),
    SendUnsubscribe { subscription_id: u64 },
}

#[derive(Debug, Clone)]
pub enum LiveWireState {
    Idle,
    Subscribing {
        request_id: u64,
        query: LiveSubscribe,
    },
    Active(LiveSeqTracker),
    Unsubscribing {
        request_id: u64,
        subscription_id: u64,
    },
}

/// Deterministic single-subscription state machine that prevents duplicate `LiveSubscribe` Conflicts,
/// coalesces rapid target changes while subscribe/unsubscribe is in flight, and immediately unsubscribes
/// late acks when the window was hidden or the target changed.
#[derive(Debug, Clone)]
pub struct LiveSyncState {
    pub window_active: bool,
    pub desired: Option<LiveSubscribe>,
    pub wire: LiveWireState,
    pub force_resubscribe: bool,
}

impl LiveSyncState {
    pub fn new(window_active: bool, desired: Option<LiveSubscribe>) -> Self {
        Self {
            window_active,
            desired,
            wire: LiveWireState::Idle,
            force_resubscribe: false,
        }
    }

    pub fn effective_target(&self) -> Option<&LiveSubscribe> {
        if self.window_active {
            self.desired.as_ref()
        } else {
            None
        }
    }

    pub fn set_window_active(&mut self, active: bool) -> Option<LiveWireCommand> {
        self.window_active = active;
        self.reconcile()
    }

    pub fn set_desired(&mut self, query: Option<LiveSubscribe>) -> Option<LiveWireCommand> {
        self.desired = query;
        self.reconcile()
    }

    pub fn request_resubscribe(&mut self) -> Option<LiveWireCommand> {
        self.force_resubscribe = true;
        self.reconcile()
    }

    pub fn reconcile(&mut self) -> Option<LiveWireCommand> {
        let target = self.effective_target().cloned();
        match &self.wire {
            LiveWireState::Idle => {
                self.force_resubscribe = false;
                target.map(LiveWireCommand::SendSubscribe)
            }
            LiveWireState::Subscribing { .. } | LiveWireState::Unsubscribing { .. } => None,
            LiveWireState::Active(tracker) => {
                if self.force_resubscribe || target.as_ref() != Some(&tracker.query) {
                    let subscription_id = tracker.subscription_id;
                    Some(LiveWireCommand::SendUnsubscribe { subscription_id })
                } else {
                    None
                }
            }
        }
    }

    pub fn mark_subscribe_sent(&mut self, request_id: u64, query: LiveSubscribe) {
        self.wire = LiveWireState::Subscribing { request_id, query };
    }

    pub fn mark_unsubscribe_sent(&mut self, request_id: u64, subscription_id: u64) {
        self.wire = LiveWireState::Unsubscribing {
            request_id,
            subscription_id,
        };
    }

    pub fn on_subscribe_response(
        &mut self,
        request_id: u64,
        outcome: Outcome,
    ) -> (Vec<PipeEvent>, Option<LiveWireCommand>) {
        let query = match &self.wire {
            LiveWireState::Subscribing {
                request_id: rid,
                query,
            } if *rid == request_id => query.clone(),
            _ => return (Vec::new(), None),
        };
        match outcome {
            Outcome::Ok(Reply::Live(accepted)) => {
                let matches_latest =
                    !self.force_resubscribe && self.effective_target() == Some(&query);
                if !matches_latest {
                    // Late ack after hide/unsubscribe/filter-change/resubscribe:
                    // NEVER forward LiveAccepted or frames to UI; immediately unsubscribe.
                    self.wire = LiveWireState::Idle;
                    return (
                        Vec::new(),
                        Some(LiveWireCommand::SendUnsubscribe {
                            subscription_id: accepted.subscription_id,
                        }),
                    );
                }
                let scope = query.traffic.scope;
                let overlay_proxy = query.overlay_proxy;
                self.wire =
                    LiveWireState::Active(LiveSeqTracker::from_accepted(&accepted, query.clone()));
                (
                    vec![PipeEvent::LiveAccepted {
                        accepted,
                        query,
                        scope,
                        overlay_proxy,
                    }],
                    None,
                )
            }
            Outcome::Error(err) => {
                self.wire = LiveWireState::Idle;
                let target = self.effective_target().cloned();
                if target.as_ref().is_some_and(|t| t != &query) {
                    // Desired filter changed while failed subscribe was in flight: advance to latest target.
                    let cmd = self.reconcile();
                    (Vec::new(), cmd)
                } else if target.as_ref() == Some(&query) {
                    // Same query failed: surface error once without tight retry loop.
                    self.force_resubscribe = false;
                    (vec![PipeEvent::LiveError(err)], None)
                } else {
                    self.force_resubscribe = false;
                    (Vec::new(), None)
                }
            }
            _ => {
                self.wire = LiveWireState::Idle;
                (Vec::new(), None)
            }
        }
    }

    pub fn on_unsubscribe_response(&mut self, request_id: u64) -> Option<LiveWireCommand> {
        if matches!(
            self.wire,
            LiveWireState::Unsubscribing { request_id: rid, .. } if rid == request_id
        ) {
            self.wire = LiveWireState::Idle;
            self.reconcile()
        } else {
            None
        }
    }

    pub fn on_live_message(
        &mut self,
        subscription_id: u64,
        stream_epoch: &str,
        event: LiveEvent,
    ) -> (Option<PipeEvent>, Option<LiveWireCommand>) {
        if self.force_resubscribe || !self.window_active {
            return (None, None);
        }
        let LiveWireState::Active(tracker) = &mut self.wire else {
            return (None, None);
        };
        if self.desired.as_ref() != Some(&tracker.query) {
            return (None, None);
        }
        let scope = tracker.query.traffic.scope;
        let overlay_proxy = tracker.query.overlay_proxy;
        match tracker.on_event(subscription_id, stream_epoch, event) {
            SeqOutcome::BootstrapChunk { samples, complete } => (
                Some(PipeEvent::LiveBootstrap {
                    subscription_id,
                    stream_epoch: stream_epoch.to_string(),
                    samples,
                    complete,
                    scope,
                    overlay_proxy,
                }),
                None,
            ),
            SeqOutcome::Frame(sample) => (
                Some(PipeEvent::LiveFrame {
                    subscription_id,
                    stream_epoch: stream_epoch.to_string(),
                    sample,
                    scope,
                    overlay_proxy,
                }),
                None,
            ),
            SeqOutcome::LocalGapDetected {
                first_missing,
                last_missing,
            } => {
                let cmd = self.request_resubscribe();
                (
                    Some(PipeEvent::LiveGap {
                        first_missing,
                        last_missing,
                        reason_text: format!(
                            "检测到实时序号缺口（seq {first_missing}..={last_missing}），正在重新引导订阅"
                        ),
                    }),
                    cmd,
                )
            }
            SeqOutcome::ServerGap {
                first_missing,
                last_missing,
                reason,
                resubscribe,
            } => {
                let reason_label = match reason {
                    GapReason::SlowClient => "客户端消费过慢（服务端清空队列，正在重新订阅）",
                    GapReason::MemoryLimit => "服务环形缓冲达到内存上限",
                    GapReason::Sleep => "系统休眠/唤醒间隔",
                    GapReason::ClockChanged => "系统时钟跳变",
                    GapReason::CollectorStopped => "采集器暂停或重启",
                };
                let cmd = if resubscribe {
                    self.request_resubscribe()
                } else {
                    None
                };
                (
                    Some(PipeEvent::LiveGap {
                        first_missing,
                        last_missing,
                        reason_text: format!(
                            "{reason_label}（seq {first_missing}..={last_missing}）"
                        ),
                    }),
                    cmd,
                )
            }
            SeqOutcome::Invalidated { rule_revision } => {
                let cmd = self.request_resubscribe();
                (Some(PipeEvent::LiveInvalidated { rule_revision }), cmd)
            }
            SeqOutcome::IgnoreStale => (None, None),
        }
    }
}

/// Bounded same-snapshot cursor pagination accumulator for `AppsList`.
#[derive(Debug, Clone)]
pub struct AppsPageAccumulator {
    pub query_seq: u64,
    pub base_query: AppsQuery,
    snapshot_id: Option<String>,
    as_of_ms: TimestampMs,
    rows: Vec<AppRow>,
    pages_fetched: usize,
    max_pages: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AppsPageStep {
    NextPage(AppsQuery),
    /// The returned cursor marks a display prefix that hit the page budget.
    Complete(Page<AppRow>),
    Error(ApiError),
}

impl AppsPageAccumulator {
    pub fn new(query_seq: u64, base_query: AppsQuery) -> Self {
        Self::with_max_pages(query_seq, base_query, MAX_PAGINATION_PAGES)
    }

    pub fn with_max_pages(query_seq: u64, mut base_query: AppsQuery, max_pages: usize) -> Self {
        base_query.page.cursor = None;
        Self {
            query_seq,
            base_query,
            snapshot_id: None,
            as_of_ms: 0,
            rows: Vec::new(),
            pages_fetched: 0,
            max_pages: max_pages.max(1),
        }
    }

    pub fn on_page(&mut self, page: Page<AppRow>, latest_query_seq: u64) -> Option<AppsPageStep> {
        if self.query_seq != latest_query_seq {
            return None;
        }
        match &self.snapshot_id {
            None => {
                self.snapshot_id = Some(page.snapshot_id);
                self.as_of_ms = page.as_of_ms;
            }
            Some(expected) if expected != &page.snapshot_id => {
                return Some(AppsPageStep::Error(ApiError {
                    code: ErrorCode::Conflict,
                    message: format!(
                        "应用列表分页快照不一致（预期 {expected}，收到 {}），已中止续页",
                        page.snapshot_id
                    ),
                    native_code: None,
                    related_job_id: None,
                }));
            }
            Some(_) => {}
        }
        self.rows.extend(page.rows);
        self.pages_fetched += 1;

        match page.next_cursor {
            Some(cursor) if self.pages_fetched < self.max_pages => {
                let mut next = self.base_query.clone();
                next.page.cursor = Some(cursor);
                Some(AppsPageStep::NextPage(next))
            }
            next_cursor => Some(AppsPageStep::Complete(Page {
                snapshot_id: self.snapshot_id.take().unwrap_or_default(),
                as_of_ms: self.as_of_ms,
                rows: std::mem::take(&mut self.rows),
                next_cursor,
            })),
        }
    }

    pub fn on_error(&self, err: ApiError, latest_query_seq: u64) -> Option<AppsPageStep> {
        if self.query_seq != latest_query_seq {
            return None;
        }
        Some(AppsPageStep::Error(err))
    }
}

/// Bounded same-snapshot cursor pagination accumulator for `HistoryQuery`.
#[derive(Debug, Clone)]
pub struct HistoryPageAccumulator {
    pub query_seq: u64,
    pub for_overview: bool,
    pub part: HistoryPartKind,
    pub base_query: HistoryQuery,
    expected_identity: Option<(String, String)>,
    header: Option<HistoryResult>,
    rows: Vec<HistoryRow>,
    pages_fetched: usize,
    max_pages: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum HistoryPageStep {
    NextPage(HistoryQuery),
    Complete(HistoryResult),
    Error(ApiError),
}

impl HistoryPageAccumulator {
    pub fn new(
        query_seq: u64,
        for_overview: bool,
        part: HistoryPartKind,
        base_query: HistoryQuery,
    ) -> Self {
        Self::with_max_pages(
            query_seq,
            for_overview,
            part,
            base_query,
            MAX_PAGINATION_PAGES,
        )
    }

    pub fn with_max_pages(
        query_seq: u64,
        for_overview: bool,
        part: HistoryPartKind,
        mut base_query: HistoryQuery,
        max_pages: usize,
    ) -> Self {
        base_query.page.cursor = None;
        Self {
            query_seq,
            for_overview,
            part,
            base_query,
            expected_identity: None,
            header: None,
            rows: Vec::new(),
            pages_fetched: 0,
            max_pages: max_pages.max(1),
        }
    }

    pub fn on_page(
        &mut self,
        mut result: HistoryResult,
        latest_query_seq: u64,
    ) -> Option<HistoryPageStep> {
        if self.query_seq != latest_query_seq {
            return None;
        }
        let next_cursor = result.page.next_cursor.take();
        let page_rows = std::mem::take(&mut result.page.rows);
        match &self.expected_identity {
            None => {
                self.expected_identity =
                    Some((result.query_id.clone(), result.page.snapshot_id.clone()));
                self.header = Some(result);
            }
            Some((exp_qid, exp_sid))
                if exp_qid != &result.query_id || exp_sid != &result.page.snapshot_id =>
            {
                return Some(HistoryPageStep::Error(ApiError {
                    code: ErrorCode::Conflict,
                    message: format!(
                        "历史查询分页快照不一致（预期 {exp_qid}/{exp_sid}，收到 {}/{}），已中止续页",
                        result.query_id, result.page.snapshot_id
                    ),
                    native_code: None,
                    related_job_id: None,
                }));
            }
            Some(_) => {}
        }
        self.rows.extend(page_rows);
        self.pages_fetched += 1;

        match next_cursor {
            Some(cursor) => {
                if self.pages_fetched >= self.max_pages {
                    return Some(HistoryPageStep::Error(ApiError {
                        code: ErrorCode::ResponseTooLarge,
                        message: format!(
                            "历史查询分页超过上限（{} 页，已获取 {} 行）",
                            self.max_pages,
                            self.rows.len()
                        ),
                        native_code: None,
                        related_job_id: None,
                    }));
                }
                let mut next = self.base_query.clone();
                next.page.cursor = Some(cursor);
                Some(HistoryPageStep::NextPage(next))
            }
            None => {
                let mut full = self
                    .header
                    .take()
                    .expect("header initialized on first page");
                full.page.rows = std::mem::take(&mut self.rows);
                full.page.next_cursor = None;
                Some(HistoryPageStep::Complete(full))
            }
        }
    }

    pub fn on_error(&self, err: ApiError, latest_query_seq: u64) -> Option<HistoryPageStep> {
        if self.query_seq != latest_query_seq {
            return None;
        }
        Some(HistoryPageStep::Error(err))
    }
}

/// Bounded same-snapshot cursor pagination accumulator for `NetworksList`.
#[derive(Debug, Clone)]
pub struct NetworksPageAccumulator {
    snapshot_id: Option<String>,
    as_of_ms: TimestampMs,
    rows: Vec<NetworkRow>,
    pages_fetched: usize,
    max_pages: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum NetworksPageStep {
    NextPage(PageRequest),
    Complete(Page<NetworkRow>),
    Error(ApiError),
}

impl NetworksPageAccumulator {
    pub fn with_max_pages(max_pages: usize) -> Self {
        Self {
            snapshot_id: None,
            as_of_ms: 0,
            rows: Vec::new(),
            pages_fetched: 0,
            max_pages: max_pages.max(1),
        }
    }

    pub fn on_page(&mut self, page: Page<NetworkRow>) -> NetworksPageStep {
        match &self.snapshot_id {
            None => {
                self.snapshot_id = Some(page.snapshot_id);
                self.as_of_ms = page.as_of_ms;
            }
            Some(expected) if expected != &page.snapshot_id => {
                return NetworksPageStep::Error(ApiError {
                    code: ErrorCode::Conflict,
                    message: format!(
                        "网络列表分页快照不一致（预期 {expected}，收到 {}），已中止续页",
                        page.snapshot_id
                    ),
                    native_code: None,
                    related_job_id: None,
                });
            }
            Some(_) => {}
        }
        self.rows.extend(page.rows);
        self.pages_fetched += 1;

        match page.next_cursor {
            Some(cursor) => {
                if self.pages_fetched >= self.max_pages {
                    return NetworksPageStep::Error(ApiError {
                        code: ErrorCode::ResponseTooLarge,
                        message: format!(
                            "网络列表分页超过上限（{} 页，已获取 {} 行）",
                            self.max_pages,
                            self.rows.len()
                        ),
                        native_code: None,
                        related_job_id: None,
                    });
                }
                NetworksPageStep::NextPage(PageRequest {
                    limit: MAX_PAGE_LIMIT,
                    cursor: Some(cursor),
                })
            }
            None => NetworksPageStep::Complete(Page {
                snapshot_id: self.snapshot_id.take().unwrap_or_default(),
                as_of_ms: self.as_of_ms,
                rows: std::mem::take(&mut self.rows),
                next_cursor: None,
            }),
        }
    }
}

/// Generic bounded same-snapshot cursor paginator used by `QueryScheduler` for Connections,
/// Hosts, Ports, Firewall, Devices, and Notifications so all paginated queries share strict
/// serialization within the service's shared snapshot budget.
#[derive(Debug, Clone)]
struct GenericPageAccumulator<T> {
    query_seq: u64,
    label: &'static str,
    snapshot_id: Option<String>,
    as_of_ms: TimestampMs,
    rows: Vec<T>,
    pages_fetched: usize,
    max_pages: usize,
}

enum GenericPageStep<T> {
    NextCursor(String),
    Complete(Page<T>),
    Error(ApiError),
}

impl<T> GenericPageAccumulator<T> {
    fn new(query_seq: u64, label: &'static str, max_pages: usize) -> Self {
        Self {
            query_seq,
            label,
            snapshot_id: None,
            as_of_ms: 0,
            rows: Vec::new(),
            pages_fetched: 0,
            max_pages: max_pages.max(1),
        }
    }

    fn on_page(&mut self, page: Page<T>, latest_seq: u64) -> Option<GenericPageStep<T>> {
        if self.query_seq != latest_seq {
            return None;
        }
        match &self.snapshot_id {
            None => {
                self.snapshot_id = Some(page.snapshot_id);
                self.as_of_ms = page.as_of_ms;
            }
            Some(expected) if expected != &page.snapshot_id => {
                return Some(GenericPageStep::Error(ApiError {
                    code: ErrorCode::Conflict,
                    message: format!(
                        "{}分页快照不一致（预期 {expected}，收到 {}），已中止续页",
                        self.label, page.snapshot_id
                    ),
                    native_code: None,
                    related_job_id: None,
                }));
            }
            Some(_) => {}
        }
        self.rows.extend(page.rows);
        self.pages_fetched += 1;
        match page.next_cursor {
            Some(cursor) if self.pages_fetched < self.max_pages => {
                Some(GenericPageStep::NextCursor(cursor))
            }
            next_cursor => Some(GenericPageStep::Complete(Page {
                snapshot_id: self.snapshot_id.take().unwrap_or_default(),
                as_of_ms: self.as_of_ms,
                rows: std::mem::take(&mut self.rows),
                next_cursor,
            })),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QueryLane {
    Networks,
    Apps,
    Overview,
    History,
    Connections,
    Hosts,
    DetailHosts,
    Ports,
    Firewall,
    Devices,
    Notifications,
}

impl QueryLane {
    const ALL: [Self; 11] = [
        Self::Networks,
        Self::Apps,
        Self::Overview,
        Self::History,
        Self::Connections,
        Self::Hosts,
        Self::DetailHosts,
        Self::Ports,
        Self::Firewall,
        Self::Devices,
        Self::Notifications,
    ];

    fn next_order(last: Option<Self>) -> [Self; 11] {
        let start = last
            .and_then(|l| {
                Self::ALL
                    .iter()
                    .position(|&x| x == l)
                    .map(|i| (i + 1) % Self::ALL.len())
            })
            .unwrap_or(0);
        let mut out = Self::ALL;
        out.rotate_left(start);
        out
    }
}

#[derive(Debug, Clone)]
struct PendingAppsJob {
    query_seq: u64,
    query: AppsQuery,
}

#[derive(Debug, Clone)]
struct PendingHistoryBundleJob {
    query_seq: u64,
    for_overview: bool,
    parts: VecDeque<(HistoryPartKind, HistoryQuery)>,
}

#[derive(Debug, Clone)]
struct PendingConnectionsJob {
    query_seq: u64,
    query: ConnectionsQuery,
}

#[derive(Debug, Clone)]
struct PendingHostsJob {
    query_seq: u64,
    query: HostsQuery,
}

#[derive(Debug, Clone)]
struct PendingPortsJob {
    query_seq: u64,
    query: PortsQuery,
}

#[derive(Debug, Clone)]
struct PendingDevicesJob {
    query_seq: u64,
    query: DevicesQuery,
}

#[derive(Debug, Clone)]
struct PendingNotificationsJob {
    query_seq: u64,
    query: NotificationsQuery,
}

#[derive(Debug, Clone)]
enum ActiveScheduledQuery {
    Releasing {
        request_id: Option<u64>,
    },
    Networks {
        request_id: Option<u64>,
        acc: NetworksPageAccumulator,
    },
    Apps {
        request_id: Option<u64>,
        acc: AppsPageAccumulator,
    },
    History {
        request_id: Option<u64>,
        acc: HistoryPageAccumulator,
        remaining_parts: VecDeque<(HistoryPartKind, HistoryQuery)>,
    },
    Connections {
        request_id: Option<u64>,
        base_query: ConnectionsQuery,
        acc: GenericPageAccumulator<ConnectionRow>,
    },
    Hosts {
        request_id: Option<u64>,
        for_detail: bool,
        base_query: HostsQuery,
        acc: GenericPageAccumulator<HostRow>,
    },
    Ports {
        request_id: Option<u64>,
        base_query: PortsQuery,
        acc: GenericPageAccumulator<PortRow>,
    },
    Firewall {
        request_id: Option<u64>,
        revision: Option<Revision>,
        management_enabled: bool,
        acc: GenericPageAccumulator<FirewallRow>,
    },
    Devices {
        request_id: Option<u64>,
        base_query: DevicesQuery,
        acc: GenericPageAccumulator<DeviceRow>,
    },
    Notifications {
        request_id: Option<u64>,
        base_query: NotificationsQuery,
        acc: GenericPageAccumulator<NotificationRow>,
    },
}

impl ActiveScheduledQuery {
    fn request_id(&self) -> Option<u64> {
        match self {
            Self::Releasing { request_id }
            | Self::Networks { request_id, .. }
            | Self::Apps { request_id, .. }
            | Self::History { request_id, .. }
            | Self::Connections { request_id, .. }
            | Self::Hosts { request_id, .. }
            | Self::Ports { request_id, .. }
            | Self::Firewall { request_id, .. }
            | Self::Devices { request_id, .. }
            | Self::Notifications { request_id, .. } => *request_id,
        }
    }

    fn set_request_id(&mut self, id: Option<u64>) {
        match self {
            Self::Releasing { request_id }
            | Self::Networks { request_id, .. }
            | Self::Apps { request_id, .. }
            | Self::History { request_id, .. }
            | Self::Connections { request_id, .. }
            | Self::Hosts { request_id, .. }
            | Self::Ports { request_id, .. }
            | Self::Firewall { request_id, .. }
            | Self::Devices { request_id, .. }
            | Self::Notifications { request_id, .. } => *request_id = id,
        }
    }

    fn unfinished_snapshot(&self, outcome: &Outcome) -> Option<PaginationTarget> {
        fn page_identity<T>(page: &Page<T>) -> (&str, bool) {
            (&page.snapshot_id, page.next_cursor.is_some())
        }

        if let Self::History { acc, .. } = self {
            let previous = acc.expected_identity.as_ref().map(|(id, _)| id.as_str());
            let reply = match outcome {
                Outcome::Ok(Reply::History(result)) => {
                    Some((result.query_id.as_str(), result.page.next_cursor.is_some()))
                }
                _ => None,
            };
            return unfinished_id(previous, reply).map(|query_id| PaginationTarget::History {
                query_id: query_id.into(),
            });
        }

        let previous = match self {
            Self::Networks { acc, .. } => acc.snapshot_id.as_deref(),
            Self::Apps { acc, .. } => acc.snapshot_id.as_deref(),
            Self::Connections { acc, .. } => acc.snapshot_id.as_deref(),
            Self::Hosts { acc, .. } => acc.snapshot_id.as_deref(),
            Self::Ports { acc, .. } => acc.snapshot_id.as_deref(),
            Self::Firewall { acc, .. } => acc.snapshot_id.as_deref(),
            Self::Devices { acc, .. } => acc.snapshot_id.as_deref(),
            Self::Notifications { acc, .. } => acc.snapshot_id.as_deref(),
            Self::History { .. } | Self::Releasing { .. } => return None,
        };
        let reply = match (self, outcome) {
            (Self::Networks { .. }, Outcome::Ok(Reply::Networks(page))) => {
                Some(page_identity(page))
            }
            (Self::Apps { .. }, Outcome::Ok(Reply::Apps(page))) => Some(page_identity(page)),
            (Self::Connections { .. }, Outcome::Ok(Reply::Connections(page))) => {
                Some(page_identity(page))
            }
            (Self::Hosts { .. }, Outcome::Ok(Reply::Hosts(page))) => Some(page_identity(page)),
            (Self::Ports { .. }, Outcome::Ok(Reply::Ports(page))) => Some(page_identity(page)),
            (Self::Devices { .. }, Outcome::Ok(Reply::Devices(page))) => Some(page_identity(page)),
            (Self::Firewall { .. }, Outcome::Ok(Reply::Firewall(snap))) => {
                Some(page_identity(&snap.page))
            }
            (Self::Notifications { .. }, Outcome::Ok(Reply::Notifications(snap))) => {
                Some(page_identity(&snap.page))
            }
            _ => None,
        };
        unfinished_id(previous, reply).map(|snapshot_id| PaginationTarget::Memory {
            snapshot_id: snapshot_id.into(),
        })
    }
}

fn unfinished_id<'a>(previous: Option<&'a str>, reply: Option<(&'a str, bool)>) -> Option<&'a str> {
    match reply {
        Some((id, has_cursor)) if previous.is_none_or(|p| p == id) => has_cursor.then_some(id),
        _ => previous,
    }
}

/// Unified single-connection bounded scheduler for ALL paginated queries (`Networks`, `Apps`,
/// `Overview`, `History`, `Connections`, `Hosts`, `DetailHosts`, `Ports`, `Firewall`, `Devices`,
/// `Notifications`).
#[derive(Debug, Clone)]
pub struct QueryScheduler {
    max_pages: usize,
    release_supported: bool,
    latest_apps_seq: u64,
    latest_overview_seq: u64,
    latest_history_seq: u64,
    latest_connections_seq: u64,
    latest_hosts_seq: u64,
    latest_detail_hosts_seq: u64,
    latest_ports_seq: u64,
    latest_firewall_seq: u64,
    latest_devices_seq: u64,
    latest_notifications_seq: u64,
    pending_networks: bool,
    pending_apps: Option<PendingAppsJob>,
    pending_overview: Option<PendingHistoryBundleJob>,
    pending_history: Option<PendingHistoryBundleJob>,
    pending_connections: Option<PendingConnectionsJob>,
    pending_hosts: Option<PendingHostsJob>,
    pending_detail_hosts: Option<PendingHostsJob>,
    pending_ports: Option<PendingPortsJob>,
    pending_firewall: Option<u64>,
    pending_devices: Option<PendingDevicesJob>,
    pending_notifications: Option<PendingNotificationsJob>,
    active: Option<ActiveScheduledQuery>,
    last_lane: Option<QueryLane>,
}

impl Default for QueryScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl QueryScheduler {
    pub fn new() -> Self {
        Self::with_max_pages(MAX_PAGINATION_PAGES)
    }

    pub fn with_max_pages(max_pages: usize) -> Self {
        Self {
            max_pages: max_pages.max(1),
            release_supported: false,
            latest_apps_seq: 0,
            latest_overview_seq: 0,
            latest_history_seq: 0,
            latest_connections_seq: 0,
            latest_hosts_seq: 0,
            latest_detail_hosts_seq: 0,
            latest_ports_seq: 0,
            latest_firewall_seq: 0,
            latest_devices_seq: 0,
            latest_notifications_seq: 0,
            pending_networks: false,
            pending_apps: None,
            pending_overview: None,
            pending_history: None,
            pending_connections: None,
            pending_hosts: None,
            pending_detail_hosts: None,
            pending_ports: None,
            pending_firewall: None,
            pending_devices: None,
            pending_notifications: None,
            active: None,
            last_lane: None,
        }
    }

    fn set_service_version(&mut self, version: &str) {
        // Protocol v1 also serves 0.1.1; that release cannot decode this method.
        let mut parts = version.split('.');
        let mut number = || parts.next().and_then(|part| part.parse::<u32>().ok());
        self.release_supported = match (number(), number(), number()) {
            (Some(major), Some(minor), Some(patch)) => {
                parts.next().is_none() && (major, minor, patch) >= (0, 1, 2)
            }
            _ => false,
        };
    }

    pub fn has_active(&self) -> bool {
        self.active.is_some()
    }

    pub fn pending_slot_count(&self) -> usize {
        usize::from(self.pending_networks)
            + usize::from(self.pending_apps.is_some())
            + usize::from(self.pending_overview.is_some())
            + usize::from(self.pending_history.is_some())
            + usize::from(self.pending_connections.is_some())
            + usize::from(self.pending_hosts.is_some())
            + usize::from(self.pending_detail_hosts.is_some())
            + usize::from(self.pending_ports.is_some())
            + usize::from(self.pending_firewall.is_some())
            + usize::from(self.pending_devices.is_some())
            + usize::from(self.pending_notifications.is_some())
    }

    pub fn enqueue_networks(&mut self) {
        self.pending_networks = true;
    }

    pub fn enqueue_apps(&mut self, query_seq: u64, mut query: AppsQuery) {
        query.page.cursor = None;
        self.latest_apps_seq = query_seq;
        self.pending_apps = Some(PendingAppsJob { query_seq, query });
    }

    pub fn enqueue_connections(&mut self, query_seq: u64, mut query: ConnectionsQuery) {
        query.page.cursor = None;
        self.latest_connections_seq = query_seq;
        self.pending_connections = Some(PendingConnectionsJob { query_seq, query });
    }

    pub fn enqueue_hosts(&mut self, query_seq: u64, for_detail: bool, mut query: HostsQuery) {
        query.page.cursor = None;
        if for_detail {
            self.latest_detail_hosts_seq = query_seq;
            self.pending_detail_hosts = Some(PendingHostsJob { query_seq, query });
        } else {
            self.latest_hosts_seq = query_seq;
            self.pending_hosts = Some(PendingHostsJob { query_seq, query });
        }
    }

    pub fn enqueue_ports(&mut self, query_seq: u64, mut query: PortsQuery) {
        query.page.cursor = None;
        self.latest_ports_seq = query_seq;
        self.pending_ports = Some(PendingPortsJob { query_seq, query });
    }

    pub fn enqueue_firewall(&mut self, query_seq: u64) {
        self.latest_firewall_seq = query_seq;
        self.pending_firewall = Some(query_seq);
    }

    pub fn enqueue_devices(&mut self, query_seq: u64, mut query: DevicesQuery) {
        query.page.cursor = None;
        self.latest_devices_seq = query_seq;
        self.pending_devices = Some(PendingDevicesJob { query_seq, query });
    }

    pub fn enqueue_notifications(&mut self, query_seq: u64, mut query: NotificationsQuery) {
        query.page.cursor = None;
        self.latest_notifications_seq = query_seq;
        self.pending_notifications = Some(PendingNotificationsJob { query_seq, query });
    }

    pub fn enqueue_history_bundle(
        &mut self,
        query_seq: u64,
        for_overview: bool,
        mut trend: HistoryQuery,
        composition: Option<HistoryQuery>,
        calendar: Option<HistoryQuery>,
    ) {
        trend.page.cursor = None;
        let mut parts = VecDeque::with_capacity(3);
        parts.push_back((HistoryPartKind::Trend, trend));
        if let Some(mut comp) = composition {
            comp.page.cursor = None;
            parts.push_back((HistoryPartKind::Composition, comp));
        }
        if let Some(mut cal) = calendar {
            cal.page.cursor = None;
            parts.push_back((HistoryPartKind::Calendar, cal));
        }

        if for_overview {
            self.latest_overview_seq = query_seq;
            self.pending_overview = Some(PendingHistoryBundleJob {
                query_seq,
                for_overview: true,
                parts,
            });
        } else {
            self.latest_history_seq = query_seq;
            self.pending_history = Some(PendingHistoryBundleJob {
                query_seq,
                for_overview: false,
                parts,
            });
        }
    }

    pub fn pump_next(&mut self) -> Option<Request> {
        if self.active.is_some() {
            return None;
        }
        for lane in QueryLane::next_order(self.last_lane) {
            match lane {
                QueryLane::Networks => {
                    if self.pending_networks {
                        self.pending_networks = false;
                        self.last_lane = Some(QueryLane::Networks);
                        let req = Request::NetworksList {
                            page: PageRequest {
                                limit: MAX_PAGE_LIMIT,
                                cursor: None,
                            },
                        };
                        let acc = NetworksPageAccumulator::with_max_pages(self.max_pages);
                        self.active = Some(ActiveScheduledQuery::Networks {
                            request_id: None,
                            acc,
                        });
                        return Some(req);
                    }
                }
                QueryLane::Apps => {
                    if let Some(job) = self.pending_apps.take() {
                        self.last_lane = Some(QueryLane::Apps);
                        let req = Request::AppsList(job.query.clone());
                        let acc = AppsPageAccumulator::with_max_pages(
                            job.query_seq,
                            job.query,
                            self.max_pages,
                        );
                        self.active = Some(ActiveScheduledQuery::Apps {
                            request_id: None,
                            acc,
                        });
                        return Some(req);
                    }
                }
                QueryLane::Overview => {
                    if let Some(mut job) = self.pending_overview.take() {
                        if let Some((part, query)) = job.parts.pop_front() {
                            self.last_lane = Some(QueryLane::Overview);
                            let req = Request::HistoryQuery(query.clone());
                            let acc = HistoryPageAccumulator::with_max_pages(
                                job.query_seq,
                                job.for_overview,
                                part,
                                query,
                                self.max_pages,
                            );
                            self.active = Some(ActiveScheduledQuery::History {
                                request_id: None,
                                acc,
                                remaining_parts: job.parts,
                            });
                            return Some(req);
                        }
                    }
                }
                QueryLane::History => {
                    if let Some(mut job) = self.pending_history.take() {
                        if let Some((part, query)) = job.parts.pop_front() {
                            self.last_lane = Some(QueryLane::History);
                            let req = Request::HistoryQuery(query.clone());
                            let acc = HistoryPageAccumulator::with_max_pages(
                                job.query_seq,
                                job.for_overview,
                                part,
                                query,
                                self.max_pages,
                            );
                            self.active = Some(ActiveScheduledQuery::History {
                                request_id: None,
                                acc,
                                remaining_parts: job.parts,
                            });
                            return Some(req);
                        }
                    }
                }
                QueryLane::Connections => {
                    if let Some(job) = self.pending_connections.take() {
                        self.last_lane = Some(QueryLane::Connections);
                        let req = Request::ConnectionsLive(job.query.clone());
                        let acc =
                            GenericPageAccumulator::new(job.query_seq, "活动连接", self.max_pages);
                        self.active = Some(ActiveScheduledQuery::Connections {
                            request_id: None,
                            base_query: job.query,
                            acc,
                        });
                        return Some(req);
                    }
                }
                QueryLane::Hosts => {
                    if let Some(job) = self.pending_hosts.take() {
                        self.last_lane = Some(QueryLane::Hosts);
                        let req = Request::HostsHistory(job.query.clone());
                        let acc =
                            GenericPageAccumulator::new(job.query_seq, "历史主机", self.max_pages);
                        self.active = Some(ActiveScheduledQuery::Hosts {
                            request_id: None,
                            for_detail: false,
                            base_query: job.query,
                            acc,
                        });
                        return Some(req);
                    }
                }
                QueryLane::DetailHosts => {
                    if let Some(job) = self.pending_detail_hosts.take() {
                        self.last_lane = Some(QueryLane::DetailHosts);
                        let req = Request::HostsHistory(job.query.clone());
                        let acc = GenericPageAccumulator::new(
                            job.query_seq,
                            "应用通信主机",
                            self.max_pages,
                        );
                        self.active = Some(ActiveScheduledQuery::Hosts {
                            request_id: None,
                            for_detail: true,
                            base_query: job.query,
                            acc,
                        });
                        return Some(req);
                    }
                }
                QueryLane::Ports => {
                    if let Some(job) = self.pending_ports.take() {
                        self.last_lane = Some(QueryLane::Ports);
                        let req = Request::PortsLocal(job.query.clone());
                        let acc =
                            GenericPageAccumulator::new(job.query_seq, "本地端口", self.max_pages);
                        self.active = Some(ActiveScheduledQuery::Ports {
                            request_id: None,
                            base_query: job.query,
                            acc,
                        });
                        return Some(req);
                    }
                }
                QueryLane::Firewall => {
                    if let Some(query_seq) = self.pending_firewall.take() {
                        self.last_lane = Some(QueryLane::Firewall);
                        let req = Request::FirewallList {
                            page: PageRequest {
                                limit: MAX_PAGE_LIMIT,
                                cursor: None,
                            },
                        };
                        let acc =
                            GenericPageAccumulator::new(query_seq, "防火墙规则", self.max_pages);
                        self.active = Some(ActiveScheduledQuery::Firewall {
                            request_id: None,
                            revision: None,
                            management_enabled: false,
                            acc,
                        });
                        return Some(req);
                    }
                }
                QueryLane::Devices => {
                    if let Some(job) = self.pending_devices.take() {
                        self.last_lane = Some(QueryLane::Devices);
                        let req = Request::DevicesList(job.query.clone());
                        let acc = GenericPageAccumulator::new(
                            job.query_seq,
                            "局域网设备",
                            self.max_pages,
                        );
                        self.active = Some(ActiveScheduledQuery::Devices {
                            request_id: None,
                            base_query: job.query,
                            acc,
                        });
                        return Some(req);
                    }
                }
                QueryLane::Notifications => {
                    if let Some(job) = self.pending_notifications.take() {
                        self.last_lane = Some(QueryLane::Notifications);
                        let req = Request::NotificationsList(job.query.clone());
                        let acc =
                            GenericPageAccumulator::new(job.query_seq, "通知列表", self.max_pages);
                        self.active = Some(ActiveScheduledQuery::Notifications {
                            request_id: None,
                            base_query: job.query,
                            acc,
                        });
                        return Some(req);
                    }
                }
            }
        }
        None
    }

    pub fn mark_sent(&mut self, request_id: u64) {
        if let Some(active) = self.active.as_mut() {
            active.set_request_id(Some(request_id));
        }
    }

    pub fn on_response(
        &mut self,
        request_id: u64,
        outcome: Outcome,
    ) -> (Vec<PipeEvent>, Option<Request>) {
        if self
            .active
            .as_ref()
            .and_then(ActiveScheduledQuery::request_id)
            != Some(request_id)
        {
            return (Vec::new(), None);
        }

        let Some(active) = self.active.take() else {
            return (Vec::new(), None);
        };

        let unfinished = self
            .release_supported
            .then(|| active.unfinished_snapshot(&outcome))
            .flatten();
        let mut events = Vec::new();
        let mut limit_event = None;
        match active {
            ActiveScheduledQuery::Releasing { .. } => {
                if let Outcome::Error(error) = outcome {
                    log::warn!("pagination_release_failed code={:?}", error.code);
                }
            }
            ActiveScheduledQuery::Networks { mut acc, .. } => match outcome {
                Outcome::Ok(Reply::Networks(page)) => match acc.on_page(page) {
                    NetworksPageStep::NextPage(next_page) => {
                        self.active = Some(ActiveScheduledQuery::Networks {
                            request_id: None,
                            acc,
                        });
                        return (events, Some(Request::NetworksList { page: next_page }));
                    }
                    NetworksPageStep::Complete(full) => {
                        events.push(PipeEvent::NetworksLoaded(Ok(full)));
                    }
                    NetworksPageStep::Error(err) => {
                        events.push(PipeEvent::NetworksLoaded(Err(err)));
                    }
                },
                Outcome::Error(err) => {
                    events.push(PipeEvent::NetworksLoaded(Err(err)));
                }
                Outcome::Ok(_) => {
                    events.push(PipeEvent::NetworksLoaded(Err(ApiError {
                        code: ErrorCode::Internal,
                        message: "网络列表响应类型不匹配".into(),
                        native_code: None,
                        related_job_id: None,
                    })));
                }
            },
            ActiveScheduledQuery::Apps { mut acc, .. } => {
                let query_seq = acc.query_seq;
                match outcome {
                    Outcome::Ok(Reply::Apps(page)) => {
                        match acc.on_page(page, self.latest_apps_seq) {
                            Some(AppsPageStep::NextPage(next_q)) => {
                                self.active = Some(ActiveScheduledQuery::Apps {
                                    request_id: None,
                                    acc,
                                });
                                return (events, Some(Request::AppsList(next_q)));
                            }
                            Some(AppsPageStep::Complete(mut full)) => {
                                limit_event = PageKind::Apps.limit_event(query_seq, &mut full);
                                events.push(PipeEvent::AppsLoaded {
                                    query_seq,
                                    result: Ok(full),
                                });
                            }
                            Some(AppsPageStep::Error(err)) => {
                                events.push(PipeEvent::AppsLoaded {
                                    query_seq,
                                    result: Err(err),
                                });
                            }
                            None => {}
                        }
                    }
                    Outcome::Error(err) => {
                        if let Some(AppsPageStep::Error(err)) =
                            acc.on_error(err, self.latest_apps_seq)
                        {
                            events.push(PipeEvent::AppsLoaded {
                                query_seq,
                                result: Err(err),
                            });
                        }
                    }
                    Outcome::Ok(_) => {
                        if query_seq == self.latest_apps_seq {
                            events.push(PipeEvent::AppsLoaded {
                                query_seq,
                                result: Err(ApiError {
                                    code: ErrorCode::Internal,
                                    message: "应用列表响应类型不匹配".into(),
                                    native_code: None,
                                    related_job_id: None,
                                }),
                            });
                        }
                    }
                }
            }
            ActiveScheduledQuery::History {
                mut acc,
                mut remaining_parts,
                ..
            } => {
                let latest_seq = if acc.for_overview {
                    self.latest_overview_seq
                } else {
                    self.latest_history_seq
                };
                let query_seq = acc.query_seq;
                let for_overview = acc.for_overview;
                let part = acc.part;

                match outcome {
                    Outcome::Ok(Reply::History(history)) => {
                        match acc.on_page(history, latest_seq) {
                            Some(HistoryPageStep::NextPage(next_q)) => {
                                self.active = Some(ActiveScheduledQuery::History {
                                    request_id: None,
                                    acc,
                                    remaining_parts,
                                });
                                return (events, Some(Request::HistoryQuery(next_q)));
                            }
                            Some(HistoryPageStep::Complete(full)) => {
                                events.push(PipeEvent::HistoryPartLoaded {
                                    query_seq,
                                    for_overview,
                                    part,
                                    result: Ok(full),
                                });
                                if let Some((next_part, next_query)) = remaining_parts.pop_front() {
                                    let next_req = Request::HistoryQuery(next_query.clone());
                                    let next_acc = HistoryPageAccumulator::with_max_pages(
                                        query_seq,
                                        for_overview,
                                        next_part,
                                        next_query,
                                        self.max_pages,
                                    );
                                    self.active = Some(ActiveScheduledQuery::History {
                                        request_id: None,
                                        acc: next_acc,
                                        remaining_parts,
                                    });
                                    return (events, Some(next_req));
                                }
                            }
                            Some(HistoryPageStep::Error(err)) => {
                                events.push(PipeEvent::HistoryPartLoaded {
                                    query_seq,
                                    for_overview,
                                    part,
                                    result: Err(err),
                                });
                            }
                            None => {}
                        }
                    }
                    Outcome::Error(err) => {
                        if let Some(HistoryPageStep::Error(err)) = acc.on_error(err, latest_seq) {
                            events.push(PipeEvent::HistoryPartLoaded {
                                query_seq,
                                for_overview,
                                part,
                                result: Err(err),
                            });
                        }
                    }
                    Outcome::Ok(_) => {
                        if query_seq == latest_seq {
                            events.push(PipeEvent::HistoryPartLoaded {
                                query_seq,
                                for_overview,
                                part,
                                result: Err(ApiError {
                                    code: ErrorCode::Internal,
                                    message: "历史查询响应类型不匹配".into(),
                                    native_code: None,
                                    related_job_id: None,
                                }),
                            });
                        }
                    }
                }
            }
            ActiveScheduledQuery::Connections {
                base_query,
                mut acc,
                ..
            } => {
                let query_seq = acc.query_seq;
                match outcome {
                    Outcome::Ok(Reply::Connections(page)) => {
                        match acc.on_page(page, self.latest_connections_seq) {
                            Some(GenericPageStep::NextCursor(cursor)) => {
                                let mut next_q = base_query.clone();
                                next_q.page.cursor = Some(cursor);
                                self.active = Some(ActiveScheduledQuery::Connections {
                                    request_id: None,
                                    base_query,
                                    acc,
                                });
                                return (events, Some(Request::ConnectionsLive(next_q)));
                            }
                            Some(GenericPageStep::Complete(mut full)) => {
                                limit_event =
                                    PageKind::Connections.limit_event(query_seq, &mut full);
                                events.push(PipeEvent::ConnectionsLoaded {
                                    query_seq,
                                    result: Ok(full),
                                });
                            }
                            Some(GenericPageStep::Error(err)) => {
                                events.push(PipeEvent::ConnectionsLoaded {
                                    query_seq,
                                    result: Err(err),
                                });
                            }
                            None => {}
                        }
                    }
                    Outcome::Error(err) => {
                        if query_seq == self.latest_connections_seq {
                            events.push(PipeEvent::ConnectionsLoaded {
                                query_seq,
                                result: Err(err),
                            });
                        }
                    }
                    Outcome::Ok(_) => {
                        if query_seq == self.latest_connections_seq {
                            events.push(PipeEvent::ConnectionsLoaded {
                                query_seq,
                                result: Err(ApiError {
                                    code: ErrorCode::Internal,
                                    message: "活动连接响应类型不匹配".into(),
                                    native_code: None,
                                    related_job_id: None,
                                }),
                            });
                        }
                    }
                }
            }
            ActiveScheduledQuery::Hosts {
                for_detail,
                base_query,
                mut acc,
                ..
            } => {
                let query_seq = acc.query_seq;
                let latest_seq = if for_detail {
                    self.latest_detail_hosts_seq
                } else {
                    self.latest_hosts_seq
                };
                match outcome {
                    Outcome::Ok(Reply::Hosts(page)) => match acc.on_page(page, latest_seq) {
                        Some(GenericPageStep::NextCursor(cursor)) => {
                            let mut next_q = base_query.clone();
                            next_q.page.cursor = Some(cursor);
                            self.active = Some(ActiveScheduledQuery::Hosts {
                                request_id: None,
                                for_detail,
                                base_query,
                                acc,
                            });
                            return (events, Some(Request::HostsHistory(next_q)));
                        }
                        Some(GenericPageStep::Complete(mut full)) => {
                            let kind = if for_detail {
                                PageKind::DetailHosts
                            } else {
                                PageKind::Hosts
                            };
                            limit_event = kind.limit_event(query_seq, &mut full);
                            events.push(PipeEvent::HostsLoaded {
                                query_seq,
                                for_detail,
                                result: Ok(full),
                            });
                        }
                        Some(GenericPageStep::Error(err)) => {
                            events.push(PipeEvent::HostsLoaded {
                                query_seq,
                                for_detail,
                                result: Err(err),
                            });
                        }
                        None => {}
                    },
                    Outcome::Error(err) => {
                        if query_seq == latest_seq {
                            events.push(PipeEvent::HostsLoaded {
                                query_seq,
                                for_detail,
                                result: Err(err),
                            });
                        }
                    }
                    Outcome::Ok(_) => {
                        if query_seq == latest_seq {
                            events.push(PipeEvent::HostsLoaded {
                                query_seq,
                                for_detail,
                                result: Err(ApiError {
                                    code: ErrorCode::Internal,
                                    message: "历史主机响应类型不匹配".into(),
                                    native_code: None,
                                    related_job_id: None,
                                }),
                            });
                        }
                    }
                }
            }
            ActiveScheduledQuery::Ports {
                base_query,
                mut acc,
                ..
            } => {
                let query_seq = acc.query_seq;
                match outcome {
                    Outcome::Ok(Reply::Ports(page)) => {
                        match acc.on_page(page, self.latest_ports_seq) {
                            Some(GenericPageStep::NextCursor(cursor)) => {
                                let mut next_q = base_query.clone();
                                next_q.page.cursor = Some(cursor);
                                self.active = Some(ActiveScheduledQuery::Ports {
                                    request_id: None,
                                    base_query,
                                    acc,
                                });
                                return (events, Some(Request::PortsLocal(next_q)));
                            }
                            Some(GenericPageStep::Complete(mut full)) => {
                                limit_event = PageKind::Ports.limit_event(query_seq, &mut full);
                                events.push(PipeEvent::PortsLoaded {
                                    query_seq,
                                    result: Ok(full),
                                });
                            }
                            Some(GenericPageStep::Error(err)) => {
                                events.push(PipeEvent::PortsLoaded {
                                    query_seq,
                                    result: Err(err),
                                });
                            }
                            None => {}
                        }
                    }
                    Outcome::Error(err) => {
                        if query_seq == self.latest_ports_seq {
                            events.push(PipeEvent::PortsLoaded {
                                query_seq,
                                result: Err(err),
                            });
                        }
                    }
                    Outcome::Ok(_) => {
                        if query_seq == self.latest_ports_seq {
                            events.push(PipeEvent::PortsLoaded {
                                query_seq,
                                result: Err(ApiError {
                                    code: ErrorCode::Internal,
                                    message: "本地端口响应类型不匹配".into(),
                                    native_code: None,
                                    related_job_id: None,
                                }),
                            });
                        }
                    }
                }
            }
            ActiveScheduledQuery::Firewall {
                mut revision,
                mut management_enabled,
                mut acc,
                ..
            } => {
                let query_seq = acc.query_seq;
                match outcome {
                    Outcome::Ok(Reply::Firewall(snap)) => {
                        if revision.is_none() {
                            revision = Some(snap.revision);
                            management_enabled = snap.management_enabled;
                        }
                        match acc.on_page(snap.page, self.latest_firewall_seq) {
                            Some(GenericPageStep::NextCursor(cursor)) => {
                                self.active = Some(ActiveScheduledQuery::Firewall {
                                    request_id: None,
                                    revision,
                                    management_enabled,
                                    acc,
                                });
                                return (
                                    events,
                                    Some(Request::FirewallList {
                                        page: PageRequest {
                                            limit: MAX_PAGE_LIMIT,
                                            cursor: Some(cursor),
                                        },
                                    }),
                                );
                            }
                            Some(GenericPageStep::Complete(mut page)) => {
                                limit_event = PageKind::Firewall.limit_event(query_seq, &mut page);
                                events.push(PipeEvent::FirewallLoaded {
                                    query_seq,
                                    result: Ok(FirewallSnapshot {
                                        revision: revision.unwrap_or(0),
                                        management_enabled,
                                        page,
                                    }),
                                });
                            }
                            Some(GenericPageStep::Error(err)) => {
                                events.push(PipeEvent::FirewallLoaded {
                                    query_seq,
                                    result: Err(err),
                                });
                            }
                            None => {}
                        }
                    }
                    Outcome::Error(err) => {
                        if query_seq == self.latest_firewall_seq {
                            events.push(PipeEvent::FirewallLoaded {
                                query_seq,
                                result: Err(err),
                            });
                        }
                    }
                    Outcome::Ok(_) => {
                        if query_seq == self.latest_firewall_seq {
                            events.push(PipeEvent::FirewallLoaded {
                                query_seq,
                                result: Err(ApiError {
                                    code: ErrorCode::Internal,
                                    message: "防火墙规则响应类型不匹配".into(),
                                    native_code: None,
                                    related_job_id: None,
                                }),
                            });
                        }
                    }
                }
            }
            ActiveScheduledQuery::Devices {
                base_query,
                mut acc,
                ..
            } => {
                let query_seq = acc.query_seq;
                match outcome {
                    Outcome::Ok(Reply::Devices(page)) => {
                        match acc.on_page(page, self.latest_devices_seq) {
                            Some(GenericPageStep::NextCursor(cursor)) => {
                                let mut next_q = base_query.clone();
                                next_q.page.cursor = Some(cursor);
                                self.active = Some(ActiveScheduledQuery::Devices {
                                    request_id: None,
                                    base_query,
                                    acc,
                                });
                                return (events, Some(Request::DevicesList(next_q)));
                            }
                            Some(GenericPageStep::Complete(mut full)) => {
                                limit_event = PageKind::Devices.limit_event(query_seq, &mut full);
                                events.push(PipeEvent::DevicesLoaded {
                                    query_seq,
                                    result: Ok(full),
                                });
                            }
                            Some(GenericPageStep::Error(err)) => {
                                events.push(PipeEvent::DevicesLoaded {
                                    query_seq,
                                    result: Err(err),
                                });
                            }
                            None => {}
                        }
                    }
                    Outcome::Error(err) => {
                        if query_seq == self.latest_devices_seq {
                            events.push(PipeEvent::DevicesLoaded {
                                query_seq,
                                result: Err(err),
                            });
                        }
                    }
                    Outcome::Ok(_) => {
                        if query_seq == self.latest_devices_seq {
                            events.push(PipeEvent::DevicesLoaded {
                                query_seq,
                                result: Err(ApiError {
                                    code: ErrorCode::Internal,
                                    message: "局域网设备响应类型不匹配".into(),
                                    native_code: None,
                                    related_job_id: None,
                                }),
                            });
                        }
                    }
                }
            }
            ActiveScheduledQuery::Notifications {
                base_query,
                mut acc,
                ..
            } => {
                let query_seq = acc.query_seq;
                match outcome {
                    Outcome::Ok(Reply::Notifications(snap)) => {
                        let unread_count = snap.unread_count;
                        match acc.on_page(snap.page, self.latest_notifications_seq) {
                            Some(GenericPageStep::NextCursor(cursor)) => {
                                let mut next_q = base_query.clone();
                                next_q.page.cursor = Some(cursor);
                                self.active = Some(ActiveScheduledQuery::Notifications {
                                    request_id: None,
                                    base_query,
                                    acc,
                                });
                                return (events, Some(Request::NotificationsList(next_q)));
                            }
                            Some(GenericPageStep::Complete(mut page)) => {
                                limit_event =
                                    PageKind::Notifications.limit_event(query_seq, &mut page);
                                events.push(PipeEvent::NotificationsLoaded {
                                    query_seq,
                                    result: Ok(NotificationsSnapshot { unread_count, page }),
                                });
                            }
                            Some(GenericPageStep::Error(err)) => {
                                events.push(PipeEvent::NotificationsLoaded {
                                    query_seq,
                                    result: Err(err),
                                });
                            }
                            None => {}
                        }
                    }
                    Outcome::Error(err) => {
                        if query_seq == self.latest_notifications_seq {
                            events.push(PipeEvent::NotificationsLoaded {
                                query_seq,
                                result: Err(err),
                            });
                        }
                    }
                    Outcome::Ok(_) => {
                        if query_seq == self.latest_notifications_seq {
                            events.push(PipeEvent::NotificationsLoaded {
                                query_seq,
                                result: Err(ApiError {
                                    code: ErrorCode::Internal,
                                    message: "通知列表响应类型不匹配".into(),
                                    native_code: None,
                                    related_job_id: None,
                                }),
                            });
                        }
                    }
                }
            }
        }

        events.extend(limit_event);
        if let Some(target) = unfinished {
            // The service dispatches requests concurrently, so wait for the release before
            // opening a replacement snapshot. One ACK replaces all discarded continuations.
            self.active = Some(ActiveScheduledQuery::Releasing { request_id: None });
            return (events, Some(Request::PaginationRelease { target }));
        }
        (events, self.pump_next())
    }
}

#[derive(Debug, Clone)]
enum PendingKind {
    Hello,
    LiveSubscribe,
    LiveUnsubscribe,
    ScheduledQuery,
    Rules,
    RulePreview,
    Diagnostics,
    ConnectionRoute {
        request_seq: u64,
        connection_id: u64,
        service_epoch: String,
    },
    RouteCancellation,
    Settings,
    SettingsUpdate,
    SrumStatus,
    PatchRules,
    Mutation(MutationKind),
    DeviceAction(&'static str),
    NotificationAction(&'static str),
    NotificationWatch,
    RetryStorage,
    JobStart(JobPurpose),
    JobGet(u64),
    JobCancel(u64),
    ArtifactRead,
    ArtifactRelease,
    RestoreBegin,
    RestoreWrite,
    RestoreCommit,
}

/// Handle owned by `NetFacetApp` for non-blocking communication with the background pipe thread
/// (or a deterministic in-memory `PipeTestDriver` in headless tests).
pub struct PipeClientHandle {
    cmd_tx: mpsc::SyncSender<PipeCommand>,
    events: Arc<Mutex<VecDeque<PipeEvent>>>,
    wake_ui: Arc<WakeSignal>,
    stop_flag: Arc<AtomicBool>,
    #[cfg(windows)]
    cmd_event: Option<Arc<win_pipe::Handle>>,
    #[cfg(windows)]
    stop_event: Option<Arc<win_pipe::Handle>>,
    worker: Option<JoinHandle<()>>,
    on_drop: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// Deterministic test driver paired with `PipeClientHandle::controllable` so headless GPUI tests
/// can inspect emitted `PipeCommand`s and inject `PipeEvent`s strictly on the test thread without
/// spawning a real OS `"netfacet-pipe-io"` thread.
pub struct PipeTestDriver {
    cmd_rx: mpsc::Receiver<PipeCommand>,
    events: Arc<Mutex<VecDeque<PipeEvent>>>,
    wake_ui: Arc<WakeSignal>,
    dropped: Arc<AtomicBool>,
}

impl PipeTestDriver {
    pub fn drain_commands(&self) -> Vec<PipeCommand> {
        let mut out = Vec::new();
        while let Ok(cmd) = self.cmd_rx.try_recv() {
            out.push(cmd);
        }
        out
    }

    pub fn push_event(&self, ev: PipeEvent) {
        push_event(&self.events, &self.wake_ui, ev);
    }

    pub fn is_handle_dropped(&self) -> bool {
        self.dropped.load(Ordering::Acquire)
    }
}

impl PipeClientHandle {
    /// Creates an isolated, threadless pipe handle for deterministic headless GPUI tests.
    pub fn controllable(wake_ui: Arc<WakeSignal>) -> (Self, PipeTestDriver) {
        let (cmd_tx, cmd_rx) = mpsc::sync_channel::<PipeCommand>(128);
        let events = Arc::new(Mutex::new(VecDeque::with_capacity(64)));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicBool::new(false));
        let dropped_cb = Arc::clone(&dropped);
        let handle = Self {
            cmd_tx,
            events: Arc::clone(&events),
            wake_ui: Arc::clone(&wake_ui),
            stop_flag,
            #[cfg(windows)]
            cmd_event: None,
            #[cfg(windows)]
            stop_event: None,
            worker: None,
            on_drop: Some(Arc::new(move || {
                dropped_cb.store(true, Ordering::Release);
            })),
        };
        let driver = PipeTestDriver {
            cmd_rx,
            events,
            wake_ui,
            dropped,
        };
        (handle, driver)
    }

    pub fn spawn(wake_ui: Arc<WakeSignal>) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::sync_channel::<PipeCommand>(64);
        let events = Arc::new(Mutex::new(VecDeque::with_capacity(64)));
        let stop_flag = Arc::new(AtomicBool::new(false));

        #[cfg(windows)]
        let (cmd_event, stop_event) = {
            let cmd =
                Arc::new(win_pipe::create_manual_event(false).expect("create pipe cmd event"));
            let stop =
                Arc::new(win_pipe::create_manual_event(false).expect("create pipe stop event"));
            (cmd, stop)
        };
        #[cfg(windows)]
        let cmd_event_bg = Arc::clone(&cmd_event);
        #[cfg(windows)]
        let stop_event_bg = Arc::clone(&stop_event);

        let events_bg = Arc::clone(&events);
        let wake_bg = Arc::clone(&wake_ui);
        let stop_bg = Arc::clone(&stop_flag);

        let worker = std::thread::Builder::new()
            .name("netfacet-pipe-io".into())
            .spawn(move || {
                #[cfg(windows)]
                {
                    win_pipe::worker_loop(
                        cmd_rx,
                        events_bg,
                        wake_bg,
                        stop_bg,
                        cmd_event_bg,
                        stop_event_bg,
                    );
                }
                #[cfg(not(windows))]
                {
                    let _ = (cmd_rx, stop_bg);
                    push_event(
                        &events_bg,
                        &wake_bg,
                        PipeEvent::Disconnected {
                            reason: DisconnectReason::ServiceUnavailable,
                            detail: "Windows 命名管道客户端仅支持 Windows 平台".into(),
                        },
                    );
                }
            })
            .expect("spawn netfacet-pipe-io thread");

        Self {
            cmd_tx,
            events,
            wake_ui,
            stop_flag,
            #[cfg(windows)]
            cmd_event: Some(cmd_event),
            #[cfg(windows)]
            stop_event: Some(stop_event),
            worker: Some(worker),
            on_drop: None,
        }
    }

    pub fn send(&self, cmd: PipeCommand) {
        let _ = self.cmd_tx.try_send(cmd);
        #[cfg(windows)]
        if let Some(ev) = &self.cmd_event {
            win_pipe::signal_event(ev.0);
        }
    }

    pub fn drain_events(&self) -> Vec<PipeEvent> {
        let mut guard = self.events.lock().unwrap();
        guard.drain(..).collect()
    }

    pub fn wake_signal(&self) -> Arc<WakeSignal> {
        Arc::clone(&self.wake_ui)
    }
}

impl Drop for PipeClientHandle {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        let _ = self.cmd_tx.try_send(PipeCommand::Shutdown);
        #[cfg(windows)]
        {
            if let Some(ev) = &self.stop_event {
                win_pipe::signal_event(ev.0);
            }
            if let Some(ev) = &self.cmd_event {
                win_pipe::signal_event(ev.0);
            }
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        if let Some(cb) = self.on_drop.take() {
            cb();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct QueueOverflowReport {
    pub dropped_live: bool,
    pub first_missing: Option<u64>,
    pub last_missing: Option<u64>,
}

fn live_event_seq_range(ev: &PipeEvent) -> Option<(Option<u64>, Option<u64>)> {
    match ev {
        PipeEvent::LiveAccepted { .. } => Some((None, None)),
        PipeEvent::LiveFrame { sample, .. } => Some((Some(sample.seq), Some(sample.seq))),
        PipeEvent::LiveBootstrap { samples, .. } => {
            let min = samples.iter().map(|s| s.seq).min();
            let max = samples.iter().map(|s| s.seq).max();
            Some((min, max))
        }
        _ => None,
    }
}

#[cfg(windows)]
fn discard_queued_live_snapshot(events: &Mutex<VecDeque<PipeEvent>>) {
    events.lock().unwrap().retain(|event| {
        !matches!(
            event,
            PipeEvent::LiveAccepted { .. }
                | PipeEvent::LiveBootstrap { .. }
                | PipeEvent::LiveFrame { .. }
                | PipeEvent::LiveGap { .. }
                | PipeEvent::LiveError(_)
        )
    });
}

fn merge_seq_bounds(
    min_acc: &mut Option<u64>,
    max_acc: &mut Option<u64>,
    lo: Option<u64>,
    hi: Option<u64>,
) {
    if let Some(v) = lo {
        *min_acc = Some(min_acc.map_or(v, |cur| cur.min(v)));
    }
    if let Some(v) = hi {
        *max_acc = Some(max_acc.map_or(v, |cur| cur.max(v)));
    }
}

/// Enqueues `ev` into a bounded UI event queue. When full, NEVER silently drops `LiveFrame` or
/// `LiveBootstrap` events: drains queued live events into an explicit `PipeEvent::LiveGap` covering
/// the exact dropped sequence range and returns `dropped_live = true` so the worker re-bootstraps.
pub fn push_event_with_limit(
    events: &Arc<Mutex<VecDeque<PipeEvent>>>,
    wake_ui: &Arc<WakeSignal>,
    ev: PipeEvent,
    limit: usize,
) -> QueueOverflowReport {
    crate::app_log::record_pipe_event(&ev);
    let limit = limit.max(1);
    let mut report = QueueOverflowReport::default();
    {
        let mut guard = events.lock().unwrap();
        if guard.len() < limit {
            guard.push_back(ev);
        } else {
            let mut min_seq = None;
            let mut max_seq = None;
            let mut dropped_live = false;

            let mut kept = VecDeque::with_capacity(guard.len());
            while let Some(existing) = guard.pop_front() {
                if let Some((lo, hi)) = live_event_seq_range(&existing) {
                    dropped_live = true;
                    merge_seq_bounds(&mut min_seq, &mut max_seq, lo, hi);
                } else {
                    kept.push_back(existing);
                }
            }
            *guard = kept;

            let incoming_is_live = if let Some((lo, hi)) = live_event_seq_range(&ev) {
                dropped_live = true;
                merge_seq_bounds(&mut min_seq, &mut max_seq, lo, hi);
                true
            } else {
                false
            };

            if dropped_live {
                report = QueueOverflowReport {
                    dropped_live: true,
                    first_missing: min_seq,
                    last_missing: max_seq,
                };
                let first = min_seq.unwrap_or(0);
                let last = max_seq.unwrap_or(first);
                let existing_gap = guard.iter_mut().rev().find_map(|e| match e {
                    PipeEvent::LiveGap {
                        first_missing,
                        last_missing,
                        reason_text,
                    } => Some((first_missing, last_missing, reason_text)),
                    _ => None,
                });
                if let Some((f, l, text)) = existing_gap {
                    if min_seq.is_some() {
                        *f = (*f).min(first);
                    }
                    if max_seq.is_some() {
                        *l = (*l).max(last);
                    }
                    *text = format!(
                        "前端事件队列溢出（丢弃 seq {}..={}），正在重新引导订阅",
                        *f, *l
                    );
                } else {
                    let reserve = if incoming_is_live { 1 } else { 2.min(limit) };
                    while guard.len() + reserve > limit && !guard.is_empty() {
                        guard.pop_front();
                    }
                    let reason_text = if min_seq.is_some() {
                        format!("前端事件队列溢出（丢弃 seq {first}..={last}），正在重新引导订阅")
                    } else {
                        "前端事件队列溢出（实时引导块丢失），正在重新引导订阅".into()
                    };
                    guard.push_back(PipeEvent::LiveGap {
                        first_missing: first,
                        last_missing: last,
                        reason_text,
                    });
                }
                if !incoming_is_live {
                    if guard.len() >= limit {
                        guard.pop_front();
                    }
                    guard.push_back(ev);
                }
            } else {
                guard.pop_front();
                guard.push_back(ev);
            }
        }
    }
    wake_ui.notify();
    report
}

fn push_event(
    events: &Arc<Mutex<VecDeque<PipeEvent>>>,
    wake_ui: &Arc<WakeSignal>,
    ev: PipeEvent,
) -> QueueOverflowReport {
    push_event_with_limit(events, wake_ui, ev, MAX_PENDING_EVENTS)
}

#[cfg(windows)]
pub mod win_pipe {
    use super::*;
    use std::{
        io,
        mem::size_of,
        path::{Path, PathBuf},
        time::Instant,
    };
    use windows::{
        Win32::{
            Foundation::*,
            Security::{Authorization::*, *},
            Storage::FileSystem::*,
            System::{IO::*, Pipes::*, Services::*, Threading::*},
        },
        core::{Error, HRESULT, PCWSTR, PWSTR, Result},
    };

    pub struct Handle(pub HANDLE);
    unsafe impl Send for Handle {}
    unsafe impl Sync for Handle {}
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_invalid() && !self.0.0.is_null() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    struct ScHandle(SC_HANDLE);
    impl Drop for ScHandle {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseServiceHandle(self.0);
            }
        }
    }

    pub(crate) struct SecurityDescriptor(pub(crate) PSECURITY_DESCRIPTOR);
    impl Drop for SecurityDescriptor {
        fn drop(&mut self) {
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0.0)));
            }
        }
    }

    pub(crate) fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(Some(0)).collect()
    }

    pub(crate) fn pcw(value: &[u16]) -> PCWSTR {
        PCWSTR(value.as_ptr())
    }

    fn denied() -> Error {
        Error::from_hresult(HRESULT(0x8007_0005u32 as i32))
    }

    fn ticks(ft: FILETIME) -> i64 {
        ((u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)) as i64
    }

    pub(crate) fn io_error(e: Error) -> io::Error {
        io::Error::from_raw_os_error(e.code().0 & 0xffff)
    }

    pub fn create_manual_event(initial: bool) -> Result<Handle> {
        Ok(Handle(unsafe { CreateEventW(None, true, initial, None)? }))
    }

    pub fn signal_event(ev: HANDLE) {
        if !ev.is_invalid() && !ev.0.is_null() {
            unsafe {
                let _ = SetEvent(ev);
            }
        }
    }

    pub fn is_event_signaled(ev: HANDLE) -> bool {
        if ev.is_invalid() || ev.0.is_null() {
            return false;
        }
        unsafe { WaitForSingleObject(ev, 0) == WAIT_OBJECT_0 }
    }

    pub(crate) fn sid_string(sid: PSID) -> Result<String> {
        let mut out = PWSTR::null();
        unsafe {
            ConvertSidToStringSidW(sid, &mut out)?;
            let value = out.to_string()?;
            let _ = LocalFree(Some(HLOCAL(out.0.cast())));
            Ok(value)
        }
    }

    pub(crate) fn current_user_sid_string() -> Result<String> {
        let mut token = HANDLE::default();
        unsafe {
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        }
        let token = Handle(token);
        let mut needed = 0u32;
        let _ = unsafe { GetTokenInformation(token.0, TokenUser, None, 0, &mut needed) };
        if needed == 0 {
            return Err(Error::from_thread());
        }
        let mut buf = vec![0u8; needed as usize];
        unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                Some(buf.as_mut_ptr().cast()),
                needed,
                &mut needed,
            )?;
            let tu = &*(buf.as_ptr().cast::<TOKEN_USER>());
            sid_string(tu.User.Sid)
        }
    }

    fn privileged_owner(sid: &str) -> bool {
        matches!(
            sid,
            "S-1-5-18"
                | "S-1-5-32-544"
                | "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"
        )
    }

    /// Exact match of `netfacet-service/src/security.rs::validate_acl`.
    pub(crate) fn validate_acl(
        owner: PSID,
        acl: *const ACL,
        leaf: bool,
        volume_root: bool,
    ) -> Result<()> {
        if acl.is_null() || !privileged_owner(&sid_string(owner)?) {
            return Err(denied());
        }
        // Ancestors reject replacement/delete/DELETE_CHILD/DACL/owner; leaf also rejects content writes.
        let mut forbidden =
            0x1000_0000u32 | 0x4000_0000 | 0x000d_0040 | if leaf { 0x0000_0116 } else { 0 };
        // Only an actual DOS volume root is non-replaceable by DELETE on itself.
        // DELETE_CHILD and all ACL/owner modification permissions remain forbidden.
        if volume_root && !leaf {
            forbidden &= !0x0001_0000;
        }
        unsafe {
            for index in 0..(*acl).AceCount {
                let mut raw = std::ptr::null_mut();
                GetAce(acl, u32::from(index), &mut raw)?;
                let header = &*raw.cast::<ACE_HEADER>();
                if header.AceFlags & (INHERIT_ONLY_ACE.0 as u8) != 0 {
                    continue;
                }
                if matches!(header.AceType, 0 | 5 | 9 | 11) {
                    if header.AceType != 0 {
                        return Err(denied());
                    }
                    let ace = &*raw.cast::<ACCESS_ALLOWED_ACE>();
                    if ace.Mask & forbidden != 0 {
                        let sid = PSID((&ace.SidStart as *const u32).cast_mut().cast());
                        if !privileged_owner(&sid_string(sid)?) {
                            return Err(denied());
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn is_dos_volume_root(path: &Path) -> bool {
        use std::path::{Component, Prefix};
        let mut parts = path.components();
        matches!(parts.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
            && matches!(parts.next(), Some(Component::RootDir))
            && parts.next().is_none()
    }

    pub fn protected_acl(path: &Path, leaf: bool) -> Result<()> {
        let name = wide(path.to_str().ok_or_else(denied)?);
        let mut owner = PSID::default();
        let mut acl = std::ptr::null_mut();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        unsafe {
            GetNamedSecurityInfoW(
                pcw(&name),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                Some(&mut owner),
                None,
                Some(&mut acl),
                None,
                &mut sd,
            )
            .ok()?;
        }
        let _sd = SecurityDescriptor(sd);
        validate_acl(owner, acl, leaf, !leaf && is_dos_volume_root(path))
    }

    pub(crate) fn final_path(path: &Path) -> Result<PathBuf> {
        let text = wide(path.to_str().ok_or_else(denied)?);
        let file = Handle(unsafe {
            CreateFileW(
                pcw(&text),
                FILE_READ_ATTRIBUTES.0 | READ_CONTROL.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                None,
            )?
        });
        let mut buf = vec![0u16; 32768];
        let n =
            unsafe { GetFinalPathNameByHandleW(file.0, &mut buf, FILE_NAME_NORMALIZED) } as usize;
        if n == 0 || n >= buf.len() {
            return Err(Error::from_thread());
        }
        Ok(PathBuf::from(String::from_utf16_lossy(&buf[..n])))
    }

    pub fn protected_path(path: &Path) -> Result<PathBuf> {
        let final_name = final_path(path)?;
        let expected = normalize_windows_exe_path(&format!(
            "{}\\trust-check.exe",
            path.to_string_lossy().trim_end_matches('\\')
        ))
        .map_err(|_| denied())?;
        let resolved = normalize_windows_exe_path(&format!(
            "{}\\trust-check.exe",
            final_name.to_string_lossy().trim_end_matches('\\')
        ))
        .map_err(|_| denied())?;
        if expected != resolved {
            return Err(denied());
        }
        for (index, ancestor) in final_name.ancestors().enumerate() {
            if ancestor.as_os_str().is_empty() {
                break;
            }
            protected_acl(ancestor, index == 0)?;
        }
        Ok(final_name)
    }

    pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    }

    pub(crate) fn process_path(process: HANDLE) -> Result<PathBuf> {
        let mut buf = vec![0u16; 32768];
        let mut len = buf.len() as u32;
        unsafe {
            QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )?;
        }
        Ok(PathBuf::from(String::from_utf16_lossy(
            &buf[..len as usize],
        )))
    }

    pub(crate) fn process_times(process: HANDLE) -> Result<(i64, Option<i64>)> {
        let (mut start, mut end, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        unsafe {
            GetProcessTimes(process, &mut start, &mut end, &mut kernel, &mut user)?;
        }
        Ok((ticks(start), (ticks(end) != 0).then_some(ticks(end))))
    }

    /// Queries SCM for `NetFacetService` PID and protected registered EXE path.
    pub fn scm_process() -> Result<(u32, PathBuf)> {
        let manager = ScHandle(unsafe { OpenSCManagerW(None, None, SC_MANAGER_CONNECT)? });
        let name = wide(SERVICE_NAME);
        let service = ScHandle(unsafe {
            OpenServiceW(
                manager.0,
                pcw(&name),
                SERVICE_QUERY_STATUS | SERVICE_QUERY_CONFIG,
            )?
        });
        let mut status = SERVICE_STATUS_PROCESS::default();
        let mut len = 0;
        unsafe {
            QueryServiceStatusEx(
                service.0,
                SC_STATUS_PROCESS_INFO,
                Some(std::slice::from_raw_parts_mut(
                    (&mut status as *mut SERVICE_STATUS_PROCESS).cast(),
                    size_of::<SERVICE_STATUS_PROCESS>(),
                )),
                &mut len,
            )?;
        }
        // QueryServiceConfigW accepts at most 8 KiB, including its variable-length strings.
        let mut bytes = vec![0u64; 8192 / size_of::<u64>()];
        unsafe {
            QueryServiceConfigW(
                service.0,
                Some(bytes.as_mut_ptr().cast()),
                size_of_val(bytes.as_slice()) as u32,
                &mut len,
            )?;
            let config = &*bytes.as_ptr().cast::<QUERY_SERVICE_CONFIGW>();
            if config.dwServiceType != SERVICE_WIN32_OWN_PROCESS
                || !config
                    .lpServiceStartName
                    .to_string()?
                    .eq_ignore_ascii_case("LocalSystem")
            {
                return Err(denied());
            }
            let command = config.lpBinaryPathName.to_string()?;
            let path = command
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .unwrap_or(&command);
            if path.contains('"') || !Path::new(path).is_absolute() {
                return Err(denied());
            }
            Ok((status.dwProcessId, protected_path(Path::new(path))?))
        }
    }

    /// Verifies the connected named pipe server BEFORE exchanging any protocol bytes.
    /// Aligned strictly with `crates/netfacet-service/src/security.rs::verify_server`:
    /// - Never calls `OpenProcessToken` on the SYSTEM service process (standard users allowed).
    /// - Uses `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` + protected path + exit-time + SCM TOCTOU re-check.
    pub fn verify_server(pipe: HANDLE) -> Result<()> {
        let mut pid = 0;
        unsafe {
            GetNamedPipeServerProcessId(pipe, &mut pid)?;
        }
        let (registered_pid, registered_path) = scm_process()?;
        if pid == 0 || pid != registered_pid {
            return Err(denied());
        }
        let process =
            Handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)? });
        if !same_path(
            &protected_path(&process_path(process.0)?)?,
            &registered_path,
        ) || process_times(process.0)?.1.is_some()
            || scm_process()?.0 != pid
        {
            return Err(denied());
        }
        Ok(())
    }

    fn open_pipe() -> std::result::Result<Handle, (DisconnectReason, String)> {
        let name = wide(PIPE_NAME);
        let flags = FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION;
        let res = unsafe {
            CreateFileW(
                pcw(&name),
                CLIENT_ACCESS,
                FILE_SHARE_MODE(0),
                None,
                OPEN_EXISTING,
                flags,
                None,
            )
        };
        match res {
            Ok(h) if !h.is_invalid() => Ok(Handle(h)),
            Ok(_) => Err((
                DisconnectReason::ServiceUnavailable,
                "打开命名管道返回无效句柄".into(),
            )),
            Err(e) => {
                let code = (e.code().0 & 0xffff) as u32;
                let reason = match code {
                    2 | 231 => DisconnectReason::ServiceUnavailable, // FILE_NOT_FOUND / PIPE_BUSY
                    5 => DisconnectReason::PermissionDenied,         // ACCESS_DENIED
                    _ => DisconnectReason::IoError,
                };
                let detail = match code {
                    2 => "未找到 NetFacetService 命名管道（服务未运行或未安装）".into(),
                    231 => "NetFacetService 管道繁忙，稍后可重试".into(),
                    5 => "当前进程无权访问 NetFacetService 命名管道".into(),
                    _ => format!("连接命名管道失败（Win32 错误 {code}）"),
                };
                Err((reason, detail))
            }
        }
    }

    enum ConnFailure {
        Stopped,
        Disconnected(DisconnectReason, String),
    }

    fn cancel_and_harvest(handle: HANDLE, ov: &mut OVERLAPPED) -> u32 {
        let mut transferred = 0u32;
        unsafe {
            let _ = CancelIoEx(handle, Some(ov));
            let _ = GetOverlappedResult(handle, ov, &mut transferred, true);
        }
        transferred
    }

    /// Waits for an already-pending overlapped I/O (`ERROR_IO_PENDING`) to complete, time out at
    /// `deadline`, or be interrupted by `stop_ev`.
    ///
    /// INVARIANT: On EVERY return path (Ok, TimedOut, Interrupted, or OS error), the kernel
    /// operation has either completed or been cancelled AND harvested via
    /// `GetOverlappedResult(..., TRUE)` before this function returns, so `ov` and any borrowed
    /// caller buffer are always safe to drop immediately.
    pub(crate) fn complete_overlapped(
        handle: HANDLE,
        ov: &mut OVERLAPPED,
        stop_ev: HANDLE,
        deadline: Instant,
    ) -> io::Result<u32> {
        let rem_ms = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(u32::MAX as u128) as u32;
        let handles = [stop_ev, ov.hEvent];
        let wait = unsafe { WaitForMultipleObjects(&handles, false, rem_ms) };
        if wait == WAIT_OBJECT_0 {
            let _ = cancel_and_harvest(handle, ov);
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Pipe I/O cancelled by stop event",
            ));
        }
        if wait == WAIT_EVENT(WAIT_OBJECT_0.0 + 1) {
            let mut transferred = 0u32;
            return match unsafe { GetOverlappedResult(handle, ov, &mut transferred, true) } {
                Ok(()) => Ok(transferred),
                Err(e) => Err(io_error(e)),
            };
        }
        let _ = cancel_and_harvest(handle, ov);
        if wait == WAIT_TIMEOUT {
            Err(io::Error::new(io::ErrorKind::TimedOut, "Pipe I/O timeout"))
        } else {
            Err(io_error(Error::from_thread()))
        }
    }

    pub(crate) fn write_frame_until(
        handle: HANDLE,
        mut frame: &[u8],
        deadline: Instant,
        stop_ev: HANDLE,
    ) -> io::Result<()> {
        let ev = create_manual_event(false).map_err(io_error)?;
        while !frame.is_empty() {
            if is_event_signaled(stop_ev) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Pipe write cancelled before submit",
                ));
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Write deadline expired before submit",
                ));
            }
            unsafe {
                let _ = ResetEvent(ev.0);
            }
            let mut ov = OVERLAPPED {
                hEvent: ev.0,
                ..Default::default()
            };
            let mut n = 0u32;
            match unsafe { WriteFile(handle, Some(frame), Some(&mut n), Some(&mut ov)) } {
                Ok(()) => {}
                Err(e) if (e.code().0 & 0xffff) as u32 == ERROR_IO_PENDING.0 => {
                    // NEVER return via `?` before `complete_overlapped` harvests `ov`/`frame`!
                    n = complete_overlapped(handle, &mut ov, stop_ev, deadline)?;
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

    fn write_frame(
        handle: HANDLE,
        frame: &[u8],
        timeout: Duration,
        stop_ev: HANDLE,
    ) -> io::Result<()> {
        write_frame_until(handle, frame, Instant::now() + timeout, stop_ev)
    }

    pub(crate) fn read_exact_until(
        handle: HANDLE,
        mut buf: &mut [u8],
        deadline: Instant,
        ev: HANDLE,
        stop_ev: HANDLE,
    ) -> io::Result<()> {
        while !buf.is_empty() {
            if is_event_signaled(stop_ev) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Pipe read cancelled before submit",
                ));
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Read deadline expired before submit",
                ));
            }
            unsafe {
                let _ = ResetEvent(ev);
            }
            let mut ov = OVERLAPPED {
                hEvent: ev,
                ..Default::default()
            };
            let mut n = 0u32;
            match unsafe { ReadFile(handle, Some(buf), Some(&mut n), Some(&mut ov)) } {
                Ok(()) => {}
                Err(e) if (e.code().0 & 0xffff) as u32 == ERROR_IO_PENDING.0 => {
                    // NEVER return via `?` before `complete_overlapped` harvests `ov`/`buf`!
                    n = complete_overlapped(handle, &mut ov, stop_ev, deadline)?;
                }
                Err(e) => return Err(io_error(e)),
            }
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            buf = &mut buf[n as usize..];
        }
        Ok(())
    }

    fn map_io_failure(err: io::Error, prefix: &str) -> ConnFailure {
        if err.kind() == io::ErrorKind::Interrupted {
            ConnFailure::Stopped
        } else {
            ConnFailure::Disconnected(DisconnectReason::IoError, format!("{prefix}：{err}"))
        }
    }

    fn read_full_frame_from_first_byte(
        handle: HANDLE,
        first_byte: u8,
        ev: HANDLE,
        stop_ev: HANDLE,
        deadline: Instant,
    ) -> std::result::Result<Vec<u8>, ConnFailure> {
        let mut header = [first_byte, 0, 0, 0];
        read_exact_until(handle, &mut header[1..], deadline, ev, stop_ev)
            .map_err(|e| map_io_failure(e, "读取响应帧头失败"))?;
        let length = parse_frame_length(header).map_err(|e| {
            ConnFailure::Disconnected(
                DisconnectReason::ProtocolError,
                format!("服务端响应帧长度非法：{e:?}"),
            )
        })?;
        let mut payload = vec![0u8; length];
        read_exact_until(handle, &mut payload, deadline, ev, stop_ev)
            .map_err(|e| map_io_failure(e, "读取响应帧体失败"))?;
        Ok(payload)
    }

    struct ActiveArtifactDownload {
        artifact_id: String,
        dest_path: PathBuf,
        tmp_path: PathBuf,
        file: std::fs::File,
        written: u64,
    }

    struct ActiveRestoreUpload {
        upload_id: Option<String>,
        file: std::fs::File,
        total_bytes: u64,
        sent_bytes: u64,
    }

    struct ActiveConnection {
        pipe: Handle,
        stop_ev: HANDLE,
        next_request_id: u64,
        pending: HashMap<u64, PendingKind>,
        live_sync: LiveSyncState,
        query_scheduler: QueryScheduler,
        active_download: Option<ActiveArtifactDownload>,
        active_upload: Option<ActiveRestoreUpload>,
        read_ev: Handle,
    }

    impl ActiveConnection {
        fn cancel_connection_route(&mut self) -> std::result::Result<(), ConnFailure> {
            let ids: Vec<_> = self
                .pending
                .iter()
                .filter_map(|(id, kind)| {
                    matches!(kind, PendingKind::ConnectionRoute { .. }).then_some(*id)
                })
                .collect();
            for request_id in ids {
                self.pending.remove(&request_id);
                let cancellation = self.send_request(
                    Request::Cancel { request_id },
                    PendingKind::RouteCancellation,
                )?;
                // Cancellation acknowledgement is not UI state; late route replies are ignored too.
                self.pending.remove(&cancellation);
            }
            Ok(())
        }

        fn send_request(
            &mut self,
            request: Request,
            kind: PendingKind,
        ) -> std::result::Result<u64, ConnFailure> {
            if is_event_signaled(self.stop_ev) {
                return Err(ConnFailure::Stopped);
            }
            if self.next_request_id >= SESSION_REQUEST_LIMIT {
                return Err(ConnFailure::Disconnected(
                    DisconnectReason::IoError,
                    "连接请求序号已达会话上限，需要重连".into(),
                ));
            }
            if self.pending.len() >= MAX_IN_FLIGHT_REQUESTS {
                return Err(ConnFailure::Disconnected(
                    DisconnectReason::ProtocolError,
                    "管道并发未完成请求数达到上限".into(),
                ));
            }
            let id = self.next_request_id;
            self.next_request_id += 1;
            let msg = ClientMessage {
                protocol_version: PROTOCOL_VERSION,
                request_id: id,
                request,
            };
            let frame = encode_frame(&msg)
                .map_err(|e| ConnFailure::Disconnected(DisconnectReason::ProtocolError, e))?;
            write_frame(self.pipe.0, &frame, Duration::from_secs(5), self.stop_ev)
                .map_err(|e| map_io_failure(e, "写入管道失败"))?;
            self.pending.insert(id, kind);
            Ok(id)
        }

        fn execute_live_cmd(
            &mut self,
            cmd: Option<LiveWireCommand>,
        ) -> std::result::Result<(), ConnFailure> {
            let Some(cmd) = cmd else {
                return Ok(());
            };
            match cmd {
                LiveWireCommand::SendSubscribe(query) => {
                    let req_id = self.send_request(
                        Request::LiveSubscribe(query.clone()),
                        PendingKind::LiveSubscribe,
                    )?;
                    self.live_sync.mark_subscribe_sent(req_id, query);
                }
                LiveWireCommand::SendUnsubscribe { subscription_id } => {
                    let req_id = self.send_request(
                        Request::LiveUnsubscribe { subscription_id },
                        PendingKind::LiveUnsubscribe,
                    )?;
                    self.live_sync
                        .mark_unsubscribe_sent(req_id, subscription_id);
                }
            }
            Ok(())
        }

        fn dispatch_scheduled_request(
            &mut self,
            request: Option<Request>,
        ) -> std::result::Result<(), ConnFailure> {
            if let Some(req) = request {
                let req_id = self.send_request(req, PendingKind::ScheduledQuery)?;
                self.query_scheduler.mark_sent(req_id);
            }
            Ok(())
        }

        fn pump_scheduled_query(&mut self) -> std::result::Result<(), ConnFailure> {
            let next_req = self.query_scheduler.pump_next();
            self.dispatch_scheduled_request(next_req)
        }
    }

    fn emit_event_and_reconcile(
        conn: &mut ActiveConnection,
        events: &Arc<Mutex<VecDeque<PipeEvent>>>,
        wake_ui: &Arc<WakeSignal>,
        ev: PipeEvent,
    ) -> std::result::Result<(), ConnFailure> {
        let report = push_event(events, wake_ui, ev);
        if report.dropped_live {
            let cmd = conn.live_sync.request_resubscribe();
            conn.execute_live_cmd(cmd)?;
        }
        Ok(())
    }

    fn connect_and_handshake(
        events: &Arc<Mutex<VecDeque<PipeEvent>>>,
        wake_ui: &Arc<WakeSignal>,
        stop_ev: HANDLE,
        window_active: bool,
        desired_live: Option<LiveSubscribe>,
    ) -> std::result::Result<(ActiveConnection, Hello), ConnFailure> {
        if is_event_signaled(stop_ev) {
            return Err(ConnFailure::Stopped);
        }
        push_event(events, wake_ui, PipeEvent::Connecting);
        let pipe = open_pipe().map_err(|(r, d)| ConnFailure::Disconnected(r, d))?;
        if is_event_signaled(stop_ev) {
            return Err(ConnFailure::Stopped);
        }
        if let Err(err) = verify_server(pipe.0) {
            let code = (err.code().0 & 0xffff) as u32;
            return Err(ConnFailure::Disconnected(
                DisconnectReason::ServerVerificationFailed,
                format!(
                    "拒绝连接：NetFacetService SCM/PID/受保护路径与 ACL 校验未通过（错误 {code}）"
                ),
            ));
        }

        let read_ev = create_manual_event(false).map_err(|e| {
            ConnFailure::Disconnected(
                DisconnectReason::IoError,
                format!("创建读取事件失败：{}", io_error(e)),
            )
        })?;
        let mut conn = ActiveConnection {
            pipe,
            stop_ev,
            next_request_id: 1,
            pending: HashMap::new(),
            live_sync: LiveSyncState::new(window_active, desired_live),
            query_scheduler: QueryScheduler::new(),
            active_download: None,
            active_upload: None,
            read_ev,
        };
        let hello_id = conn.send_request(
            Request::Hello {
                client_version: env!("CARGO_PKG_VERSION").to_string(),
            },
            PendingKind::Hello,
        )?;

        // First frame handshake must finish within 5 seconds (interruptible by stop_ev).
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut first = [0u8; 1];
        read_exact_until(conn.pipe.0, &mut first, deadline, conn.read_ev.0, stop_ev)
            .map_err(|e| map_io_failure(e, "握手超时或断开"))?;
        let payload = read_full_frame_from_first_byte(
            conn.pipe.0,
            first[0],
            conn.read_ev.0,
            stop_ev,
            deadline,
        )?;
        let msg = decode_server_message(&payload).map_err(|e| match e {
            DecodeError::UnsupportedVersion(v) => ConnFailure::Disconnected(
                DisconnectReason::UnsupportedVersion,
                format!("服务端协议版本 v{v} 与前端 v{PROTOCOL_VERSION} 不兼容"),
            ),
            DecodeError::FrameLength(m) | DecodeError::MalformedJson(m) => {
                ConnFailure::Disconnected(DisconnectReason::ProtocolError, m)
            }
        })?;
        conn.pending.remove(&hello_id);

        match msg {
            ServerMessage::Response {
                request_id,
                outcome: Outcome::Ok(Reply::Hello(hello)),
                ..
            } if request_id == hello_id => {
                if hello.protocol_version != PROTOCOL_VERSION {
                    return Err(ConnFailure::Disconnected(
                        DisconnectReason::UnsupportedVersion,
                        format!(
                            "服务端 Hello 协议版本 v{} 与前端 v{PROTOCOL_VERSION} 不兼容",
                            hello.protocol_version
                        ),
                    ));
                }
                if hello.max_frame_bytes == 0 || hello.max_frame_bytes > MAX_FRAME_BYTES {
                    return Err(ConnFailure::Disconnected(
                        DisconnectReason::ProtocolError,
                        format!("服务端声明非法最大帧长 {}", hello.max_frame_bytes),
                    ));
                }
                conn.query_scheduler
                    .set_service_version(&hello.service_version);
                Ok((conn, hello))
            }
            ServerMessage::Response {
                outcome: Outcome::Error(api_err),
                ..
            } => {
                let reason = match api_err.code {
                    ErrorCode::UnsupportedVersion => DisconnectReason::UnsupportedVersion,
                    ErrorCode::PermissionDenied | ErrorCode::UntrustedClient => {
                        DisconnectReason::PermissionDenied
                    }
                    _ => DisconnectReason::ProtocolError,
                };
                Err(ConnFailure::Disconnected(reason, api_err.message))
            }
            _ => Err(ConnFailure::Disconnected(
                DisconnectReason::ProtocolError,
                "握手阶段收到非 Hello 响应".into(),
            )),
        }
    }

    pub fn worker_loop(
        cmd_rx: mpsc::Receiver<PipeCommand>,
        events: Arc<Mutex<VecDeque<PipeEvent>>>,
        wake_ui: Arc<WakeSignal>,
        stop_flag: Arc<AtomicBool>,
        cmd_ev_handle: Arc<Handle>,
        stop_ev_handle: Arc<Handle>,
    ) {
        let cmd_ev = cmd_ev_handle.0;
        let stop_ev = stop_ev_handle.0;
        let mut window_active = true;
        let mut desired_live: Option<LiveSubscribe> = None;
        let mut conn: Option<ActiveConnection> = None;
        let mut last_attempt = Instant::now() - Duration::from_secs(60);

        while !stop_flag.load(Ordering::Acquire) && !is_event_signaled(stop_ev) {
            // Drain pending commands and coalesce latest state before I/O.
            let mut force_connect = false;
            let mut live_state_dirty = false;
            let mut window_deactivated = false;
            let mut fetch_networks = false;
            let mut latest_apps_cmd: Option<(u64, AppsQuery)> = None;
            let mut latest_connections_cmd: Option<(u64, ConnectionsQuery)> = None;
            let mut latest_route_cmd: Option<PipeCommand> = None;
            let mut latest_hosts_cmd: Option<(u64, HostsQuery)> = None;
            let mut latest_detail_hosts_cmd: Option<(u64, HostsQuery)> = None;
            let mut latest_ports_cmd: Option<(u64, PortsQuery)> = None;
            let mut latest_firewall_seq: Option<u64> = None;
            let mut latest_devices_cmd: Option<(u64, DevicesQuery)> = None;
            let mut latest_notifications_cmd: Option<(u64, NotificationsQuery)> = None;
            let mut latest_overview_cmd: Option<(
                u64,
                HistoryQuery,
                Option<HistoryQuery>,
                Option<HistoryQuery>,
            )> = None;
            let mut latest_history_cmd: Option<(
                u64,
                HistoryQuery,
                Option<HistoryQuery>,
                Option<HistoryQuery>,
            )> = None;
            let mut other_cmds = Vec::new();

            while let Ok(cmd) = cmd_rx.try_recv() {
                match cmd {
                    PipeCommand::Shutdown => return,
                    PipeCommand::SetWindowActive(active) => {
                        window_deactivated |= window_active && !active;
                        window_active = active;
                        live_state_dirty = true;
                        if active && conn.is_none() {
                            force_connect = true;
                        }
                    }
                    PipeCommand::Connect => {
                        force_connect = true;
                    }
                    PipeCommand::SubscribeLive(sub) => {
                        desired_live = Some(sub);
                        live_state_dirty = true;
                    }
                    PipeCommand::UnsubscribeLive => {
                        desired_live = None;
                        live_state_dirty = true;
                    }
                    PipeCommand::FetchNetworks => {
                        fetch_networks = true;
                    }
                    PipeCommand::FetchApps { query_seq, query } => {
                        latest_apps_cmd = Some((query_seq, query));
                    }
                    PipeCommand::FetchConnections { query_seq, query } => {
                        latest_connections_cmd = Some((query_seq, query));
                    }
                    cmd @ (PipeCommand::FetchConnectionRoute { .. }
                    | PipeCommand::CancelConnectionRoute) => {
                        latest_route_cmd = Some(cmd);
                    }
                    PipeCommand::FetchHosts {
                        query_seq,
                        for_detail,
                        query,
                    } => {
                        if for_detail {
                            latest_detail_hosts_cmd = Some((query_seq, query));
                        } else {
                            latest_hosts_cmd = Some((query_seq, query));
                        }
                    }
                    PipeCommand::FetchPorts { query_seq, query } => {
                        latest_ports_cmd = Some((query_seq, query));
                    }
                    PipeCommand::FetchFirewall { query_seq } => {
                        latest_firewall_seq = Some(query_seq);
                    }
                    PipeCommand::FetchDevices { query_seq, query } => {
                        latest_devices_cmd = Some((query_seq, query));
                    }
                    PipeCommand::FetchNotifications { query_seq, query } => {
                        latest_notifications_cmd = Some((query_seq, query));
                    }
                    PipeCommand::FetchHistoryBundle {
                        query_seq,
                        for_overview,
                        trend,
                        composition,
                        calendar,
                    } => {
                        if for_overview {
                            latest_overview_cmd = Some((query_seq, trend, composition, calendar));
                        } else {
                            latest_history_cmd = Some((query_seq, trend, composition, calendar));
                        }
                    }
                    other => other_cmds.push(other),
                }
            }
            unsafe {
                let _ = ResetEvent(cmd_ev);
            }
            if stop_flag.load(Ordering::Acquire) || is_event_signaled(stop_ev) {
                return;
            }

            if conn.is_none()
                && (force_connect
                    || (window_active && last_attempt.elapsed() >= Duration::from_secs(5)))
            {
                last_attempt = Instant::now();
                match connect_and_handshake(
                    &events,
                    &wake_ui,
                    stop_ev,
                    window_active,
                    desired_live.clone(),
                ) {
                    Ok((mut new_conn, hello)) => {
                        push_event(&events, &wake_ui, PipeEvent::Connected(hello));
                        // Reconcile live subscription ONCE via LiveSyncState (never duplicates SubscribeLive).
                        let initial_cmd = new_conn.live_sync.reconcile();
                        match new_conn.execute_live_cmd(initial_cmd) {
                            Ok(()) => {
                                live_state_dirty = false;
                                conn = Some(new_conn);
                            }
                            Err(ConnFailure::Stopped) => return,
                            Err(ConnFailure::Disconnected(reason, detail)) => {
                                push_event(
                                    &events,
                                    &wake_ui,
                                    PipeEvent::Disconnected { reason, detail },
                                );
                                continue;
                            }
                        }
                    }
                    Err(ConnFailure::Stopped) => return,
                    Err(ConnFailure::Disconnected(reason, detail)) => {
                        push_event(
                            &events,
                            &wake_ui,
                            PipeEvent::Disconnected { reason, detail },
                        );
                    }
                }
            }

            if let Some(c) = conn.as_mut() {
                let mut failure: Option<ConnFailure> = None;

                if live_state_dirty {
                    c.live_sync.window_active = window_active;
                    c.live_sync.desired = desired_live.clone();
                    // Hiding can release the UI ring before a same-query restore is coalesced.
                    let cmd = if window_deactivated {
                        c.live_sync.request_resubscribe()
                    } else {
                        c.live_sync.reconcile()
                    };
                    if window_deactivated
                        || matches!(cmd, Some(LiveWireCommand::SendUnsubscribe { .. }))
                    {
                        discard_queued_live_snapshot(&events);
                    }
                    if let Err(err) = c.execute_live_cmd(cmd) {
                        failure = Some(err);
                    }
                }

                if fetch_networks {
                    c.query_scheduler.enqueue_networks();
                }
                if let Some((query_seq, query)) = latest_apps_cmd.take() {
                    c.query_scheduler.enqueue_apps(query_seq, query);
                }
                if let Some((query_seq, query)) = latest_connections_cmd.take() {
                    c.query_scheduler.enqueue_connections(query_seq, query);
                }
                if let Some((query_seq, query)) = latest_hosts_cmd.take() {
                    c.query_scheduler.enqueue_hosts(query_seq, false, query);
                }
                if let Some((query_seq, query)) = latest_detail_hosts_cmd.take() {
                    c.query_scheduler.enqueue_hosts(query_seq, true, query);
                }
                if let Some((query_seq, query)) = latest_ports_cmd.take() {
                    c.query_scheduler.enqueue_ports(query_seq, query);
                }
                if let Some(query_seq) = latest_firewall_seq.take() {
                    c.query_scheduler.enqueue_firewall(query_seq);
                }
                if let Some((query_seq, query)) = latest_devices_cmd.take() {
                    c.query_scheduler.enqueue_devices(query_seq, query);
                }
                if let Some((query_seq, query)) = latest_notifications_cmd.take() {
                    c.query_scheduler.enqueue_notifications(query_seq, query);
                }
                if let Some((query_seq, trend, composition, calendar)) = latest_overview_cmd.take()
                {
                    c.query_scheduler.enqueue_history_bundle(
                        query_seq,
                        true,
                        trend,
                        composition,
                        calendar,
                    );
                }
                if let Some((query_seq, trend, composition, calendar)) = latest_history_cmd.take() {
                    c.query_scheduler.enqueue_history_bundle(
                        query_seq,
                        false,
                        trend,
                        composition,
                        calendar,
                    );
                }
                if failure.is_none() {
                    if let Err(err) = c.pump_scheduled_query() {
                        failure = Some(err);
                    }
                }
                if failure.is_none() {
                    if let Some(cmd) = latest_route_cmd.take() {
                        if let Err(err) = dispatch_misc_command(c, cmd, &events, &wake_ui) {
                            failure = Some(err);
                        }
                    }
                }
                if failure.is_none() {
                    for cmd in other_cmds {
                        if let Err(err) = dispatch_misc_command(c, cmd, &events, &wake_ui) {
                            failure = Some(err);
                            break;
                        }
                    }
                }

                if let Some(fail) = failure {
                    match fail {
                        ConnFailure::Stopped => return,
                        ConnFailure::Disconnected(reason, detail) => {
                            conn = None;
                            discard_queued_live_snapshot(&events);
                            push_event(
                                &events,
                                &wake_ui,
                                PipeEvent::Disconnected { reason, detail },
                            );
                            continue;
                        }
                    }
                }

                // Wait non-blockingly for incoming pipe bytes, a new command, or stop signal.
                match pump_one_read_or_wait(c, cmd_ev, stop_ev, &events, &wake_ui) {
                    Ok(()) => {}
                    Err(ConnFailure::Stopped) => return,
                    Err(ConnFailure::Disconnected(reason, detail)) => {
                        conn = None;
                        discard_queued_live_snapshot(&events);
                        push_event(
                            &events,
                            &wake_ui,
                            PipeEvent::Disconnected { reason, detail },
                        );
                    }
                }
            } else {
                // Disconnected idle wait: 0% CPU until command arrives, stop fires, or 5s reconnect backoff expires.
                let wait_ms = if window_active { 5_000 } else { INFINITE };
                let handles = [stop_ev, cmd_ev];
                unsafe {
                    let _ = WaitForMultipleObjects(&handles, false, wait_ms);
                }
            }
        }
    }

    fn dispatch_misc_command(
        conn: &mut ActiveConnection,
        cmd: PipeCommand,
        events: &Arc<Mutex<VecDeque<PipeEvent>>>,
        wake_ui: &Arc<WakeSignal>,
    ) -> std::result::Result<(), ConnFailure> {
        match cmd {
            PipeCommand::FetchConnectionRoute {
                request_seq,
                connection_id,
                service_epoch,
            } => {
                conn.cancel_connection_route()?;
                conn.send_request(
                    Request::ConnectionRoute {
                        connection_id,
                        service_epoch: service_epoch.clone(),
                    },
                    PendingKind::ConnectionRoute {
                        request_seq,
                        connection_id,
                        service_epoch,
                    },
                )?;
            }
            PipeCommand::CancelConnectionRoute => conn.cancel_connection_route()?,
            PipeCommand::FetchRules => {
                conn.send_request(Request::RulesList, PendingKind::Rules)?;
            }
            PipeCommand::PreviewRule { id, draft } => {
                conn.send_request(
                    Request::RulesPreview { id, draft },
                    PendingKind::RulePreview,
                )?;
            }
            PipeCommand::UpsertRule {
                id,
                draft,
                expected_revision,
            } => {
                conn.send_request(
                    Request::RulesUpsert {
                        id,
                        draft,
                        expected_revision,
                    },
                    PendingKind::Mutation(MutationKind::RuleUpsert),
                )?;
            }
            PipeCommand::DeleteRules {
                ids,
                expected_revision,
            } => {
                conn.send_request(
                    Request::RulesDelete {
                        ids,
                        expected_revision,
                    },
                    PendingKind::Mutation(MutationKind::RuleDelete),
                )?;
            }
            PipeCommand::PatchAppsRule {
                app_ids,
                patch,
                expected_revision,
            } => {
                conn.send_request(
                    Request::RulesPatchApps {
                        app_ids,
                        patch,
                        expected_revision,
                    },
                    PendingKind::PatchRules,
                )?;
            }
            PipeCommand::UpsertFirewall {
                id,
                spec,
                expected_revision,
            } => {
                conn.send_request(
                    Request::FirewallUpsert {
                        id,
                        spec,
                        expected_revision,
                    },
                    PendingKind::Mutation(MutationKind::FirewallUpsert),
                )?;
            }
            PipeCommand::DeleteFirewall {
                ids,
                expected_revision,
            } => {
                conn.send_request(
                    Request::FirewallDelete {
                        ids,
                        expected_revision,
                    },
                    PendingKind::Mutation(MutationKind::FirewallDelete),
                )?;
            }
            PipeCommand::SetFirewallEnabled {
                ids,
                enabled,
                expected_revision,
            } => {
                conn.send_request(
                    Request::FirewallSetEnabled {
                        ids,
                        enabled,
                        expected_revision,
                    },
                    PendingKind::Mutation(MutationKind::FirewallSetEnabled),
                )?;
            }
            PipeCommand::SetFirewallManagement {
                enabled,
                expected_revision,
            } => {
                conn.send_request(
                    Request::FirewallSetManagement {
                        enabled,
                        expected_revision,
                    },
                    PendingKind::Mutation(MutationKind::FirewallSetManagement),
                )?;
            }
            PipeCommand::DisableAllFirewall { expected_revision } => {
                conn.send_request(
                    Request::FirewallDisableAll { expected_revision },
                    PendingKind::Mutation(MutationKind::FirewallDisableAll),
                )?;
            }
            PipeCommand::DeleteAllFirewall { expected_revision } => {
                conn.send_request(
                    Request::FirewallDeleteAll { expected_revision },
                    PendingKind::Mutation(MutationKind::FirewallDeleteAll),
                )?;
            }
            PipeCommand::StartDeviceScan(scan) => {
                conn.send_request(
                    Request::DevicesScan(scan),
                    PendingKind::JobStart(JobPurpose::DeviceScan),
                )?;
            }
            PipeCommand::UpdateDevice { id, label, watched } => {
                conn.send_request(
                    Request::DevicesUpdate { id, label, watched },
                    PendingKind::DeviceAction("update"),
                )?;
            }
            PipeCommand::RemoveDevices { ids } => {
                conn.send_request(
                    Request::DevicesRemove { ids },
                    PendingKind::DeviceAction("remove"),
                )?;
            }
            PipeCommand::MergeDevices {
                keep_id,
                remove_ids,
            } => {
                conn.send_request(
                    Request::DevicesMerge {
                        keep_id,
                        remove_ids,
                    },
                    PendingKind::DeviceAction("merge"),
                )?;
            }
            PipeCommand::MarkNotificationsRead { selection, read } => {
                conn.send_request(
                    Request::NotificationsMarkRead { selection, read },
                    PendingKind::NotificationAction("mark_read"),
                )?;
            }
            PipeCommand::DismissNotifications { selection } => {
                conn.send_request(
                    Request::NotificationsDismiss { selection },
                    PendingKind::NotificationAction("dismiss"),
                )?;
            }
            PipeCommand::WatchNotifications { enabled } => {
                conn.send_request(
                    Request::NotificationsWatch { enabled },
                    PendingKind::NotificationWatch,
                )?;
            }
            PipeCommand::FetchDiagnostics => {
                conn.send_request(Request::DiagnosticsSnapshot, PendingKind::Diagnostics)?;
            }
            PipeCommand::FetchSettings => {
                conn.send_request(Request::SettingsGet, PendingKind::Settings)?;
            }
            PipeCommand::UpdateSettings {
                section,
                expected_revision,
            } => {
                conn.send_request(
                    Request::SettingsUpdate {
                        section,
                        expected_revision,
                    },
                    PendingKind::SettingsUpdate,
                )?;
            }
            PipeCommand::ResetSettings {
                domain,
                expected_revision,
            } => {
                conn.send_request(
                    Request::SettingsReset {
                        domain,
                        expected_revision,
                    },
                    PendingKind::SettingsUpdate,
                )?;
            }
            PipeCommand::RetryStorage => {
                conn.send_request(Request::SettingsRetryStorage, PendingKind::RetryStorage)?;
            }
            PipeCommand::FetchSrumStatus => {
                conn.send_request(Request::SrumStatus, PendingKind::SrumStatus)?;
            }
            PipeCommand::StartSrumImport => {
                conn.send_request(
                    Request::SrumImport,
                    PendingKind::JobStart(JobPurpose::SrumImport),
                )?;
            }
            PipeCommand::StartHistoryExport { query_id, columns } => {
                conn.send_request(
                    Request::HistoryExport { query_id, columns },
                    PendingKind::JobStart(JobPurpose::HistoryExport),
                )?;
            }
            PipeCommand::StartDiagnosticsExport => {
                conn.send_request(
                    Request::DiagnosticsExport,
                    PendingKind::JobStart(JobPurpose::DiagnosticsExport),
                )?;
            }
            PipeCommand::StartStorageBackup => {
                conn.send_request(
                    Request::StorageBackup,
                    PendingKind::JobStart(JobPurpose::Backup),
                )?;
            }
            PipeCommand::PollJob { job_id } => {
                conn.send_request(Request::JobsGet { job_id }, PendingKind::JobGet(job_id))?;
            }
            PipeCommand::CancelJob { job_id } => {
                conn.send_request(
                    Request::JobsCancel { job_id },
                    PendingKind::JobCancel(job_id),
                )?;
            }
            PipeCommand::DownloadArtifact {
                artifact_id,
                dest_path,
            } => {
                if conn.active_download.is_some() {
                    emit_event_and_reconcile(
                        conn,
                        events,
                        wake_ui,
                        PipeEvent::ArtifactDownloadFinished {
                            artifact_id,
                            dest_path,
                            result: Err("已有导出/备份下载任务正在进行中，请稍候".into()),
                        },
                    )?;
                    return Ok(());
                }
                let tmp_path = dest_path.with_extension("netfacet.part");
                if let Some(parent) = dest_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                match std::fs::File::create(&tmp_path) {
                    Ok(file) => {
                        conn.active_download = Some(ActiveArtifactDownload {
                            artifact_id: artifact_id.clone(),
                            dest_path,
                            tmp_path,
                            file,
                            written: 0,
                        });
                        conn.send_request(
                            Request::ArtifactsRead {
                                artifact_id,
                                offset: 0,
                                max_bytes: MAX_ARTIFACT_CHUNK_BYTES,
                            },
                            PendingKind::ArtifactRead,
                        )?;
                    }
                    Err(e) => {
                        let _ = conn.send_request(
                            Request::ArtifactsRelease {
                                artifact_id: artifact_id.clone(),
                            },
                            PendingKind::ArtifactRelease,
                        );
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::ArtifactDownloadFinished {
                                artifact_id,
                                dest_path,
                                result: Err(format!("创建本地目标文件失败：{e}")),
                            },
                        )?;
                    }
                }
            }
            PipeCommand::UploadRestore { src_path } => {
                if conn.active_upload.is_some() {
                    emit_event_and_reconcile(
                        conn,
                        events,
                        wake_ui,
                        PipeEvent::RestoreCommitted(Err("已有恢复上传任务正在进行中".into())),
                    )?;
                    return Ok(());
                }
                match std::fs::File::open(&src_path).and_then(|f| Ok((f.metadata()?.len(), f))) {
                    Ok((0, _)) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::RestoreCommitted(Err("所选备份文件为空".into())),
                        )?;
                    }
                    Ok((total_bytes, file)) => {
                        conn.active_upload = Some(ActiveRestoreUpload {
                            upload_id: None,
                            file,
                            total_bytes,
                            sent_bytes: 0,
                        });
                        conn.send_request(
                            Request::StorageRestoreBegin {
                                size_bytes: total_bytes,
                            },
                            PendingKind::RestoreBegin,
                        )?;
                    }
                    Err(e) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::RestoreCommitted(Err(format!("打开本地备份文件失败：{e}"))),
                        )?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn pump_one_read_or_wait(
        conn: &mut ActiveConnection,
        cmd_ev: HANDLE,
        stop_ev: HANDLE,
        events: &Arc<Mutex<VecDeque<PipeEvent>>>,
        wake_ui: &Arc<WakeSignal>,
    ) -> std::result::Result<(), ConnFailure> {
        if is_event_signaled(stop_ev) {
            return Err(ConnFailure::Stopped);
        }
        unsafe {
            let _ = ResetEvent(conn.read_ev.0);
        }
        let mut first = [0u8; 1];
        let mut ov = OVERLAPPED {
            hEvent: conn.read_ev.0,
            ..Default::default()
        };
        let mut n = 0u32;
        let pending =
            match unsafe { ReadFile(conn.pipe.0, Some(&mut first), Some(&mut n), Some(&mut ov)) } {
                Ok(()) => false,
                Err(e) if (e.code().0 & 0xffff) as u32 == ERROR_IO_PENDING.0 => true,
                Err(e) => {
                    return Err(ConnFailure::Disconnected(
                        DisconnectReason::IoError,
                        format!("管道读取中断：{}", io_error(e)),
                    ));
                }
            };

        if pending {
            let handles = [stop_ev, cmd_ev, conn.read_ev.0];
            let wait = unsafe { WaitForMultipleObjects(&handles, false, 5_000) };
            if wait == WAIT_OBJECT_0 {
                let _ = cancel_and_harvest(conn.pipe.0, &mut ov);
                return Err(ConnFailure::Stopped);
            } else if wait == WAIT_EVENT(WAIT_OBJECT_0.0 + 1) || wait == WAIT_TIMEOUT {
                // Cancel overlapped read and wait for kernel completion BEFORE `first`/`ov` drop!
                n = cancel_and_harvest(conn.pipe.0, &mut ov);
                if n == 0 {
                    return Ok(());
                }
            } else if wait == WAIT_EVENT(WAIT_OBJECT_0.0 + 2) {
                unsafe {
                    GetOverlappedResult(conn.pipe.0, &ov, &mut n, true).map_err(|e| {
                        ConnFailure::Disconnected(
                            DisconnectReason::IoError,
                            format!("管道连接关闭：{}", io_error(e)),
                        )
                    })?;
                }
            } else {
                let _ = cancel_and_harvest(conn.pipe.0, &mut ov);
                return Err(ConnFailure::Disconnected(
                    DisconnectReason::IoError,
                    "等待管道事件失败".into(),
                ));
            }
        }

        if n == 0 {
            return Err(ConnFailure::Disconnected(
                DisconnectReason::IoError,
                "服务端关闭了命名管道".into(),
            ));
        }

        let deadline = Instant::now() + Duration::from_secs(10);
        let payload = read_full_frame_from_first_byte(
            conn.pipe.0,
            first[0],
            conn.read_ev.0,
            stop_ev,
            deadline,
        )?;
        let msg = decode_server_message(&payload).map_err(|e| match e {
            DecodeError::UnsupportedVersion(v) => ConnFailure::Disconnected(
                DisconnectReason::UnsupportedVersion,
                format!("服务端消息版本 v{v} 与前端 v{PROTOCOL_VERSION} 不兼容"),
            ),
            DecodeError::FrameLength(m) | DecodeError::MalformedJson(m) => {
                ConnFailure::Disconnected(DisconnectReason::ProtocolError, m)
            }
        })?;

        handle_server_message(conn, msg, events, wake_ui)
    }

    fn handle_server_message(
        conn: &mut ActiveConnection,
        msg: ServerMessage,
        events: &Arc<Mutex<VecDeque<PipeEvent>>>,
        wake_ui: &Arc<WakeSignal>,
    ) -> std::result::Result<(), ConnFailure> {
        match msg {
            ServerMessage::Response {
                request_id,
                outcome,
                ..
            } => {
                let Some(kind) = conn.pending.remove(&request_id) else {
                    return Ok(());
                };
                match (kind, outcome) {
                    (
                        PendingKind::ConnectionRoute {
                            request_seq,
                            connection_id,
                            service_epoch,
                        },
                        outcome,
                    ) => {
                        let result = match outcome {
                            Outcome::Ok(Reply::ConnectionRoute(route))
                                if route.connection_id == connection_id =>
                            {
                                Ok(route)
                            }
                            Outcome::Error(error) => Err(error),
                            _ => Err(ApiError {
                                code: ErrorCode::Internal,
                                message: "连接追溯响应与当前请求不一致，请重试。".into(),
                                native_code: None,
                                related_job_id: None,
                            }),
                        };
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::ConnectionRouteLoaded {
                                request_seq,
                                connection_id,
                                service_epoch,
                                result,
                            },
                        )?;
                    }
                    (PendingKind::LiveSubscribe, outcome) => {
                        let (out_events, next_cmd) =
                            conn.live_sync.on_subscribe_response(request_id, outcome);
                        conn.execute_live_cmd(next_cmd)?;
                        for ev in out_events {
                            emit_event_and_reconcile(conn, events, wake_ui, ev)?;
                        }
                    }
                    (PendingKind::LiveUnsubscribe, _) => {
                        let next_cmd = conn.live_sync.on_unsubscribe_response(request_id);
                        conn.execute_live_cmd(next_cmd)?;
                    }
                    (PendingKind::ScheduledQuery, outcome) => {
                        let (out_events, next_req) =
                            conn.query_scheduler.on_response(request_id, outcome);
                        for ev in out_events {
                            emit_event_and_reconcile(conn, events, wake_ui, ev)?;
                        }
                        conn.dispatch_scheduled_request(next_req)?;
                    }
                    (PendingKind::Rules, Outcome::Ok(Reply::Rules(r))) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::RulesLoaded(Ok(r)),
                        )?;
                    }
                    (PendingKind::Rules, Outcome::Error(e)) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::RulesLoaded(Err(e)),
                        )?;
                    }
                    (PendingKind::RulePreview, Outcome::Ok(Reply::RulePreview(p))) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::RulePreviewLoaded(Ok(p)),
                        )?;
                    }
                    (PendingKind::RulePreview, Outcome::Error(e)) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::RulePreviewLoaded(Err(e)),
                        )?;
                    }
                    (PendingKind::Diagnostics, Outcome::Ok(Reply::Diagnostics(d))) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::DiagnosticsLoaded(Ok(d)),
                        )?;
                    }
                    (PendingKind::Diagnostics, Outcome::Error(e)) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::DiagnosticsLoaded(Err(e)),
                        )?;
                    }
                    (PendingKind::Settings, Outcome::Ok(Reply::Settings(s))) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::SettingsLoaded(Ok(s)),
                        )?;
                    }
                    (PendingKind::Settings, Outcome::Error(e)) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::SettingsLoaded(Err(e)),
                        )?;
                    }
                    (PendingKind::SettingsUpdate, Outcome::Ok(Reply::Settings(s))) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::SettingsUpdated(Ok(s)),
                        )?;
                    }
                    (PendingKind::SettingsUpdate, Outcome::Error(e)) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::SettingsUpdated(Err(e)),
                        )?;
                    }
                    (PendingKind::SrumStatus, Outcome::Ok(Reply::Srum(s))) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::SrumStatusLoaded(Ok(s)),
                        )?;
                    }
                    (PendingKind::SrumStatus, Outcome::Error(e)) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::SrumStatusLoaded(Err(e)),
                        )?;
                    }
                    (PendingKind::PatchRules, Outcome::Ok(Reply::Mutation(m))) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::RulesPatched(Ok(m)),
                        )?;
                    }
                    (PendingKind::PatchRules, Outcome::Error(e)) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::RulesPatched(Err(e)),
                        )?;
                    }
                    (PendingKind::Mutation(kind), Outcome::Ok(Reply::Mutation(m))) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::MutationFinished {
                                kind,
                                result: Ok(m),
                            },
                        )?;
                    }
                    (PendingKind::Mutation(kind), Outcome::Error(e)) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::MutationFinished {
                                kind,
                                result: Err(e),
                            },
                        )?;
                    }
                    (PendingKind::DeviceAction(action), Outcome::Ok(Reply::Ack)) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::DeviceActionFinished {
                                action,
                                result: Ok(()),
                            },
                        )?;
                    }
                    (PendingKind::DeviceAction(action), Outcome::Error(e)) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::DeviceActionFinished {
                                action,
                                result: Err(e),
                            },
                        )?;
                    }
                    (PendingKind::NotificationAction(action), Outcome::Ok(Reply::Ack)) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::NotificationActionFinished {
                                action,
                                result: Ok(()),
                            },
                        )?;
                    }
                    (PendingKind::NotificationAction(action), Outcome::Error(e)) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::NotificationActionFinished {
                                action,
                                result: Err(e),
                            },
                        )?;
                    }
                    (PendingKind::NotificationWatch, _) => {}
                    (PendingKind::RetryStorage, Outcome::Ok(Reply::Ack)) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::StorageRetried(Ok(())),
                        )?;
                    }
                    (PendingKind::RetryStorage, Outcome::Error(e)) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::StorageRetried(Err(e)),
                        )?;
                    }
                    (PendingKind::JobStart(purpose), Outcome::Ok(Reply::Job(job))) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::JobAccepted {
                                purpose,
                                result: Ok(job),
                            },
                        )?;
                    }
                    (PendingKind::JobStart(purpose), Outcome::Error(e)) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::JobAccepted {
                                purpose,
                                result: Err(e),
                            },
                        )?;
                    }
                    (PendingKind::JobGet(job_id), Outcome::Ok(Reply::JobStatus(status))) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::JobStatusLoaded {
                                job_id,
                                result: Ok(status),
                            },
                        )?;
                    }
                    (PendingKind::JobGet(job_id), Outcome::Error(e)) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::JobStatusLoaded {
                                job_id,
                                result: Err(e),
                            },
                        )?;
                    }
                    (PendingKind::JobCancel(job_id), Outcome::Ok(Reply::Ack)) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::JobCancelled {
                                job_id,
                                result: Ok(()),
                            },
                        )?;
                    }
                    (PendingKind::JobCancel(job_id), Outcome::Error(e)) => {
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::JobCancelled {
                                job_id,
                                result: Err(e),
                            },
                        )?;
                    }
                    (PendingKind::ArtifactRead, Outcome::Ok(Reply::Artifact(chunk))) => {
                        use std::io::Write as _;
                        if let Some(mut dl) = conn.active_download.take() {
                            if let Err(io_err) = dl.file.write_all(&chunk.data) {
                                drop(dl.file);
                                let _ = std::fs::remove_file(&dl.tmp_path);
                                let _ = conn.send_request(
                                    Request::ArtifactsRelease {
                                        artifact_id: dl.artifact_id.clone(),
                                    },
                                    PendingKind::ArtifactRelease,
                                );
                                emit_event_and_reconcile(
                                    conn,
                                    events,
                                    wake_ui,
                                    PipeEvent::ArtifactDownloadFinished {
                                        artifact_id: dl.artifact_id,
                                        dest_path: dl.dest_path,
                                        result: Err(format!("写入导出文件失败：{io_err}")),
                                    },
                                )?;
                            } else {
                                dl.written = dl.written.saturating_add(chunk.data.len() as u64);
                                if chunk.eof {
                                    let _ = dl.file.flush();
                                    drop(dl.file);
                                    let rename_res = std::fs::rename(&dl.tmp_path, &dl.dest_path)
                                        .or_else(|_| {
                                            let _ = std::fs::remove_file(&dl.dest_path);
                                            std::fs::rename(&dl.tmp_path, &dl.dest_path)
                                        });
                                    let _ = conn.send_request(
                                        Request::ArtifactsRelease {
                                            artifact_id: dl.artifact_id.clone(),
                                        },
                                        PendingKind::ArtifactRelease,
                                    );
                                    let result = match rename_res {
                                        Ok(()) => Ok(dl.written),
                                        Err(e) => {
                                            let _ = std::fs::remove_file(&dl.tmp_path);
                                            Err(format!("保存目标文件失败：{e}"))
                                        }
                                    };
                                    emit_event_and_reconcile(
                                        conn,
                                        events,
                                        wake_ui,
                                        PipeEvent::ArtifactDownloadFinished {
                                            artifact_id: dl.artifact_id,
                                            dest_path: dl.dest_path,
                                            result,
                                        },
                                    )?;
                                } else {
                                    let next_offset = dl.written;
                                    let art_id = dl.artifact_id.clone();
                                    conn.active_download = Some(dl);
                                    conn.send_request(
                                        Request::ArtifactsRead {
                                            artifact_id: art_id,
                                            offset: next_offset,
                                            max_bytes: MAX_ARTIFACT_CHUNK_BYTES,
                                        },
                                        PendingKind::ArtifactRead,
                                    )?;
                                }
                            }
                        }
                    }
                    (PendingKind::ArtifactRead, Outcome::Error(e)) => {
                        if let Some(dl) = conn.active_download.take() {
                            drop(dl.file);
                            let _ = std::fs::remove_file(&dl.tmp_path);
                            let _ = conn.send_request(
                                Request::ArtifactsRelease {
                                    artifact_id: dl.artifact_id.clone(),
                                },
                                PendingKind::ArtifactRelease,
                            );
                            emit_event_and_reconcile(
                                conn,
                                events,
                                wake_ui,
                                PipeEvent::ArtifactDownloadFinished {
                                    artifact_id: dl.artifact_id,
                                    dest_path: dl.dest_path,
                                    result: Err(e.message),
                                },
                            )?;
                        }
                    }
                    (PendingKind::ArtifactRelease, _) => {}
                    (PendingKind::RestoreBegin, Outcome::Ok(Reply::Upload(up))) => {
                        use std::io::Read as _;
                        if let Some(mut st) = conn.active_upload.take() {
                            st.upload_id = Some(up.upload_id.clone());
                            let mut buf = vec![0u8; MAX_ARTIFACT_CHUNK_BYTES as usize];
                            match st.file.read(&mut buf) {
                                Ok(0) => {
                                    conn.send_request(
                                        Request::StorageRestoreCommit {
                                            upload_id: up.upload_id,
                                        },
                                        PendingKind::RestoreCommit,
                                    )?;
                                }
                                Ok(n) => {
                                    buf.truncate(n);
                                    let offset = st.sent_bytes;
                                    st.sent_bytes = st.sent_bytes.saturating_add(n as u64);
                                    let total_bytes = st.total_bytes;
                                    let sent_bytes = st.sent_bytes;
                                    conn.active_upload = Some(st);
                                    conn.send_request(
                                        Request::StorageRestoreWrite {
                                            upload_id: up.upload_id,
                                            offset,
                                            data: buf,
                                        },
                                        PendingKind::RestoreWrite,
                                    )?;
                                    emit_event_and_reconcile(
                                        conn,
                                        events,
                                        wake_ui,
                                        PipeEvent::RestoreUploadProgress {
                                            sent_bytes,
                                            total_bytes,
                                        },
                                    )?;
                                }
                                Err(e) => {
                                    emit_event_and_reconcile(
                                        conn,
                                        events,
                                        wake_ui,
                                        PipeEvent::RestoreCommitted(Err(format!(
                                            "读取本地备份文件失败：{e}"
                                        ))),
                                    )?;
                                }
                            }
                        }
                    }
                    (PendingKind::RestoreBegin, Outcome::Error(e)) => {
                        conn.active_upload = None;
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::RestoreCommitted(Err(e.message)),
                        )?;
                    }
                    (PendingKind::RestoreWrite, Outcome::Ok(Reply::Upload(up))) => {
                        use std::io::Read as _;
                        if let Some(mut st) = conn.active_upload.take() {
                            let mut buf = vec![0u8; MAX_ARTIFACT_CHUNK_BYTES as usize];
                            match st.file.read(&mut buf) {
                                Ok(0) => {
                                    conn.send_request(
                                        Request::StorageRestoreCommit {
                                            upload_id: up.upload_id,
                                        },
                                        PendingKind::RestoreCommit,
                                    )?;
                                }
                                Ok(n) => {
                                    buf.truncate(n);
                                    let offset = st.sent_bytes;
                                    st.sent_bytes = st.sent_bytes.saturating_add(n as u64);
                                    let total_bytes = st.total_bytes;
                                    let sent_bytes = st.sent_bytes;
                                    conn.active_upload = Some(st);
                                    conn.send_request(
                                        Request::StorageRestoreWrite {
                                            upload_id: up.upload_id,
                                            offset,
                                            data: buf,
                                        },
                                        PendingKind::RestoreWrite,
                                    )?;
                                    emit_event_and_reconcile(
                                        conn,
                                        events,
                                        wake_ui,
                                        PipeEvent::RestoreUploadProgress {
                                            sent_bytes,
                                            total_bytes,
                                        },
                                    )?;
                                }
                                Err(e) => {
                                    emit_event_and_reconcile(
                                        conn,
                                        events,
                                        wake_ui,
                                        PipeEvent::RestoreCommitted(Err(format!(
                                            "读取本地备份文件失败：{e}"
                                        ))),
                                    )?;
                                }
                            }
                        }
                    }
                    (PendingKind::RestoreWrite, Outcome::Error(e)) => {
                        conn.active_upload = None;
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::RestoreCommitted(Err(e.message)),
                        )?;
                    }
                    (PendingKind::RestoreCommit, Outcome::Ok(Reply::Job(job))) => {
                        conn.active_upload = None;
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::RestoreCommitted(Ok(job)),
                        )?;
                    }
                    (PendingKind::RestoreCommit, Outcome::Error(e)) => {
                        conn.active_upload = None;
                        emit_event_and_reconcile(
                            conn,
                            events,
                            wake_ui,
                            PipeEvent::RestoreCommitted(Err(e.message)),
                        )?;
                    }
                    _ => {}
                }
            }
            ServerMessage::Live {
                subscription_id,
                stream_epoch,
                event,
                ..
            } => {
                let (ev_opt, next_cmd) =
                    conn.live_sync
                        .on_live_message(subscription_id, &stream_epoch, event);
                conn.execute_live_cmd(next_cmd)?;
                if let Some(ev) = ev_opt {
                    emit_event_and_reconcile(conn, events, wake_ui, ev)?;
                }
            }
            ServerMessage::NotificationsChanged {
                unread_count,
                last_id,
                ..
            } => {
                emit_event_and_reconcile(
                    conn,
                    events,
                    wake_ui,
                    PipeEvent::NotificationsChanged {
                        unread_count,
                        last_id,
                    },
                )?;
            }
        }
        Ok(())
    }

    /// Long-lived elevated connection to `NetFacetService` owned by the one-shot UAC helper process.
    /// Keeps the pipe connection alive across the full lifetime of admin Jobs (`DevicesScan`,
    /// `SrumImport`, `StorageBackup`, `StorageRestoreCommit`) so service `DisconnectPolicy::Cancel`
    /// never cancels the job prematurely, and exposes `send_and_recv` distinguishing pre-send vs
    /// post-send failures (`UnknownAfterSend`, never replayed).
    pub(crate) struct ElevatedServicePipe {
        conn: ActiveConnection,
        stop_ev: Handle,
    }

    impl ElevatedServicePipe {
        pub(crate) fn connect() -> std::result::Result<Self, String> {
            let stop_ev = create_manual_event(false).map_err(|e| format!("创建事件失败：{e}"))?;
            let events = Arc::new(Mutex::new(VecDeque::new()));
            let wake = WakeSignal::new();
            let (conn, hello) = match connect_and_handshake(&events, &wake, stop_ev.0, true, None) {
                Ok(v) => v,
                Err(ConnFailure::Stopped) => return Err("操作已中止".into()),
                Err(ConnFailure::Disconnected(_, detail)) => return Err(detail),
            };
            if !hello.permissions.manage_machine {
                return Err(
                    "当前提权子进程未通过服务管理员权限校验（manage_machine = false），已拒绝执行"
                        .into(),
                );
            }
            Ok(Self { conn, stop_ev })
        }

        pub(crate) fn send_and_recv(
            &mut self,
            req: Request,
            timeout: Duration,
        ) -> std::result::Result<Outcome, (bool, String)> {
            let id = self
                .conn
                .send_request(req, PendingKind::Hello)
                .map_err(|e| match e {
                    ConnFailure::Stopped => (false, "操作已中止".into()),
                    ConnFailure::Disconnected(_, d) => (false, d),
                })?;
            let deadline = Instant::now() + timeout;
            loop {
                let mut first = [0u8; 1];
                read_exact_until(
                    self.conn.pipe.0,
                    &mut first,
                    deadline,
                    self.conn.read_ev.0,
                    self.stop_ev.0,
                )
                .map_err(|e| (true, format!("等待服务端响应中断：{e}")))?;
                let payload = read_full_frame_from_first_byte(
                    self.conn.pipe.0,
                    first[0],
                    self.conn.read_ev.0,
                    self.stop_ev.0,
                    deadline,
                )
                .map_err(|e| match e {
                    ConnFailure::Stopped => (true, "读取中断".into()),
                    ConnFailure::Disconnected(_, d) => (true, d),
                })?;
                let msg = decode_server_message(&payload)
                    .map_err(|e| (true, format!("解析服务端响应失败：{e:?}")))?;
                if let ServerMessage::Response {
                    request_id,
                    outcome,
                    ..
                } = msg
                {
                    if request_id == id {
                        self.conn.pending.remove(&id);
                        return Ok(outcome);
                    }
                }
            }
        }
    }

    #[cfg(test)]
    mod win_tests {
        use super::*;

        fn check_sddl(sddl: &str, leaf: bool) -> Result<()> {
            check_sddl_location(sddl, leaf, false)
        }

        fn check_sddl_location(sddl: &str, leaf: bool, volume_root: bool) -> Result<()> {
            let text = wide(sddl);
            let mut sd = PSECURITY_DESCRIPTOR::default();
            unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    pcw(&text),
                    SDDL_REVISION_1,
                    &mut sd,
                    None,
                )?;
            }
            let _guard = SecurityDescriptor(sd);
            let mut owner = PSID::default();
            let mut defaulted = windows::core::BOOL::default();
            let mut present = windows::core::BOOL::default();
            let mut acl = std::ptr::null_mut();
            unsafe {
                GetSecurityDescriptorOwner(sd, &mut owner, &mut defaulted)?;
                GetSecurityDescriptorDacl(sd, &mut present, &mut acl, &mut defaulted)?;
            }
            if !present.as_bool() {
                return Err(denied());
            }
            validate_acl(owner, acl, leaf, volume_root)
        }

        #[test]
        fn client_acl_rules_match_service_security_contract() {
            let template = "O:SYD:P(A;OICIIO;GA;;;CO)(A;;FA;;;SY)(A;;FA;;;BA)(A;;0x4;;;BU)";
            assert!(check_sddl(template, false).is_ok());
            assert!(check_sddl(template, true).is_err());
            for mask in [0x40, 0x10000, 0x40000, 0x80000, 0x10000000, 0x40000000] {
                assert!(
                    check_sddl(&format!("O:SYD:P(A;;FA;;;SY)(A;;0x{mask:x};;;BU)"), false).is_err()
                );
            }
            assert!(check_sddl("O:SYD:P(A;;FA;;;SY)(A;;0x2;;;BU)", true).is_err());
            assert!(check_sddl("O:SYD:P(A;OICIIO;GA;;;CO)(A;;FA;;;SY)(A;;FR;;;BU)", true).is_ok());
        }

        #[test]
        fn client_protected_path_accepts_system_dirs_and_rejects_temp_dir() {
            assert!(protected_acl(Path::new(r"C:\ProgramData"), false).is_ok());
            assert!(protected_acl(Path::new(r"C:\ProgramData"), true).is_err());
            assert!(protected_path(Path::new(r"C:\Program Files")).is_ok());
            assert!(protected_path(Path::new(r"C:\Windows\System32\notepad.exe")).is_ok());
            assert!(protected_path(&std::env::temp_dir()).is_err());
            if let Some(root) = std::env::var_os("NETFACET_INSTALL_TRUST_FIXTURE") {
                for file in ["netfacet-app.exe", "netfacet-service.exe"] {
                    assert!(protected_path(&PathBuf::from(&root).join(file)).is_ok());
                }
            }
        }

        #[test]
        fn client_volume_root_delete_exception_preserves_replacement_checks() {
            for path in [r"E:\", r"\\?\E:\"] {
                assert!(is_dos_volume_root(Path::new(path)));
            }
            for path in [
                r"E:",
                r"E:\Apps",
                r"\\server\share\",
                r"\\?\UNC\server\share\",
                r"\\?\Volume{abc}\",
            ] {
                assert!(!is_dos_volume_root(Path::new(path)));
            }
            let sddl = "O:SYD:P(A;;FA;;;SY)(A;OICIIO;GA;;;AU)(A;;0x1301bf;;;AU)";
            assert!(check_sddl_location(sddl, false, true).is_ok());
            assert!(check_sddl_location(sddl, false, false).is_err());
            assert!(check_sddl_location(sddl, true, true).is_err());
            for mask in [0x40, 0x40000, 0x80000, 0x10000000, 0x40000000] {
                let bad = format!("O:SYD:P(A;;FA;;;SY)(A;;0x{mask:x};;;AU)");
                assert!(check_sddl_location(&bad, false, true).is_err());
            }
            assert!(check_sddl_location("O:BUD:P(A;;FR;;;BU)", false, true).is_err());
        }

        #[test]
        fn scm_process_query_uses_8kib_buffer_without_rpc_bad_stub() {
            match scm_process() {
                Ok((_pid, reg_path)) => {
                    assert!(
                        reg_path
                            .file_name()
                            .is_some_and(|n| n.eq_ignore_ascii_case("netfacet-service.exe")),
                        "registered SCM binary should be netfacet-service.exe"
                    );
                }
                Err(err) => {
                    let code = (err.code().0 & 0xffff) as u32;
                    assert_ne!(
                        code, 1783,
                        "QueryServiceConfigW must never fail with RPC_X_BAD_STUB_DATA (0x6F7 / 1783)"
                    );
                    // Only ERROR_SERVICE_DOES_NOT_EXIST (1060) is expected when service isn't installed.
                    assert_eq!(code, 1060, "unexpected SCM error code {code} ({err:?})");
                }
            }
        }

        fn make_temp_pipe_pair(tag: &str, out_buf: u32, in_buf: u32) -> (Handle, Handle) {
            static PIPE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
            let seq = PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
            let name = wide(&format!(
                r"\\.\pipe\NetFacet-client-io-test-{tag}-{}-{seq}",
                std::process::id()
            ));
            let server = Handle(unsafe {
                CreateNamedPipeW(
                    pcw(&name),
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    1,
                    out_buf,
                    in_buf,
                    0,
                    None,
                )
            });
            assert!(!server.0.is_invalid(), "CreateNamedPipeW failed");

            let conn_ev = create_manual_event(false).unwrap();
            let mut ov = OVERLAPPED {
                hEvent: conn_ev.0,
                ..Default::default()
            };
            let connect_res = unsafe { ConnectNamedPipe(server.0, Some(&mut ov)) };
            let pending = match connect_res {
                Ok(()) => false,
                Err(e) if (e.code().0 & 0xffff) as u32 == ERROR_IO_PENDING.0 => true,
                Err(e) if (e.code().0 & 0xffff) as u32 == ERROR_PIPE_CONNECTED.0 => false,
                Err(e) => panic!("ConnectNamedPipe failed: {e}"),
            };

            let client = Handle(unsafe {
                CreateFileW(
                    pcw(&name),
                    FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                    FILE_SHARE_MODE(0),
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED,
                    None,
                )
                .expect("CreateFileW test pipe client")
            });
            if pending {
                let mut n = 0u32;
                unsafe {
                    GetOverlappedResult(server.0, &ov, &mut n, true)
                        .expect("ConnectNamedPipe completion");
                }
            }
            (server, client)
        }

        #[test]
        fn write_frame_until_rejects_expired_deadline_before_submit() {
            let stop_ev = create_manual_event(false).unwrap();
            let expired = Instant::now() - Duration::from_millis(5);
            // Passing INVALID_HANDLE_VALUE proves WriteFile was NOT called because TimedOut wins pre-submit.
            let err =
                write_frame_until(INVALID_HANDLE_VALUE, b"hello", expired, stop_ev.0).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::TimedOut);

            let read_ev = create_manual_event(false).unwrap();
            let mut buf = [0u8; 4];
            let err_r = read_exact_until(
                INVALID_HANDLE_VALUE,
                &mut buf,
                expired,
                read_ev.0,
                stop_ev.0,
            )
            .unwrap_err();
            assert_eq!(err_r.kind(), io::ErrorKind::TimedOut);
        }

        #[test]
        fn write_frame_until_pending_timeout_cancels_and_harvests_overlapped() {
            let (_server, client) = make_temp_pipe_pair("write_timeout", 4096, 4096);
            let stop_ev = create_manual_event(false).unwrap();
            // Payload larger than kernel pipe buffer forces ERROR_IO_PENDING while server does not read.
            let payload = vec![0xABu8; 128 * 1024];
            let deadline = Instant::now() + Duration::from_millis(25);
            let err = write_frame_until(client.0, &payload, deadline, stop_ev.0).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::TimedOut);

            // Confirm ZERO pending overlapped I/O remains on the handle (fully harvested before drop).
            let cancel_err = unsafe { CancelIoEx(client.0, None) }.unwrap_err();
            assert_eq!(
                (cancel_err.code().0 & 0xffff) as u32,
                ERROR_NOT_FOUND.0,
                "expected ERROR_NOT_FOUND proving no dangling overlapped write remains"
            );
        }

        #[test]
        fn stop_event_interrupts_pending_read_and_write_promptly_and_harvests() {
            // 1. Blocked read (simulating 10s handshake / full-frame wait) interrupted in <500ms by stop_ev.
            let (_server_r, client_r) = make_temp_pipe_pair("stop_read", 4096, 4096);
            let read_ev = create_manual_event(false).unwrap();
            let stop_r = Arc::new(create_manual_event(false).unwrap());
            let stop_r_bg = Arc::clone(&stop_r);
            let start_r = Instant::now();
            let trigger_r = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(30));
                signal_event(stop_r_bg.0);
            });
            let mut buf = [0u8; 16];
            let err_r = read_exact_until(
                client_r.0,
                &mut buf,
                Instant::now() + Duration::from_secs(10),
                read_ev.0,
                stop_r.0,
            )
            .unwrap_err();
            trigger_r.join().unwrap();
            assert_eq!(err_r.kind(), io::ErrorKind::Interrupted);
            assert!(
                start_r.elapsed() < Duration::from_secs(1),
                "stop_ev must interrupt 10s read promptly, took {:?}",
                start_r.elapsed()
            );
            let cancel_r = unsafe { CancelIoEx(client_r.0, None) }.unwrap_err();
            assert_eq!((cancel_r.code().0 & 0xffff) as u32, ERROR_NOT_FOUND.0);

            // 2. Blocked write (10s deadline) interrupted in <500ms by stop_ev and harvested.
            let (_server_w, client_w) = make_temp_pipe_pair("stop_write", 4096, 4096);
            let stop_w = Arc::new(create_manual_event(false).unwrap());
            let stop_w_bg = Arc::clone(&stop_w);
            let start_w = Instant::now();
            let trigger_w = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(30));
                signal_event(stop_w_bg.0);
            });
            let payload = vec![0xCDu8; 128 * 1024];
            let err_w = write_frame_until(
                client_w.0,
                &payload,
                Instant::now() + Duration::from_secs(10),
                stop_w.0,
            )
            .unwrap_err();
            trigger_w.join().unwrap();
            assert_eq!(err_w.kind(), io::ErrorKind::Interrupted);
            assert!(
                start_w.elapsed() < Duration::from_secs(1),
                "stop_ev must interrupt 10s write promptly, took {:?}",
                start_w.elapsed()
            );
            let cancel_w = unsafe { CancelIoEx(client_w.0, None) }.unwrap_err();
            assert_eq!((cancel_w.code().0 & 0xffff) as u32, ERROR_NOT_FOUND.0);

            // 3. PipeClientHandle::drop joins worker cleanly and promptly.
            let drop_start = Instant::now();
            let wake = WakeSignal::new();
            let handle = PipeClientHandle::spawn(wake);
            drop(handle);
            assert!(
                drop_start.elapsed() < Duration::from_secs(1),
                "PipeClientHandle drop join must finish promptly, took {:?}",
                drop_start.elapsed()
            );
        }

        #[test]
        fn route_request_replaces_and_cancels_old_wire_request_and_ignores_late_reply() {
            let (_server, client) =
                make_temp_pipe_pair("route_replacement", 256 * 1024, 256 * 1024);
            let stop = create_manual_event(false).unwrap();
            let mut conn = ActiveConnection {
                pipe: client,
                stop_ev: stop.0,
                next_request_id: 1,
                pending: HashMap::new(),
                live_sync: LiveSyncState::new(true, None),
                query_scheduler: QueryScheduler::new(),
                active_download: None,
                active_upload: None,
                read_ev: create_manual_event(false).unwrap(),
            };
            let events = Arc::new(Mutex::new(VecDeque::new()));
            let wake = WakeSignal::new();
            for request_seq in [10, 11] {
                dispatch_misc_command(
                    &mut conn,
                    PipeCommand::FetchConnectionRoute {
                        request_seq,
                        connection_id: 7,
                        service_epoch: "epoch-route".into(),
                    },
                    &events,
                    &wake,
                )
                .unwrap_or_else(|_| panic!("route wire operation failed"));
            }
            assert_eq!(conn.pending.len(), 1);
            assert!(!conn.pending.contains_key(&1));
            let current_id = *conn.pending.keys().next().unwrap();
            let route = ConnectionRoute {
                connection_id: 7,
                as_of_ms: 123,
                status: ConnectionRouteStatus::Unverified,
                local_proxy: None,
                network_path: vec![],
            };
            for request_id in [1, current_id] {
                handle_server_message(
                    &mut conn,
                    ServerMessage::Response {
                        protocol_version: PROTOCOL_VERSION,
                        request_id,
                        outcome: Outcome::Ok(Reply::ConnectionRoute(route.clone())),
                    },
                    &events,
                    &wake,
                )
                .unwrap_or_else(|_| panic!("route wire operation failed"));
            }
            let output = events.lock().unwrap();
            assert_eq!(output.len(), 1);
            assert!(matches!(&output[0], PipeEvent::ConnectionRouteLoaded {
                request_seq: 11, connection_id: 7, service_epoch, result: Ok(_),
            } if service_epoch == "epoch-route"));
            drop(output);
            dispatch_misc_command(
                &mut conn,
                PipeCommand::FetchConnectionRoute {
                    request_seq: 12,
                    connection_id: 8,
                    service_epoch: "epoch-route".into(),
                },
                &events,
                &wake,
            )
            .unwrap_or_else(|_| panic!("route wire operation failed"));
            dispatch_misc_command(
                &mut conn,
                PipeCommand::CancelConnectionRoute,
                &events,
                &wake,
            )
            .unwrap_or_else(|_| panic!("route cancellation failed"));
            assert!(conn.pending.is_empty());
        }

        #[test]
        fn active_connection_schedules_history_bundle_serially_over_named_pipe_with_two_lease_cap()
        {
            let (server, client) = make_temp_pipe_pair("history_sched", 256 * 1024, 256 * 1024);
            let stop_ev = create_manual_event(false).unwrap();
            let cmd_ev = create_manual_event(false).unwrap();
            let read_ev = create_manual_event(false).unwrap();
            let events = Arc::new(Mutex::new(VecDeque::new()));
            let wake_ui = WakeSignal::new();

            // Background pipe server with two leases, released by EOF or an explicit request.
            let server_handle = std::thread::spawn(move || {
                let server = server;
                let srv_read_ev = create_manual_event(false).unwrap();
                let srv_stop_ev = create_manual_event(false).unwrap();
                let mut active_leases: HashMap<String, (HistoryView, usize, usize)> =
                    HashMap::new();
                let mut peak_leases = 0usize;
                let mut busy_count = 0usize;
                let mut next_snap = 1u64;
                let mut wire_views: Vec<(HistoryView, usize)> = Vec::new();

                loop {
                    let deadline = Instant::now() + Duration::from_secs(5);
                    let mut header = [0u8; 4];
                    if read_exact_until(
                        server.0,
                        &mut header,
                        deadline,
                        srv_read_ev.0,
                        srv_stop_ev.0,
                    )
                    .is_err()
                    {
                        break;
                    }
                    let len = parse_frame_length(header).unwrap();
                    let mut body = vec![0u8; len];
                    read_exact_until(server.0, &mut body, deadline, srv_read_ev.0, srv_stop_ev.0)
                        .unwrap();
                    let req: ClientMessage = serde_json::from_slice(&body).unwrap();

                    let outcome = match req.request {
                        Request::PaginationRelease {
                            target: PaginationTarget::History { query_id },
                        } => {
                            assert_eq!(query_id, "pipe-q1");
                            assert!(active_leases.remove(&query_id).is_some());
                            Outcome::Ok(Reply::Ack)
                        }
                        Request::HistoryQuery(hq) => {
                            let limit = usize::from(hq.page.limit);
                            let total_rows = match hq.view {
                                HistoryView::Trend => 1_200,
                                HistoryView::Composition => 1_100,
                                HistoryView::Calendar => 750,
                                _ => 100,
                            };
                            let (qid, offset) = if let Some(cur) = hq.page.cursor {
                                let (id, off) = cur.rsplit_once(':').unwrap();
                                let off: usize = off.parse().unwrap();
                                assert!(
                                    active_leases.contains_key(id),
                                    "cursor {cur} missing active lease"
                                );
                                (id.to_string(), off)
                            } else if active_leases.len() >= 2 {
                                busy_count += 1;
                                let resp = ServerMessage::Response {
                                    protocol_version: PROTOCOL_VERSION,
                                    request_id: req.request_id,
                                    outcome: Outcome::Error(ApiError {
                                        code: ErrorCode::Busy,
                                        message: "reader limit exceeded".into(),
                                        native_code: None,
                                        related_job_id: None,
                                    }),
                                };
                                let payload = serde_json::to_vec(&resp).unwrap();
                                let mut frame = Vec::with_capacity(4 + payload.len());
                                frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
                                frame.extend_from_slice(&payload);
                                write_frame(
                                    server.0,
                                    &frame,
                                    Duration::from_secs(5),
                                    srv_stop_ev.0,
                                )
                                .unwrap();
                                continue;
                            } else {
                                let id = format!("pipe-q{next_snap}");
                                next_snap += 1;
                                active_leases.insert(id.clone(), (hq.view, total_rows, limit));
                                peak_leases = peak_leases.max(active_leases.len());
                                (id, 0)
                            };
                            wire_views.push((hq.view, offset));
                            let end = (offset + limit).min(total_rows);
                            let next_cursor = (end < total_rows).then(|| format!("{qid}:{end}"));
                            if next_cursor.is_none() {
                                active_leases.remove(&qid);
                            }
                            let rows: Vec<HistoryRow> = (offset..end)
                                .map(|i| HistoryRow {
                                    interval: TimeRange {
                                        start_ms: (i as i64) * 3_600_000,
                                        end_ms: (i as i64 + 1) * 3_600_000,
                                    },
                                    local_label: format!("2026-12-01 {:02}:00 +08:00", i % 24),
                                    utc_offset_minutes: 480,
                                    key: None,
                                    label: None,
                                    amount: Amount {
                                        bytes: Bytes { rx: 10, tx: 5 },
                                        availability: Availability::Complete,
                                        quality_flags: 0,
                                    },
                                })
                                .collect();
                            Outcome::Ok(Reply::History(HistoryResult {
                                query_id: qid.clone(),
                                rule_revision: 1,
                                time_zone: "China Standard Time".into(),
                                effective_windows: vec![],
                                resolved_grain: Grain::Hour,
                                summary: HistorySummary {
                                    net: Amount {
                                        bytes: Bytes { rx: 10, tx: 5 },
                                        availability: Availability::Complete,
                                        quality_flags: 0,
                                    },
                                    captured: Amount {
                                        bytes: Bytes { rx: 10, tx: 5 },
                                        availability: Availability::Complete,
                                        quality_flags: 0,
                                    },
                                    srum: Amount {
                                        bytes: Bytes::default(),
                                        availability: Availability::NotApplicable,
                                        quality_flags: 0,
                                    },
                                    excluded_bytes: Bytes::default(),
                                    hidden_bytes: Bytes::default(),
                                    covered_ms: 3_600_000,
                                    requested_ms: 3_600_000,
                                },
                                page: Page {
                                    snapshot_id: qid,
                                    as_of_ms: 1_000,
                                    rows,
                                    next_cursor,
                                },
                            }))
                        }
                        other => panic!("unexpected request on pipe: {other:?}"),
                    };

                    let resp = ServerMessage::Response {
                        protocol_version: PROTOCOL_VERSION,
                        request_id: req.request_id,
                        outcome,
                    };
                    let payload = serde_json::to_vec(&resp).unwrap();
                    let mut frame = Vec::with_capacity(4 + payload.len());
                    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
                    frame.extend_from_slice(&payload);
                    write_frame(server.0, &frame, Duration::from_secs(5), srv_stop_ev.0).unwrap();
                }

                (peak_leases, busy_count, active_leases.len(), wire_views)
            });

            let make_part = |view: HistoryView, end_days: i64| HistoryQuery {
                traffic: TrafficFilter {
                    scope: Scope::App,
                    networks: NetworkSelection::AllEligible {},
                    app_ids: vec![],
                    direction: Direction::Total,
                },
                range: TimeRange {
                    start_ms: 0,
                    end_ms: 86_400_000 * end_days,
                },
                daily_hours: None,
                source: DataSource::Captured,
                view,
                grain: Grain::Hour,
                group_by: GroupBy::App,
                week_start: WeekStart::Monday,
                top_n: None,
                sort: vec![],
                page: PageRequest {
                    limit: 500,
                    cursor: None,
                },
            };

            let mut conn = ActiveConnection {
                pipe: client,
                stop_ev: stop_ev.0,
                next_request_id: 1,
                pending: HashMap::new(),
                live_sync: LiveSyncState::new(true, None),
                query_scheduler: QueryScheduler::new(),
                active_download: None,
                active_upload: None,
                read_ev,
            };

            conn.query_scheduler.set_service_version("0.1.2");
            // Enqueue a three-part bundle (>500 rows each) through production ActiveConnection.
            conn.query_scheduler.enqueue_history_bundle(
                1,
                false,
                make_part(HistoryView::Trend, 30),
                Some(make_part(HistoryView::Composition, 30)),
                Some(make_part(HistoryView::Calendar, 30)),
            );
            conn.pump_scheduled_query().ok().unwrap();
            assert_eq!(conn.pending.len(), 1, "only Trend page 1 may be in flight");

            // Pump first page response of seq=1 Trend, then immediately trigger filter change seq=2!
            pump_one_read_or_wait(&mut conn, cmd_ev.0, stop_ev.0, &events, &wake_ui)
                .ok()
                .unwrap();
            conn.query_scheduler.enqueue_history_bundle(
                2,
                false,
                make_part(HistoryView::Trend, 60),
                Some(make_part(HistoryView::Composition, 60)),
                Some(make_part(HistoryView::Calendar, 60)),
            );
            conn.pump_scheduled_query().ok().unwrap();

            // Handle the already in-flight continuation, release its lease, then run seq=2.
            while conn.query_scheduler.has_active() {
                pump_one_read_or_wait(&mut conn, cmd_ev.0, stop_ev.0, &events, &wake_ui)
                    .ok()
                    .unwrap();
            }
            drop(conn);

            let (peak_leases, busy_count, remaining_leases, wire_views) =
                server_handle.join().unwrap();
            assert_eq!(busy_count, 0, "must never hit server Busy");
            assert_eq!(peak_leases, 1, "must hold at most 1 reader lease at a time");
            assert_eq!(remaining_leases, 0, "the stale snapshot must be released");

            // Exact page order: seq=1 Trend (0, 500) -> seq=2 Trend (0, 500, 1000)
            // -> seq=2 Composition (0, 500, 1000) -> seq=2 Calendar (0, 500).
            assert_eq!(
                wire_views,
                vec![
                    (HistoryView::Trend, 0),
                    (HistoryView::Trend, 500),
                    (HistoryView::Trend, 0),
                    (HistoryView::Trend, 500),
                    (HistoryView::Trend, 1000),
                    (HistoryView::Composition, 0),
                    (HistoryView::Composition, 500),
                    (HistoryView::Composition, 1000),
                    (HistoryView::Calendar, 0),
                    (HistoryView::Calendar, 500),
                ]
            );

            let emitted: Vec<PipeEvent> = events.lock().unwrap().drain(..).collect();
            assert_eq!(emitted.len(), 3, "only seq=2's 3 parts should be emitted");
            for (ev, (expected_part, expected_rows)) in emitted.into_iter().zip([
                (HistoryPartKind::Trend, 1_200usize),
                (HistoryPartKind::Composition, 1_100),
                (HistoryPartKind::Calendar, 750),
            ]) {
                match ev {
                    PipeEvent::HistoryPartLoaded {
                        query_seq,
                        for_overview,
                        part,
                        result: Ok(h),
                    } => {
                        assert_eq!(query_seq, 2);
                        assert!(!for_overview);
                        assert_eq!(part, expected_part);
                        assert_eq!(h.page.rows.len(), expected_rows);
                        assert_eq!(h.page.next_cursor, None);
                    }
                    other => panic!("unexpected pipe event: {other:?}"),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_with_seq(seq: u64) -> LiveSample {
        LiveSample {
            seq,
            start_ms: (seq as i64) * 1000,
            ts_ms: (seq as i64 + 1) * 1000,
            elapsed_ms: 1000,
            scope_rates: vec![],
            per_app_rates: vec![],
            per_network_rates: vec![],
        }
    }

    #[test]
    fn framing_enforces_4mib_limit_and_protocol_version() {
        assert!(matches!(
            parse_frame_length(0u32.to_le_bytes()),
            Err(DecodeError::FrameLength(_))
        ));
        assert!(matches!(
            parse_frame_length((MAX_FRAME_BYTES + 1).to_le_bytes()),
            Err(DecodeError::FrameLength(_))
        ));
        assert_eq!(
            parse_frame_length(MAX_FRAME_BYTES.to_le_bytes()).unwrap(),
            MAX_FRAME_BYTES as usize
        );

        let bad_ver = serde_json::to_vec(&ServerMessage::Response {
            protocol_version: PROTOCOL_VERSION + 1,
            request_id: 1,
            outcome: Outcome::Ok(Reply::Ack),
        })
        .unwrap();
        assert_eq!(
            decode_server_message(&bad_ver),
            Err(DecodeError::UnsupportedVersion(PROTOCOL_VERSION + 1))
        );

        let ok_msg = ServerMessage::Response {
            protocol_version: PROTOCOL_VERSION,
            request_id: 7,
            outcome: Outcome::Ok(Reply::Ack),
        };
        let bytes = serde_json::to_vec(&ok_msg).unwrap();
        assert_eq!(decode_server_message(&bytes).unwrap(), ok_msg);
    }

    #[test]
    fn live_seq_tracker_detects_gap_stale_and_invalidation() {
        let query = LiveSubscribe {
            traffic: TrafficFilter {
                scope: Scope::App,
                networks: NetworkSelection::AllEligible {},
                app_ids: vec![],
                direction: Direction::Total,
            },
            window_seconds: 120,
            include_per_app: false,
            include_per_network: false,
            overlay_proxy: false,
        };
        let accepted = LiveAccepted {
            subscription_id: 42,
            stream_epoch: "epoch-1".into(),
            next_seq: 10,
            sample_interval_ms: 1000,
            retained_from_ms: 1000,
            rule_revision: 3,
        };
        let mut tracker = LiveSeqTracker::from_accepted(&accepted, query);

        assert!(matches!(
            tracker.on_event(
                42,
                "epoch-1",
                LiveEvent::Bootstrap {
                    samples: vec![sample_with_seq(8), sample_with_seq(9)],
                    complete: true
                }
            ),
            SeqOutcome::BootstrapChunk { complete: true, .. }
        ));
        assert!(!tracker.bootstrapping);

        // Stale epoch / wrong subscription ignored
        assert_eq!(
            tracker.on_event(
                99,
                "epoch-1",
                LiveEvent::Frame {
                    sample: sample_with_seq(10)
                }
            ),
            SeqOutcome::IgnoreStale
        );
        // Exact next_seq accepted
        assert!(matches!(
            tracker.on_event(42, "epoch-1", LiveEvent::Frame { sample: sample_with_seq(10) }),
            SeqOutcome::Frame(s) if s.seq == 10
        ));
        // Duplicate seq ignored
        assert_eq!(
            tracker.on_event(
                42,
                "epoch-1",
                LiveEvent::Frame {
                    sample: sample_with_seq(10)
                }
            ),
            SeqOutcome::IgnoreStale
        );
        // Missing seq 11..=12 detected
        assert_eq!(
            tracker.on_event(
                42,
                "epoch-1",
                LiveEvent::Frame {
                    sample: sample_with_seq(13)
                }
            ),
            SeqOutcome::LocalGapDetected {
                first_missing: 11,
                last_missing: 12
            }
        );
        // Server SlowClient gap triggers resubscribe
        assert_eq!(
            tracker.on_event(
                42,
                "epoch-1",
                LiveEvent::Gap {
                    first_missing_seq: 14,
                    last_missing_seq: 20,
                    reason: GapReason::SlowClient
                }
            ),
            SeqOutcome::ServerGap {
                first_missing: 14,
                last_missing: 20,
                reason: GapReason::SlowClient,
                resubscribe: true
            }
        );
        // Invalidation updates rule_revision
        assert_eq!(
            tracker.on_event(42, "epoch-1", LiveEvent::Invalidated { rule_revision: 4 }),
            SeqOutcome::Invalidated { rule_revision: 4 }
        );
        assert_eq!(tracker.rule_revision, 4);
    }

    #[test]
    fn windows_exe_path_normalization_rejects_traversal_and_ads() {
        assert_eq!(
            normalize_windows_exe_path(r"\\?\C:\Program Files\NetFacet\netfacet-service.exe")
                .unwrap(),
            r"c:\program files\netfacet\netfacet-service.exe"
        );
        assert!(normalize_windows_exe_path(r"C:\Program Files\..\Temp\evil.exe").is_err());
        assert!(normalize_windows_exe_path(r"C:\Program Files\NetFacet\svc.exe:stream").is_err());
        assert!(normalize_windows_exe_path(r"relative\svc.exe").is_err());
    }

    #[test]
    fn live_bootstrap_chunks_and_temporal_gaps_keep_stream_sequence_intact() {
        let mut accepted = make_accepted(77, 10);
        accepted.stream_epoch = "epoch-2".into();
        let mut tracker =
            LiveSeqTracker::from_accepted(&accepted, make_live_query(Scope::App, 300));
        let bootstrap = |seqs: &[u64], complete| LiveEvent::Bootstrap {
            samples: seqs.iter().copied().map(sample_with_seq).collect(),
            complete,
        };
        assert_eq!(
            tracker.on_event(77, "epoch-1", bootstrap(&[5], true)),
            SeqOutcome::IgnoreStale
        );
        assert!(matches!(
            tracker.on_event(77, "epoch-2", bootstrap(&[6, 7], false)),
            SeqOutcome::BootstrapChunk { samples, complete: false } if samples.len() == 2
        ));
        assert_eq!(
            tracker.on_event(
                77,
                "epoch-2",
                LiveEvent::Frame {
                    sample: sample_with_seq(10)
                }
            ),
            SeqOutcome::IgnoreStale
        );
        assert!(matches!(
            tracker.on_event(77, "epoch-2", bootstrap(&[7, 9, 8, 10], true)),
            SeqOutcome::BootstrapChunk { samples, complete: true } if samples.len() == 1 && samples[0].seq == 9
        ));
        assert_eq!(
            tracker.on_event(77, "epoch-2", bootstrap(&[9], true)),
            SeqOutcome::IgnoreStale
        );

        for (seq, reason) in [(10, GapReason::Sleep), (11, GapReason::ClockChanged)] {
            assert!(matches!(
                tracker.on_event(
                    77,
                    "epoch-2",
                    LiveEvent::Gap {
                        first_missing_seq: seq,
                        last_missing_seq: seq,
                        reason
                    }
                ),
                SeqOutcome::ServerGap {
                    resubscribe: false,
                    ..
                }
            ));
            assert!(matches!(
                tracker.on_event(77, "epoch-2", LiveEvent::Frame { sample: sample_with_seq(seq) }),
                SeqOutcome::Frame(sample) if sample.seq == seq
            ));
        }
        assert_eq!(tracker.expected_next_seq, 12);
    }

    #[test]
    fn queued_live_events_keep_the_confirmed_query_and_stream_identity() {
        let mut original = make_live_query(Scope::App, 300);
        original.traffic.networks = NetworkSelection::Selected {
            ids: vec![7],
            include_unknown: false,
        };
        original.traffic.app_ids = vec![42];
        original.traffic.direction = Direction::Download;
        let mut sync = LiveSyncState::new(true, Some(original.clone()));
        sync.mark_subscribe_sent(10, original.clone());
        let mut accepted = make_accepted(77, 10);
        accepted.rule_revision = 9;
        let (queued, _) = sync.on_subscribe_response(10, Outcome::Ok(Reply::Live(accepted)));
        let bootstrap = sync
            .on_live_message(
                77,
                "epoch-1",
                LiveEvent::Bootstrap {
                    samples: vec![sample_with_seq(9)],
                    complete: true,
                },
            )
            .0
            .unwrap();
        let frame = sync
            .on_live_message(
                77,
                "epoch-1",
                LiveEvent::Frame {
                    sample: sample_with_seq(10),
                },
            )
            .0
            .unwrap();
        let mut newer = original.clone();
        newer.traffic.networks = NetworkSelection::Selected {
            ids: vec![8],
            include_unknown: true,
        };
        newer.window_seconds = 900;
        sync.set_desired(Some(newer));
        assert!(
            matches!(&queued[0], PipeEvent::LiveAccepted { accepted, query, .. }
            if *query == original && accepted.rule_revision == 9 && accepted.subscription_id == 77)
        );
        assert!(
            matches!(bootstrap, PipeEvent::LiveBootstrap { subscription_id: 77, ref stream_epoch, .. } if stream_epoch == "epoch-1")
        );
        assert!(
            matches!(frame, PipeEvent::LiveFrame { subscription_id: 77, ref stream_epoch, .. } if stream_epoch == "epoch-1")
        );
    }

    fn make_live_query(scope: Scope, window_seconds: u16) -> LiveSubscribe {
        LiveSubscribe {
            traffic: TrafficFilter {
                scope,
                networks: NetworkSelection::AllEligible {},
                app_ids: vec![],
                direction: Direction::Total,
            },
            window_seconds,
            include_per_app: false,
            include_per_network: false,
            overlay_proxy: false,
        }
    }

    fn make_accepted(sub_id: u64, next_seq: u64) -> LiveAccepted {
        LiveAccepted {
            subscription_id: sub_id,
            stream_epoch: "epoch-1".into(),
            next_seq,
            sample_interval_ms: 1000,
            retained_from_ms: 1000,
            rule_revision: 1,
        }
    }

    #[test]
    fn live_sync_coalesces_subscribe_prevents_conflict_and_unsubscribes_late_ack_when_hidden() {
        let q1 = make_live_query(Scope::App, 120);
        let q2 = make_live_query(Scope::Physical, 300);
        let q3 = make_live_query(Scope::Proxy, 60);

        // 1. Connect with queued desired_live: reconcile sends ONCE, never duplicates before ack.
        let mut sync = LiveSyncState::new(true, Some(q1.clone()));
        assert_eq!(
            sync.reconcile(),
            Some(LiveWireCommand::SendSubscribe(q1.clone()))
        );
        sync.mark_subscribe_sent(10, q1.clone());
        assert_eq!(
            sync.reconcile(),
            None,
            "must NOT send duplicate LiveSubscribe while Subscribing is in flight"
        );

        // 2. While q1 is Subscribing, user switches filter to q2 and then hides window BEFORE ack.
        assert_eq!(sync.set_desired(Some(q2.clone())), None);
        assert_eq!(sync.set_window_active(false), None);

        // 3. Late ack for q1 arrives while hidden -> MUST emit zero UI events & immediately unsubscribe!
        let (events, cmd) =
            sync.on_subscribe_response(10, Outcome::Ok(Reply::Live(make_accepted(77, 1))));
        assert!(
            events.is_empty(),
            "late ack while hidden must NOT emit LiveAccepted to UI"
        );
        assert_eq!(
            cmd,
            Some(LiveWireCommand::SendUnsubscribe {
                subscription_id: 77
            })
        );
        sync.mark_unsubscribe_sent(11, 77);

        // 4. Late live frame for sub 77 arriving before unsubscribe ack MUST be dropped, never pushed to UI.
        let (ev_late, cmd_late) = sync.on_live_message(
            77,
            "epoch-1",
            LiveEvent::Frame {
                sample: sample_with_seq(1),
            },
        );
        assert!(ev_late.is_none());
        assert!(cmd_late.is_none());

        // 5. Unsubscribe ack arrives while still hidden -> stays Idle.
        assert_eq!(sync.on_unsubscribe_response(11), None);
        assert!(matches!(sync.wire, LiveWireState::Idle));

        // 6. Window restores -> immediately subscribes directly to latest coalesced target q2!
        assert_eq!(
            sync.set_window_active(true),
            Some(LiveWireCommand::SendSubscribe(q2.clone()))
        );
        sync.mark_subscribe_sent(12, q2.clone());
        let (events_q2, cmd_q2) =
            sync.on_subscribe_response(12, Outcome::Ok(Reply::Live(make_accepted(78, 5))));
        assert_eq!(events_q2.len(), 1);
        assert!(matches!(events_q2[0], PipeEvent::LiveAccepted { .. }));
        assert!(cmd_q2.is_none());

        // 7. Filter change q2 -> q3 while Active unsubscribes first, then subscribes q3 after ack (zero Conflict).
        assert_eq!(
            sync.set_desired(Some(q3.clone())),
            Some(LiveWireCommand::SendUnsubscribe {
                subscription_id: 78
            })
        );
        sync.mark_unsubscribe_sent(13, 78);
        assert_eq!(
            sync.on_unsubscribe_response(13),
            Some(LiveWireCommand::SendSubscribe(q3))
        );
    }

    #[test]
    fn live_same_query_restore_requests_a_new_bootstrap_and_quarantines_old_events() {
        let query = make_live_query(Scope::App, 300);
        let mut sync = LiveSyncState::new(true, Some(query.clone()));
        sync.mark_subscribe_sent(1, query.clone());
        let (accepted_events, _) =
            sync.on_subscribe_response(1, Outcome::Ok(Reply::Live(make_accepted(77, 10))));
        assert_eq!(
            sync.request_resubscribe(),
            Some(LiveWireCommand::SendUnsubscribe {
                subscription_id: 77
            })
        );
        assert!(
            sync.on_live_message(
                77,
                "epoch-1",
                LiveEvent::Bootstrap {
                    samples: vec![sample_with_seq(9)],
                    complete: true
                }
            )
            .0
            .is_none()
        );

        #[cfg(windows)]
        {
            let queued = Mutex::new(VecDeque::from(accepted_events));
            queued.lock().unwrap().push_back(PipeEvent::Connecting);
            discard_queued_live_snapshot(&queued);
            assert!(matches!(
                queued.lock().unwrap().make_contiguous(),
                [PipeEvent::Connecting]
            ));
        }

        sync.mark_unsubscribe_sent(2, 77);
        assert_eq!(
            sync.on_unsubscribe_response(2),
            Some(LiveWireCommand::SendSubscribe(query.clone()))
        );
        sync.mark_subscribe_sent(3, query);
        let (events, _) =
            sync.on_subscribe_response(3, Outcome::Ok(Reply::Live(make_accepted(78, 11))));
        assert_eq!(events.len(), 1);
        assert!(
            sync.on_live_message(
                77,
                "epoch-1",
                LiveEvent::Bootstrap {
                    samples: vec![sample_with_seq(9)],
                    complete: true
                }
            )
            .0
            .is_none()
        );
        assert!(
            matches!(sync.on_live_message(78, "epoch-1", LiveEvent::Bootstrap { samples: vec![sample_with_seq(9), sample_with_seq(10)], complete: true }).0, Some(PipeEvent::LiveBootstrap { samples, complete: true, .. }) if samples.len() == 2)
        );
    }

    #[test]
    fn event_queue_overflow_emits_explicit_gap_and_triggers_rebootstrap() {
        let events = Arc::new(Mutex::new(VecDeque::new()));
        let wake = WakeSignal::new();

        // Fill queue to capacity 4 with LiveFrame seq 10..=13
        for seq in 10..=13 {
            let rep = push_event_with_limit(
                &events,
                &wake,
                PipeEvent::LiveFrame {
                    subscription_id: 1,
                    stream_epoch: "epoch-1".into(),
                    sample: sample_with_seq(seq),
                    scope: Scope::App,
                    overlay_proxy: false,
                },
                4,
            );
            assert!(!rep.dropped_live);
        }

        // 5th LiveFrame (seq 14) overflows -> drains live frames into ONE explicit LiveGap(10..=14)
        let rep = push_event_with_limit(
            &events,
            &wake,
            PipeEvent::LiveFrame {
                subscription_id: 1,
                stream_epoch: "epoch-1".into(),
                sample: sample_with_seq(14),
                scope: Scope::App,
                overlay_proxy: false,
            },
            4,
        );
        assert_eq!(
            rep,
            QueueOverflowReport {
                dropped_live: true,
                first_missing: Some(10),
                last_missing: Some(14),
            }
        );

        let drained: Vec<PipeEvent> = events.lock().unwrap().drain(..).collect();
        assert_eq!(drained.len(), 1, "must NOT leave spliced LiveFrames behind");
        match &drained[0] {
            PipeEvent::LiveGap {
                first_missing,
                last_missing,
                ..
            } => {
                assert_eq!(*first_missing, 10);
                assert_eq!(*last_missing, 14);
            }
            other => panic!("expected LiveGap, got {other:?}"),
        }

        // Feeding overflow report into Active LiveSyncState immediately unsubscribes & re-bootstraps.
        let q = make_live_query(Scope::App, 120);
        let mut sync = LiveSyncState::new(true, Some(q.clone()));
        sync.mark_subscribe_sent(1, q.clone());
        let _ = sync.on_subscribe_response(1, Outcome::Ok(Reply::Live(make_accepted(99, 10))));
        assert_eq!(
            sync.request_resubscribe(),
            Some(LiveWireCommand::SendUnsubscribe {
                subscription_id: 99
            })
        );
        sync.mark_unsubscribe_sent(2, 99);
        // Trailing frame seq 15 before unsubscribe ack is dropped (no spliced curve!)
        let (ev_after, _) = sync.on_live_message(
            99,
            "epoch-1",
            LiveEvent::Frame {
                sample: sample_with_seq(15),
            },
        );
        assert!(ev_after.is_none());
        assert_eq!(
            sync.on_unsubscribe_response(2),
            Some(LiveWireCommand::SendSubscribe(q))
        );

        // Control event overflow when queue has control + live frames preserves control events AND emits Gap!
        push_event_with_limit(&events, &wake, PipeEvent::Connecting, 3);
        push_event_with_limit(
            &events,
            &wake,
            PipeEvent::LiveFrame {
                subscription_id: 1,
                stream_epoch: "epoch-1".into(),
                sample: sample_with_seq(20),
                scope: Scope::App,
                overlay_proxy: false,
            },
            3,
        );
        push_event_with_limit(
            &events,
            &wake,
            PipeEvent::LiveFrame {
                subscription_id: 1,
                stream_epoch: "epoch-1".into(),
                sample: sample_with_seq(21),
                scope: Scope::App,
                overlay_proxy: false,
            },
            3,
        );
        let rep2 = push_event_with_limit(
            &events,
            &wake,
            PipeEvent::Disconnected {
                reason: DisconnectReason::IoError,
                detail: "test".into(),
            },
            3,
        );
        assert!(rep2.dropped_live);
        assert_eq!(rep2.first_missing, Some(20));
        assert_eq!(rep2.last_missing, Some(21));
        let drained2: Vec<PipeEvent> = events.lock().unwrap().drain(..).collect();
        assert!(drained2.iter().any(|e| matches!(e, PipeEvent::Connecting)));
        assert!(drained2.iter().any(|e| matches!(
            e,
            PipeEvent::LiveGap {
                first_missing: 20,
                last_missing: 21,
                ..
            }
        )));
        assert!(
            drained2
                .iter()
                .any(|e| matches!(e, PipeEvent::Disconnected { .. }))
        );
    }

    fn make_app_row(id: i64) -> AppRow {
        AppRow {
            key: RowKey::App(id),
            app: AppIdentity {
                id,
                display_name: format!("App {id}"),
                exe_path: None,
                msix_key: None,
                kind: AppKind::Desktop,
            },
            rule: EffectiveRule {
                rule_id: None,
                revision: 1,
                flags: RuleFlags::default(),
            },
            running_processes: 1,
            connections: 0,
            active_last_five_seconds: false,
            rate: None,
            rate_state: Availability::Complete,
            total: Amount {
                bytes: Bytes { rx: 1000, tx: 500 },
                availability: Availability::Complete,
                quality_flags: 0,
            },
            total_share: None,
            rank_share: None,
        }
    }

    fn make_apps_query() -> AppsQuery {
        AppsQuery {
            traffic: TrafficFilter {
                scope: Scope::App,
                networks: NetworkSelection::AllEligible {},
                app_ids: vec![],
                direction: Direction::Total,
            },
            segment: AppSegment::All,
            grouping: AppGrouping::App,
            states: AppStateFilter::default(),
            search: String::new(),
            totals_range: TimeRange {
                start_ms: 0,
                end_ms: 86_400_000,
            },
            sort: vec![],
            page: PageRequest {
                limit: 200,
                cursor: None,
            },
        }
    }

    fn make_history_query() -> HistoryQuery {
        HistoryQuery {
            traffic: TrafficFilter {
                scope: Scope::App,
                networks: NetworkSelection::AllEligible {},
                app_ids: vec![],
                direction: Direction::Total,
            },
            range: TimeRange {
                start_ms: 0,
                end_ms: 86_400_000 * 30,
            },
            daily_hours: None,
            source: DataSource::Captured,
            view: HistoryView::Trend,
            grain: Grain::Hour,
            group_by: GroupBy::App,
            week_start: WeekStart::Monday,
            top_n: None,
            sort: vec![],
            page: PageRequest {
                limit: 500,
                cursor: None,
            },
        }
    }

    fn make_history_result_page(
        query_id: &str,
        snapshot_id: &str,
        start_idx: usize,
        count: usize,
        next_cursor: Option<String>,
    ) -> HistoryResult {
        let rows = (start_idx..start_idx + count)
            .map(|i| HistoryRow {
                interval: TimeRange {
                    start_ms: (i as i64) * 3_600_000,
                    end_ms: (i as i64 + 1) * 3_600_000,
                },
                local_label: format!("2026-12-{:02} {:02}:00 +08:00", 1 + (i / 24) % 28, i % 24),
                utc_offset_minutes: 480,
                key: None,
                label: None,
                amount: Amount {
                    bytes: Bytes { rx: 100, tx: 50 },
                    availability: Availability::Complete,
                    quality_flags: 0,
                },
            })
            .collect();
        HistoryResult {
            query_id: query_id.into(),
            rule_revision: 1,
            time_zone: "China Standard Time".into(),
            effective_windows: vec![],
            resolved_grain: Grain::Hour,
            summary: HistorySummary {
                net: Amount {
                    bytes: Bytes {
                        rx: 120_000,
                        tx: 60_000,
                    },
                    availability: Availability::Complete,
                    quality_flags: 0,
                },
                captured: Amount {
                    bytes: Bytes {
                        rx: 120_000,
                        tx: 60_000,
                    },
                    availability: Availability::Complete,
                    quality_flags: 0,
                },
                srum: Amount {
                    bytes: Bytes::default(),
                    availability: Availability::NotApplicable,
                    quality_flags: 0,
                },
                excluded_bytes: Bytes::default(),
                hidden_bytes: Bytes::default(),
                covered_ms: 1_200 * 3_600_000,
                requested_ms: 1_200 * 3_600_000,
            },
            page: Page {
                snapshot_id: snapshot_id.into(),
                as_of_ms: 1_000_000,
                rows,
                next_cursor,
            },
        }
    }

    #[test]
    fn apps_paginator_fetches_over_200_rows_same_snapshot_and_rejects_expired_mismatch_stale() {
        // 450 rows across 3 pages (200 + 200 + 50)
        let mut acc = AppsPageAccumulator::new(1, make_apps_query());
        let p1 = Page {
            snapshot_id: "snap-a".into(),
            as_of_ms: 100,
            rows: (1..=200).map(make_app_row).collect(),
            next_cursor: Some("snap-a:200".into()),
        };
        let step1 = acc.on_page(p1, 1).unwrap();
        match step1 {
            AppsPageStep::NextPage(q) => assert_eq!(q.page.cursor.as_deref(), Some("snap-a:200")),
            other => panic!("expected NextPage, got {other:?}"),
        }

        let p2 = Page {
            snapshot_id: "snap-a".into(),
            as_of_ms: 100,
            rows: (201..=400).map(make_app_row).collect(),
            next_cursor: Some("snap-a:400".into()),
        };
        assert!(matches!(
            acc.on_page(p2, 1),
            Some(AppsPageStep::NextPage(_))
        ));

        let p3 = Page {
            snapshot_id: "snap-a".into(),
            as_of_ms: 100,
            rows: (401..=450).map(make_app_row).collect(),
            next_cursor: None,
        };
        match acc.on_page(p3, 1).unwrap() {
            AppsPageStep::Complete(full) => {
                assert_eq!(full.snapshot_id, "snap-a");
                assert_eq!(full.rows.len(), 450);
                assert_eq!(full.next_cursor, None);
            }
            other => panic!("expected Complete, got {other:?}"),
        }

        // Snapshot mismatch on page 2 MUST error instead of mixing snapshots
        let mut mismatch = AppsPageAccumulator::new(2, make_apps_query());
        let _ = mismatch.on_page(
            Page {
                snapshot_id: "snap-1".into(),
                as_of_ms: 1,
                rows: vec![make_app_row(1)],
                next_cursor: Some("snap-1:1".into()),
            },
            2,
        );
        let err = mismatch
            .on_page(
                Page {
                    snapshot_id: "snap-2".into(),
                    as_of_ms: 2,
                    rows: vec![make_app_row(2)],
                    next_cursor: None,
                },
                2,
            )
            .unwrap();
        assert!(matches!(
            err,
            AppsPageStep::Error(ApiError {
                code: ErrorCode::Conflict,
                ..
            })
        ));

        // Filter change (latest_query_seq moved from 3 to 4) MUST drop stale page immediately
        let mut stale = AppsPageAccumulator::new(3, make_apps_query());
        assert!(
            stale
                .on_page(
                    Page {
                        snapshot_id: "snap-3".into(),
                        as_of_ms: 1,
                        rows: vec![make_app_row(1)],
                        next_cursor: None,
                    },
                    4
                )
                .is_none()
        );

        // QueryExpired mid-pagination surfaces error
        let exp = stale
            .on_error(
                ApiError {
                    code: ErrorCode::QueryExpired,
                    message: "expired".into(),
                    native_code: None,
                    related_job_id: None,
                },
                3,
            )
            .unwrap();
        assert!(matches!(
            exp,
            AppsPageStep::Error(ApiError {
                code: ErrorCode::QueryExpired,
                ..
            })
        ));
    }

    #[test]
    fn history_paginator_fetches_over_500_rows_same_snapshot_and_rejects_stale_or_mismatch() {
        // 1,200 rows across 3 pages (500 + 500 + 200)
        let mut acc =
            HistoryPageAccumulator::new(10, false, HistoryPartKind::Trend, make_history_query());
        match acc
            .on_page(
                make_history_result_page("db-q1", "db-q1", 0, 500, Some("db-q1:500".into())),
                10,
            )
            .unwrap()
        {
            HistoryPageStep::NextPage(q) => assert_eq!(q.page.cursor.as_deref(), Some("db-q1:500")),
            other => panic!("expected NextPage, got {other:?}"),
        }
        assert!(matches!(
            acc.on_page(
                make_history_result_page("db-q1", "db-q1", 500, 500, Some("db-q1:1000".into())),
                10
            ),
            Some(HistoryPageStep::NextPage(_))
        ));
        match acc
            .on_page(
                make_history_result_page("db-q1", "db-q1", 1000, 200, None),
                10,
            )
            .unwrap()
        {
            HistoryPageStep::Complete(full) => {
                assert_eq!(full.query_id, "db-q1");
                assert_eq!(full.page.rows.len(), 1200);
                assert_eq!(full.page.next_cursor, None);
            }
            other => panic!("expected Complete, got {other:?}"),
        }

        // Snapshot/query_id mismatch on page 2 rejected
        let mut mis =
            HistoryPageAccumulator::new(11, false, HistoryPartKind::Trend, make_history_query());
        let _ = mis.on_page(
            make_history_result_page("db-q1", "db-q1", 0, 10, Some("db-q1:10".into())),
            11,
        );
        assert!(matches!(
            mis.on_page(make_history_result_page("db-q2", "db-q2", 10, 10, None), 11),
            Some(HistoryPageStep::Error(ApiError {
                code: ErrorCode::Conflict,
                ..
            }))
        ));

        // Stale query_seq dropped
        let mut stale =
            HistoryPageAccumulator::new(12, false, HistoryPartKind::Trend, make_history_query());
        assert!(
            stale
                .on_page(make_history_result_page("db-q3", "db-q3", 0, 5, None), 13)
                .is_none()
        );

        // Bounded max_pages prevents runaway continuation
        let mut bounded = HistoryPageAccumulator::with_max_pages(
            14,
            false,
            HistoryPartKind::Trend,
            make_history_query(),
            2,
        );
        assert!(matches!(
            bounded.on_page(
                make_history_result_page("db-q4", "db-q4", 0, 5, Some("db-q4:5".into())),
                14
            ),
            Some(HistoryPageStep::NextPage(_))
        ));
        assert!(matches!(
            bounded.on_page(
                make_history_result_page("db-q4", "db-q4", 5, 5, Some("db-q4:10".into())),
                14
            ),
            Some(HistoryPageStep::Error(ApiError {
                code: ErrorCode::ResponseTooLarge,
                ..
            }))
        ));
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum WireTraceItem {
        History {
            view: HistoryView,
            end_ms: i64,
            offset: usize,
            query_id: String,
        },
        Apps {
            totals_end_ms: i64,
            offset: usize,
            snapshot_id: String,
        },
    }

    struct ActiveHistoryLease {
        fingerprint: String,
        total_rows: usize,
        limit: usize,
    }

    fn view_tag(view: HistoryView) -> u8 {
        match view {
            HistoryView::Trend => 1,
            HistoryView::Composition => 2,
            HistoryView::Calendar => 3,
            _ => 4,
        }
    }

    struct SimulatedTwoLeaseServer {
        max_leases: usize,
        next_history_id: u64,
        next_apps_id: u64,
        active_leases: HashMap<String, ActiveHistoryLease>,
        apps_pages: HashMap<String, (String, usize)>,
        peak_active_leases: usize,
        busy_errors: usize,
        history_rows_by_view: HashMap<(u8, i64), usize>,
        apps_rows_by_end_ms: HashMap<i64, usize>,
        expire_next_history_continuation: bool,
        fail_next_history_first_page: Option<ErrorCode>,
        wire_trace: Vec<WireTraceItem>,
    }

    impl SimulatedTwoLeaseServer {
        fn new(max_leases: usize) -> Self {
            Self {
                max_leases,
                next_history_id: 1,
                next_apps_id: 1,
                active_leases: HashMap::new(),
                apps_pages: HashMap::new(),
                peak_active_leases: 0,
                busy_errors: 0,
                history_rows_by_view: HashMap::new(),
                apps_rows_by_end_ms: HashMap::new(),
                expire_next_history_continuation: false,
                fail_next_history_first_page: None,
                wire_trace: Vec::new(),
            }
        }

        fn set_history_rows(&mut self, view: HistoryView, end_ms: i64, rows: usize) {
            self.history_rows_by_view
                .insert((view_tag(view), end_ms), rows);
        }

        fn set_apps_rows(&mut self, totals_end_ms: i64, rows: usize) {
            self.apps_rows_by_end_ms.insert(totals_end_ms, rows);
        }

        fn handle(&mut self, req: Request) -> Outcome {
            match req {
                Request::PaginationRelease { target } => {
                    match target {
                        PaginationTarget::History { query_id } => {
                            self.active_leases.remove(&query_id);
                        }
                        PaginationTarget::Memory { snapshot_id } => {
                            self.apps_pages.remove(&snapshot_id);
                        }
                    }
                    Outcome::Ok(Reply::Ack)
                }
                Request::HistoryQuery(hq) => {
                    let mut fp_query = hq.clone();
                    fp_query.page.cursor = None;
                    let fp = serde_json::to_string(&fp_query).unwrap();
                    let limit = usize::from(hq.page.limit);

                    if let Some(cursor) = hq.page.cursor {
                        let (qid, off_str) = cursor.rsplit_once(':').unwrap();
                        let offset: usize = off_str.parse().unwrap();
                        if self.expire_next_history_continuation {
                            self.expire_next_history_continuation = false;
                            self.active_leases.remove(qid);
                            return Outcome::Error(ApiError {
                                code: ErrorCode::QueryExpired,
                                message: "query snapshot expired".into(),
                                native_code: None,
                                related_job_id: None,
                            });
                        }
                        let Some(lease) = self.active_leases.get(qid) else {
                            return Outcome::Error(ApiError {
                                code: ErrorCode::QueryExpired,
                                message: "snapshot not found".into(),
                                native_code: None,
                                related_job_id: None,
                            });
                        };
                        if lease.fingerprint != fp || lease.limit != limit {
                            return Outcome::Error(ApiError {
                                code: ErrorCode::InvalidArgument,
                                message: "cursor fingerprint mismatch".into(),
                                native_code: None,
                                related_job_id: None,
                            });
                        }
                        let total_rows = lease.total_rows;
                        let end = (offset + limit).min(total_rows);
                        let next_cursor = (end < total_rows).then(|| format!("{qid}:{end}"));
                        self.wire_trace.push(WireTraceItem::History {
                            view: hq.view,
                            end_ms: hq.range.end_ms,
                            offset,
                            query_id: qid.to_string(),
                        });
                        if next_cursor.is_none() {
                            self.active_leases.remove(qid);
                        }
                        return Outcome::Ok(Reply::History(make_history_result_page(
                            qid,
                            qid,
                            offset,
                            end - offset,
                            next_cursor,
                        )));
                    }

                    if let Some(code) = self.fail_next_history_first_page.take() {
                        return Outcome::Error(ApiError {
                            code,
                            message: format!("injected failure {code:?}"),
                            native_code: None,
                            related_job_id: None,
                        });
                    }

                    if self.active_leases.len() >= self.max_leases {
                        self.busy_errors += 1;
                        return Outcome::Error(ApiError {
                            code: ErrorCode::Busy,
                            message: "max 2 active history readers".into(),
                            native_code: None,
                            related_job_id: None,
                        });
                    }

                    let qid = format!("srv-h{}", self.next_history_id);
                    self.next_history_id += 1;
                    let total_rows = *self
                        .history_rows_by_view
                        .get(&(view_tag(hq.view), hq.range.end_ms))
                        .unwrap_or(&600);
                    let end = limit.min(total_rows);
                    let next_cursor = (end < total_rows).then(|| format!("{qid}:{end}"));

                    // Match real `query_loop`: lease is briefly held, and immediately cancelled
                    // before reply if `next_cursor.is_none()`.
                    self.active_leases.insert(
                        qid.clone(),
                        ActiveHistoryLease {
                            fingerprint: fp,
                            total_rows,
                            limit,
                        },
                    );
                    self.peak_active_leases = self.peak_active_leases.max(self.active_leases.len());
                    self.wire_trace.push(WireTraceItem::History {
                        view: hq.view,
                        end_ms: hq.range.end_ms,
                        offset: 0,
                        query_id: qid.clone(),
                    });
                    if next_cursor.is_none() {
                        self.active_leases.remove(&qid);
                    }
                    Outcome::Ok(Reply::History(make_history_result_page(
                        &qid,
                        &qid,
                        0,
                        end,
                        next_cursor,
                    )))
                }
                Request::AppsList(aq) => {
                    let mut fp_q = aq.clone();
                    fp_q.page.cursor = None;
                    let fp = serde_json::to_string(&fp_q).unwrap();
                    let limit = usize::from(aq.page.limit);

                    if let Some(cursor) = aq.page.cursor {
                        let (sid, off_str) = cursor.rsplit_once(':').unwrap();
                        let offset: usize = off_str.parse().unwrap();
                        let Some((expected_fp, total_rows)) = self.apps_pages.get(sid) else {
                            return Outcome::Error(ApiError {
                                code: ErrorCode::QueryExpired,
                                message: "apps snapshot expired".into(),
                                native_code: None,
                                related_job_id: None,
                            });
                        };
                        assert_eq!(expected_fp, &fp);
                        let end = (offset + limit).min(*total_rows);
                        let next_cursor = (end < *total_rows).then(|| format!("{sid}:{end}"));
                        self.wire_trace.push(WireTraceItem::Apps {
                            totals_end_ms: aq.totals_range.end_ms,
                            offset,
                            snapshot_id: sid.to_string(),
                        });
                        if next_cursor.is_none() {
                            self.apps_pages.remove(sid);
                        }
                        return Outcome::Ok(Reply::Apps(Page {
                            snapshot_id: sid.to_string(),
                            as_of_ms: 100,
                            rows: ((offset + 1)..=end)
                                .map(|i| make_app_row(i as i64))
                                .collect(),
                            next_cursor,
                        }));
                    }

                    // Page 1 borrows 1 history reader lease internally and releases it immediately.
                    if self.active_leases.len() >= self.max_leases {
                        self.busy_errors += 1;
                        return Outcome::Error(ApiError {
                            code: ErrorCode::Busy,
                            message: "apps.list internal history borrow hit reader cap".into(),
                            native_code: None,
                            related_job_id: None,
                        });
                    }
                    self.peak_active_leases =
                        self.peak_active_leases.max(self.active_leases.len() + 1);

                    if self.apps_pages.len() >= 2 {
                        self.busy_errors += 1;
                        return Outcome::Error(ApiError {
                            code: ErrorCode::Busy,
                            message: "Two memory snapshots already active".into(),
                            native_code: None,
                            related_job_id: None,
                        });
                    }
                    let sid = format!("srv-a{}", self.next_apps_id);
                    self.next_apps_id += 1;
                    let total_rows = *self
                        .apps_rows_by_end_ms
                        .get(&aq.totals_range.end_ms)
                        .unwrap_or(&450);
                    let end = limit.min(total_rows);
                    let next_cursor = (end < total_rows).then(|| format!("{sid}:{end}"));
                    if next_cursor.is_some() {
                        self.apps_pages.insert(sid.clone(), (fp, total_rows));
                    }
                    self.wire_trace.push(WireTraceItem::Apps {
                        totals_end_ms: aq.totals_range.end_ms,
                        offset: 0,
                        snapshot_id: sid.clone(),
                    });
                    Outcome::Ok(Reply::Apps(Page {
                        snapshot_id: sid,
                        as_of_ms: 100,
                        rows: (1..=end).map(|i| make_app_row(i as i64)).collect(),
                        next_cursor,
                    }))
                }
                other => panic!("unexpected request: {other:?}"),
            }
        }
    }

    fn make_history_query_for(view: HistoryView, end_ms: i64, limit: u16) -> HistoryQuery {
        let mut q = make_history_query();
        q.view = view;
        q.range.end_ms = end_ms;
        q.page.limit = limit;
        q
    }

    fn make_apps_query_for(totals_end_ms: i64, limit: u16) -> AppsQuery {
        let mut q = make_apps_query();
        q.totals_range.end_ms = totals_end_ms;
        q.page.limit = limit;
        q
    }

    fn drive_scheduler_step(
        sched: &mut QueryScheduler,
        server: &mut SimulatedTwoLeaseServer,
        next_req_id: &mut u64,
        pending_req: &mut Option<(u64, Request)>,
        events: &mut Vec<PipeEvent>,
    ) -> bool {
        let Some((rid, req)) = pending_req.take() else {
            return false;
        };
        let outcome = server.handle(req);
        let (evs, next) = sched.on_response(rid, outcome);
        events.extend(evs);
        if let Some(next_req) = next {
            let id = *next_req_id;
            *next_req_id += 1;
            sched.mark_sent(id);
            *pending_req = Some((id, next_req));
        }
        true
    }

    #[test]
    fn query_scheduler_releases_each_superseded_apps_snapshot_before_the_replacement() {
        let mut server = SimulatedTwoLeaseServer::new(2);
        let mut sched = QueryScheduler::new();
        sched.set_service_version("0.1.2");
        sched.enqueue_apps(1, make_apps_query_for(1_000, 200));
        let mut next = sched.pump_next().unwrap();

        for seq in 1..=5 {
            let request_id = seq * 2;
            sched.mark_sent(request_id);
            sched.enqueue_apps(seq + 1, make_apps_query_for((seq as i64 + 1) * 1_000, 200));
            let (events, release) = sched.on_response(request_id, server.handle(next));
            assert!(events.is_empty());
            let release = release.unwrap();
            assert_eq!(
                release,
                Request::PaginationRelease {
                    target: PaginationTarget::Memory {
                        snapshot_id: format!("srv-a{seq}")
                    },
                }
            );
            sched.mark_sent(request_id + 1);
            assert!(sched.pump_next().is_none());
            let (events, replacement) = sched.on_response(request_id + 1, server.handle(release));
            assert!(events.is_empty());
            assert!(server.apps_pages.is_empty());
            next = replacement.unwrap();
        }

        server.set_apps_rows(6_000, 200);
        sched.mark_sent(12);
        let (events, next) = sched.on_response(12, server.handle(next));
        assert!(
            matches!(events.as_slice(), [PipeEvent::AppsLoaded { query_seq: 6, result: Ok(page) }]
            if page.rows.len() == 200 && page.next_cursor.is_none())
        );
        assert!(next.is_none());
        assert!(server.apps_pages.is_empty());
        assert_eq!(server.busy_errors, 0);
    }

    #[test]
    fn query_scheduler_legacy_service_skips_release_for_stale_and_truncated_apps() {
        let mut server = SimulatedTwoLeaseServer::new(2);
        let mut sched = QueryScheduler::with_max_pages(1);
        sched.set_service_version("0.1.1");
        sched.enqueue_apps(1, make_apps_query_for(1_000, 200));
        let first = sched.pump_next().unwrap();
        sched.mark_sent(1);
        sched.enqueue_apps(2, make_apps_query_for(2_000, 200));
        let (events, next) = sched.on_response(1, server.handle(first));
        assert!(events.is_empty());
        let next = next.unwrap();
        assert!(matches!(&next, Request::AppsList(query) if query.page.cursor.is_none()));

        sched.mark_sent(2);
        let (events, next) = sched.on_response(2, server.handle(next));
        assert!(matches!(events.as_slice(), [
            PipeEvent::AppsLoaded { query_seq: 2, result: Ok(page) },
            PipeEvent::PageLimitReached { query_seq: 2, kind: PageKind::Apps, retained_rows: 200 },
        ] if page.rows.len() == 200 && page.next_cursor.is_none()));
        assert!(next.is_none());
    }

    #[test]
    fn query_scheduler_keeps_the_connection_prefix_and_reports_only_actual_truncation() {
        for total in [6_400, 6_401] {
            let mut sched = QueryScheduler::new();
            sched.set_service_version("0.1.2");
            sched.enqueue_connections(
                13,
                ConnectionsQuery {
                    app_ids: vec![],
                    networks: NetworkSelection::AllEligible {},
                    transport: None,
                    states: vec![],
                    search: String::new(),
                    sort: vec![],
                    page: PageRequest {
                        limit: 200,
                        cursor: None,
                    },
                },
            );

            let mut request = sched.pump_next().unwrap();
            for page in 0..MAX_PAGINATION_PAGES {
                let Request::ConnectionsLive(query) = request else {
                    panic!("expected a connection page")
                };
                let offset = page * 200;
                let end = offset + 200;
                assert_eq!(
                    query.page.cursor,
                    (offset > 0).then(|| format!("conn:{offset}"))
                );
                let rows = (offset..end)
                    .map(|index| ConnectionRow {
                        connection_id: index as u64 + 1,
                        app_id: None,
                        process: None,
                        transport: Transport::Tcp,
                        local: Endpoint {
                            address: "127.0.0.1".into(),
                            port: 80,
                        },
                        remote: Endpoint {
                            address: "127.0.0.1".into(),
                            port: 8000,
                        },
                        state: ConnectionState::Established,
                        adapter_id: None,
                        profile_id: None,
                        observed_from_ms: 0,
                        total: Amount {
                            bytes: Bytes::default(),
                            availability: Availability::Complete,
                            quality_flags: 0,
                        },
                        host_label: None,
                    })
                    .collect();
                let request_id = page as u64 + 1;
                sched.mark_sent(request_id);
                let (events, next) = sched.on_response(
                    request_id,
                    Outcome::Ok(Reply::Connections(Page {
                        snapshot_id: "conn".into(),
                        as_of_ms: 100,
                        rows,
                        next_cursor: (end < total).then(|| format!("conn:{end}")),
                    })),
                );
                if page + 1 < MAX_PAGINATION_PAGES {
                    assert!(events.is_empty());
                    request = next.unwrap();
                    continue;
                }

                let [
                    PipeEvent::ConnectionsLoaded {
                        query_seq: 13,
                        result: Ok(page),
                    },
                    after_load @ ..,
                ] = events.as_slice()
                else {
                    panic!("expected a loaded prefix")
                };
                assert!(page.next_cursor.is_none());
                assert!(page.rows.iter().map(|row| row.connection_id).eq(1..=6_400));
                if total == 6_400 {
                    assert!(after_load.is_empty());
                    assert!(next.is_none());
                } else {
                    assert!(matches!(
                        after_load,
                        [PipeEvent::PageLimitReached {
                            query_seq: 13,
                            kind: PageKind::Connections,
                            retained_rows: 6_400,
                        }]
                    ));
                    assert_eq!(
                        next,
                        Some(Request::PaginationRelease {
                            target: PaginationTarget::Memory {
                                snapshot_id: "conn".into()
                            },
                        })
                    );
                }
                break;
            }
        }
    }

    #[test]
    fn query_scheduler_serializes_multipage_bundle_overview_and_apps_within_two_leases() {
        let mut server = SimulatedTwoLeaseServer::new(2);
        server.set_history_rows(HistoryView::Trend, 30_000, 1_200);
        server.set_history_rows(HistoryView::Composition, 30_000, 1_100);
        server.set_history_rows(HistoryView::Calendar, 30_000, 750);
        server.set_history_rows(HistoryView::Trend, 7_000, 650); // Overview (>500 rows, limit 200 -> 4 pages)
        server.set_apps_rows(86_400_000, 450); // Apps (limit 200 -> 3 pages)

        let mut sched = QueryScheduler::new();
        sched.enqueue_apps(1, make_apps_query_for(86_400_000, 200));
        sched.enqueue_history_bundle(
            10,
            true,
            make_history_query_for(HistoryView::Trend, 7_000, 200),
            None,
            None,
        );
        sched.enqueue_history_bundle(
            100,
            false,
            make_history_query_for(HistoryView::Trend, 30_000, 500),
            Some(make_history_query_for(
                HistoryView::Composition,
                30_000,
                500,
            )),
            Some(make_history_query_for(HistoryView::Calendar, 30_000, 500)),
        );

        let mut next_req_id = 1u64;
        let first = sched.pump_next().expect("initial request");
        sched.mark_sent(next_req_id);
        let mut in_flight = Some((next_req_id, first));
        next_req_id += 1;

        let mut events = Vec::new();
        while drive_scheduler_step(
            &mut sched,
            &mut server,
            &mut next_req_id,
            &mut in_flight,
            &mut events,
        ) {}

        assert_eq!(server.busy_errors, 0, "must never trigger Busy");
        assert!(
            server.peak_active_leases <= 1,
            "single connection should hold at most 1 lease, saw {}",
            server.peak_active_leases
        );
        assert!(
            server.active_leases.is_empty(),
            "all reader leases must be released on final page"
        );

        // Verify strict same-snapshot sequential pagination order:
        // Apps (0, 200, 400) -> Overview Trend (0, 200, 400, 600)
        // -> History Trend (0, 500, 1000) -> Composition (0, 500, 1000) -> Calendar (0, 500)
        let offsets: Vec<(&str, usize)> = server
            .wire_trace
            .iter()
            .map(|item| match item {
                WireTraceItem::Apps { offset, .. } => ("apps", *offset),
                WireTraceItem::History {
                    view,
                    end_ms: 7_000,
                    offset,
                    ..
                } => {
                    assert_eq!(*view, HistoryView::Trend);
                    ("overview", *offset)
                }
                WireTraceItem::History { view, offset, .. } => match view {
                    HistoryView::Trend => ("hist-trend", *offset),
                    HistoryView::Composition => ("hist-comp", *offset),
                    HistoryView::Calendar => ("hist-cal", *offset),
                    _ => unreachable!(),
                },
            })
            .collect();
        assert_eq!(
            offsets,
            vec![
                ("apps", 0),
                ("apps", 200),
                ("apps", 400),
                ("overview", 0),
                ("overview", 200),
                ("overview", 400),
                ("overview", 600),
                ("hist-trend", 0),
                ("hist-trend", 500),
                ("hist-trend", 1000),
                ("hist-comp", 0),
                ("hist-comp", 500),
                ("hist-comp", 1000),
                ("hist-cal", 0),
                ("hist-cal", 500),
            ]
        );

        // Verify all 5 complete UI events emitted with exact row counts
        assert_eq!(events.len(), 5);
        assert!(matches!(
            &events[0],
            PipeEvent::AppsLoaded { query_seq: 1, result: Ok(p) } if p.rows.len() == 450 && p.next_cursor.is_none()
        ));
        assert!(matches!(
            &events[1],
            PipeEvent::HistoryPartLoaded { query_seq: 10, for_overview: true, part: HistoryPartKind::Trend, result: Ok(h) }
                if h.page.rows.len() == 650 && h.page.next_cursor.is_none()
        ));
        assert!(matches!(
            &events[2],
            PipeEvent::HistoryPartLoaded { query_seq: 100, for_overview: false, part: HistoryPartKind::Trend, result: Ok(h) }
                if h.page.rows.len() == 1_200 && h.page.next_cursor.is_none()
        ));
        assert!(matches!(
            &events[3],
            PipeEvent::HistoryPartLoaded { query_seq: 100, for_overview: false, part: HistoryPartKind::Composition, result: Ok(h) }
                if h.page.rows.len() == 1_100 && h.page.next_cursor.is_none()
        ));
        assert!(matches!(
            &events[4],
            PipeEvent::HistoryPartLoaded { query_seq: 100, for_overview: false, part: HistoryPartKind::Calendar, result: Ok(h) }
                if h.page.rows.len() == 750 && h.page.next_cursor.is_none()
        ));
    }

    #[test]
    fn query_scheduler_coalesces_rapid_filters_and_releases_stale_lease_without_publishing() {
        let mut server = SimulatedTwoLeaseServer::new(2);
        // Stale seq=1 History Trend has 3 pages (1200 rows)
        server.set_history_rows(HistoryView::Trend, 10_000, 1_200);
        server.set_history_rows(HistoryView::Composition, 10_000, 800);
        server.set_history_rows(HistoryView::Calendar, 10_000, 600);
        // Latest seq=5 History bundle (all 3 parts > 500 rows)
        server.set_history_rows(HistoryView::Trend, 50_000, 1_100);
        server.set_history_rows(HistoryView::Composition, 50_000, 900);
        server.set_history_rows(HistoryView::Calendar, 50_000, 650);
        // Latest Overview seq=11
        server.set_history_rows(HistoryView::Trend, 11_000, 550);
        // Latest Apps seq=21
        server.set_apps_rows(21_000, 420);

        let mut sched = QueryScheduler::new();
        sched.set_service_version("0.1.2");
        sched.enqueue_history_bundle(
            1,
            false,
            make_history_query_for(HistoryView::Trend, 10_000, 500),
            Some(make_history_query_for(
                HistoryView::Composition,
                10_000,
                500,
            )),
            Some(make_history_query_for(HistoryView::Calendar, 10_000, 500)),
        );

        let mut next_req_id = 1u64;
        let first = sched.pump_next().unwrap();
        sched.mark_sent(next_req_id);
        let mut in_flight = Some((next_req_id, first));
        next_req_id += 1;
        let mut events = Vec::new();

        // Execute page 1 of seq=1 Trend (server now holds 1 pinned lease!)
        assert!(drive_scheduler_step(
            &mut sched,
            &mut server,
            &mut next_req_id,
            &mut in_flight,
            &mut events
        ));
        assert_eq!(server.active_leases.len(), 1);
        assert!(events.is_empty());

        // Rapid burst of filter switches across History (2..=5), Overview (10..=11), Apps (20..=21)
        for seq in 2..=5u64 {
            let end_ms = (seq as i64) * 10_000;
            sched.enqueue_history_bundle(
                seq,
                false,
                make_history_query_for(HistoryView::Trend, end_ms, 500),
                Some(make_history_query_for(
                    HistoryView::Composition,
                    end_ms,
                    500,
                )),
                Some(make_history_query_for(HistoryView::Calendar, end_ms, 500)),
            );
        }
        for seq in 10..=11u64 {
            sched.enqueue_history_bundle(
                seq,
                true,
                make_history_query_for(HistoryView::Trend, (seq as i64) * 1_000, 200),
                None,
                None,
            );
        }
        for seq in 20..=21u64 {
            sched.enqueue_apps(seq, make_apps_query_for((seq as i64) * 1_000, 200));
        }

        // Bounded O(1) pending slots: exactly 3 (Apps, Overview, History), never unbounded!
        assert_eq!(sched.pending_slot_count(), 3);
        assert!(
            sched.pump_next().is_none(),
            "the already in-flight page must finish before dispatching a replacement"
        );

        // Drive to idle
        while drive_scheduler_step(
            &mut sched,
            &mut server,
            &mut next_req_id,
            &mut in_flight,
            &mut events,
        ) {}

        assert_eq!(server.busy_errors, 0);
        assert!(server.peak_active_leases <= 1);
        assert!(
            server.active_leases.is_empty(),
            "the stale seq=1 snapshot must be explicitly released"
        );

        // Seq=1 Trend stopped after its in-flight continuation. No Composition/Calendar of
        // seq=1 and NO coalesced seq=2/3/4, Overview 10, or Apps 20 ever touched the wire!
        let stale_trend_pages: Vec<usize> = server
            .wire_trace
            .iter()
            .filter_map(|item| match item {
                WireTraceItem::History {
                    view: HistoryView::Trend,
                    end_ms: 10_000,
                    offset,
                    ..
                } => Some(*offset),
                _ => None,
            })
            .collect();
        assert_eq!(stale_trend_pages, vec![0, 500]);
        assert!(
            !server.wire_trace.iter().any(|item| matches!(
                item,
                WireTraceItem::History {
                    view: HistoryView::Composition | HistoryView::Calendar,
                    end_ms: 10_000,
                    ..
                } | WireTraceItem::History {
                    end_ms: 20_000 | 30_000 | 40_000,
                    ..
                } | WireTraceItem::Apps {
                    totals_end_ms: 20_000,
                    ..
                }
            )),
            "stale unstarted bundle parts and coalesced intermediate filters must never be sent"
        );
        // Overview seq=10 was coalesced away, so just the two in-flight Trend pages used 10,000.
        assert_eq!(
            server
                .wire_trace
                .iter()
                .filter(|item| matches!(item, WireTraceItem::History { end_ms: 10_000, .. }))
                .count(),
            2
        );

        // Verify ZERO stale events emitted; ONLY Apps 21, Overview 11, History 5 (3 parts)!
        assert_eq!(events.len(), 5);
        assert!(events.iter().any(|e| matches!(
            e,
            PipeEvent::AppsLoaded { query_seq: 21, result: Ok(p) } if p.rows.len() == 420
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            PipeEvent::HistoryPartLoaded { query_seq: 11, for_overview: true, part: HistoryPartKind::Trend, result: Ok(h) } if h.page.rows.len() == 550
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            PipeEvent::HistoryPartLoaded { query_seq: 5, for_overview: false, part: HistoryPartKind::Trend, result: Ok(h) } if h.page.rows.len() == 1_100
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            PipeEvent::HistoryPartLoaded { query_seq: 5, for_overview: false, part: HistoryPartKind::Composition, result: Ok(h) } if h.page.rows.len() == 900
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            PipeEvent::HistoryPartLoaded { query_seq: 5, for_overview: false, part: HistoryPartKind::Calendar, result: Ok(h) } if h.page.rows.len() == 650
        )));
    }

    #[test]
    fn query_scheduler_recovers_from_query_expired_page_limit_and_errors_to_run_latest() {
        // 1. Mid-pagination QueryExpired on History seq=1 Trend aborts seq=1 Composition/Calendar
        //    and immediately proceeds to queued Overview seq=2.
        let mut server = SimulatedTwoLeaseServer::new(2);
        server.set_history_rows(HistoryView::Trend, 10_000, 1_200);
        server.set_history_rows(HistoryView::Trend, 20_000, 350);
        let mut sched = QueryScheduler::with_max_pages(2);
        sched.enqueue_history_bundle(
            1,
            false,
            make_history_query_for(HistoryView::Trend, 10_000, 500),
            Some(make_history_query_for(
                HistoryView::Composition,
                10_000,
                500,
            )),
            Some(make_history_query_for(HistoryView::Calendar, 10_000, 500)),
        );
        let first = sched.pump_next().unwrap();
        let mut next_req_id = 1u64;
        sched.mark_sent(next_req_id);
        let mut in_flight = Some((next_req_id, first));
        next_req_id += 1;
        let mut events = Vec::new();

        // Page 1 of seq=1 Trend succeeds; inject QueryExpired on page 2 and queue Overview seq=2
        assert!(drive_scheduler_step(
            &mut sched,
            &mut server,
            &mut next_req_id,
            &mut in_flight,
            &mut events
        ));
        server.expire_next_history_continuation = true;
        sched.enqueue_history_bundle(
            2,
            true,
            make_history_query_for(HistoryView::Trend, 20_000, 200),
            None,
            None,
        );
        while drive_scheduler_step(
            &mut sched,
            &mut server,
            &mut next_req_id,
            &mut in_flight,
            &mut events,
        ) {}

        assert_eq!(server.busy_errors, 0);
        assert!(server.active_leases.is_empty());
        assert_eq!(events.len(), 2);
        assert!(matches!(
            &events[0],
            PipeEvent::HistoryPartLoaded {
                query_seq: 1,
                for_overview: false,
                part: HistoryPartKind::Trend,
                result: Err(ApiError {
                    code: ErrorCode::QueryExpired,
                    ..
                }),
            }
        ));
        assert!(matches!(
            &events[1],
            PipeEvent::HistoryPartLoaded {
                query_seq: 2,
                for_overview: true,
                part: HistoryPartKind::Trend,
                result: Ok(h),
            } if h.page.rows.len() == 350
        ));
        // Composition/Calendar of failed seq=1 were aborted and never sent
        assert!(!server.wire_trace.iter().any(|item| matches!(
            item,
            WireTraceItem::History {
                view: HistoryView::Composition | HistoryView::Calendar,
                ..
            }
        )));

        // 2. Page cap exceeded (max_pages=2 on 5-page Trend seq=3) emits ResponseTooLarge,
        //    aborts remaining parts, and immediately serves subsequent History seq=4 (2 pages).
        let mut server2 = SimulatedTwoLeaseServer::new(2);
        server2.set_history_rows(HistoryView::Trend, 30_000, 2_500); // 5 pages > max_pages=2
        server2.set_history_rows(HistoryView::Trend, 40_000, 900); // 2 pages <= max_pages=2
        server2.set_history_rows(HistoryView::Composition, 40_000, 700); // 2 pages

        let mut sched2 = QueryScheduler::with_max_pages(2);
        sched2.set_service_version("0.1.2");
        sched2.enqueue_history_bundle(
            3,
            false,
            make_history_query_for(HistoryView::Trend, 30_000, 500),
            Some(make_history_query_for(
                HistoryView::Composition,
                30_000,
                500,
            )),
            None,
        );
        let first2 = sched2.pump_next().unwrap();
        let mut rid2 = 1u64;
        sched2.mark_sent(rid2);
        let mut inflight2 = Some((rid2, first2));
        rid2 += 1;
        let mut events2 = Vec::new();
        while drive_scheduler_step(
            &mut sched2,
            &mut server2,
            &mut rid2,
            &mut inflight2,
            &mut events2,
        ) {}
        assert_eq!(events2.len(), 1);
        assert!(server2.active_leases.is_empty());
        assert!(matches!(
            &events2[0],
            PipeEvent::HistoryPartLoaded {
                query_seq: 3,
                part: HistoryPartKind::Trend,
                result: Err(ApiError {
                    code: ErrorCode::ResponseTooLarge,
                    ..
                }),
                ..
            }
        ));

        // Latest History seq=4 succeeds immediately without Busy despite seq=3 hitting page cap
        sched2.enqueue_history_bundle(
            4,
            false,
            make_history_query_for(HistoryView::Trend, 40_000, 500),
            Some(make_history_query_for(
                HistoryView::Composition,
                40_000,
                500,
            )),
            None,
        );
        let next4 = sched2.pump_next().unwrap();
        sched2.mark_sent(rid2);
        inflight2 = Some((rid2, next4));
        rid2 += 1;
        events2.clear();
        while drive_scheduler_step(
            &mut sched2,
            &mut server2,
            &mut rid2,
            &mut inflight2,
            &mut events2,
        ) {}
        assert_eq!(server2.busy_errors, 0);
        assert_eq!(events2.len(), 2);
        assert!(matches!(
            &events2[0],
            PipeEvent::HistoryPartLoaded { query_seq: 4, part: HistoryPartKind::Trend, result: Ok(h), .. }
                if h.page.rows.len() == 900
        ));
        assert!(matches!(
            &events2[1],
            PipeEvent::HistoryPartLoaded { query_seq: 4, part: HistoryPartKind::Composition, result: Ok(h), .. }
                if h.page.rows.len() == 700
        ));

        // 3. Release a stale query at its already in-flight continuation and run the latest.
        let mut server3 = SimulatedTwoLeaseServer::new(2);
        server3.set_history_rows(HistoryView::Trend, 50_000, 4_000); // 8 pages > max_pages=3
        server3.set_history_rows(HistoryView::Trend, 60_000, 400); // 1 page latest
        let mut sched3 = QueryScheduler::with_max_pages(3);
        sched3.set_service_version("0.1.2");
        sched3.enqueue_history_bundle(
            5,
            false,
            make_history_query_for(HistoryView::Trend, 50_000, 500),
            None,
            None,
        );
        let first3 = sched3.pump_next().unwrap();
        let mut rid3 = 1u64;
        sched3.mark_sent(rid3);
        let mut inflight3 = Some((rid3, first3));
        rid3 += 1;
        let mut events3 = Vec::new();
        assert!(drive_scheduler_step(
            &mut sched3,
            &mut server3,
            &mut rid3,
            &mut inflight3,
            &mut events3
        ));
        // Supersede seq=5 with seq=6 while the second page is already in flight.
        sched3.enqueue_history_bundle(
            6,
            false,
            make_history_query_for(HistoryView::Trend, 60_000, 500),
            None,
            None,
        );
        while drive_scheduler_step(
            &mut sched3,
            &mut server3,
            &mut rid3,
            &mut inflight3,
            &mut events3,
        ) {}
        let stale_pages = server3
            .wire_trace
            .iter()
            .filter(|item| matches!(item, WireTraceItem::History { end_ms: 50_000, .. }))
            .count();
        assert_eq!(
            stale_pages, 2,
            "only the already in-flight continuation may run"
        );
        assert!(server3.active_leases.is_empty());
        assert_eq!(events3.len(), 1, "must emit zero stale events for seq=5");
        assert!(matches!(
            &events3[0],
            PipeEvent::HistoryPartLoaded { query_seq: 6, result: Ok(h), .. } if h.page.rows.len() == 400
        ));

        // 4. Server error (RangeTooLarge) on page 1 + QueryExpired on a stale page:
        //    emits an error only for the current query and proceeds cleanly.
        let mut server4 = SimulatedTwoLeaseServer::new(2);
        server4.fail_next_history_first_page = Some(ErrorCode::RangeTooLarge);
        server4.set_history_rows(HistoryView::Trend, 70_000, 1_200);
        server4.set_history_rows(HistoryView::Trend, 80_000, 300);
        let mut sched4 = QueryScheduler::new();
        sched4.set_service_version("0.1.2");
        sched4.enqueue_history_bundle(
            7,
            false,
            make_history_query_for(HistoryView::Trend, 65_000, 500),
            Some(make_history_query_for(
                HistoryView::Composition,
                65_000,
                500,
            )),
            None,
        );
        let first4 = sched4.pump_next().unwrap();
        let mut rid4 = 1u64;
        sched4.mark_sent(rid4);
        let mut inflight4 = Some((rid4, first4));
        rid4 += 1;
        let mut events4 = Vec::new();
        while drive_scheduler_step(
            &mut sched4,
            &mut server4,
            &mut rid4,
            &mut inflight4,
            &mut events4,
        ) {}
        assert_eq!(events4.len(), 1);
        assert!(matches!(
            &events4[0],
            PipeEvent::HistoryPartLoaded {
                query_seq: 7,
                result: Err(ApiError {
                    code: ErrorCode::RangeTooLarge,
                    ..
                }),
                ..
            }
        ));

        // Supersede seq=8 and inject QueryExpired on its already in-flight continuation.
        events4.clear();
        sched4.enqueue_history_bundle(
            8,
            false,
            make_history_query_for(HistoryView::Trend, 70_000, 500),
            None,
            None,
        );
        let next8 = sched4.pump_next().unwrap();
        sched4.mark_sent(rid4);
        inflight4 = Some((rid4, next8));
        rid4 += 1;
        assert!(drive_scheduler_step(
            &mut sched4,
            &mut server4,
            &mut rid4,
            &mut inflight4,
            &mut events4
        ));
        sched4.enqueue_history_bundle(
            9,
            false,
            make_history_query_for(HistoryView::Trend, 80_000, 500),
            None,
            None,
        );
        server4.expire_next_history_continuation = true;
        while drive_scheduler_step(
            &mut sched4,
            &mut server4,
            &mut rid4,
            &mut inflight4,
            &mut events4,
        ) {}
        assert_eq!(
            events4.len(),
            1,
            "an expired stale page must emit zero error events"
        );
        assert!(matches!(
            &events4[0],
            PipeEvent::HistoryPartLoaded { query_seq: 9, result: Ok(h), .. } if h.page.rows.len() == 300
        ));
    }

    #[test]
    fn query_scheduler_serializes_networks_and_multipage_apps_without_clobbering_single_slot_cache()
    {
        let mut sched = QueryScheduler::new();
        sched.enqueue_networks();
        let mut apps_q = make_apps_query();
        apps_q.page.limit = 20;
        sched.enqueue_apps(1, apps_q);

        // Simulate server single-slot `pages[owner]` cache shared by NetworksList and AppsList.
        let mut cached_kind: Option<&'static str> = None;
        let mut req_id = 1u64;
        let mut events = Vec::new();
        let mut wire_order = Vec::new();

        let mut next = sched.pump_next();
        while let Some(req) = next {
            sched.mark_sent(req_id);
            let outcome = match req {
                Request::NetworksList { page } => {
                    wire_order.push(("networks", page.cursor.is_some()));
                    if page.cursor.is_none() {
                        cached_kind = Some("networks");
                    } else {
                        assert_eq!(cached_kind, Some("networks"), "networks cursor clobbered");
                    }
                    let offset = page
                        .cursor
                        .as_deref()
                        .map_or(0usize, |c| c.parse().unwrap());
                    let rows: Vec<NetworkRow> = (offset..(offset + 2).min(3))
                        .map(|i| NetworkRow {
                            id: i as i64 + 1,
                            name: format!("net-{i}"),
                            identity: NetworkIdentity::Adapter {
                                interface_guid: format!("guid-{i}"),
                                class: AdapterClass::Physical,
                            },
                            connected: true,
                            removed: false,
                            linked_ids: vec![],
                        })
                        .collect();
                    let next_cursor = (offset + 2 < 3).then(|| (offset + 2).to_string());
                    Outcome::Ok(Reply::Networks(Page {
                        snapshot_id: "net-snap-1".into(),
                        as_of_ms: 1000,
                        rows,
                        next_cursor,
                    }))
                }
                Request::AppsList(q) => {
                    wire_order.push(("apps", q.page.cursor.is_some()));
                    if q.page.cursor.is_none() {
                        cached_kind = Some("apps");
                    } else {
                        assert_eq!(
                            cached_kind,
                            Some("apps"),
                            "apps cursor clobbered by networks"
                        );
                    }
                    let offset = q
                        .page
                        .cursor
                        .as_deref()
                        .map_or(0usize, |c| c.parse().unwrap());
                    let end = (offset + usize::from(q.page.limit)).min(45);
                    let rows: Vec<AppRow> =
                        (offset..end).map(|i| make_app_row(i as i64 + 1)).collect();
                    let next_cursor = (end < 45).then(|| end.to_string());
                    Outcome::Ok(Reply::Apps(Page {
                        snapshot_id: "apps-snap-1".into(),
                        as_of_ms: 2000,
                        rows,
                        next_cursor,
                    }))
                }
                other => panic!("unexpected request: {other:?}"),
            };
            let (ev, next_req) = sched.on_response(req_id, outcome);
            events.extend(ev);
            req_id += 1;
            next = next_req;
        }

        assert_eq!(
            wire_order,
            vec![
                ("networks", false),
                ("networks", true),
                ("apps", false),
                ("apps", true),
                ("apps", true),
            ]
        );
        assert_eq!(events.len(), 2);
        assert!(matches!(&events[0], PipeEvent::NetworksLoaded(Ok(p)) if p.rows.len() == 3));
        assert!(
            matches!(&events[1], PipeEvent::AppsLoaded { query_seq: 1, result: Ok(p) } if p.rows.len() == 45)
        );
    }

    #[test]
    fn query_scheduler_serializes_all_new_paginated_lanes_without_clobbering_single_slot_cache() {
        let mut sched = QueryScheduler::new();
        sched.enqueue_connections(
            1,
            ConnectionsQuery {
                app_ids: vec![],
                networks: NetworkSelection::AllEligible {},
                transport: None,
                states: vec![],
                search: String::new(),
                sort: vec![],
                page: PageRequest {
                    limit: 1,
                    cursor: None,
                },
            },
        );
        sched.enqueue_hosts(
            2,
            false,
            HostsQuery {
                traffic: TrafficFilter {
                    scope: Scope::App,
                    networks: NetworkSelection::AllEligible {},
                    app_ids: vec![],
                    direction: Direction::Total,
                },
                range: TimeRange {
                    start_ms: 0,
                    end_ms: 1000,
                },
                daily_hours: None,
                grouping: HostGrouping::Host,
                search: String::new(),
                sort: vec![],
                page: PageRequest {
                    limit: 1,
                    cursor: None,
                },
            },
        );
        sched.enqueue_ports(
            3,
            PortsQuery {
                app_ids: vec![],
                kind: None,
                search: String::new(),
                sort: vec![],
                page: PageRequest {
                    limit: 1,
                    cursor: None,
                },
            },
        );
        sched.enqueue_firewall(4);
        sched.enqueue_devices(
            5,
            DevicesQuery {
                networks: NetworkSelection::AllEligible {},
                presence: None,
                search: String::new(),
                sort: vec![],
                page: PageRequest {
                    limit: 1,
                    cursor: None,
                },
            },
        );
        sched.enqueue_notifications(
            6,
            NotificationsQuery {
                unread_only: false,
                kinds: vec![],
                page: PageRequest {
                    limit: 1,
                    cursor: None,
                },
            },
        );

        let mut cached_kind: Option<&'static str> = None;
        let mut req_id = 10u64;
        let mut events = Vec::new();
        let mut wire_order = Vec::new();

        let mut next = sched.pump_next();
        while let Some(req) = next {
            sched.mark_sent(req_id);
            let outcome = match req {
                Request::ConnectionsLive(q) => {
                    wire_order.push(("connections", q.page.cursor.is_some()));
                    if q.page.cursor.is_none() {
                        cached_kind = Some("connections");
                    } else {
                        assert_eq!(cached_kind, Some("connections"));
                    }
                    let next_cursor = q.page.cursor.is_none().then(|| "c2".to_string());
                    Outcome::Ok(Reply::Connections(Page {
                        snapshot_id: "conn-snap".into(),
                        as_of_ms: 1000,
                        rows: vec![],
                        next_cursor,
                    }))
                }
                Request::HostsHistory(q) => {
                    wire_order.push(("hosts", q.page.cursor.is_some()));
                    if q.page.cursor.is_none() {
                        cached_kind = Some("hosts");
                    } else {
                        assert_eq!(cached_kind, Some("hosts"));
                    }
                    let next_cursor = q.page.cursor.is_none().then(|| "h2".to_string());
                    Outcome::Ok(Reply::Hosts(Page {
                        snapshot_id: "hosts-snap".into(),
                        as_of_ms: 1000,
                        rows: vec![],
                        next_cursor,
                    }))
                }
                Request::PortsLocal(q) => {
                    wire_order.push(("ports", q.page.cursor.is_some()));
                    if q.page.cursor.is_none() {
                        cached_kind = Some("ports");
                    } else {
                        assert_eq!(cached_kind, Some("ports"));
                    }
                    let next_cursor = q.page.cursor.is_none().then(|| "p2".to_string());
                    Outcome::Ok(Reply::Ports(Page {
                        snapshot_id: "ports-snap".into(),
                        as_of_ms: 1000,
                        rows: vec![],
                        next_cursor,
                    }))
                }
                Request::FirewallList { page } => {
                    wire_order.push(("firewall", page.cursor.is_some()));
                    if page.cursor.is_none() {
                        cached_kind = Some("firewall");
                    } else {
                        assert_eq!(cached_kind, Some("firewall"));
                    }
                    let next_cursor = page.cursor.is_none().then(|| "f2".to_string());
                    Outcome::Ok(Reply::Firewall(FirewallSnapshot {
                        revision: 1,
                        management_enabled: true,
                        page: Page {
                            snapshot_id: "fw-snap".into(),
                            as_of_ms: 1000,
                            rows: vec![],
                            next_cursor,
                        },
                    }))
                }
                Request::DevicesList(q) => {
                    wire_order.push(("devices", q.page.cursor.is_some()));
                    if q.page.cursor.is_none() {
                        cached_kind = Some("devices");
                    } else {
                        assert_eq!(cached_kind, Some("devices"));
                    }
                    let next_cursor = q.page.cursor.is_none().then(|| "d2".to_string());
                    Outcome::Ok(Reply::Devices(Page {
                        snapshot_id: "dev-snap".into(),
                        as_of_ms: 1000,
                        rows: vec![],
                        next_cursor,
                    }))
                }
                Request::NotificationsList(q) => {
                    wire_order.push(("notifications", q.page.cursor.is_some()));
                    if q.page.cursor.is_none() {
                        cached_kind = Some("notifications");
                    } else {
                        assert_eq!(cached_kind, Some("notifications"));
                    }
                    let next_cursor = q.page.cursor.is_none().then(|| "n2".to_string());
                    Outcome::Ok(Reply::Notifications(NotificationsSnapshot {
                        unread_count: 2,
                        page: Page {
                            snapshot_id: "notif-snap".into(),
                            as_of_ms: 1000,
                            rows: vec![],
                            next_cursor,
                        },
                    }))
                }
                other => panic!("unexpected request: {other:?}"),
            };
            let (ev, next_req) = sched.on_response(req_id, outcome);
            events.extend(ev);
            req_id += 1;
            next = next_req;
        }

        // Every 2-page lane must finish page 1 + page 2 contiguously before the next lane starts.
        assert_eq!(wire_order.len(), 12);
        for chunk in wire_order.chunks(2) {
            assert_eq!(chunk[0].0, chunk[1].0, "lane interleaved: {wire_order:?}");
            assert!(!chunk[0].1 && chunk[1].1);
        }
        assert_eq!(events.len(), 6);
        assert!(events.iter().any(|e| matches!(
            e,
            PipeEvent::ConnectionsLoaded {
                query_seq: 1,
                result: Ok(_)
            }
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            PipeEvent::HostsLoaded {
                query_seq: 2,
                for_detail: false,
                result: Ok(_)
            }
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            PipeEvent::PortsLoaded {
                query_seq: 3,
                result: Ok(_)
            }
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            PipeEvent::FirewallLoaded {
                query_seq: 4,
                result: Ok(_)
            }
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            PipeEvent::DevicesLoaded {
                query_seq: 5,
                result: Ok(_)
            }
        )));
        assert!(events.iter().any(|e| matches!(e, PipeEvent::NotificationsLoaded { query_seq: 6, result: Ok(s) } if s.unread_count == 2)));
    }
}
