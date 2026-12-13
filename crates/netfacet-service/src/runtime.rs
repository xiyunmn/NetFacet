use crate::{
    connections::local_tcp::LocalTcp,
    etw,
    framing::error,
    interfaces, live, proxy,
    storage::{Batch, Seed, Storage},
    win::*,
};
use netfacet_core::{
    aggregate::{Aggregator, CounterSample, LocalLeg, TrafficEvent},
    identity::ProcessIdentity,
    ring::{AppNetworkAmount, LiveRing},
    rules::{RuleSet, excludes_from_app_net},
    store::*,
};
use netfacet_protocol::*;
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver},
    },
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct Data {
    pub apps: HashMap<Id, AppIdentity>,
    pub networks: HashMap<Id, NetworkRow>,
    pub processes: Vec<ProcessIdentity>,
    pub current: Option<Arc<LiveSample>>,
    pub last_active: HashMap<Id, i64>,
    pub connections: HashMap<Id, u32>,
    pub connection_counts_at: Option<i64>,
    pub process_connections: HashMap<ProcessKey, u32>,
    pub process_last_active: HashMap<ProcessKey, i64>,
    pub process_rates: Vec<netfacet_core::detail::ProcessUsageRow>,
    pub adapters: Vec<interfaces::Adapter>,
    pub connection_snapshot: Option<Arc<crate::connections::ConnectionSnapshot>>,
}
pub struct Shared {
    pub epoch: RwLock<String>,
    pub jobs: Mutex<crate::jobs::JobManager>,
    pub srum_status: Mutex<SrumStatus>,
    pub artifacts: Result<crate::artifacts::ArtifactStore, ApiError>,
    pub firewall: Result<crate::firewall::FirewallWorker, ApiError>,
    // Covers intent preparation, COM completion and persistence. Never held by capture/writer.
    firewall_operations: Mutex<()>,
    pub backup_active: Arc<AtomicBool>,
    pub connection_tracker: Mutex<crate::connections::ConnectionTracker>,
    pub maintenance: AtomicBool,
    pub database_gate: RwLock<()>,
    pub sampler_paused: AtomicBool,
    pub aggregate_paused: AtomicBool,
    pub stop: Arc<AtomicBool>,
    pub ring: Mutex<LiveRing>,
    pub rules: RwLock<RuleSet>,
    pub settings: RwLock<SettingsSnapshot>,
    pub data: RwLock<Data>,
    pub storage: Storage,
    pub subscribers: live::Subscribers,
    pub metrics: Arc<etw::Metrics>,
    pub os_metrics: Mutex<etw::OsMetrics>,
    pub component_status: Mutex<HashMap<String, ComponentStatus>>,
    pub ipc_dropped: AtomicU64,
    pub lag: AtomicU64,
    pub events_per_second: Mutex<f64>,
    started: Instant,
    pub next_subscription: AtomicU64,
    process_changes: ProcessRefreshQueue,
    pages: Mutex<HashMap<String, MemoryPage>>,
}
enum PageRows {
    Networks(Vec<NetworkRow>),
    Json(Vec<serde_json::Value>),
}
struct MemoryPage {
    owner: u64,
    id: String,
    created: u64,
    fingerprint: String,
    rows: PageRows,
    at: i64,
    _reservation: crate::storage::SnapshotReservation,
    metadata: serde_json::Value,
}
impl Shared {
    pub fn artifacts(&self) -> Result<&crate::artifacts::ArtifactStore, ApiError> {
        self.artifacts.as_ref().map_err(Clone::clone)
    }
    pub fn firewall(&self) -> Result<&crate::firewall::FirewallWorker, ApiError> {
        self.firewall.as_ref().map_err(Clone::clone)
    }
    pub fn firewall_operation(
        &self,
        _: &std::sync::RwLockReadGuard<'_, ()>,
    ) -> std::sync::MutexGuard<'_, ()> {
        self.firewall_operations.lock().unwrap()
    }
    pub fn epoch(&self) -> String {
        self.epoch.read().unwrap().clone()
    }
    pub fn uptime(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }
    pub fn component(&self, name: &str, state: ComponentState, detail: Option<String>) {
        let mut items = self.component_status.lock().unwrap();
        if let Some(old) = items.get(name) {
            if old.state == state && old.last_error == detail {
                return;
            }
        }
        if let Some(e) = &detail {
            crate::service::log(&format!("{name}: {e}"));
        }
        items.insert(
            name.into(),
            ComponentStatus {
                name: name.into(),
                state,
                last_error: detail,
            },
        );
    }
    pub fn components(&self) -> Vec<ComponentStatus> {
        let mut values: Vec<_> = self
            .component_status
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect();
        let state = self.storage.status.lock().unwrap();
        values.push(ComponentStatus {
            name: "storage".into(),
            state: if state.failed.is_some() {
                ComponentState::Failed
            } else {
                ComponentState::Running
            },
            last_error: state.failed.as_ref().map(|e| e.message.clone()),
        });
        values.sort_by(|a, b| a.name.cmp(&b.name));
        values
    }
    pub fn diagnostics(&self) -> Diagnostics {
        let ring = self.ring.lock().unwrap();
        let os = self.os_metrics.lock().unwrap();
        let store = self.storage.status.lock().unwrap().clone();
        let dropped = self.metrics.queue_dropped.load(Ordering::Relaxed);
        Diagnostics {
            now_ms: now_ms(),
            service_epoch: self.epoch(),
            uptime_ms: self.uptime(),
            components: self.components(),
            etw_events_per_sec: *self.events_per_second.lock().unwrap(),
            etw_events_lost: os.events_lost,
            etw_realtime_buffers_lost: os.realtime_buffers_lost,
            etw_log_buffers_lost: os.log_buffers_lost,
            user_queue_dropped_events: dropped,
            dropped_events: os.events_lost + dropped,
            decode_errors: self.metrics.decode_errors.load(Ordering::Relaxed),
            queue_depth: self.metrics.depth.load(Ordering::Relaxed) as u32,
            queue_high_water: self.metrics.high_water.load(Ordering::Relaxed) as u32,
            max_consumer_lag_ms: self.lag.load(Ordering::Relaxed),
            etw_buffer_count: os.buffers,
            etw_free_buffers: os.free,
            sample_interval_ms: self.settings.read().unwrap().collection.sample_interval_ms,
            ring_points: ring.len() as u32,
            nominal_ring_capacity: ring.nominal_capacity() as u32,
            retained_from_ms: ring.retained_from_ms(),
            ring_bytes: ring.bytes() as u64,
            ring_evictions: ring.evictions(),
            subscriber_count: self.subscribers.lock().unwrap().len() as u32,
            ipc_dropped_frames: self.ipc_dropped.load(Ordering::Relaxed),
            storage_pending_bytes: store.pending_bytes,
            last_commit_ms: store.last_commit,
            wal_bytes: std::fs::metadata("C:\\ProgramData\\NetFacet\\data.db-wal")
                .map(|m| m.len())
                .unwrap_or(0),
            storage_gaps: store.gaps,
        }
    }
    pub fn validate_networks(&self, filter: &TrafficFilter) -> Result<(), ApiError> {
        if let NetworkSelection::Selected { ids, .. } = &filter.networks {
            let data = self.data.read().unwrap();
            for id in ids {
                let network = data
                    .networks
                    .get(id)
                    .ok_or_else(|| error(ErrorCode::NotFound, "Network identity not found"))?;
                if let NetworkIdentity::Adapter { class, .. } = network.identity {
                    if filter.scope == Scope::Physical && class != AdapterClass::Physical
                        || filter.scope == Scope::Virtual && class != AdapterClass::Virtual
                    {
                        return Err(error(
                            ErrorCode::InvalidNetworkForScope,
                            "Adapter class does not match scope",
                        ));
                    }
                }
            }
        }
        Ok(())
    }
    pub fn check_epoch(&self, expected: &str) -> Result<(), ApiError> {
        if *self.epoch.read().unwrap() != expected {
            return Err(error(ErrorCode::Cancelled, "Database epoch changed"));
        }
        Ok(())
    }
    pub fn enter_job<'a>(
        &'a self,
        expected: &str,
        context: &crate::jobs::JobContext,
    ) -> Result<std::sync::RwLockReadGuard<'a, ()>, ApiError> {
        let gate = self.database_gate.read().unwrap();
        context.check_cancelled()?;
        self.check_epoch(expected)?;
        if self.maintenance.load(Ordering::Acquire) {
            return Err(error(
                ErrorCode::Cancelled,
                "Job superseded by database restore",
            ));
        }
        Ok(gate)
    }
    pub fn publish_settings(&self, expected: &str, snapshot: SettingsSnapshot) {
        let epoch = self.epoch.read().unwrap();
        let mut settings = self.settings.write().unwrap();
        if *epoch == expected && snapshot.revision >= settings.revision {
            *settings = snapshot;
        }
    }
    pub fn publish_rules(&self, expected: &str, mut snapshot: RuleSet) {
        let epoch = self.epoch.read().unwrap();
        // Same lock order as registration. Reapply identities captured while the DB replied.
        let data = self.data.read().unwrap();
        let mut rules = self.rules.write().unwrap();
        if *epoch != expected || snapshot.revision() < rules.revision() {
            return;
        }
        snapshot.register_apps(data.apps.values().cloned());
        let revision = snapshot.revision();
        *rules = snapshot;
        drop(rules);
        drop(data);
        for subscriber in self.subscribers.lock().unwrap().values() {
            subscriber.lock().unwrap().invalidate(revision);
        }
    }
    pub fn update_rules(&self, expected: &str) -> Result<(), ApiError> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.storage
            .commands
            .try_send(crate::storage::Command::Rules(tx))
            .map_err(|_| error(ErrorCode::Busy, "Rules queue full"))?;
        let rules = rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| error(ErrorCode::Busy, "Rule snapshot deadline"))??;
        self.publish_rules(expected, rules);
        Ok(())
    }
    pub fn restore(
        &self,
        prepared: crate::artifacts::PreparedRestore,
        context: &crate::jobs::JobContext,
    ) -> Result<(), ApiError> {
        {
            let checked = Store::open_query_file_with_budget(
                prepared.path(),
                Instant::now() + Duration::from_secs(10),
                context.cancellation_flag(),
            )
            .map_err(|e| e.api_error())?;
            let settings = crate::storage::settings(&checked).map_err(|e| e.api_error())?;
            for section in [
                SettingsSection::Collection(settings.collection),
                SettingsSection::Storage(settings.storage),
                SettingsSection::Limits(settings.limits),
                SettingsSection::Discovery(settings.discovery),
                SettingsSection::Notifications(settings.notifications),
            ] {
                crate::notifications::validate_settings(&section)?;
            }
            crate::timezone::Zone::named(checked.history_time_zone()).map_err(|_| {
                error(
                    ErrorCode::InvalidArgument,
                    "Restore history time zone is not installed on this machine",
                )
            })?;
        }
        if self.maintenance.swap(true, Ordering::AcqRel) {
            return Err(error(ErrorCode::Busy, "Another restore is active"));
        }
        struct Resume<'a>(&'a AtomicBool);
        impl Drop for Resume<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let _resume = Resume(&self.maintenance);
        let deadline = Instant::now() + Duration::from_secs(15);
        while !self.sampler_paused.load(Ordering::Acquire)
            || !self.aggregate_paused.load(Ordering::Acquire)
        {
            context.check_cancelled()?;
            if self.stop.load(Ordering::Acquire) || Instant::now() >= deadline {
                return Err(error(
                    ErrorCode::Busy,
                    "Collectors could not quiesce for restore",
                ));
            }
            std::thread::park_timeout(Duration::from_millis(10));
        }
        let _gate = self.database_gate.write().unwrap();
        context.seal_commit()?;
        let (reply, rx) = mpsc::sync_channel(1);
        self.storage
            .commands
            .try_send(crate::storage::Command::Restore { prepared, reply })
            .map_err(|_| error(ErrorCode::Busy, "Restore writer queue full"))?;
        // Once the replacement is accepted, keep capture quiesced until the writer confirms
        // its real outcome. A reply timeout must never resume the old pipeline during a swap.
        rx.recv().map_err(|_| {
            error(
                ErrorCode::StorageUnavailable,
                "Restore writer disconnected during replacement",
            )
        })??;
        let old_epoch = self.epoch();
        let mut epoch = self.epoch.write().unwrap();
        *epoch = format!("{}-{}-restore", old_epoch, now_ms());
        self.jobs.lock().unwrap().cancel_epoch(&old_epoch);
        if let Some(seed) = self.storage.recovered.lock().unwrap().as_ref() {
            *self.rules.write().unwrap() = seed.rules.clone();
            *self.settings.write().unwrap() = seed.settings.clone();
            *self.data.write().unwrap() = Data {
                apps: seed.apps.iter().cloned().map(|a| (a.id, a)).collect(),
                networks: seed.networks.iter().cloned().map(|n| (n.id, n)).collect(),
                ..Data::default()
            };
        }
        drop(epoch);
        self.pages.lock().unwrap().clear();
        *self.connection_tracker.lock().unwrap() = Default::default();
        let interval = self.settings.read().unwrap().collection.sample_interval_ms;
        *self.ring.lock().unwrap() = LiveRing::new(interval).expect("validated interval");
        let revision = self.rules.read().unwrap().revision();
        for sub in self.subscribers.lock().unwrap().values() {
            sub.lock().unwrap().invalidate(revision);
        }
        Ok(())
    }
    pub fn release(&self, owner: u64) {
        self.pages.lock().unwrap().retain(|_, p| p.owner != owner);
        self.jobs.lock().unwrap().disconnect(owner);
        if let Ok(artifacts) = &self.artifacts {
            artifacts.disconnect(owner);
        }
        self.subscribers.lock().unwrap().remove(&owner);
        if self
            .storage
            .commands
            .try_send(crate::storage::Command::Release(owner))
            .is_err()
        {
            crate::service::log(
                "Query-release queue full; database leases expire after 10 seconds",
            );
        }
    }
    pub fn cleanup_pages(&self) {
        self.cleanup_pages_at(self.uptime());
    }
    pub fn release_page(&self, owner: u64, snapshot_id: &str) -> Result<(), ApiError> {
        let mut pages = self.pages.lock().unwrap();
        if pages
            .get(snapshot_id)
            .is_some_and(|page| page.owner != owner)
        {
            return Err(error(
                ErrorCode::PermissionDenied,
                "Snapshot belongs to another connection",
            ));
        }
        pages.remove(snapshot_id);
        Ok(())
    }
    fn cleanup_pages_at(&self, now: u64) {
        self.pages
            .lock()
            .unwrap()
            .retain(|_, p| now.saturating_sub(p.created) < 10_000);
    }
    pub fn networks_page(
        &self,
        owner: u64,
        page: PageRequest,
    ) -> Result<Page<NetworkRow>, ApiError> {
        crate::framing::page(&page)?;
        if page.cursor.is_none() {
            let mut rows: Vec<_> = self
                .data
                .read()
                .unwrap()
                .networks
                .values()
                .cloned()
                .collect();
            rows.sort_by_key(|r| r.id);
            self.cache_page(
                owner,
                format!("networks:{}", page.limit),
                PageRows::Networks(rows),
                serde_json::Value::Null,
            )?;
        }
        let mut pages = self.pages.lock().unwrap();
        let (p, offset) = self.get_page(
            &mut pages,
            owner,
            page.cursor.as_deref(),
            &format!("networks:{}", page.limit),
        )?;
        let PageRows::Networks(rows) = &p.rows else {
            return Err(error(ErrorCode::QueryExpired, "Snapshot type changed"));
        };
        if offset > rows.len() || offset % usize::from(page.limit) != 0 {
            return Err(error(ErrorCode::InvalidArgument, "Invalid cursor offset"));
        }
        let result = memory_page(p, rows, offset, page.limit);
        if result.next_cursor.is_none() {
            pages.remove(&result.snapshot_id);
        }
        Ok(result)
    }
    fn cache_page(
        &self,
        owner: u64,
        fingerprint: String,
        rows: PageRows,
        metadata: serde_json::Value,
    ) -> Result<(), ApiError> {
        let mut pages = self.pages.lock().unwrap();
        pages.retain(|_, p| {
            self.uptime() - p.created < 10_000
                && !(p.owner == owner && p.fingerprint == fingerprint)
        });
        if pages.len() >= 2 {
            return Err(error(
                ErrorCode::Busy,
                "Two read snapshots are already active",
            ));
        }
        let bytes = match &rows {
            PageRows::Networks(v) => {
                v.len() * std::mem::size_of::<NetworkRow>()
                    + 2 * serde_json::to_vec(v).unwrap().len()
            }
            PageRows::Json(v) => {
                v.len() * std::mem::size_of::<serde_json::Value>()
                    + 3 * serde_json::to_vec(v).unwrap().len()
            }
        };
        let reservation = crate::storage::SnapshotReservation::new(
            bytes + 256 + fingerprint.len() + 2 * serde_json::to_vec(&metadata).unwrap().len(),
        )?;
        let id = format!(
            "{}-{owner}-{}",
            self.epoch(),
            self.next_subscription.fetch_add(1, Ordering::Relaxed)
        );
        pages.insert(
            id.clone(),
            MemoryPage {
                owner,
                id,
                created: self.uptime(),
                fingerprint,
                rows,
                at: now_ms(),
                _reservation: reservation,
                metadata,
            },
        );
        Ok(())
    }
    fn get_page<'a>(
        &self,
        pages: &'a mut HashMap<String, MemoryPage>,
        owner: u64,
        cursor: Option<&str>,
        fingerprint: &str,
    ) -> Result<(&'a MemoryPage, usize), ApiError> {
        self.get_page_at(pages, owner, cursor, fingerprint, self.uptime())
    }
    fn get_page_at<'a>(
        &self,
        pages: &'a mut HashMap<String, MemoryPage>,
        owner: u64,
        cursor: Option<&str>,
        fingerprint: &str,
        now: u64,
    ) -> Result<(&'a MemoryPage, usize), ApiError> {
        pages.retain(|_, p| now.saturating_sub(p.created) < 10_000);
        let id = cursor.and_then(|c| c.rsplit_once(':')).map(|(id, _)| id);
        let p = pages
            .values()
            .find(|p| {
                p.owner == owner && p.fingerprint == fingerprint && id.is_none_or(|id| p.id == id)
            })
            .ok_or_else(|| error(ErrorCode::QueryExpired, "Snapshot expired or query changed"))?;
        let offset = match cursor {
            None => 0,
            Some(v) => {
                let (id, index) = v
                    .rsplit_once(':')
                    .ok_or_else(|| error(ErrorCode::InvalidArgument, "Invalid cursor"))?;
                if id != p.id {
                    return Err(error(
                        ErrorCode::QueryExpired,
                        "Cursor belongs to another snapshot",
                    ));
                }
                index
                    .parse()
                    .map_err(|_| error(ErrorCode::InvalidArgument, "Invalid cursor offset"))?
            }
        };
        Ok((p, offset))
    }
    pub fn paged<T: serde::Serialize + serde::de::DeserializeOwned>(
        &self,
        owner: u64,
        page: PageRequest,
        fingerprint: String,
        build: impl FnOnce() -> Result<Vec<T>, ApiError>,
    ) -> Result<Page<T>, ApiError> {
        self.paged_metadata(owner, page, fingerprint, || build().map(|rows| ((), rows)))
            .map(|(_, page)| page)
    }
    pub fn paged_metadata<
        T: serde::Serialize + serde::de::DeserializeOwned,
        M: serde::Serialize + serde::de::DeserializeOwned,
    >(
        &self,
        owner: u64,
        mut page: PageRequest,
        fingerprint: String,
        build: impl FnOnce() -> Result<(M, Vec<T>), ApiError>,
    ) -> Result<(M, Page<T>), ApiError> {
        crate::framing::page(&page)?;
        let cursor = page.cursor.take();
        if cursor.is_none() {
            let (metadata, rows) = build()?;
            let values = rows
                .into_iter()
                .map(|r| serde_json::to_value(r).expect("typed row"))
                .collect();
            self.cache_page(
                owner,
                fingerprint.clone(),
                PageRows::Json(values),
                serde_json::to_value(metadata).expect("typed metadata"),
            )?;
        }
        let mut pages = self.pages.lock().unwrap();
        let (p, offset) = self.get_page(&mut pages, owner, cursor.as_deref(), &fingerprint)?;
        let PageRows::Json(rows) = &p.rows else {
            return Err(error(ErrorCode::QueryExpired, "Page type changed"));
        };
        if offset > rows.len() || offset % usize::from(page.limit) != 0 {
            return Err(error(ErrorCode::InvalidArgument, "Invalid cursor offset"));
        }
        let metadata = serde_json::from_value(p.metadata.clone()).expect("cached typed metadata");
        let wire = memory_page(p, rows, offset, page.limit);
        let result = Page {
            snapshot_id: wire.snapshot_id,
            as_of_ms: wire.as_of_ms,
            rows: wire
                .rows
                .into_iter()
                .map(|r| serde_json::from_value(r).expect("cached typed row"))
                .collect(),
            next_cursor: wire.next_cursor,
        };
        if result.next_cursor.is_none() {
            pages.remove(&result.snapshot_id);
        }
        Ok((metadata, result))
    }
    pub fn apps_page(
        &self,
        owner: u64,
        query: AppsQuery,
        control: crate::storage::RequestControl,
    ) -> Result<Page<AppRow>, ApiError> {
        self.validate_networks(&query.traffic)?;
        if matches!(
            query.traffic.scope,
            Scope::Physical | Scope::Virtual | Scope::Unattributed
        ) {
            return Err(error(
                ErrorCode::InvalidArgument,
                "This scope has no app detail",
            ));
        }
        if query.sort.iter().any(|s| {
            !matches!(
                s.field,
                SortField::Name
                    | SortField::TotalBytes
                    | SortField::RxBytes
                    | SortField::TxBytes
                    | SortField::RxRate
                    | SortField::TxRate
                    | SortField::Pid
            )
        }) {
            return Err(error(ErrorCode::InvalidArgument, "Unsupported app sort"));
        }
        let mut key = query.clone();
        key.page.cursor = None;
        let fingerprint = serde_json::to_string(&key).unwrap();
        self.paged(owner, query.page.clone(), fingerprint, || {
            let q = query.clone();
            let (totals, process_totals) = self.storage.read(control, move |s| {
                let totals = s
                    .app_totals(&q.traffic, q.totals_range)
                    .map_err(|e| e.api_error())?;
                let processes = if q.grouping == AppGrouping::Process {
                    s.process_totals(&q.traffic, q.totals_range, None)
                        .map_err(|e| e.api_error())?
                } else {
                    vec![]
                };
                Ok((totals, processes))
            })?;
            let rules = self.rules.read().unwrap().clone();
            let data = self.data.read().unwrap();
            let now = now_ms();
            let search = query.search.to_lowercase();
            let mut rows = Vec::new();
            for app in data.apps.values() {
                if !query.traffic.app_ids.is_empty() && !query.traffic.app_ids.contains(&app.id) {
                    continue;
                }
                let rule = rules.effective(app);
                let flags = rule.flags;
                let state = &query.states;
                if !app.display_name.to_lowercase().contains(&search)
                    && !app
                        .exe_path
                        .as_ref()
                        .is_some_and(|v| v.to_lowercase().contains(&search))
                {
                    continue;
                }
                if state.hidden.is_some_and(|v| v != flags.hide_from_ranking)
                    || state
                        .excluded
                        .is_some_and(|v| v != flags.exclude_from_app_total)
                    || state
                        .capture_disabled
                        .is_some_and(|v| v != flags.disable_app_capture)
                    || !state.kinds.is_empty() && !state.kinds.contains(&app.kind)
                    || query.segment == AppSegment::ProxyCore && !flags.is_proxy_core
                {
                    continue;
                }
                let mut keys = Vec::new();
                if query.grouping == AppGrouping::App {
                    keys.push(RowKey::App(app.id));
                } else {
                    for p in data.processes.iter().filter(|p| p.app_id == Some(app.id)) {
                        keys.push(RowKey::Process(p.key));
                    }
                    for p in process_totals.iter().filter(|p| p.app_id == Some(app.id)) {
                        let key = RowKey::Process(p.process);
                        if !keys.contains(&key) {
                            keys.push(key);
                        }
                    }
                }
                for key in keys {
                    let running = data
                        .processes
                        .iter()
                        .filter(|p| {
                            p.app_id == Some(app.id)
                                && p.end_ms.is_none()
                                && match key {
                                    RowKey::Process(k) => p.key == k,
                                    _ => true,
                                }
                        })
                        .count() as u32;
                    let connections = match key {
                        RowKey::Process(p) => data.process_connections.get(&p).copied(),
                        _ => data.connections.get(&app.id).copied(),
                    }
                    .unwrap_or(0);
                    if state.running.is_some_and(|v| v != (running > 0))
                        || state
                            .has_connections
                            .is_some_and(|v| v != (connections > 0))
                    {
                        continue;
                    }
                    let process_bytes = |r: &&netfacet_core::detail::ProcessUsageRow| {
                        r.key.usage.scope == query.traffic.scope
                            && r.key.usage.app_id == Some(app.id)
                            && netfacet_core::detail::matches_network(
                                &query.traffic.networks,
                                r.key.usage.adapter_id,
                                r.key.usage.profile_id,
                            )
                            && match key {
                                RowKey::Process(p) => r.key.process == p,
                                _ => true,
                            }
                    };
                    let mut bytes = Bytes::default();
                    let mut quality = 0;
                    for p in data.process_rates.iter().filter(process_bytes) {
                        bytes.rx = bytes.rx.saturating_add(p.bytes.rx);
                        bytes.tx = bytes.tx.saturating_add(p.bytes.tx);
                        quality |= p.quality_flags;
                    }
                    let active = match key {
                        RowKey::Process(p) => data
                            .process_last_active
                            .get(&p)
                            .is_some_and(|at| now - *at < 5000),
                        _ => data
                            .last_active
                            .get(&app.id)
                            .is_some_and(|at| now - *at < 5000),
                    };
                    if query.segment == AppSegment::ActiveLastFiveSeconds && !active {
                        continue;
                    }
                    let elapsed = data.current.as_ref().map_or(0, |v| v.elapsed_ms);
                    let availability = if flags.disable_app_capture {
                        Availability::Disabled
                    } else {
                        data.current
                            .as_ref()
                            .and_then(|s| {
                                s.scope_rates
                                    .iter()
                                    .find(|r| r.scope == query.traffic.scope)
                            })
                            .map_or(Availability::NoData, |r| r.amount.availability)
                    };
                    let rate = if elapsed > 0
                        && matches!(availability, Availability::Complete | Availability::Partial)
                    {
                        Some(Rates {
                            rx_bytes_per_sec: if query.traffic.direction == Direction::Upload {
                                0.0
                            } else {
                                bytes.rx as f64 * 1000.0 / elapsed as f64
                            },
                            tx_bytes_per_sec: if query.traffic.direction == Direction::Download {
                                0.0
                            } else {
                                bytes.tx as f64 * 1000.0 / elapsed as f64
                            },
                        })
                    } else {
                        None
                    };
                    let total = match key {
                        RowKey::Process(p) => process_totals
                            .iter()
                            .find(|r| r.process == p)
                            .map(|r| r.total),
                        _ => totals.iter().find(|r| r.0 == app.id).map(|r| r.1),
                    }
                    .unwrap_or(Amount {
                        bytes: Bytes::default(),
                        availability: Availability::NoData,
                        quality_flags: quality,
                    });
                    rows.push(AppRow {
                        key,
                        app: app.clone(),
                        rule,
                        running_processes: running,
                        connections,
                        active_last_five_seconds: active,
                        rate,
                        rate_state: availability,
                        total,
                        total_share: None,
                        rank_share: None,
                    });
                    if rows.len() > 20_000 {
                        return Err(error(
                            ErrorCode::RangeTooLarge,
                            "App snapshot exceeds query budget; narrow the filters",
                        ));
                    }
                }
            }
            rows.sort_by(|a, b| {
                for sort in &query.sort {
                    let o = match sort.field {
                        SortField::Name => a.app.display_name.cmp(&b.app.display_name),
                        SortField::TotalBytes => a.total.bytes.total().cmp(&b.total.bytes.total()),
                        SortField::RxBytes => a.total.bytes.rx.cmp(&b.total.bytes.rx),
                        SortField::TxBytes => a.total.bytes.tx.cmp(&b.total.bytes.tx),
                        SortField::RxRate => a
                            .rate
                            .map_or(0.0, |r| r.rx_bytes_per_sec)
                            .total_cmp(&b.rate.map_or(0.0, |r| r.rx_bytes_per_sec)),
                        SortField::TxRate => a
                            .rate
                            .map_or(0.0, |r| r.tx_bytes_per_sec)
                            .total_cmp(&b.rate.map_or(0.0, |r| r.tx_bytes_per_sec)),
                        SortField::Pid => {
                            let pid = |r: &AppRow| match r.key {
                                RowKey::Process(p) => p.pid,
                                _ => 0,
                            };
                            pid(a).cmp(&pid(b))
                        }
                        _ => unreachable!(),
                    };
                    let o = if sort.descending { o.reverse() } else { o };
                    if o != std::cmp::Ordering::Equal {
                        return o;
                    }
                }
                a.app
                    .id
                    .cmp(&b.app.id)
                    .then_with(|| format!("{:?}", a.key).cmp(&format!("{:?}", b.key)))
            });
            Ok(rows)
        })
    }
}
fn memory_page<T: Clone>(p: &MemoryPage, rows: &[T], offset: usize, limit: u16) -> Page<T> {
    let end = offset.saturating_add(limit as usize).min(rows.len());
    Page {
        snapshot_id: p.id.clone(),
        as_of_ms: p.at,
        rows: rows.get(offset..end).unwrap_or(&[]).to_vec(),
        next_cursor: (end < rows.len()).then(|| format!("{}:{end}", p.id)),
    }
}

struct Evidence {
    at_ms: i64,
    process_refresh_started: Option<Instant>,
    interfaces: Option<interfaces::Snapshot>,
    endpoints: proxy::EndpointSnapshot,
    endpoint_table: Option<crate::connections::EndpointTable>,
    processes: Vec<ProcessIdentity>,
    apps: Vec<AppIdentity>,
}

struct ProcessRefreshQueue {
    sender: mpsc::SyncSender<()>,
    pending: Mutex<HashSet<u32>>,
    capacity: usize,
}

impl ProcessRefreshQueue {
    fn new(capacity: usize) -> (Self, Receiver<()>) {
        let (sender, receiver) = mpsc::sync_channel(1);
        (
            Self {
                sender,
                pending: Mutex::new(HashSet::new()),
                capacity,
            },
            receiver,
        )
    }

    fn request(&self, pid: u32) -> Result<(), mpsc::TrySendError<u32>> {
        let mut pending = self.pending.lock().unwrap();
        if pending.contains(&pid) {
            return Ok(());
        }
        if pending.len() >= self.capacity {
            return Err(mpsc::TrySendError::Full(pid));
        }
        // A single wakeup covers all changes until the sampler takes the batch.
        if pending.is_empty() && self.sender.try_send(()).is_err() {
            return Err(mpsc::TrySendError::Disconnected(pid));
        }
        pending.insert(pid);
        Ok(())
    }

    fn take(&self, receiver: &Receiver<()>) -> HashSet<u32> {
        let mut pending = self.pending.lock().unwrap();
        // The periodic tick may have occurred before recv_timeout took the wakeup.
        let _ = receiver.try_recv();
        std::mem::take(&mut *pending)
    }
}

fn apply_process_snapshot(
    index: &mut HashMap<u32, Vec<ProcessIdentity>>,
    agg: &mut Aggregator,
    processes: &mut [ProcessIdentity],
) {
    for process in processes.iter_mut() {
        // The sampler can publish a snapshot taken before an exit already seen by ETW.
        if process.end_ms.is_none() {
            process.end_ms = index
                .get(&process.key.pid)
                .and_then(|rows| rows.iter().find(|old| old.key == process.key))
                .and_then(|old| old.end_ms);
        }
        agg.processes.insert(process.clone());
    }
    index.clear();
    for process in processes {
        index
            .entry(process.key.pid)
            .or_default()
            .push(process.clone());
    }
}

struct InterfaceCapture {
    enabled: bool,
    boundary: i64,
    coverage_at: i64,
    last_sample: Option<i64>,
    ready: bool,
    adapters: HashSet<Id>,
}
impl InterfaceCapture {
    fn new(enabled: bool, at: i64) -> Self {
        Self {
            enabled,
            boundary: at,
            coverage_at: at,
            last_sample: None,
            ready: false,
            adapters: HashSet::new(),
        }
    }
    fn unavailable(&mut self, at: i64, state: CoverageState, coverage: &mut Vec<Coverage>) {
        if at > self.coverage_at {
            for id in &self.adapters {
                coverage.push(Coverage {
                    source: CoverageSource::Interface,
                    adapter_id: Some(*id),
                    range: TimeRange {
                        start_ms: self.coverage_at,
                        end_ms: at,
                    },
                    state,
                    quality_flags: if state == CoverageState::Disabled {
                        0
                    } else {
                        quality_flags::SOURCE_GAP
                    },
                    continue_previous: self.coverage_at > self.boundary,
                });
            }
            self.coverage_at = at;
        }
    }
    fn transition(
        &mut self,
        enabled: bool,
        at: i64,
        agg: &mut Aggregator,
        coverage: &mut Vec<Coverage>,
    ) {
        if enabled == self.enabled {
            return;
        }
        self.unavailable(
            at,
            if self.enabled {
                CoverageState::Failed
            } else {
                CoverageState::Disabled
            },
            coverage,
        );
        agg.reset_counters();
        self.enabled = enabled;
        self.boundary = at;
        self.last_sample = None;
        self.ready = false;
    }
    fn sample(
        &mut self,
        snapshot: &interfaces::Snapshot,
        hours: &[netfacet_core::history::HistoryHour],
        now: i64,
        agg: &mut Aggregator,
        coverage: &mut Vec<Coverage>,
    ) {
        self.adapters
            .extend(snapshot.adapters.iter().map(|a| a.network.id));
        if !self.enabled || snapshot.at_ms < self.boundary {
            return;
        }
        let hour = hours.iter().find(|h| h.contains(snapshot.at_ms));
        let gap = self
            .last_sample
            .is_some_and(|at| snapshot.at_ms - at > 2500 || snapshot.at_ms <= at);
        if gap || hour.is_none() || now.saturating_sub(snapshot.at_ms) > 2500 {
            self.unavailable(snapshot.at_ms.max(now), CoverageState::Failed, coverage);
            agg.reset_counters();
            self.ready = false;
            self.last_sample = None;
            if hour.is_none() || now.saturating_sub(snapshot.at_ms) > 2500 {
                return;
            }
        }
        let hour = hour.expect("validated hour");
        let mut complete_sample = false;
        for a in &snapshot.adapters {
            let NetworkIdentity::Adapter { class, .. } = a.network.identity else {
                continue;
            };
            if let Some(c) = agg.counter(
                CounterSample {
                    ts_ms: snapshot.at_ms,
                    adapter_id: a.network.id,
                    profile_id: a.profile.as_ref().map(|p| p.id),
                    luid: a.luid,
                    class,
                    octets: a.octets,
                    discontinuous: false,
                    boundary_uncertain: false,
                },
                hour,
            ) {
                complete_sample = true;
                coverage.push(c);
            }
        }
        self.ready = complete_sample;
        self.last_sample = Some(snapshot.at_ms);
        self.coverage_at = self.coverage_at.max(snapshot.at_ms);
    }
}

fn refresh_hours(
    hours: &mut Vec<netfacet_core::history::HistoryHour>,
    at: i64,
    load: impl FnOnce() -> windows::core::Result<Vec<netfacet_core::history::HistoryHour>>,
) -> windows::core::Result<&netfacet_core::history::HistoryHour> {
    let locate = |rows: &[netfacet_core::history::HistoryHour]| {
        let index = rows.partition_point(|hour| hour.range.end_ms <= at);
        rows.get(index).filter(|hour| hour.contains(at)).map(|_| index)
    };
    if let Some(index) = locate(hours) {
        return Ok(&hours[index]);
    }
    let fresh = load()?;
    let index = locate(&fresh).ok_or_else(crate::security::denied)?;
    *hours = fresh;
    Ok(&hours[index])
}

#[derive(Default)]
struct ProducerDrain {
    sampler_done: bool,
    etw_done: bool,
    events_empty: bool,
}
impl ProducerDrain {
    fn complete(&self) -> bool {
        self.sampler_done && self.etw_done && self.events_empty
    }
}
pub struct Runtime {
    pub shared: Arc<Shared>,
    aggregate: Option<std::thread::JoinHandle<()>>,
    sampler: Option<std::thread::JoinHandle<()>>,
    writer: Option<std::thread::JoinHandle<()>>,
    coordinator: Option<std::thread::JoinHandle<()>>,
}
impl Runtime {
    pub fn start(stop: Arc<AtomicBool>) -> windows::core::Result<Self> {
        let current_zone = crate::timezone::Zone::current()?;
        let (storage, ready, writer) = Storage::start(
            "C:\\ProgramData\\NetFacet\\data.db".into(),
            current_zone.id.clone(),
        );
        let initial = ready
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| crate::security::denied())?;
        let seed = match initial {
            Ok(s) => s,
            Err(e) => {
                crate::service::log(&format!("Storage startup failed: {e:?}"));
                Seed {
                    usage: vec![],
                    hosts: vec![],
                    process_usage: vec![],
                    rules: RuleSet::default(),
                    settings: SettingsSnapshot {
                        revision: 0,
                        history_time_zone: current_zone.id.clone(),
                        collection: CollectionSettings::default(),
                        storage: StorageSettings::default(),
                        limits: LimitsSettings::default(),
                        discovery: DiscoverySettings::default(),
                        notifications: NotificationSettings::default(),
                    },
                    sequence: 0,
                    apps: vec![],
                    networks: vec![],
                }
            }
        };
        crate::timezone::Zone::named(&seed.settings.history_time_zone)?;
        let (process_changes, process_change_rx) = ProcessRefreshQueue::new(4096);
        let started = storage.started;
        let shared = Arc::new(Shared {
            epoch: RwLock::new(format!("{}-{}", std::process::id(), now_ms())),
            jobs: Mutex::new(
                crate::jobs::JobManager::new(4, 16).map_err(|_| crate::security::denied())?,
            ),
            srum_status: Mutex::new(SrumStatus {
                state: JobState::Succeeded,
                job_id: None,
                last_run_ms: None,
                imported_range: None,
                cutoff_ms: None,
                imported_rows: 0,
                skipped_rows: 0,
                error: None,
            }),
            artifacts: crate::artifacts::ArtifactStore::open(std::path::Path::new(
                "C:\\ProgramData\\NetFacet",
            )),
            firewall: crate::firewall::FirewallWorker::start(),
            firewall_operations: Mutex::new(()),
            backup_active: Arc::new(AtomicBool::new(false)),
            connection_tracker: Mutex::new(Default::default()),
            maintenance: AtomicBool::new(false),
            database_gate: RwLock::new(()),
            sampler_paused: AtomicBool::new(false),
            aggregate_paused: AtomicBool::new(false),
            stop,
            ring: Mutex::new(
                LiveRing::new(seed.settings.collection.sample_interval_ms)
                    .expect("validated sample interval"),
            ),
            rules: RwLock::new(seed.rules.clone()),
            settings: RwLock::new(seed.settings),
            data: RwLock::new(Data {
                apps: seed.apps.into_iter().map(|a| (a.id, a)).collect(),
                networks: seed.networks.into_iter().map(|n| (n.id, n)).collect(),
                ..Data::default()
            }),
            storage,
            subscribers: Mutex::new(HashMap::new()),
            metrics: Arc::new(etw::Metrics::default()),
            os_metrics: Mutex::new(etw::OsMetrics::default()),
            component_status: Mutex::new(HashMap::new()),
            ipc_dropped: AtomicU64::new(0),
            lag: AtomicU64::new(0),
            events_per_second: Mutex::new(0.0),
            started,
            next_subscription: AtomicU64::new(1),
            process_changes,
            pages: Mutex::new(HashMap::new()),
        });
        shared.component("dns", ComponentState::Disabled, None);
        for name in [
            "firewall",
            "notifications",
            "artifacts",
            "connection_detail",
            "srum",
        ] {
            shared.component(name, ComponentState::Running, None);
        }
        if let Err(e) = &shared.artifacts {
            shared.component("artifacts", ComponentState::Failed, Some(e.message.clone()));
        }
        if let Err(e) = &shared.firewall {
            shared.component(
                "firewall",
                ComponentState::Unavailable,
                Some(e.message.clone()),
            );
        }
        shared.component("devices", ComponentState::Disabled, None);
        let (evidence_tx, evidence_rx) = mpsc::sync_channel(2);
        let coordinator_shared = shared.clone();
        let coordinator = std::thread::spawn(move || management_loop(coordinator_shared));
        let s = shared.clone();
        let sampler = std::thread::spawn(move || sample_loop(s, evidence_tx, process_change_rx));
        let s = shared.clone();
        let aggregate = std::thread::spawn(move || {
            let mut initial = AggregateSeed {
                usage: seed.usage,
                hosts: seed.hosts,
                process_usage: seed.process_usage,
                sequence: seed.sequence,
            };
            loop {
                let zone = match crate::timezone::Zone::named(
                    &s.settings.read().unwrap().history_time_zone,
                ) {
                    Ok(z) => z,
                    Err(e) => {
                        s.component("timezone", ComponentState::Failed, Some(e.to_string()));
                        break;
                    }
                };
                initial = aggregate_loop(
                    s.clone(),
                    &evidence_rx,
                    initial.usage,
                    initial.hosts,
                    initial.process_usage,
                    initial.sequence,
                    zone,
                );
                s.aggregate_paused.store(true, Ordering::Release);
                while s.maintenance.load(Ordering::Acquire) && !s.stop.load(Ordering::Acquire) {
                    std::thread::park_timeout(Duration::from_millis(10));
                }
                if s.stop.load(Ordering::Acquire) {
                    break;
                }
                if let Some(seed) = s.storage.recovered.lock().unwrap().take() {
                    initial = AggregateSeed {
                        usage: seed.usage,
                        hosts: seed.hosts,
                        process_usage: seed.process_usage,
                        sequence: seed.sequence,
                    };
                    // Restore published identities before releasing database_gate.
                }
                s.aggregate_paused.store(false, Ordering::Release);
            }
        });
        Ok(Self {
            shared,
            aggregate: Some(aggregate),
            sampler: Some(sampler),
            writer: Some(writer),
            coordinator: Some(coordinator),
        })
    }
    pub fn shutdown(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        let workers = self.shared.jobs.lock().unwrap().begin_shutdown();
        if let Some(thread) = self.coordinator.take() {
            if thread.join().is_err() {
                crate::service::log("Management coordinator panicked");
            }
        }
        if let Some(t) = self.sampler.take() {
            if t.join().is_err() {
                crate::service::log("Sampler panicked during shutdown");
            }
        }
        if let Some(t) = self.aggregate.take() {
            if t.join().is_err() {
                crate::service::log("Aggregator panicked during shutdown");
            }
        }
        // A sealed restore can still take the jobs mutex to invalidate the old epoch.
        // Join after dropping that mutex, with the SQLite writer available to finish the job.
        for worker in workers {
            if worker.join().is_err() {
                crate::service::log("Job worker panicked during shutdown");
            }
        }
        if let Some(t) = self.writer.take() {
            let _ = self
                .shared
                .storage
                .commands
                .send(crate::storage::Command::Stop);
            if t.join().is_err() {
                crate::service::log("Writer panicked during shutdown");
            }
        }
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub(crate) fn firewall_observe_apply(
    shared: &Shared,
    intents: Vec<netfacet_core::management::FirewallIntent>,
    apply: bool,
    pending_only: bool,
) -> Result<Vec<crate::firewall::FirewallResult>, ApiError> {
    firewall_observe_apply_with(intents, apply, pending_only, |intents, write| {
        let worker = shared.firewall()?;
        let response = if write {
            worker.submit_apply(intents)?
        } else {
            worker.submit_inspect(intents)?
        };
        // Do not release the operation barrier on timeout while COM may still mutate the OS.
        response.recv().map_err(|_| {
            error(
                ErrorCode::OsError,
                "Firewall worker disconnected; OS outcome unknown",
            )
        })?
    })
}
fn firewall_observe_apply_with(
    intents: Vec<netfacet_core::management::FirewallIntent>,
    apply: bool,
    pending_only: bool,
    mut perform: impl FnMut(
        Vec<netfacet_core::management::FirewallIntent>,
        bool,
    ) -> Result<Vec<crate::firewall::FirewallResult>, ApiError>,
) -> Result<Vec<crate::firewall::FirewallResult>, ApiError> {
    let pending: Vec<_> = intents
        .iter()
        .filter(|i| !pending_only || i.state == SyncState::Pending)
        .cloned()
        .collect();
    let mut results = perform(intents, false)?;
    if apply && !pending.is_empty() {
        // Inspect before recovery; never replay applied/drifted/failed intentions automatically.
        let applied = perform(pending, true)?;
        for result in applied {
            if let Some(old) = results.iter_mut().find(|r| r.intent.id == result.intent.id) {
                *old = result;
            }
        }
    }
    Ok(results)
}
fn management_loop(shared: Arc<Shared>) {
    // Reconcile only this database's intents. Restore suspends management and deliberately
    // does not run this startup path again; the user must explicitly enable it afterward.
    let startup = (|| -> Result<(), ApiError> {
        let _gate = shared.database_gate.read().unwrap();
        let _operation = shared.firewall_operation(&_gate);
        let (reply, rx) = mpsc::sync_channel(1);
        shared
            .storage
            .commands
            .try_send(crate::storage::Command::FirewallPrepare {
                request: Request::FirewallList {
                    page: PageRequest {
                        limit: 500,
                        cursor: None,
                    },
                },
                control: Default::default(),
                reply,
            })
            .map_err(|_| error(ErrorCode::Busy, "Startup firewall preparation queue full"))?;
        let (_, intents, apply) = rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| error(ErrorCode::Busy, "Startup firewall preparation deadline"))??;
        let results = firewall_observe_apply(&shared, intents, apply, true)?;
        let detail = results.iter().find_map(|r| r.error.clone());
        let (reply, rx) = mpsc::sync_channel(1);
        shared
            .storage
            .commands
            .try_send(crate::storage::Command::FirewallResults { results, reply })
            .map_err(|_| error(ErrorCode::Busy, "Startup firewall result queue full"))?;
        rx.recv_timeout(Duration::from_secs(10))
            .map_err(|_| error(ErrorCode::Busy, "Startup firewall persistence deadline"))??;
        shared.component(
            "firewall",
            if detail.is_some() {
                ComponentState::Failed
            } else {
                ComponentState::Running
            },
            detail,
        );
        Ok(())
    })();
    if let Err(e) = startup {
        shared.component("firewall", ComponentState::Failed, Some(e.message));
    }
    let mut next_scan = Instant::now();
    let mut previous = DiscoverySettings::default();
    while !shared.stop.load(Ordering::Acquire) {
        shared.cleanup_pages();
        shared.jobs.lock().unwrap().cleanup_expired();
        if let Ok(artifacts) = &shared.artifacts {
            artifacts.cleanup_expired();
        }
        let settings = shared.settings.read().unwrap().discovery.clone();
        if settings != previous {
            next_scan = Instant::now();
            previous = settings.clone();
        }
        if !settings.enabled {
            shared.component("devices", ComponentState::Disabled, None);
        } else if Instant::now() >= next_scan && !shared.maintenance.load(Ordering::Acquire) {
            let ids: Vec<_> = shared
                .data
                .read()
                .unwrap()
                .adapters
                .iter()
                .filter(|a| a.network.connected)
                .map(|a| a.network.id)
                .collect();
            for adapter_id in ids {
                if let Err(e) = crate::dispatch::execute(
                    &shared,
                    0,
                    Request::DevicesScan(DeviceScan {
                        adapter_id,
                        ipv4_cidr: None,
                    }),
                    &Permissions {
                        read: true,
                        manage_machine: true,
                    },
                    Default::default(),
                ) {
                    if e.code != ErrorCode::Busy {
                        shared.component("devices", ComponentState::Failed, Some(e.message));
                    }
                }
            }
            next_scan = Instant::now()
                + Duration::from_secs(u64::from(settings.scan_interval_minutes) * 60);
        }
        std::thread::park_timeout(Duration::from_millis(200));
    }
}

fn sample_network_identity(
    shared: &Shared,
    counters_enabled: bool,
    sample: impl FnOnce() -> windows::core::Result<interfaces::Snapshot>,
) -> interfaces::Snapshot {
    match sample() {
        Ok(v) => {
            shared.component(
                "interfaces",
                if counters_enabled {
                    ComponentState::Running
                } else {
                    ComponentState::Disabled
                },
                None,
            );
            shared.component("network_identity", ComponentState::Running, None);
            v
        }
        Err(e) => {
            let detail = Some(format!("Interface snapshot failed: {}", e.code().0));
            shared.component("network_identity", ComponentState::Failed, detail.clone());
            shared.component(
                "interfaces",
                if counters_enabled {
                    ComponentState::Failed
                } else {
                    ComponentState::Disabled
                },
                detail,
            );
            interfaces::Snapshot::default()
        }
    }
}
fn sample_loop(
    shared: Arc<Shared>,
    sender: mpsc::SyncSender<Evidence>,
    process_changes: Receiver<()>,
) {
    let mut table = crate::processes::ProcessTable::default();
    let mut persisted = HashMap::<ProcessKey, Option<i64>>::new();
    let mut dns_setting = None;
    let mut last_sampler_tick = Instant::now();
    let mut next_tick = last_sampler_tick;
    while !shared.stop.load(Ordering::Acquire) {
        if shared.maintenance.load(Ordering::Acquire) {
            shared.sampler_paused.store(true, Ordering::Release);
            while shared.maintenance.load(Ordering::Acquire) && !shared.stop.load(Ordering::Acquire)
            {
                std::thread::park_timeout(Duration::from_millis(10));
            }
            table = crate::processes::ProcessTable::default();
            persisted.clear();
            next_tick = Instant::now();
            shared.sampler_paused.store(false, Ordering::Release);
            continue;
        }
        let started = Instant::now();
        let changed = shared.process_changes.take(&process_changes);
        let periodic = started >= next_tick;
        let settings = shared.settings.read().unwrap().collection.clone();
        if periodic {
            next_tick = started + Duration::from_millis(settings.sample_interval_ms.min(1000) as u64);
            for pid in changed {
                table.observe(pid);
            }
        } else {
            table.refresh_changed(now_ms(), &changed);
        }
        let now = now_ms();
        if dns_setting != Some(settings.dns_enabled) {
            dns_setting = Some(settings.dns_enabled);
            if settings.dns_enabled {
                match crate::dns::probe_dns_client() {
                    Ok(report) => shared.component(
                        "dns",
                        if report.has_process_answers && report.has_ttl {
                            ComponentState::Running
                        } else {
                            ComponentState::Unavailable
                        },
                        Some(report.detail),
                    ),
                    Err(e) => {
                        shared.component("dns", ComponentState::Unavailable, Some(e.to_string()))
                    }
                }
            } else {
                shared.component("dns", ComponentState::Disabled, None);
            }
        }
        if last_sampler_tick.elapsed() > Duration::from_secs(10) {
            if shared
                .storage
                .commands
                .try_send(crate::storage::Command::DeviceResume)
                .is_err()
            {
                shared.component(
                    "devices",
                    ComponentState::Failed,
                    Some("Device resume barrier queue full".into()),
                );
            }
        }
        last_sampler_tick = Instant::now();
        let process_refresh_started = if !periodic {
            None
        } else if let Err(e) = table.refresh(now) {
            shared.component(
                "processes",
                ComponentState::Failed,
                Some(format!("Process snapshot failed: {}", e.code().0)),
            );
            None
        } else {
            shared.component("processes", ComponentState::Running, None);
            Some(started)
        };
        let interfaces = if periodic {
            sample_network_identity(&shared, settings.interfaces_enabled, interfaces::sample)
        } else {
            interfaces::Snapshot::default()
        };
        if let Some(e) = &interfaces.profile_error {
            shared.component(
                "network_profiles",
                ComponentState::Unavailable,
                Some(e.clone()),
            );
        } else if interfaces.at_ms > 0 {
            shared.component("network_profiles", ComponentState::Running, None);
        }
        let registrations: Vec<_> = table
            .processes
            .values()
            .filter(|p| persisted.get(&p.key).is_none_or(|end| *end != p.exit_ticks))
            .map(|p| crate::storage::Register {
                app: p.app.clone(),
                relative: p.relative_exe.clone(),
                process: ProcessIdentity {
                    key: p.key,
                    app_id: p.app.as_ref().filter(|a| a.id > 0).map(|a| a.id),
                    start_ms: unix_ms(p.key.start_time_utc),
                    end_ms: p.exit_ticks.map(unix_ms),
                },
            })
            .collect();
        let mut published = false;
        let needs_storage = periodic || !registrations.is_empty();
        let registration = if !needs_storage {
            Ok(Ok((registrations, interfaces)))
        } else {
            let (tx, rx) = mpsc::sync_channel(1);
            match shared.storage.commands.try_send(crate::storage::Command::Register {
                processes: registrations,
                networks: interfaces,
                reply: tx,
            }) {
                Ok(()) => rx.recv_timeout(Duration::from_secs(5)),
                Err(mpsc::TrySendError::Full(_)) => Ok(Err(error(
                    ErrorCode::Busy, "Identity registration queue full",
                ))),
                Err(mpsc::TrySendError::Disconnected(_)) => Err(mpsc::RecvTimeoutError::Disconnected),
            }
        };
        match registration {
                Ok(Ok((registrations, interfaces))) => {
                    if needs_storage {
                        shared.component("identity_storage", ComponentState::Running, None);
                    }
                    let mut apps = Vec::new();
                    for registered in registrations {
                        if let Some(process) = table.processes.get_mut(&registered.process.key) {
                            persisted.insert(registered.process.key, process.exit_ticks);
                            process.app = registered.app.clone();
                            process.relative_exe = registered.relative;
                        }
                        if let Some(app) = registered.app {
                            apps.push(app);
                        }
                    }
                    persisted.retain(|key, _| table.processes.contains_key(key));
                    let endpoint_at = now_ms();
                    let endpoint_ticks = (endpoint_at + 11_644_473_600_000) * 10_000;
                    let rules = shared.rules.read().unwrap();
                    let changed_flags: HashMap<_, _> = apps
                        .iter()
                        .map(|app| (app.id, rules.effective(app).flags))
                        .collect();
                    let owners: HashMap<_, _> = table
                        .processes
                        .values()
                        .filter(|process| {
                            process.key.start_time_utc <= endpoint_ticks && process.exit_ticks.is_none()
                        })
                        .map(|process| {
                            let app_id = process.app.as_ref().filter(|app| app.id > 0).map(|app| app.id);
                            let flags = app_id
                                .map(|id| changed_flags.get(&id).copied().unwrap_or_else(|| rules.flags(id)))
                                .unwrap_or_default();
                            (process.key.pid, (process, app_id, flags))
                        })
                        .collect();
                    drop(rules);
                    let mut endpoint_owners = HashMap::new();
                    let endpoint_table = match crate::connections::enumerate(
                        |pid| {
                            endpoint_owners
                                .entry(pid)
                                .or_insert_with(|| {
                                    let Some(&(p, app_id, flags)) = owners.get(&pid) else {
                                        return Default::default();
                                    };
                                    // The process census can precede endpoint enumeration.
                                    // If that handle exited, the PID alone cannot bind this row.
                                    if crate::security::process_times(p.handle.0).ok()
                                        != Some((p.key.start_time_utc, None))
                                    {
                                        return Default::default();
                                    }
                                    crate::connections::EndpointOwner {
                                        process: Some(p.key),
                                        app_id,
                                        proxy_core: flags.is_proxy_core,
                                        capture_disabled: flags.disable_app_capture,
                                    }
                                })
                                .clone()
                        },
                        endpoint_at,
                    ) {
                        Ok(table) => {
                            shared.component("endpoints", ComponentState::Running, None);
                            Some(table)
                        }
                        Err(e) => {
                            shared.component(
                                "endpoints",
                                ComponentState::Failed,
                                Some(e.to_string()),
                            );
                            None
                        }
                    };
                    let addresses = interfaces.addresses();
                    let endpoints = match &endpoint_table {
                        Some(table) => table.proxy_snapshot(addresses),
                        None => proxy::EndpointSnapshot {
                            local_addresses: addresses,
                            ..Default::default()
                        },
                    };
                    let processes = table
                        .processes
                        .values()
                        .map(|p| ProcessIdentity {
                            key: p.key,
                            app_id: p.app.as_ref().filter(|a| a.id > 0).map(|a| a.id),
                            start_ms: unix_ms(p.key.start_time_utc),
                            end_ms: p.exit_ticks.map(unix_ms),
                        })
                        .collect();
                    if publish_evidence(
                        &sender,
                        Evidence {
                            at_ms: now,
                            process_refresh_started,
                            interfaces: periodic.then_some(interfaces),
                            endpoints,
                            endpoint_table,
                            processes,
                            apps,
                        },
                        &shared.stop,
                    )
                    .is_err()
                    {
                        shared.component(
                            "sampler_queue",
                            ComponentState::Failed,
                            Some(
                                "Sampler evidence queue full; stale associations become unknown"
                                    .into(),
                            ),
                        );
                    } else if process_refresh_started.is_some() {
                        shared.component("sampler_queue", ComponentState::Running, None);
                    }
                    published = true;
                }
                Ok(Err(e)) => {
                    shared.component("identity_storage", ComponentState::Failed, Some(e.message))
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => shared.component(
                    "identity_storage",
                    ComponentState::Failed,
                    Some("Identity storage disconnected".into()),
                ),
                Err(mpsc::RecvTimeoutError::Timeout) => shared.component(
                    "identity_storage",
                    ComponentState::Failed,
                    Some("Identity registration deadline exceeded".into()),
                ),
        }
        if !published {
            // Storage failures must never freeze old live PID lifecycles. Identities without a durable
            // AppId remain anonymous; network/proxy evidence is withheld rather than reused stale.
            let processes = table
                .processes
                .values()
                .map(|p| ProcessIdentity {
                    key: p.key,
                    app_id: p.app.as_ref().filter(|a| a.id > 0).map(|a| a.id),
                    start_ms: unix_ms(p.key.start_time_utc),
                    end_ms: p.exit_ticks.map(unix_ms),
                })
                .collect();
            if publish_evidence(
                &sender,
                Evidence {
                    at_ms: now,
                    process_refresh_started,
                    interfaces: Some(interfaces::Snapshot::default()),
                    endpoints: proxy::EndpointSnapshot::default(),
                    endpoint_table: None,
                    processes,
                    apps: vec![],
                },
                &shared.stop,
            )
            .is_err()
            {
                shared.component("sampler_queue",ComponentState::Failed,Some("Lifecycle evidence queue full; event attribution requires a fresh snapshot".into()));
            }
        }
        while Instant::now() < next_tick && !shared.stop.load(Ordering::Acquire) {
            let wait = next_tick.saturating_duration_since(Instant::now());
            match process_changes.recv_timeout(wait.min(Duration::from_millis(50))) {
                Ok(()) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => return,
            }
        }
    }
}

fn publish_evidence<T>(
    sender: &mpsc::SyncSender<T>,
    sample: T,
    stop: &AtomicBool,
) -> Result<(), ()> {
    match sender.try_send(sample) {
        Ok(()) => Ok(()),
        Err(mpsc::TrySendError::Full(sample)) if stop.load(Ordering::Acquire) => {
            sender.send(sample).map_err(|_| ())
        }
        Err(_) => Err(()),
    }
}

#[derive(Hash, PartialEq, Eq)]
struct HostFactKey {
    hour: i64,
    app: Option<Id>,
    adapter: Option<Id>,
    profile: Option<Id>,
    scope: Scope,
    host: String,
    ip: String,
    evidence: u8,
}
impl From<&HostUsage> for HostFactKey {
    fn from(h: &HostUsage) -> Self {
        Self {
            hour: h.hour_ms,
            app: h.app_id,
            adapter: h.adapter_id,
            profile: h.profile_id,
            scope: h.scope,
            host: h.host.clone(),
            ip: h.remote_ip.clone(),
            evidence: h.evidence as u8,
        }
    }
}
struct AggregateSeed {
    usage: Vec<UsageRow>,
    hosts: Vec<HostUsage>,
    process_usage: Vec<netfacet_core::detail::ProcessUsageRow>,
    sequence: u64,
}

fn packet_process(
    index: &HashMap<u32, Vec<ProcessIdentity>>,
    snapshot_at: i64,
    pid: u32,
    ticks: i64,
) -> Option<ProcessKey> {
    let at = unix_ms(ticks);
    if at > snapshot_at + 1500 {
        return None;
    }
    let mut candidates = index
        .get(&pid)?
        .iter()
        .filter(|p| ticks >= p.key.start_time_utc && p.end_ms.is_none_or(|end| at < end));
    let process = candidates.next()?.key;
    candidates.next().is_none().then_some(process)
}

fn aggregate_loop(
    shared: Arc<Shared>,
    evidence_rx: &Receiver<Evidence>,
    initial: Vec<UsageRow>,
    initial_hosts: Vec<HostUsage>,
    initial_processes: Vec<netfacet_core::detail::ProcessUsageRow>,
    mut sequence: u64,
    zone: crate::timezone::Zone,
) -> AggregateSeed {
    let (event_tx, event_rx) = mpsc::sync_channel(etw::QUEUE_CAPACITY);
    let mut session: Option<etw::Session> = None;
    let mut session_os_base = etw::OsMetrics::default();
    let mut attempted = false;
    let mut agg = Aggregator::default();
    let mut absolute: HashMap<UsageKey, UsageRow> =
        initial.into_iter().map(|r| (r.key.clone(), r)).collect();
    let mut absolute_hosts: HashMap<_, _> = initial_hosts
        .into_iter()
        .map(|r| (HostFactKey::from(&r), r))
        .collect();
    let host_bytes = |row: &HostUsage| row.host.len() + row.remote_ip.len();
    let mut host_text_bytes = absolute_hosts.values().map(host_bytes).sum::<usize>();
    let mut absolute_processes: HashMap<_, _> = initial_processes
        .into_iter()
        .map(|r| (r.key.clone(), r))
        .collect();
    let mut interfaces = interfaces::Snapshot::default();
    let mut address_index = interfaces.address_index();
    let mut endpoints = proxy::EndpointSnapshot::default();
    let mut local_tcp = LocalTcp::default();
    let mut hours = match zone.hours(now_ms()) {
        Ok(h) => h,
        Err(e) => {
            shared.component("timezone", ComponentState::Failed, Some(e.to_string()));
            return AggregateSeed {
                usage: absolute.into_values().collect(),
                hosts: absolute_hosts.into_values().collect(),
                process_usage: absolute_processes.into_values().collect(),
                sequence,
            };
        }
    };
    let mut frame_start = now_ms();
    let mut last_frame = Instant::now();
    let mut last_poll = Instant::now();
    let mut last_commit = Instant::now();
    let mut seq = 0;
    let mut last_loss = 0;
    let mut last_decode = 0;
    let mut last_events = 0;
    let mut last_connection_snapshot = Instant::now() - Duration::from_secs(1);
    let mut health_at = frame_start;
    let mut first_health_interval = true;
    let mut coverage: Vec<Coverage> = Vec::new();
    let mut ack: Option<Receiver<Result<i64, ApiError>>> = None;
    let mut inflight: Option<Arc<UsageBatch>> = None;
    let mut pending_gap: Option<i64> = None;
    let mut stopping = false;
    let mut final_submitted = false;
    let mut final_acked = false;
    let mut interval_flags = 0;
    let mut etw_healthy = false;
    let mut dirty = HashSet::new();
    let mut name_cache = crate::dns::NameCache::default();
    let mut ptr: Option<crate::dns::PtrResolver> = None;
    let mut ptr_attempted = false;
    let mut process_index = HashMap::<u32, Vec<ProcessIdentity>>::new();
    let mut process_snapshot_at = 0;
    let mut last_process_event_failure = None;
    let mut activity = HashMap::<Id, i64>::new();
    let mut initialized = shared.storage.status.lock().unwrap().failed.is_none();
    let mut udp_flows = HashMap::<(ProcessKey, proxy::Socket, proxy::Socket), i64>::new();
    let mut udp_overflow = false;
    let mut capture = InterfaceCapture::new(
        shared
            .settings
            .read()
            .unwrap()
            .collection
            .interfaces_enabled,
        frame_start,
    );
    capture.adapters.extend(
        shared
            .data
            .read()
            .unwrap()
            .networks
            .values()
            .filter_map(|n| matches!(n.identity, NetworkIdentity::Adapter { .. }).then_some(n.id)),
    );
    let mut drain = ProducerDrain::default();
    loop {
        if let Some(seed) = shared.storage.recovered.lock().unwrap().take() {
            sequence = sequence.max(seed.sequence);
            if !initialized {
                absolute = seed.usage.into_iter().map(|r| (r.key.clone(), r)).collect();
                absolute_hosts = seed
                    .hosts
                    .into_iter()
                    .map(|r| (HostFactKey::from(&r), r))
                    .collect();
                host_text_bytes = absolute_hosts.values().map(host_bytes).sum();
                absolute_processes = seed
                    .process_usage
                    .into_iter()
                    .map(|r| (r.key.clone(), r))
                    .collect();
                initialized = true;
            }
            let epoch = shared.epoch();
            shared.publish_rules(&epoch, seed.rules);
            shared.publish_settings(&epoch, seed.settings);
            let mut data = shared.data.write().unwrap();
            for app in seed.apps {
                data.apps.insert(app.id, app);
            }
            for network in seed.networks {
                data.networks.entry(network.id).or_insert(network);
            }
        }
        let settings = shared.settings.read().unwrap().collection.clone();
        let clock_now = now_ms();
        if settings.dns_enabled && !ptr_attempted {
            ptr_attempted = true;
            match crate::dns::PtrResolver::start() {
                Ok(worker) => {
                    ptr = Some(worker);
                    shared.component("dns_ptr", ComponentState::Running, None);
                }
                Err(e) => shared.component("dns_ptr", ComponentState::Failed, Some(e.to_string())),
            }
        } else if !settings.dns_enabled {
            ptr = None;
            ptr_attempted = false;
            name_cache.clear();
            shared.component("dns_ptr", ComponentState::Disabled, None);
        }
        if let Some(worker) = &mut ptr {
            worker.drain(&mut name_cache);
        }
        // Lookup checks both TTL clocks. Reclaim expired entries on the health tick.
        if last_poll.elapsed() >= Duration::from_secs(1) {
            name_cache.expire(clock_now);
        }
        stopping |=
            shared.stop.load(Ordering::Acquire) || shared.maintenance.load(Ordering::Acquire);
        capture.transition(
            settings.interfaces_enabled,
            clock_now,
            &mut agg,
            &mut coverage,
        );
        let mut clock_healthy = match refresh_hours(&mut hours, clock_now, || zone.hours(clock_now))
        {
            Ok(_) => {
                shared.component("timezone", ComponentState::Running, None);
                true
            }
            Err(e) => {
                shared.component("timezone", ComponentState::Failed, Some(e.to_string()));
                capture.ready = false;
                agg.reset_counters();
                pending_gap.get_or_insert(clock_now);
                false
            }
        };
        if settings.etw_enabled && !attempted && !stopping && local_tcp.is_drained() {
            attempted = true;
            session_os_base = shared.os_metrics.lock().unwrap().clone();
            match etw::Session::start(event_tx.clone(), shared.metrics.clone()) {
                Ok(s) => {
                    local_tcp.clear();
                    session = Some(s);
                    etw_healthy = true;
                    shared.component("etw", ComponentState::Running, None);
                }
                Err(e) => {
                    shared.component(
                        "etw",
                        ComponentState::Unavailable,
                        Some(format!("StartTrace failed: {}", e.code().0)),
                    );
                    shared.component("process_events", ComponentState::Unavailable, None);
                }
            }
        }
        if (!settings.etw_enabled || stopping) && session.is_some() {
            if let Ok(os) = session.as_mut().unwrap().poll() {
                *shared.os_metrics.lock().unwrap() = os.including(&session_os_base);
            }
            if let Err(e) = session.as_mut().unwrap().stop() {
                shared.component("etw", ComponentState::Failed, Some(e.to_string()));
                etw_healthy = false;
            }
            session = None;
        }
        if !settings.etw_enabled {
            attempted = false;
            shared.component("etw", ComponentState::Disabled, None);
            last_process_event_failure = None;
            shared.component("process_events", ComponentState::Disabled, None);
        }
        if shared.stop.load(Ordering::Acquire) {
            stopping = true;
        }
        drain.etw_done = stopping && session.is_none();
        loop {
            let mut e = match evidence_rx.try_recv() {
                Ok(e) => e,
                Err(mpsc::TryRecvError::Empty) => {
                    if shared.maintenance.load(Ordering::Acquire)
                        && shared.sampler_paused.load(Ordering::Acquire)
                    {
                        drain.sampler_done = true;
                    }
                    break;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    drain.sampler_done = true;
                    if !stopping && session.is_some() && !shared.stop.load(Ordering::Acquire) {
                        last_process_event_failure = Some(Instant::now());
                        shared.component(
                            "process_events",
                            ComponentState::Failed,
                            Some("Process refresh sampler disconnected".into()),
                        );
                    }
                    break;
                }
            };
            if let Some(started) = e.process_refresh_started {
                process_snapshot_at = e.at_ms;
                if !stopping
                    && session.is_some()
                    && last_process_event_failure.is_none_or(|failure| started > failure)
                {
                    shared.component("process_events", ComponentState::Running, None);
                    last_process_event_failure = None;
                }
            }
            endpoints = e.endpoints;
            if e.interfaces.is_none() {
                endpoints.local_addresses = interfaces.addresses();
            }
            if let Some(table) = e.endpoint_table {
                if let Err(e) = shared.connection_tracker.lock().unwrap().refresh(table) {
                    shared.component("connection_detail", ComponentState::Failed, Some(e.message));
                }
            }
            apply_process_snapshot(&mut process_index, &mut agg, &mut e.processes);
            {
                let mut data = shared.data.write().unwrap();
                data.processes = e.processes;
                if !e.apps.is_empty() {
                    shared.rules.write().unwrap().register_apps(e.apps.iter().cloned());
                    data.apps.extend(e.apps.into_iter().map(|app| (app.id, app)));
                }
            }
            let Some(snapshot) = e.interfaces else { continue };
            interfaces = snapshot;
            address_index = interfaces.address_index();
            if interfaces.at_ms > 0 {
                if let Err(e) = refresh_hours(&mut hours, interfaces.at_ms, || {
                    zone.hours(interfaces.at_ms)
                }) {
                    shared.component("timezone", ComponentState::Failed, Some(e.to_string()));
                    clock_healthy = false;
                }
            }
            capture.sample(
                &interfaces,
                if clock_healthy { &hours } else { &[] },
                clock_now,
                &mut agg,
                &mut coverage,
            );
            let mut data = shared.data.write().unwrap();
            data.adapters = interfaces.adapters.clone();
            for n in data.networks.values_mut() {
                n.connected = false;
                n.linked_ids.clear();
            }
            for a in &interfaces.adapters {
                data.networks.insert(a.network.id, a.network.clone());
                if let Some(p) = &a.profile {
                    let profile = data.networks.entry(p.id).or_insert_with(|| p.clone());
                    profile.connected = p.connected;
                    profile.removed = p.removed;
                    profile.name = p.name.clone();
                    for id in &p.linked_ids {
                        if !profile.linked_ids.contains(id) {
                            profile.linked_ids.push(*id);
                        }
                    }
                }
            }
        }
        let mut consumed = 0;
        let mut producer_empty = false;
        while consumed < 8192 {
            let ready = if producer_empty || consumed >= 4096 {
                local_tcp.ready(clock_now, producer_empty && session.is_none())
            } else {
                None
            };
            let (event, deferred) = if let Some(packet) = ready {
                (etw::Event::Traffic(packet), true)
            } else if producer_empty {
                break;
            } else if let Ok(event) = event_rx.try_recv() {
                shared.metrics.depth.fetch_sub(1, Ordering::Relaxed);
                (event, false)
            } else {
                producer_empty = true;
                continue;
            };
            consumed += 1;
            match event {
                etw::Event::Process { pid, ticks, exited } => {
                    if exited {
                        if let Some(processes) = process_index.get_mut(&pid) {
                            for p in processes
                                .iter_mut()
                                .filter(|p| p.key.start_time_utc <= ticks && p.end_ms.is_none())
                            {
                                p.end_ms = Some(unix_ms(ticks));
                                agg.processes.insert(p.clone());
                            }
                        }
                    }
                    if !stopping && session.is_some() && !shared.stop.load(Ordering::Acquire) {
                        let problem = match shared.process_changes.request(pid) {
                            Ok(()) => None,
                            Err(mpsc::TrySendError::Full(_)) => Some(
                                "Process refresh queue full; periodic handle snapshots remain authoritative",
                            ),
                            Err(mpsc::TrySendError::Disconnected(_)) => {
                                Some("Process refresh sampler disconnected")
                            }
                        };
                        if let Some(detail) = problem {
                            last_process_event_failure = Some(Instant::now());
                            if !shared.stop.load(Ordering::Acquire) {
                                shared.component(
                                    "process_events",
                                    ComponentState::Failed,
                                    Some(detail.into()),
                                );
                            }
                        }
                    }
                }
                etw::Event::TcpOpened(packet, _) | etw::Event::TcpClosed(packet) => {
                    let accepted = match event {
                        etw::Event::TcpOpened(_, accepted) => Some(accepted),
                        _ => None,
                    };
                    local_tcp.record(&packet, accepted, &endpoints);
                    let at = unix_ms(packet.ticks);
                    let key = packet_process(
                        &process_index,
                        process_snapshot_at,
                        packet.pid,
                        packet.ticks,
                    );
                    let app = agg.processes.resolve(key, at).and_then(|p| p.app_id);
                    let rules = shared.rules.read().unwrap();
                    let owner = crate::connections::EndpointOwner {
                        process: key,
                        app_id: app,
                        proxy_core: app.is_some_and(|id| rules.flags(id).is_proxy_core),
                        capture_disabled: app.is_some_and(|id| rules.flags(id).disable_app_capture),
                    };
                    let mut tracker = shared.connection_tracker.lock().unwrap();
                    if let Some(accepted) = accepted {
                        if let Err(e) = tracker.tcp_open(&packet, &owner, accepted) {
                            shared.component(
                                "connection_detail",
                                ComponentState::Failed,
                                Some(e.message),
                            );
                        }
                    } else {
                        if let Err(e) = tracker.tcp_close(&packet, key) {
                            shared.component(
                                "connection_detail",
                                ComponentState::Failed,
                                Some(e.message),
                            );
                        }
                    }
                }
                etw::Event::Traffic(packet) => {
                    let is_local_tcp = endpoints.local_tcp(&packet);
                    let at = unix_ms(packet.ticks);
                    if !deferred {
                        shared.lag.fetch_max(
                            now_ms().saturating_sub(at).max(0) as u64,
                            Ordering::Relaxed,
                        );
                    }
                    if is_local_tcp && !deferred && local_tcp.defer(packet) {
                        continue;
                    }
                    let hour = match refresh_hours(&mut hours, at, || zone.hours(at)) {
                        Ok(hour) => hour,
                        Err(e) => {
                            shared.component("timezone", ComponentState::Failed, Some(e.to_string()));
                            clock_healthy = false;
                            pending_gap.get_or_insert(at);
                            continue;
                        }
                    };
                    let key = packet_process(
                        &process_index,
                        process_snapshot_at,
                        packet.pid,
                        packet.ticks,
                    );
                    let rules = shared.rules.read().unwrap();
                    let app = agg.processes.resolve(key, at).and_then(|p| p.app_id);
                    if packet.transport == proxy::Transport::Udp {
                        if let Some(key) = key {
                            let flow = (key, packet.local, packet.remote);
                            if udp_flows.len() < 65_536 || udp_flows.contains_key(&flow) {
                                udp_flows.insert(flow, at);
                            } else {
                                udp_overflow = true;
                            }
                        }
                    }
                    let proxy = app.is_some_and(|id| rules.flags(id).is_proxy_core);
                    let local_leg = if is_local_tcp != deferred {
                        // An overflowing reorder window or changed local addresses leave the leg unproven.
                        LocalLeg::Unresolved
                    } else {
                        local_tcp.classify(
                            &packet,
                            &endpoints,
                            key,
                            |pid, ticks| {
                                packet_process(&process_index, process_snapshot_at, pid, ticks)
                            },
                            |process| {
                                agg.processes
                                    .resolve(Some(process), at)
                                    .and_then(|identity| identity.app_id)
                                    .map(|id| rules.flags(id).is_proxy_core)
                            },
                        )
                    };
                    let (adapter_id, profile_id, on_link, index) =
                        interfaces.association(&address_index, packet.local.address, packet.remote.address, at);
                    let label = name_cache.lookup(key, adapter_id, packet.remote.address, at);
                    if label.is_none() {
                        if let Some(worker) = &mut ptr {
                            worker.request(packet.remote.address, adapter_id, index);
                        }
                    }
                    let owner = crate::connections::EndpointOwner {
                        process: key,
                        app_id: app,
                        proxy_core: proxy,
                        capture_disabled: app.is_some_and(|id| rules.flags(id).disable_app_capture),
                    };
                    if let Err(e) = shared.connection_tracker.lock().unwrap().observe(
                        &packet,
                        &owner,
                        adapter_id,
                        profile_id,
                        label.as_ref().map(|l| l.name.as_str()),
                    ) {
                        shared.component(
                            "connection_detail",
                            ComponentState::Failed,
                            Some(e.message),
                        );
                    }
                    let remote_ip = packet.remote.address.to_string();
                    agg.traffic(
                        &TrafficEvent {
                            ts_ms: at,
                            process: key,
                            adapter_id,
                            profile_id,
                            bytes: if packet.receive {
                                Bytes {
                                    rx: packet.size as u64,
                                    tx: 0,
                                }
                            } else {
                                Bytes {
                                    rx: 0,
                                    tx: packet.size as u64,
                                }
                            },
                            local_leg,
                            on_link,
                            host: Some((
                                label
                                    .as_ref()
                                    .map(|l| l.name.clone())
                                    .unwrap_or_else(|| remote_ip.clone()),
                                remote_ip,
                                label.map_or(NameEvidence::Ip, |l| l.evidence),
                            )),
                        },
                        hour,
                        &rules,
                    );
                    if let Some(app) = app {
                        activity.insert(app, at);
                    }
                }
            }
        }
        drain.events_empty = producer_empty && local_tcp.is_drained();
        if last_connection_snapshot.elapsed() >= Duration::from_secs(1) {
            let snapshot = Arc::new(shared.connection_tracker.lock().unwrap().snapshot());
            let previous = shared
                .data
                .write()
                .unwrap()
                .connection_snapshot
                .replace(snapshot);
            drop(previous);
            last_connection_snapshot = Instant::now();
        }
        let frame_end = Instant::now();
        let now = now_ms();
        let frame_elapsed = frame_end.duration_since(last_frame);
        let drained = stopping && drain.complete();
        if !final_submitted && (last_poll.elapsed() >= Duration::from_secs(1) || drained) {
            if !settings.interfaces_enabled {
                capture.unavailable(now, CoverageState::Disabled, &mut coverage);
            } else if !clock_healthy
                || capture
                    .last_sample
                    .is_none_or(|at| now.saturating_sub(at) > 2500)
            {
                capture.ready = false;
                capture.unavailable(now, CoverageState::Failed, &mut coverage);
                agg.reset_counters();
            }
        }
        if !final_submitted && (last_poll.elapsed() >= Duration::from_secs(1) || drained) {
            let elapsed = last_poll.elapsed().as_secs_f64();
            let events = shared.metrics.events.load(Ordering::Relaxed);
            *shared.events_per_second.lock().unwrap() =
                (events - last_events) as f64 / elapsed.max(0.001);
            last_events = events;
            if let Some(s) = session.as_mut() {
                match s.poll() {
                    Ok(os) => {
                        *shared.os_metrics.lock().unwrap() = os.including(&session_os_base);
                        etw_healthy = true;
                    }
                    Err(e) => {
                        etw_healthy = false;
                        shared.component(
                            "etw",
                            ComponentState::Failed,
                            Some(format!("ETW health query failed: {}", e.code().0)),
                        );
                    }
                }
            }
            let os = shared.os_metrics.lock().unwrap().clone();
            let loss = os.events_lost
                + shared.metrics.queue_dropped.load(Ordering::Relaxed)
                + os.realtime_buffers_lost
                + os.log_buffers_lost;
            let decode = shared.metrics.decode_errors.load(Ordering::Relaxed);
            if loss > last_loss || decode > last_decode {
                local_tcp.clear();
            }
            local_tcp.expire(now);
            let mut flags = 0;
            if loss > last_loss {
                flags |= quality_flags::ETW_LOSS;
            }
            if decode > last_decode {
                flags |= quality_flags::DECODE_LOSS;
            }
            if settings.etw_enabled && !etw_healthy {
                flags |= quality_flags::SOURCE_GAP;
            }
            interval_flags |= flags;
            let state = if !settings.etw_enabled {
                CoverageState::Disabled
            } else if !etw_healthy {
                CoverageState::Failed
            } else if flags != 0 {
                CoverageState::Partial
            } else {
                CoverageState::Complete
            };
            if flags != 0 {
                shared
                    .connection_tracker
                    .lock()
                    .unwrap()
                    .mark_quality(flags);
                for row in absolute_processes.values_mut().filter(|r| {
                    hours.iter().any(|h| {
                        h.range.start_ms == r.key.usage.hour_ms && h.range.end_ms > health_at
                    })
                }) {
                    row.quality_flags |= flags;
                }
                for row in absolute_hosts.values_mut().filter(|r| {
                    hours
                        .iter()
                        .any(|h| h.range.start_ms == r.hour_ms && h.range.end_ms > health_at)
                }) {
                    row.quality_flags |= flags;
                }
                for row in absolute.values_mut().filter(|r| {
                    hours.iter().any(|h| {
                        h.range.start_ms == r.key.hour_ms
                            && h.range.start_ms < now
                            && h.range.end_ms > health_at
                    })
                }) {
                    row.quality_flags |= flags;
                    dirty.insert(row.key.clone());
                }
                coverage.push(agg.mark_etw_quality(
                    TimeRange {
                        start_ms: health_at,
                        end_ms: now.max(health_at + 1),
                    },
                    flags,
                    &hours,
                ));
            } else {
                coverage.push(Coverage {
                    source: CoverageSource::Etw,
                    adapter_id: None,
                    range: TimeRange {
                        start_ms: health_at,
                        end_ms: now.max(health_at + 1),
                    },
                    state,
                    quality_flags: 0,
                    continue_previous: !first_health_interval,
                });
            }
            first_health_interval = false;
            health_at = now;
            last_loss = loss;
            last_decode = decode;
            last_poll = Instant::now();
            agg.processes.expire(now);
        }
        if !final_submitted
            && (frame_elapsed >= Duration::from_millis(settings.sample_interval_ms as u64)
                || drained)
        {
            let elapsed = frame_elapsed.as_millis() as u64;
            seq += 1;
            let rows: Vec<_> = agg.usage().cloned().collect();
            let details = agg.batch(0);
            let mut dimensions = Vec::<AppNetworkAmount>::new();
            for r in &rows {
                let amount = Amount {
                    bytes: r.bytes,
                    availability: Availability::Complete,
                    quality_flags: r.quality_flags,
                };
                if let Some(d) = dimensions.iter_mut().find(|d| {
                    d.scope == r.key.scope
                        && d.app_id == r.key.app_id
                        && d.adapter_id == r.key.adapter_id
                        && d.profile_id == r.key.profile_id
                }) {
                    d.amount.bytes.rx += amount.bytes.rx;
                    d.amount.bytes.tx += amount.bytes.tx;
                    d.amount.quality_flags |= amount.quality_flags;
                } else {
                    dimensions.push(AppNetworkAmount {
                        scope: r.key.scope,
                        app_id: r.key.app_id,
                        adapter_id: r.key.adapter_id,
                        profile_id: r.key.profile_id,
                        amount,
                    });
                }
            }
            let rules = shared.rules.read().unwrap().clone();
            udp_flows.retain(|_, at| now.saturating_sub(*at) <= 30_000);
            if udp_flows.is_empty() {
                udp_overflow = false;
            }
            {
                let mut data = shared.data.write().unwrap();
                data.connections.clear();
                data.process_connections.clear();
                data.process_rates = details.process_usage.clone();
                for detail in &details.process_usage {
                    if detail.bytes.total() > 0 {
                        data.process_last_active.insert(detail.key.process, now);
                    }
                }
                data.process_last_active.retain(|_, at| now - *at < 5000);
                for endpoint in endpoints.endpoints.iter().filter(|e| {
                    e.transport == proxy::Transport::Tcp && !e.listening && e.remote.is_some()
                }) {
                    if let Some(app) = agg
                        .processes
                        .resolve(endpoint.process, now)
                        .and_then(|p| p.app_id)
                    {
                        *data.connections.entry(app).or_default() += 1;
                        if let Some(key) = endpoint.process {
                            *data.process_connections.entry(key).or_default() += 1;
                        }
                    }
                }
                for ((key, _, _), at) in &udp_flows {
                    *data.process_connections.entry(*key).or_default() += 1;
                    if let Some(app) = agg
                        .processes
                        .resolve(Some(*key), *at)
                        .and_then(|p| p.app_id)
                    {
                        *data.connections.entry(app).or_default() += 1;
                    }
                }
                data.connection_counts_at =
                    (!udp_overflow && endpoints.at_ms > 0).then_some(endpoints.at_ms);
            }
            let mut scope_rates = Vec::new();
            for scope in [
                Scope::App,
                Scope::Physical,
                Scope::Proxy,
                Scope::Lan,
                Scope::Virtual,
                Scope::Unattributed,
            ] {
                let interface = matches!(scope, Scope::Physical | Scope::Virtual);
                let enabled = if interface {
                    settings.interfaces_enabled
                } else {
                    settings.etw_enabled
                };
                let running = if interface {
                    capture.ready
                        && interfaces.at_ms > 0
                        && now - interfaces.at_ms < 2500
                        && clock_healthy
                } else {
                    etw_healthy && clock_healthy
                };
                let mut amount = Amount {
                    bytes: Bytes::default(),
                    availability: if !enabled {
                        Availability::Disabled
                    } else if !running {
                        Availability::NoData
                    } else {
                        Availability::Complete
                    },
                    quality_flags: if interface { 0 } else { interval_flags },
                };
                for d in dimensions.iter().filter(|d| d.scope == scope) {
                    if scope == Scope::App
                        && d.app_id
                            .is_some_and(|id| excludes_from_app_net(rules.flags(id)))
                    {
                        continue;
                    }
                    amount.bytes.rx += d.amount.bytes.rx;
                    amount.bytes.tx += d.amount.bytes.tx;
                    amount.quality_flags |= d.amount.quality_flags;
                }
                if amount.quality_flags != 0 && running {
                    amount.availability = Availability::Partial;
                }
                scope_rates.push(ScopeRate {
                    scope,
                    amount,
                    rate: None,
                });
            }
            let mut per_app_rates = Vec::new();
            let mut per_network_rates = Vec::new();
            for d in &dimensions {
                if let Some(id) = d.app_id {
                    per_app_rates.push(AppRate {
                        app_id: id,
                        scope: d.scope,
                        amount: d.amount,
                        rate: None,
                    });
                }
                per_network_rates.push(NetworkRate {
                    adapter_id: d.adapter_id,
                    profile_id: d.profile_id,
                    scope: d.scope,
                    amount: d.amount,
                    rate: None,
                });
            }
            let sample = LiveSample {
                seq,
                start_ms: frame_start,
                ts_ms: now,
                elapsed_ms: elapsed,
                scope_rates,
                per_app_rates,
                per_network_rates,
            };
            let published = {
                let mut ring = shared.ring.lock().unwrap();
                if let Err(e) = ring.set_interval(settings.sample_interval_ms) {
                    shared.component("ring", ComponentState::Failed, Some(e.to_string()));
                }
                let monotonic_ms = frame_end.duration_since(shared.started).as_millis() as u64;
                match ring.push_detailed(sample, monotonic_ms, dimensions.clone()) {
                    Ok(gaps) => ring.latest().map(|sample| (sample, gaps)),
                    Err(e) => {
                        shared.component("ring", ComponentState::Failed, Some(e.to_string()));
                        None
                    }
                }
            };
            if let Some((sample, gaps)) = published {
                {
                    let mut data = shared.data.write().unwrap();
                    data.current = Some(sample.clone());
                    data.last_active.extend(activity.drain());
                }
                let subscribers: Vec<_> = shared
                    .subscribers
                    .lock()
                    .unwrap()
                    .values()
                    .cloned()
                    .collect();
                for sub in subscribers {
                    let dropped = sub
                        .lock()
                        .unwrap()
                        .publish(&sample, &dimensions, &gaps, &rules);
                    shared.ipc_dropped.fetch_add(dropped, Ordering::Relaxed);
                }
            }
            drop(rules);
            // Persistent absolute values are separate from interval aggregates and bounded independently.
            let estimate = (absolute.capacity() + rows.len())
                * (std::mem::size_of::<UsageRow>() + std::mem::size_of::<UsageKey>() + 32)
                * 4
                + coverage.len() * std::mem::size_of::<Coverage>()
                + (absolute_processes.capacity() + details.process_usage.len())
                    * (std::mem::size_of::<netfacet_core::detail::ProcessUsageRow>() + 64)
                    * 4
                + (absolute_hosts.capacity() + details.hosts.len())
                    * (std::mem::size_of::<HostUsage>() + 64)
                    * 4
                + absolute_hosts
                    .values()
                    .chain(details.hosts.iter())
                    .map(|h| (h.host.capacity() + h.remote_ip.capacity()) * 4)
                    .sum::<usize>();
            let persist = estimate < crate::storage::PENDING_BUDGET && pending_gap.is_none();
            if persist {
                for r in rows {
                    dirty.insert(r.key.clone());
                    let value = absolute.entry(r.key.clone()).or_insert(UsageRow {
                        key: r.key,
                        bytes: Bytes::default(),
                        quality_flags: 0,
                    });
                    value.bytes.rx += r.bytes.rx;
                    value.bytes.tx += r.bytes.tx;
                    value.quality_flags |= r.quality_flags;
                }
            } else {
                pending_gap.get_or_insert(frame_start);
            }
            if persist {
                for r in details.process_usage {
                    let value = absolute_processes.entry(r.key.clone()).or_insert(
                        netfacet_core::detail::ProcessUsageRow {
                            key: r.key,
                            bytes: Bytes::default(),
                            quality_flags: 0,
                        },
                    );
                    value.bytes.rx = value.bytes.rx.saturating_add(r.bytes.rx);
                    value.bytes.tx = value.bytes.tx.saturating_add(r.bytes.tx);
                    value.quality_flags |= r.quality_flags;
                }
                for r in details.hosts {
                    let key = HostFactKey::from(&r);
                    if let Some(value) = absolute_hosts.get_mut(&key) {
                        value.bytes.rx = value.bytes.rx.saturating_add(r.bytes.rx);
                        value.bytes.tx = value.bytes.tx.saturating_add(r.bytes.tx);
                        value.quality_flags |= r.quality_flags;
                        value.first_ms = value.first_ms.min(r.first_ms);
                        value.last_ms = value.last_ms.max(r.last_ms);
                    } else {
                        host_text_bytes += host_bytes(&r);
                        absolute_hosts.insert(key, r);
                    }
                }
            }
            agg.evict_before(i64::MAX);
            frame_start = now;
            last_frame = frame_end;
            interval_flags = 0;
        }
        if let Some(rx) = &ack {
            let result = match rx.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    let failure = error(
                        ErrorCode::StorageUnavailable,
                        "Storage writer disconnected before acknowledging COMMIT",
                    );
                    shared.storage.status.lock().unwrap().failed = Some(failure.clone());
                    Some(Err(failure))
                }
            };
            if let Some(result) = result {
                match result {
                    Ok(_) => {
                        inflight = None;
                        if final_submitted {
                            final_acked = true;
                        }
                        absolute.retain(|k, _| k.hour_ms >= now - 7_200_000);
                        absolute_processes.retain(|k, _| k.usage.hour_ms >= now - 7_200_000);
                        absolute_hosts.retain(|_, row| {
                            let keep = row.hour_ms >= now - 7_200_000;
                            if !keep {
                                host_text_bytes -= host_bytes(row);
                            }
                            keep
                        });
                    }
                    Err(e) => {
                        if let Some(batch) = inflight.take() {
                            coverage.extend(batch.coverage.iter().cloned());
                        }
                        dirty.extend(absolute.keys().cloned());
                        shared.component("storage_writer", ComponentState::Failed, Some(e.message))
                    }
                }
                ack = None;
            }
        }
        let blocked = shared.storage.status.lock().unwrap().failed.is_some();
        if !blocked
            && ack.is_none()
            && (last_commit.elapsed() >= Duration::from_secs(5) || stopping || dirty.len() >= 4096)
            && (!stopping || drained)
            && !final_submitted
        {
            if let Some(start) = pending_gap.take() {
                let mut status = shared.storage.status.lock().unwrap();
                if let Some(last) = status.gaps.last_mut().filter(|g| g.start_ms == start) {
                    last.end_ms = now.max(start + 1);
                } else {
                    status.gaps.push(TimeRange {
                        start_ms: start,
                        end_ms: now.max(start + 1),
                    });
                }
                if status.gaps.len() > 256 {
                    let first = status.gaps.remove(0);
                    status.gaps[0].start_ms = first.start_ms;
                }
                coverage.push(Coverage {
                    source: CoverageSource::Etw,
                    adapter_id: None,
                    range: TimeRange {
                        start_ms: start,
                        end_ms: now.max(start + 1),
                    },
                    state: CoverageState::Failed,
                    quality_flags: quality_flags::SOURCE_GAP,
                    continue_previous: false,
                });
                for adapter in &interfaces.adapters {
                    coverage.push(Coverage {
                        source: CoverageSource::Interface,
                        adapter_id: Some(adapter.network.id),
                        range: TimeRange {
                            start_ms: start,
                            end_ms: now.max(start + 1),
                        },
                        state: CoverageState::Failed,
                        quality_flags: quality_flags::SOURCE_GAP,
                        continue_previous: false,
                    });
                }
            }
            sequence += 1;
            let batch = Arc::new(UsageBatch {
                sequence,
                usage: absolute.values().cloned().collect(),
                hosts: absolute_hosts.values().cloned().collect(),
                process_usage: absolute_processes.values().cloned().collect(),
                coverage: std::mem::take(&mut coverage),
                notifications: None,
                ..UsageBatch::default()
            });
            let (tx, rx) = mpsc::sync_channel(1);
            let cutoff = if session.is_some() {
                hours
                    .iter()
                    .find(|h| h.contains(now))
                    .map(|h| h.range.start_ms)
            } else {
                None
            };
            match shared.storage.batches.try_send(Batch {
                batch: batch.clone(),
                hours: hours.clone(),
                ack: tx,
                cutoff,
            }) {
                Ok(()) => {
                    inflight = Some(batch);
                    ack = Some(rx);
                    dirty.clear();
                    if drained {
                        final_submitted = true;
                    }
                    last_commit = Instant::now();
                }
                Err(mpsc::TrySendError::Full(b)) => {
                    coverage.extend(b.batch.coverage.iter().cloned());
                    sequence -= 1;
                }
                Err(mpsc::TrySendError::Disconnected(b)) => {
                    coverage.extend(b.batch.coverage.iter().cloned());
                    sequence -= 1;
                    shared.storage.status.lock().unwrap().failed = Some(error(
                        ErrorCode::StorageUnavailable,
                        "Storage writer is unavailable",
                    ));
                }
            }
        }
        shared.storage.status.lock().unwrap().pending_bytes = ((absolute.len()
            + inflight.as_ref().map_or(0, |b| b.usage.len()))
            * std::mem::size_of::<UsageRow>()
            + (absolute_processes.len() + inflight.as_ref().map_or(0, |b| b.process_usage.len()))
                * std::mem::size_of::<netfacet_core::detail::ProcessUsageRow>()
            + (absolute_hosts.len() + inflight.as_ref().map_or(0, |b| b.hosts.len()))
                * std::mem::size_of::<HostUsage>()
            + host_text_bytes
            + coverage.len() * std::mem::size_of::<Coverage>())
            as u64;
        if blocked {
            pending_gap.get_or_insert(now);
            if coverage.len() > 512 {
                coverage.truncate(512);
            }
        }
        if let Some(start) = pending_gap {
            let mut status = shared.storage.status.lock().unwrap();
            if let Some(last) = status.gaps.last_mut().filter(|g| g.start_ms == start) {
                last.end_ms = now.max(start + 1);
            } else {
                status.gaps.push(TimeRange {
                    start_ms: start,
                    end_ms: now.max(start + 1),
                });
            }
            if status.gaps.len() > 256 {
                let first = status.gaps.remove(0);
                status.gaps[0].start_ms = first.start_ms;
            }
        }
        if drained && (final_acked || blocked) {
            if blocked {
                crate::service::log(
                    "Service stopping with unavailable storage; uncommitted traffic and storage gaps remain incomplete",
                );
            }
            for sub in shared.subscribers.lock().unwrap().values() {
                sub.lock().unwrap().event(LiveEvent::Gap {
                    first_missing_seq: seq + 1,
                    last_missing_seq: seq + 1,
                    reason: GapReason::CollectorStopped,
                });
            }
            return AggregateSeed {
                usage: absolute.into_values().collect(),
                hosts: absolute_hosts.into_values().collect(),
                process_usage: absolute_processes.into_values().collect(),
                sequence,
            };
        }
        if consumed == 0 {
            std::thread::park_timeout(Duration::from_millis(5));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use netfacet_core::history::{OffsetSegment, generate_hours};
    fn isolated(run: impl FnOnce(&Arc<Shared>)) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "netfacet-regression-{}-{}-{}.db",
            std::process::id(),
            now_ms(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let (storage, ready, writer) = Storage::start(path.clone(), "UTC".into());
        let state = shared(storage, ready.recv().unwrap().unwrap());
        run(&state);
        state.jobs.lock().unwrap().shutdown();
        state
            .storage
            .commands
            .send(crate::storage::Command::Stop)
            .unwrap();
        writer.join().unwrap();
        drop(state);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn rules_list_reads_published_rules_even_when_writer_queue_is_full() {
        isolated(|state| {
            let mut rules = RuleSet::default();
            rules.upsert(None, RuleDraft {
                matcher: RuleMatch::Exe("sample.exe".into()),
                flags: RuleFlags { hide_from_ranking: true, ..Default::default() },
            }, 0, 1).unwrap();
            state.publish_rules("test", rules);
            // Hold the writer inside an unbuffered reply, then fill every command slot.
            let (gate, release) = mpsc::sync_channel(0);
            state.storage.commands.send(crate::storage::Command::Rules(gate)).unwrap();
            while state.storage.commands.try_send(crate::storage::Command::Release(99)).is_ok() {}
            let result = crate::dispatch::execute(state, 1, Request::RulesList,
                &Permissions { read: true, manage_machine: false },
                crate::storage::RequestControl::default());
            drop(release);
            let Reply::Rules(snapshot) = result.unwrap() else { panic!("expected rules") };
            assert_eq!(snapshot.revision, 1);
            assert_eq!(snapshot.rows.len(), 1);
        });
    }
    #[test]
    fn connection_route_dispatch_checks_epoch_permission_source_and_cancellation() {
        isolated(|state| {
            let read = Permissions {
                read: true,
                manage_machine: false,
            };
            let request = |connection_id, epoch: &str| Request::ConnectionRoute {
                connection_id,
                service_epoch: epoch.into(),
            };
            let query = |request| {
                crate::dispatch::execute(
                    state,
                    1,
                    request,
                    &read,
                    crate::storage::RequestControl::default(),
                )
            };
            assert_eq!(
                query(request(0, "test")).unwrap_err().code,
                ErrorCode::InvalidArgument
            );
            assert_eq!(
                query(request(1, "old")).unwrap_err().code,
                ErrorCode::QueryExpired
            );
            assert_eq!(
                query(request(1, "test")).unwrap_err().code,
                ErrorCode::SourceUnavailable
            );
            let mut tracker = crate::connections::ConnectionTracker::default();
            tracker
                .refresh(crate::connections::EndpointTable {
                    at_ms: now_ms(),
                    rows: Vec::new(),
                })
                .unwrap();
            state.data.write().unwrap().connection_snapshot = Some(Arc::new(tracker.snapshot()));
            assert_eq!(
                query(request(1, "test")).unwrap_err().code,
                ErrorCode::QueryExpired
            );

            let control = crate::storage::RequestControl::default();
            control.cancel().unwrap();
            let cancelled = crate::dispatch::execute(state, 1, request(1, "test"), &read, control);
            assert_eq!(cancelled.unwrap_err().code, ErrorCode::Cancelled);
            let no_read = Permissions {
                read: false,
                manage_machine: false,
            };
            let denied = crate::dispatch::authorize(&request(1, "test"), &no_read);
            assert_eq!(denied.unwrap_err().code, ErrorCode::PermissionDenied);
        });
    }

    fn firewall_intent(id: Id, state: SyncState) -> netfacet_core::management::FirewallIntent {
        netfacet_core::management::FirewallIntent {
            id,
            state,
            os_name: format!("fixture-{id}"),
            delete: false,
            enabled_only: false,
            last_error: None,
            updated_ms: 0,
            desired: FirewallSpec {
                name: format!("rule-{id}"),
                target: FirewallTarget::Path("C:\\Fixture\\test.exe".into()),
                action: FirewallAction::Block,
                direction: FirewallDirection::Outbound,
                protocol: FirewallProtocol::Any,
                local_ports: vec![],
                remote_ports: vec![],
                remote_cidrs: vec![],
                profile_mask: 7,
                enabled: true,
            },
        }
    }
    #[test]
    fn firewall_recovery_inspects_every_intent_and_only_applies_pending() {
        let intents = vec![
            firewall_intent(1, SyncState::Applied),
            firewall_intent(2, SyncState::Drifted),
            firewall_intent(3, SyncState::Pending),
            firewall_intent(4, SyncState::Failed),
        ];
        for enabled in [false, true] {
            let mut calls = Vec::new();
            let rows =
                firewall_observe_apply_with(intents.clone(), enabled, true, |items, write| {
                    calls.push((write, items.iter().map(|i| i.id).collect::<Vec<_>>()));
                    Ok(items
                        .into_iter()
                        .map(|intent| {
                            let mut actual = intent.desired.clone();
                            if !write {
                                actual.remote_cidrs = vec!["192.0.2.0/24".into()];
                            }
                            crate::firewall::FirewallResult {
                                intent,
                                actual: Some(actual),
                                error: None,
                            }
                        })
                        .collect())
                })
                .unwrap();
            assert_eq!(calls[0], (false, vec![1, 2, 3, 4]));
            if enabled {
                assert_eq!(calls[1], (true, vec![3]));
            } else {
                assert_eq!(calls.len(), 1);
            }
            assert_eq!(
                rows[0].actual.as_ref().unwrap().remote_cidrs,
                vec!["192.0.2.0/24"]
            );
            assert_eq!(
                rows[1].actual.as_ref().unwrap().remote_cidrs,
                vec!["192.0.2.0/24"]
            );
        }
        let mut writes = 0;
        firewall_observe_apply_with(vec![intents[1].clone()], true, false, |items, write| {
            writes += usize::from(write);
            Ok(items
                .into_iter()
                .map(|intent| crate::firewall::FirewallResult {
                    actual: Some(intent.desired.clone()),
                    intent,
                    error: None,
                })
                .collect())
        })
        .unwrap();
        assert_eq!(writes, 1, "explicit upsert can replace a drifted rule");
    }
    #[test]
    fn firewall_os_apply_cannot_cross_new_desired_or_stop_management() {
        isolated(|state| {
            let observed = Arc::new(Mutex::new((0, 0, true, Vec::new())));
            let (entered, ready) = mpsc::sync_channel(1);
            let (resume, blocked) = mpsc::sync_channel(1);
            let old_state = state.clone();
            let old_observed = observed.clone();
            let old = std::thread::spawn(move || {
                let gate = old_state.database_gate.read().unwrap();
                let _operation = old_state.firewall_operation(&gate);
                old_observed.lock().unwrap().0 = 1;
                entered.send(()).unwrap();
                blocked.recv().unwrap();
                let mut s = old_observed.lock().unwrap();
                s.1 = 1;
                s.3.push(1);
            });
            ready.recv().unwrap();
            assert!(state.firewall_operations.try_lock().is_err());
            let (attempted, waiting) = mpsc::sync_channel(1);
            let new_state = state.clone();
            let new_observed = observed.clone();
            let newer = std::thread::spawn(move || {
                let gate = new_state.database_gate.read().unwrap();
                attempted.send(()).unwrap();
                let _operation = new_state.firewall_operation(&gate);
                let mut s = new_observed.lock().unwrap();
                s.0 = 2;
                s.1 = 2;
                s.3.push(2);
            });
            waiting.recv().unwrap();
            assert_eq!(observed.lock().unwrap().0, 1);
            resume.send(()).unwrap();
            old.join().unwrap();
            newer.join().unwrap();
            let (entered, ready) = mpsc::sync_channel(1);
            let (resume, blocked) = mpsc::sync_channel(1);
            let applying_state = state.clone();
            let applying_observed = observed.clone();
            let applying = std::thread::spawn(move || {
                let gate = applying_state.database_gate.read().unwrap();
                let _operation = applying_state.firewall_operation(&gate);
                applying_observed.lock().unwrap().0 = 3;
                entered.send(()).unwrap();
                blocked.recv().unwrap();
                let mut s = applying_observed.lock().unwrap();
                s.1 = 3;
                s.3.push(3);
            });
            ready.recv().unwrap();
            let (attempted, waiting) = mpsc::sync_channel(1);
            let (stopped, stop_ack) = mpsc::sync_channel(1);
            let stop_state = state.clone();
            let stop_observed = observed.clone();
            let stopping = std::thread::spawn(move || {
                let gate = stop_state.database_gate.read().unwrap();
                attempted.send(()).unwrap();
                let _operation = stop_state.firewall_operation(&gate);
                stop_observed.lock().unwrap().2 = false;
                stopped.send(()).unwrap();
            });
            waiting.recv().unwrap();
            assert!(stop_ack.try_recv().is_err());
            assert!(
                state.database_gate.try_write().is_err(),
                "restore waits outside all firewall operations"
            );
            assert_eq!(observed.lock().unwrap().1, 2);
            resume.send(()).unwrap();
            stop_ack.recv().unwrap();
            applying.join().unwrap();
            stopping.join().unwrap();
            let s = observed.lock().unwrap();
            assert_eq!((s.0, s.1, s.2), (3, 3, false));
            assert_eq!(s.3, vec![1, 2, 3]);
        });
    }
    #[test]
    fn late_snapshots_cannot_roll_back_revision_epoch_or_new_app_mapping() {
        isolated(|state| {
            let old = state.settings.read().unwrap().clone();
            let mut newer = old.clone();
            newer.revision = 2;
            newer.discovery.enabled = true;
            state.publish_settings("test", newer.clone());
            state.publish_settings("test", old.clone());
            assert_eq!(state.settings.read().unwrap().revision, 2);
            let app = AppIdentity {
                id: 42,
                display_name: "new".into(),
                exe_path: Some("C:\\Fixture\\new.exe".into()),
                msix_key: None,
                kind: AppKind::Desktop,
            };
            let mut rules = RuleSet::default();
            rules
                .upsert(
                    None,
                    RuleDraft {
                        matcher: RuleMatch::Exe("new.exe".into()),
                        flags: RuleFlags {
                            is_proxy_core: true,
                            ..Default::default()
                        },
                    },
                    0,
                    0,
                )
                .unwrap();
            state.data.write().unwrap().apps.insert(42, app);
            state.publish_rules("test", rules.clone());
            state.publish_rules("test", RuleSet::default());
            assert_eq!(state.rules.read().unwrap().revision(), 1);
            assert!(state.rules.read().unwrap().flags(42).is_proxy_core);
            *state.epoch.write().unwrap() = "restored".into();
            *state.settings.write().unwrap() = old.clone();
            *state.rules.write().unwrap() = RuleSet::default();
            state.publish_settings("test", newer);
            state.publish_rules("test", rules);
            assert_eq!(state.settings.read().unwrap().revision, old.revision);
            assert_eq!(state.rules.read().unwrap().revision(), 0);
        });
    }
    #[test]
    fn queued_identity_jobs_never_enter_after_epoch_change_or_during_restore() {
        isolated(|state| {
            let gate = state.database_gate.write().unwrap();
            let shared = state.clone();
            let scanned = Arc::new(AtomicBool::new(false));
            let marker = scanned.clone();
            let (entered, ready) = mpsc::sync_channel(1);
            let accepted = state
                .jobs
                .lock()
                .unwrap()
                .submit_bound(
                    1,
                    true,
                    JobKind::DeviceScan,
                    Some(crate::jobs::JobKey::DeviceScan(1)),
                    crate::jobs::DisconnectPolicy::Cancel,
                    Some("test".into()),
                    None,
                    move |context| {
                        entered.send(()).unwrap();
                        let _gate = shared.enter_job("test", &context)?;
                        marker.store(true, Ordering::Release);
                        Ok(None)
                    },
                )
                .unwrap();
            ready.recv().unwrap();
            assert!(!scanned.load(Ordering::Acquire));
            *state.epoch.write().unwrap() = "new".into();
            drop(gate);
            loop {
                let status = state
                    .jobs
                    .lock()
                    .unwrap()
                    .get(1, true, accepted.job_id)
                    .unwrap();
                if status.state == JobState::Cancelled {
                    break;
                }
                assert_ne!(status.state, JobState::Succeeded);
                std::thread::yield_now();
            }
            assert!(!scanned.load(Ordering::Acquire));
            state.maintenance.store(true, Ordering::Release);
            let shared = state.clone();
            let marker = scanned.clone();
            let accepted = state
                .jobs
                .lock()
                .unwrap()
                .submit_bound(
                    1,
                    true,
                    JobKind::DeviceScan,
                    None,
                    crate::jobs::DisconnectPolicy::Cancel,
                    Some("new".into()),
                    None,
                    move |context| {
                        let _gate = shared.enter_job("new", &context)?;
                        marker.store(true, Ordering::Release);
                        Ok(None)
                    },
                )
                .unwrap();
            loop {
                let status = state
                    .jobs
                    .lock()
                    .unwrap()
                    .get(1, true, accepted.job_id)
                    .unwrap();
                if status.state == JobState::Cancelled {
                    break;
                }
                assert_ne!(status.state, JobState::Succeeded);
                std::thread::yield_now();
            }
            assert!(!scanned.load(Ordering::Acquire));
        });
    }
    #[test]
    fn pagination_release_frees_memory_reservations_without_touching_another_owner() {
        isolated(|state| {
            let first_page = || PageRequest {
                limit: 1,
                cursor: None,
            };
            let other = state
                .paged(2, first_page(), "other".into(), || Ok(vec![1, 2]))
                .unwrap();
            let release = |owner, snapshot_id| {
                crate::dispatch::execute(
                    state,
                    owner,
                    Request::PaginationRelease {
                        target: PaginationTarget::Memory { snapshot_id },
                    },
                    &Permissions {
                        read: true,
                        manage_machine: false,
                    },
                    crate::storage::RequestControl::default(),
                )
            };
            for index in 0..5 {
                let page = state
                    .paged(1, first_page(), format!("filter-{index}"), || {
                        Ok(vec![1, 2])
                    })
                    .unwrap();
                let released = Arc::new(AtomicBool::new(false));
                state
                    .pages
                    .lock()
                    .unwrap()
                    .get_mut(&page.snapshot_id)
                    .unwrap()
                    ._reservation
                    .released = Some(released.clone());
                assert_eq!(
                    release(2, page.snapshot_id.clone()).unwrap_err().code,
                    ErrorCode::PermissionDenied
                );
                assert!(!released.load(Ordering::Acquire));
                assert_eq!(release(1, page.snapshot_id.clone()).unwrap(), Reply::Ack);
                assert!(released.load(Ordering::Acquire));
                assert_eq!(release(1, page.snapshot_id).unwrap(), Reply::Ack);
            }

            let last = state
                .paged::<i32>(
                    2,
                    PageRequest {
                        limit: 1,
                        cursor: other.next_cursor,
                    },
                    "other".into(),
                    || panic!("EOF must reuse the other owner's snapshot"),
                )
                .unwrap();
            assert_eq!(last.rows, vec![2]);
            assert!(last.next_cursor.is_none());
            assert!(state.pages.lock().unwrap().is_empty());
        });
    }
    #[test]
    fn timed_memory_page_cleanup_and_expired_cursor_release_reservations() {
        isolated(|state| {
            for cursor_read in [false, true] {
                state
                    .cache_page(
                        1,
                        "quota".into(),
                        PageRows::Json(vec![serde_json::json!({"a":1})]),
                        serde_json::Value::Null,
                    )
                    .unwrap();
                let released = Arc::new(AtomicBool::new(false));
                let id = {
                    let mut pages = state.pages.lock().unwrap();
                    let page = pages.values_mut().next().unwrap();
                    page._reservation.released = Some(released.clone());
                    page.id.clone()
                };
                if cursor_read {
                    let mut pages = state.pages.lock().unwrap();
                    pages.get_mut(&id).unwrap().created = 0;
                    assert!(
                        state
                            .get_page_at(&mut pages, 1, Some(&format!("{id}:0")), "quota", 10_000)
                            .is_err()
                    );
                } else {
                    state.cleanup_pages_at(state.uptime() + 10_000);
                }
                assert!(state.pages.lock().unwrap().is_empty());
                assert!(released.load(Ordering::Acquire));
            }
        });
    }
    #[test]
    fn disabled_interface_counters_keep_identity_and_failed_identity_is_explicit() {
        isolated(|state| {
            let sampled = sample_network_identity(state, false, || {
                let mut sample = snapshot(1000, 123);
                sample.adapters[0].prefixes = vec![interfaces::Prefix {
                    address: "192.168.1.10".parse().unwrap(),
                    bits: 24,
                }];
                Ok(sample)
            });
            assert_eq!(sampled.adapters.len(), 1);
            assert_eq!(
                sampled.association(
                    &sampled.address_index(),
                    "192.168.1.10".parse().unwrap(),
                    "192.168.1.20".parse().unwrap(),
                    1000
                ),
                (Some(1), None, true, sampled.adapters[0].index)
            );
            let mut duplicate = sampled.clone();
            duplicate.adapters.push(sampled.adapters[0].clone());
            for (snapshot, at) in [(&duplicate, 1000), (&sampled, 2501)] {
                assert_eq!(snapshot.association(&snapshot.address_index(),
                    "192.168.1.10".parse().unwrap(), "192.168.1.20".parse().unwrap(), at),
                    (None, None, false, 0));
            }
            let mut counters = InterfaceCapture::new(false, 0);
            let mut agg = Aggregator::default();
            let mut coverage = Vec::new();
            counters.sample(&sampled, &hours(1000), 1000, &mut agg, &mut coverage);
            assert!(!counters.ready);
            assert!(agg.usage().next().is_none());
            counters.unavailable(1000, CoverageState::Disabled, &mut coverage);
            assert_eq!(coverage[0].adapter_id, Some(1));
            assert_eq!(coverage[0].state, CoverageState::Disabled);
            let failed = sample_network_identity(state, false, || {
                Err(windows::core::Error::from_hresult(windows::core::HRESULT(
                    0x80004005u32 as i32,
                )))
            });
            assert_eq!(failed.at_ms, 0);
            assert_eq!(
                state.component_status.lock().unwrap()["network_identity"].state,
                ComponentState::Failed
            );
        });
    }
    fn hours(at: i64) -> Vec<netfacet_core::history::HistoryHour> {
        let start = at.div_euclid(3_600_000) * 3_600_000;
        generate_hours(&[OffsetSegment {
            range: TimeRange {
                start_ms: start,
                end_ms: start + 3_600_000,
            },
            utc_offset_minutes: 0,
        }])
        .unwrap()
    }
    fn snapshot(at: i64, octets: u64) -> interfaces::Snapshot {
        interfaces::Snapshot {
            at_ms: at,
            adapters: vec![interfaces::Adapter {
                network: NetworkRow {
                    id: 1,
                    name: "test".into(),
                    identity: NetworkIdentity::Adapter {
                        interface_guid: "00112233-4455-6677-8899-aabbccddeeff".into(),
                        class: AdapterClass::Physical,
                    },
                    connected: true,
                    removed: false,
                    linked_ids: vec![],
                },
                profile: None,
                luid: 1,
                index: 1,
                octets: Bytes { rx: octets, tx: 0 },
                prefixes: vec![],
            }],
            profile_error: None,
        }
    }
    #[test]
    fn disabled_then_reenabled_interfaces_never_replay_the_disabled_bytes() {
        let mut agg = Aggregator::default();
        let mut capture = InterfaceCapture::new(true, 0);
        let mut coverage = vec![];
        capture.sample(
            &snapshot(1000, 100),
            &hours(1000),
            1000,
            &mut agg,
            &mut coverage,
        );
        assert!(!capture.ready);
        capture.sample(
            &snapshot(2000, 110),
            &hours(2000),
            2000,
            &mut agg,
            &mut coverage,
        );
        assert!(capture.ready);
        capture.transition(false, 2100, &mut agg, &mut coverage);
        capture.unavailable(3_600_100, CoverageState::Disabled, &mut coverage);
        capture.transition(true, 3_600_200, &mut agg, &mut coverage);
        capture.sample(
            &snapshot(2000, 110),
            &hours(2000),
            3_600_200,
            &mut agg,
            &mut coverage,
        );
        capture.sample(
            &snapshot(3_600_300, 1010),
            &hours(3_600_300),
            3_600_300,
            &mut agg,
            &mut coverage,
        );
        assert!(!capture.ready);
        capture.sample(
            &snapshot(3_601_300, 1020),
            &hours(3_601_300),
            3_601_300,
            &mut agg,
            &mut coverage,
        );
        assert_eq!(agg.total(Scope::Physical, &RuleSet::default()).rx, 20);
        assert!(
            coverage
                .iter()
                .any(|c| c.state == CoverageState::Disabled && c.range.end_ms > 3_600_000)
        );
        assert!(!coverage.iter().any(|c| c.state == CoverageState::Complete
            && c.range.start_ms < 3_600_200
            && c.range.end_ms > 3_600_200));
    }
    #[test]
    fn hours_advance_without_any_traffic_and_missing_hours_cannot_claim_complete_zero() {
        let mut cached = hours(1000);
        let at = 6 * 86_400_000 + 1000;
        refresh_hours(&mut cached, at, || Ok(hours(at))).unwrap();
        assert!(cached.iter().any(|h| h.contains(at)));
        let mut agg = Aggregator::default();
        let mut capture = InterfaceCapture::new(true, 0);
        let mut coverage = vec![];
        capture.sample(&snapshot(at, 100), &cached, at, &mut agg, &mut coverage);
        capture.sample(
            &snapshot(at + 1000, 125),
            &cached,
            at + 1000,
            &mut agg,
            &mut coverage,
        );
        assert_eq!(agg.total(Scope::Physical, &RuleSet::default()).rx, 25);
        assert!(capture.ready);
        assert!(
            refresh_hours(&mut cached, at + 10 * 86_400_000, || Err(
                crate::security::denied()
            ))
            .is_err()
        );
        capture.sample(
            &snapshot(at + 10 * 86_400_000, 200),
            &[],
            at + 10 * 86_400_000,
            &mut agg,
            &mut coverage,
        );
        assert!(!capture.ready);
        assert!(coverage.iter().any(|c| c.state == CoverageState::Failed));
    }
    #[test]
    fn final_commit_requires_both_producers_and_an_empty_event_queue() {
        let mut drain = ProducerDrain {
            etw_done: true,
            events_empty: true,
            sampler_done: false,
        };
        assert!(!drain.complete());
        drain.sampler_done = true;
        drain.events_empty = false;
        assert!(!drain.complete());
        drain.events_empty = true;
        assert!(drain.complete());
    }
    #[test]
    fn full_evidence_queue_retains_the_shutdown_tail() {
        let (tx, rx) = mpsc::sync_channel(1);
        tx.send(1).unwrap();
        let stop = Arc::new(AtomicBool::new(true));
        let join = std::thread::spawn(move || {
            publish_evidence(&tx, 2, &stop).unwrap();
        });
        assert_eq!(rx.recv().unwrap(), 1);
        assert_eq!(rx.recv().unwrap(), 2);
        join.join().unwrap();
    }
    #[test]
    fn process_refresh_queue_coalesces_pids_and_keeps_distinct_pressure_visible() {
        let (queue, rx) = ProcessRefreshQueue::new(2);
        for _ in 0..64 {
            queue.request(10).unwrap();
        }
        queue.request(20).unwrap();
        assert_eq!(queue.request(30), Err(mpsc::TrySendError::Full(30)));

        rx.try_recv().unwrap();
        queue.request(10).unwrap();
        assert_eq!(queue.take(&rx), HashSet::from([10, 20]));
        queue.request(10).unwrap();
        assert_eq!(queue.take(&rx), HashSet::from([10]));

        drop(rx);
        assert_eq!(queue.request(30), Err(mpsc::TrySendError::Disconnected(30)));
    }
    #[test]
    fn process_burst_during_sampler_wakeup_is_drained_once() {
        let (queue, rx) = ProcessRefreshQueue::new(4096);
        queue.request(1).unwrap();
        rx.try_recv().unwrap();
        for pid in 1..=512 {
            queue.request(pid).unwrap();
        }
        assert!(rx.try_recv().is_err());
        assert_eq!(queue.take(&rx), (1..=512).collect());
        queue.request(42).unwrap();
        rx.try_recv().unwrap();
        assert_eq!(queue.take(&rx), HashSet::from([42]));
    }
    #[test]
    fn process_snapshot_preserves_observed_exit_without_closing_reused_pid() {
        let mut index = HashMap::new();
        let mut agg = Aggregator::default();
        let old = ProcessIdentity {
            key: ProcessKey {
                pid: 42,
                start_time_utc: 1,
            },
            app_id: Some(1),
            start_ms: 0,
            end_ms: Some(100),
        };
        index.insert(42, vec![old.clone()]);
        let new = ProcessIdentity {
            key: ProcessKey {
                pid: 42,
                start_time_utc: 2,
            },
            app_id: Some(2),
            start_ms: 101,
            end_ms: None,
        };
        let mut snapshot = [
            ProcessIdentity {
                end_ms: None,
                ..old.clone()
            },
            new.clone(),
        ];
        apply_process_snapshot(&mut index, &mut agg, &mut snapshot);
        assert_eq!(snapshot[0].end_ms, old.end_ms);
        assert_eq!(index[&42][0].end_ms, old.end_ms);
        assert!(agg.processes.resolve(Some(old.key), 100).is_none());
        assert_eq!(
            agg.processes.resolve(Some(new.key), 101).unwrap().app_id,
            new.app_id
        );
    }
    #[test]
    fn register_batch_keeps_pe_images_and_isolates_malformed_process_identities() {
        use std::process::{Command, Stdio};

        let image = std::env::temp_dir().join(format!(
            "netfacet-image-{}-{}.tmp",
            std::process::id(),
            now_ms()
        ));
        std::fs::copy(
            std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
                .join("System32")
                .join("cmd.exe"),
            &image,
        )
        .unwrap();
        let mut child = Command::new(&image)
            .args(["/d", "/q"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut table = crate::processes::ProcessTable::default();
        table.observe(child.id());
        child.kill().unwrap();
        child.wait().unwrap();
        std::fs::remove_file(image).unwrap();
        let process = table.processes.into_values().next().unwrap();
        let app = process.app.unwrap();
        let path = app.exe_path.as_deref().unwrap();
        assert!(path.ends_with(".tmp"));
        assert!(matches!(
            netfacet_core::identity::normalize_path(path),
            Err(netfacet_core::CoreError::InvalidArgument(e)) if e == "expected EXE filename"
        ));

        isolated(|state| {
            let now = now_ms();
            let registration = |key, app| crate::storage::Register {
                app: Some(app),
                relative: None,
                process: ProcessIdentity {
                    key,
                    app_id: None,
                    start_ms: now,
                    end_ms: None,
                },
            };
            let app_with_path = |path: &str| AppIdentity {
                exe_path: Some(path.into()),
                ..app.clone()
            };
            let (reply, result) = mpsc::sync_channel(1);
            state
                .storage
                .commands
                .send(crate::storage::Command::Register {
                    processes: vec![
                        registration(process.key, app.clone()),
                        registration(
                            ProcessKey {
                                pid: 1,
                                start_time_utc: process.key.start_time_utc,
                            },
                            app_with_path(r"C:\Apps\..\invalid.exe"),
                        ),
                        registration(
                            ProcessKey {
                                pid: 2,
                                start_time_utc: process.key.start_time_utc,
                            },
                            app_with_path(r"C:\应用\匿名.exe"),
                        ),
                    ],
                    networks: snapshot(now, 0),
                    reply,
                })
                .unwrap();
            let (registered, networks) = result
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap();
            assert!(registered[0].process.app_id.is_some());
            assert!(registered[1].app.is_none());
            assert_eq!(registered[1].process.app_id, None);
            assert!(registered[2].process.app_id.is_some());
            assert!(networks.adapters[0].network.id > 0);
            let (apps, lifetimes) = state
                .storage
                .read(Default::default(), |db| {
                    let apps = db
                        .connection()
                        .query_row("SELECT count(*) FROM apps", [], |r| r.get::<_, i64>(0))
                        .unwrap();
                    let anonymous = db
                        .connection()
                        .query_row(
                            "SELECT count(*) FROM processes WHERE app_id IS NULL",
                            [],
                            |r| r.get::<_, i64>(0),
                        )
                        .unwrap();
                    Ok((apps, anonymous))
                })
                .unwrap();
            assert_eq!((apps, lifetimes), (2, 1));
        });
    }

    #[test]
    fn shutdown_allows_worker_to_lock_jobs_and_use_the_writer() {
        struct SignalOnDrop(mpsc::SyncSender<()>);
        impl Drop for SignalOnDrop {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }

        isolated(|state| {
            let (entered, started) = mpsc::sync_channel(1);
            let (finished, done) = mpsc::sync_channel(1);
            let (wake, continue_commit) = mpsc::sync_channel(1);
            let worker_state = state.clone();
            state
                .jobs
                .lock()
                .unwrap()
                .submit_bound(
                    0,
                    true,
                    JobKind::Restore,
                    None,
                    crate::jobs::DisconnectPolicy::Continue,
                    None,
                    None,
                    move |context| {
                        context.seal_commit()?;
                        entered.send(()).unwrap();
                        continue_commit.recv().unwrap();
                        worker_state.jobs.lock().unwrap().cancel_epoch("test");
                        worker_state.update_rules("test")?;
                        finished.send(()).unwrap();
                        Ok(None)
                    },
                )
                .unwrap();
            started.recv_timeout(Duration::from_secs(2)).unwrap();
            let wake = SignalOnDrop(wake);
            state
                .jobs
                .lock()
                .unwrap()
                .submit_bound(
                    0,
                    true,
                    JobKind::Backup,
                    None,
                    crate::jobs::DisconnectPolicy::Continue,
                    None,
                    None,
                    move |_| {
                        drop(wake);
                        panic!("queued job should be cancelled during shutdown");
                    },
                )
                .unwrap();
            let mut runtime = Runtime {
                shared: state.clone(),
                aggregate: None,
                sampler: None,
                writer: None,
                coordinator: None,
            };
            let shutdown = std::thread::spawn(move || runtime.shutdown());
            done.recv_timeout(Duration::from_secs(2)).unwrap();
            shutdown.join().unwrap();
        });
    }

    fn shared(storage: Storage, seed: Seed) -> Arc<Shared> {
        static NEXT_ARTIFACT: AtomicU64 = AtomicU64::new(0);
        let started = storage.started;
        let (process_changes, _) = ProcessRefreshQueue::new(1);
        Arc::new(Shared {
            epoch: RwLock::new("test".into()),
            jobs: Mutex::new(crate::jobs::JobManager::new(1, 4).unwrap()),
            artifacts: {
                let directory = std::env::temp_dir().join(format!(
                    "netfacet-runtime-artifacts-{}-{}-{}",
                    std::process::id(),
                    now_ms(),
                    NEXT_ARTIFACT.fetch_add(1, Ordering::Relaxed)
                ));
                std::fs::create_dir_all(&directory).unwrap();
                Ok(crate::artifacts::ArtifactStore::for_test(directory))
            },
            firewall: Err(error(
                ErrorCode::SourceUnavailable,
                "No OS firewall in isolated tests",
            )),
            firewall_operations: Mutex::new(()),
            backup_active: Arc::new(AtomicBool::new(false)),
            connection_tracker: Mutex::new(Default::default()),
            maintenance: AtomicBool::new(false),
            database_gate: RwLock::new(()),
            sampler_paused: AtomicBool::new(false),
            aggregate_paused: AtomicBool::new(false),
            srum_status: Mutex::new(SrumStatus {
                state: JobState::Succeeded,
                job_id: None,
                last_run_ms: None,
                imported_range: None,
                cutoff_ms: None,
                imported_rows: 0,
                skipped_rows: 0,
                error: None,
            }),
            stop: Arc::new(AtomicBool::new(false)),
            ring: Mutex::new(LiveRing::new(1000).unwrap()),
            rules: RwLock::new(seed.rules),
            settings: RwLock::new(seed.settings),
            data: RwLock::new(Data::default()),
            storage,
            subscribers: Mutex::new(HashMap::new()),
            metrics: Arc::new(etw::Metrics::default()),
            os_metrics: Mutex::new(etw::OsMetrics::default()),
            component_status: Mutex::new(HashMap::new()),
            ipc_dropped: AtomicU64::new(0),
            lag: AtomicU64::new(0),
            events_per_second: Mutex::new(0.0),
            started,
            next_subscription: AtomicU64::new(1),
            process_changes,
            pages: Mutex::new(HashMap::new()),
        })
    }
    #[test]
    fn shutdown_commits_a_sampler_tail_that_arrives_after_the_stop_flag() {
        let path = std::env::temp_dir().join(format!(
            "netfacet-tail-{}-{}.db",
            std::process::id(),
            now_ms()
        ));
        let zone = crate::timezone::Zone::current().unwrap();
        let mut db = Store::open_file(&path, &zone.id).unwrap();
        db.save_setting(
            &SettingsSection::Collection(CollectionSettings {
                etw_enabled: false,
                interfaces_enabled: true,
                ..CollectionSettings::default()
            }),
            0,
            now_ms(),
        )
        .unwrap();
        db.upsert_network(&snapshot(0, 0).adapters[0].network, now_ms())
            .unwrap();
        drop(db);
        let (storage, ready, writer) = Storage::start(path.clone(), zone.id.clone());
        let seed = ready.recv().unwrap().unwrap();
        let sequence = seed.sequence;
        let state = shared(storage, seed);
        let (tx, rx) = mpsc::sync_channel(2);
        let s = state.clone();
        let aggregate = std::thread::spawn(move || {
            aggregate_loop(s, &rx, vec![], vec![], vec![], sequence, zone)
        });
        let at = now_ms() + 100;
        tx.send(Evidence {
            at_ms: at,
            process_refresh_started: Some(Instant::now()),
            interfaces: Some(snapshot(at, 100)),
            endpoints: proxy::EndpointSnapshot::default(),
            endpoint_table: None,
            processes: vec![],
            apps: vec![],
        })
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while state.data.read().unwrap().networks.is_empty() && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(!state.data.read().unwrap().networks.is_empty());
        tx.send(Evidence {
            at_ms: at + 500,
            process_refresh_started: None,
            interfaces: None,
            endpoints: proxy::EndpointSnapshot::default(),
            endpoint_table: None,
            processes: vec![],
            apps: vec![],
        })
        .unwrap();
        state.stop.store(true, Ordering::Release);
        std::thread::sleep(Duration::from_millis(50));
        tx.send(Evidence {
            at_ms: at + 1000,
            process_refresh_started: Some(Instant::now()),
            interfaces: Some(snapshot(at + 1000, 125)),
            endpoints: proxy::EndpointSnapshot::default(),
            endpoint_table: None,
            processes: vec![],
            apps: vec![],
        })
        .unwrap();
        drop(tx);
        aggregate.join().unwrap();
        assert!(state.storage.status.lock().unwrap().last_commit.is_some());
        state
            .storage
            .commands
            .send(crate::storage::Command::Stop)
            .unwrap();
        writer.join().unwrap();
        let db = Store::open_query_file(&path).unwrap();
        assert_eq!(
            db.load_usage()
                .unwrap()
                .iter()
                .filter(|r| r.key.scope == Scope::Physical)
                .map(|r| r.bytes.rx)
                .sum::<u64>(),
            25
        );
        drop(db);
        std::fs::remove_file(&path).unwrap();
        for suffix in ["-wal", "-shm"] {
            let sidecar = std::path::PathBuf::from(format!("{}{suffix}", path.display()));
            if sidecar.exists() {
                std::fs::remove_file(sidecar).unwrap();
            }
        }
    }
    #[test]
    fn app_pages_allow_more_than_five_hundred_and_process_keys_keep_real_bytes() {
        use netfacet_core::detail::{ProcessUsageKey, ProcessUsageRow};
        let path = std::env::temp_dir().join(format!(
            "netfacet-apps-{}-{}.db",
            std::process::id(),
            now_ms()
        ));
        let mut db = Store::open_file(&path, "UTC").unwrap();
        db.add_hours(&hours(0)).unwrap();
        let mut apps = Vec::new();
        for index in 0..501 {
            let mut app = AppIdentity {
                id: 0,
                display_name: format!("app-{index:03}"),
                exe_path: Some(format!("C:\\Fixture\\app-{index}.exe")),
                msix_key: None,
                kind: AppKind::Desktop,
            };
            app.id = db.upsert_app(&app, None, 0).unwrap();
            apps.push(app);
        }
        let process = ProcessKey {
            pid: 9,
            start_time_utc: 100_000_001,
        };
        let reused = ProcessKey {
            start_time_utc: 100_000_002,
            ..process
        };
        for key in [process, reused] {
            db.save_process(&ProcessIdentity {
                key,
                app_id: Some(apps[0].id),
                start_ms: 0,
                end_ms: None,
            })
            .unwrap();
        }
        let usage = UsageKey {
            hour_ms: 0,
            source: DataSource::Captured,
            scope: Scope::App,
            app_id: Some(apps[0].id),
            adapter_id: None,
            profile_id: None,
            reason: UnattributedReason::None,
        };
        let details = vec![
            ProcessUsageRow {
                key: ProcessUsageKey {
                    process,
                    usage: usage.clone(),
                },
                bytes: Bytes { rx: 7, tx: 1 },
                quality_flags: 0,
            },
            ProcessUsageRow {
                key: ProcessUsageKey {
                    process: reused,
                    usage: usage.clone(),
                },
                bytes: Bytes { rx: 11, tx: 2 },
                quality_flags: 0,
            },
        ];
        db.commit_usage_batch(&UsageBatch {
            sequence: 1,
            usage: vec![UsageRow {
                key: usage,
                bytes: Bytes { rx: 18, tx: 3 },
                quality_flags: 0,
            }],
            process_usage: details.clone(),
            ..Default::default()
        })
        .unwrap();
        drop(db);
        let (storage, ready, writer) = Storage::start(path.clone(), "UTC".into());
        let state = shared(storage, ready.recv().unwrap().unwrap());
        {
            let mut data = state.data.write().unwrap();
            data.apps = apps.iter().cloned().map(|a| (a.id, a)).collect();
            data.process_rates = details;
            data.current = Some(Arc::new(LiveSample {
                seq: 1,
                start_ms: 0,
                ts_ms: 1000,
                elapsed_ms: 1000,
                scope_rates: vec![ScopeRate {
                    scope: Scope::App,
                    amount: Amount {
                        bytes: Bytes { rx: 18, tx: 3 },
                        availability: Availability::Complete,
                        quality_flags: 0,
                    },
                    rate: None,
                }],
                per_app_rates: vec![],
                per_network_rates: vec![],
            }));
        }
        let mut query = AppsQuery {
            traffic: TrafficFilter {
                scope: Scope::App,
                networks: NetworkSelection::AllEligible {},
                app_ids: vec![],
                direction: Direction::Total,
            },
            segment: AppSegment::All,
            grouping: AppGrouping::App,
            states: Default::default(),
            search: String::new(),
            totals_range: TimeRange {
                start_ms: 0,
                end_ms: 3_600_000,
            },
            sort: vec![Sort {
                field: SortField::Name,
                descending: false,
            }],
            page: PageRequest {
                limit: 500,
                cursor: None,
            },
        };
        let first = state
            .apps_page(1, query.clone(), Default::default())
            .unwrap();
        assert_eq!(first.rows.len(), 500);
        query.page.cursor = first.next_cursor;
        let second = state
            .apps_page(1, query.clone(), Default::default())
            .unwrap();
        assert_eq!(second.rows.len(), 1);
        assert!(second.next_cursor.is_none());
        query.page.cursor = None;
        query.grouping = AppGrouping::Process;
        query.traffic.app_ids = vec![apps[0].id];
        let page = state.apps_page(1, query, Default::default()).unwrap();
        assert_eq!(page.rows.len(), 2);
        let old = page
            .rows
            .iter()
            .find(|r| r.key == RowKey::Process(process))
            .unwrap();
        let new = page
            .rows
            .iter()
            .find(|r| r.key == RowKey::Process(reused))
            .unwrap();
        assert_eq!(old.total.bytes, Bytes { rx: 7, tx: 1 });
        assert_eq!(new.total.bytes, Bytes { rx: 11, tx: 2 });
        assert_eq!(old.rate.unwrap().rx_bytes_per_sec, 7.0);
        assert_eq!(new.rate.unwrap().rx_bytes_per_sec, 11.0);
        state
            .storage
            .commands
            .send(crate::storage::Command::Stop)
            .unwrap();
        writer.join().unwrap();
        drop(state);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn central_restore_reopens_reader_replaces_snapshots_and_suspends_firewall() {
        let root = std::env::temp_dir().join(format!(
            "netfacet-restore-central-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("data.db");
        let (storage, ready, writer) = Storage::start(path.clone(), "UTC".into());
        let state = shared(storage, ready.recv().unwrap().unwrap());
        // Prime the central read connection so the swap has a real old reader to revoke.
        state
            .storage
            .read(Default::default(), |s| Ok(s.history_time_zone().to_owned()))
            .unwrap();
        let source = root.join("source.db");
        let mut db = Store::open_file(&source, "UTC").unwrap();
        db.upsert_app(
            &AppIdentity {
                id: 0,
                display_name: "restored".into(),
                exe_path: Some("C:\\Fixture\\restored.exe".into()),
                msix_key: None,
                kind: AppKind::Desktop,
            },
            None,
            now_ms(),
        )
        .unwrap();
        db.firewall_set_management(true, 0).unwrap();
        drop(db);
        let bytes = std::fs::read(&source).unwrap();
        let upload = state
            .artifacts()
            .unwrap()
            .begin_upload(1, true, bytes.len() as u64)
            .unwrap();
        let mut offset = 0;
        for chunk in bytes.chunks(65536) {
            state
                .artifacts()
                .unwrap()
                .write_upload(1, true, &upload.upload_id, offset, chunk)
                .unwrap();
            offset += chunk.len() as u64;
        }
        state.sampler_paused.store(true, Ordering::Release);
        state.aggregate_paused.store(true, Ordering::Release);
        let old_epoch = state.epoch();
        let restore = state.clone();
        let accepted = state
            .jobs
            .lock()
            .unwrap()
            .submit(
                1,
                true,
                JobKind::Restore,
                Some(crate::jobs::JobKey::Restore),
                crate::jobs::DisconnectPolicy::Cancel,
                move |context| {
                    let prepared = restore.artifacts()?.prepare_restore(
                        1,
                        true,
                        &upload.upload_id,
                        2,
                        &context,
                    )?;
                    restore.restore(prepared, &context)?;
                    Ok(None)
                },
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let status = state
                .jobs
                .lock()
                .unwrap()
                .get(1, true, accepted.job_id)
                .unwrap();
            match status.state {
                JobState::Succeeded => break,
                JobState::Failed => panic!("{:?}", status.error),
                _ => {
                    assert!(Instant::now() < deadline);
                    std::thread::yield_now();
                }
            }
        }
        assert_ne!(state.epoch(), old_epoch);
        assert!(!state.maintenance.load(Ordering::Acquire));
        assert_eq!(
            state
                .data
                .read()
                .unwrap()
                .apps
                .values()
                .next()
                .unwrap()
                .display_name,
            "restored"
        );
        let (name, managed) = state
            .storage
            .read(Default::default(), |s| {
                let name = s
                    .connection()
                    .query_row("SELECT display_name FROM apps", [], |r| {
                        r.get::<_, String>(0)
                    })
                    .map_err(|e| netfacet_core::CoreError::Storage(e).api_error())?;
                Ok((name, s.firewall_management_enabled()))
            })
            .unwrap();
        assert_eq!(name, "restored");
        assert!(!managed);
        assert!(!path.with_extension("restore-rollback.db").exists());
        state.jobs.lock().unwrap().shutdown();
        state
            .storage
            .commands
            .send(crate::storage::Command::Stop)
            .unwrap();
        writer.join().unwrap();
        drop(state);
        // Remove the owned tree in one Windows-aware operation. Unlinking each file and then
        // immediately calling RemoveDirectoryW can see delete-pending children as ENOTEMPTY,
        // even though directory enumeration already hides them.
        assert!(root.is_absolute() && root.starts_with(std::env::temp_dir()));
        assert!(
            root.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("netfacet-restore-central-")
        );
        std::fs::remove_dir_all(&root).unwrap_or_else(|error| {
            let remaining = std::fs::read_dir(&root)
                .unwrap()
                .map(|item| item.unwrap().path())
                .collect::<Vec<_>>();
            panic!("Restore fixture cleanup failed: {error}; remaining files: {remaining:?}");
        });
    }
}
