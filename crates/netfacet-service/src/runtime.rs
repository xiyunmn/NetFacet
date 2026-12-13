use crate::{
    etw,
    framing::error,
    interfaces, live,
    storage::{Seed, Storage},
    win::now_ms,
};
use netfacet_core::{identity::ProcessIdentity, ring::LiveRing, rules::RuleSet};
use netfacet_protocol::*;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

mod aggregation;
mod capture;
mod diagnostics;
mod maintenance;
mod management;
mod persistence;
mod publication;
mod sampling;
mod supervision;

use maintenance::Maintenance;
pub(crate) use management::firewall_observe_apply;
use persistence::AggregateSeed;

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
    maintenance: Maintenance,
    pub jobs: Mutex<crate::jobs::JobManager>,
    pub srum_status: Mutex<SrumStatus>,
    pub artifacts: Result<crate::artifacts::ArtifactStore, ApiError>,
    pub firewall: Result<crate::firewall::FirewallWorker, ApiError>,
    // Covers intent preparation, COM completion and persistence. Never held by capture/writer.
    firewall_operations: Mutex<()>,
    pub backup_active: Arc<AtomicBool>,
    pub connection_tracker: Mutex<crate::connections::ConnectionTracker>,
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
    pub fn uptime(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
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
        let initialized = initial.is_ok();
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
        let started = storage.started;
        let shared = Arc::new(Shared {
            maintenance: Maintenance::new(format!("{}-{}", std::process::id(), now_ms())),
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
        let (sampler_queues, aggregate_queues) = sampling::queues();
        let coordinator_shared = shared.clone();
        let coordinator = std::thread::spawn(move || management::run(coordinator_shared));
        let s = shared.clone();
        let sampler = std::thread::spawn(move || sampling::run(s, sampler_queues));
        let s = shared.clone();
        let aggregate = std::thread::spawn(move || {
            let initial = AggregateSeed {
                initialized,
                usage: seed.usage,
                hosts: seed.hosts,
                process_usage: seed.process_usage,
                sequence: seed.sequence,
            };
            aggregation::run(s, aggregate_queues, initial);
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

#[cfg(test)]
mod tests {
    mod history_contract;

    use super::*;
    use super::{
        aggregation::{ProducerDrain, aggregate_loop},
        capture::{InterfaceCapture, apply_process_snapshot, refresh_hours},
        management::firewall_observe_apply_with,
        sampling::{Evidence, sample_network_identity},
    };
    use crate::proxy;
    use netfacet_core::{aggregate::Aggregator, store::*};
    use std::sync::mpsc;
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
    fn diagnostics_report_capture_counters_and_storage_failure_together() {
        isolated(|state| {
            state.os_metrics.lock().unwrap().events_lost = 3;
            state.metrics.queue_dropped.store(2, Ordering::Relaxed);
            state.component("sampler_queue", ComponentState::Running, None);
            {
                let mut status = state.storage.status.lock().unwrap();
                status.failed = Some(error(ErrorCode::StorageUnavailable, "test failure"));
                status.pending_bytes = 123;
            }
            let snapshot = state.diagnostics();
            assert_eq!(snapshot.dropped_events, 5);
            assert_eq!(snapshot.storage_pending_bytes, 123);
            assert_eq!(snapshot.components, state.components());
            let storage = snapshot
                .components
                .iter()
                .find(|c| c.name == "storage")
                .unwrap();
            assert_eq!(storage.state, ComponentState::Failed);
            assert_eq!(storage.last_error.as_deref(), Some("test failure"));
            assert_eq!(
                snapshot.nominal_ring_capacity,
                state.ring.lock().unwrap().nominal_capacity() as u32
            );
        });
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
                let gate = old_state.maintenance.read();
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
                let gate = new_state.maintenance.read();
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
                let gate = applying_state.maintenance.read();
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
                let gate = stop_state.maintenance.read();
                attempted.send(()).unwrap();
                let _operation = stop_state.firewall_operation(&gate);
                stop_observed.lock().unwrap().2 = false;
                stopped.send(()).unwrap();
            });
            waiting.recv().unwrap();
            assert!(stop_ack.try_recv().is_err());
            assert!(
                state.maintenance.test_gate().try_write().is_err(),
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
            state.maintenance.set_test_epoch("restored");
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
            let gate = state.maintenance.test_gate().write().unwrap();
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
            state.maintenance.set_test_epoch("new");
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
            state.maintenance.request_test_pause();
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
        Arc::new(Shared {
            maintenance: Maintenance::new("test".into()),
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
            pages: Mutex::new(HashMap::new()),
        })
    }
    #[test]
    fn supervisor_detects_a_worker_return_before_shutdown() {
        isolated(|state| {
            let (release, wait) = mpsc::channel::<()>();
            let runtime = Runtime {
                shared: state.clone(),
                sampler: Some(std::thread::spawn(move || {
                    let _ = wait.recv_timeout(Duration::from_secs(3));
                })),
                aggregate: None,
                writer: None,
                coordinator: None,
            };
            assert_eq!(runtime.finished_worker(), None);
            release.send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            while runtime.finished_worker().is_none() && Instant::now() < deadline {
                std::thread::yield_now();
            }
            assert_eq!(runtime.finished_worker(), Some("sampler"));
        });
    }

    #[test]
    fn subscription_registration_waits_for_epoch_and_ring_replacement() {
        isolated(|state| {
            let query = LiveSubscribe {
                traffic: TrafficFilter {
                    scope: Scope::App,
                    networks: NetworkSelection::AllEligible {},
                    app_ids: vec![],
                    direction: Direction::Total,
                },
                window_seconds: 300,
                include_per_app: false,
                include_per_network: false,
                overlay_proxy: false,
            };
            let now = now_ms();
            state.ring.lock().unwrap().push(LiveSample {
                seq: 17, start_ms: now - 1000, ts_ms: now, elapsed_ms: 1000,
                scope_rates: vec![], per_app_rates: vec![], per_network_rates: vec![],
            }, 1000).unwrap();
            let old = state.subscribe_live(1, &query).unwrap();
            assert_eq!(old.accepted.next_seq, 18);
            assert_eq!(old.snapshot.len(), 1);
            let gate = state.maintenance.test_gate().write().unwrap();
            state.maintenance.set_test_epoch("next");
            let (tx, rx) = mpsc::channel();
            let reader = state.clone();
            let thread = std::thread::spawn(move || {
                tx.send(reader.subscribe_live(2, &query)).unwrap();
            });
            assert!(matches!(
                rx.recv_timeout(Duration::from_millis(50)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ));
            *state.ring.lock().unwrap() = LiveRing::new(1000).unwrap();
            drop(gate);
            let new = rx.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
            thread.join().unwrap();
            assert_eq!(new.accepted.stream_epoch, "next");
            assert_eq!(new.accepted.next_seq, 1);
            assert!(new.snapshot.is_empty());
            assert!(state.maintenance.test_gate().try_write().is_ok());
        });
    }

    #[test]
    fn resuming_without_replacement_keeps_the_live_sequence_in_the_same_epoch() {
        isolated(|state| {
            state.settings.write().unwrap().collection.etw_enabled = false;
            let (_sampler, queues) = sampling::queues();
            let zone = || crate::timezone::Zone::named("UTC").unwrap();
            let epoch = state.epoch();
            state.maintenance.request_test_pause();
            state.maintenance.acknowledge_test_pause();
            let previous = aggregate_loop(state, &queues, AggregateSeed::default(), zone());
            let last = state.ring.lock().unwrap().latest().unwrap().seq;

            // A cancelled restore leaves the old ring and subscriber cursors in place.
            state.maintenance.cancel_test_pause();
            let resumed = state.resume_aggregation(&epoch, previous).unwrap();
            state.maintenance.request_test_pause();
            state.maintenance.acknowledge_test_pause();
            aggregate_loop(state, &queues, resumed, zone());
            assert_eq!(state.epoch(), epoch);
            assert_eq!(state.ring.lock().unwrap().latest().unwrap().seq, last + 1);
        });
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
        let (sampler, queues) = sampling::queues();
        let s = state.clone();
        let aggregate = std::thread::spawn(move || {
            aggregate_loop(
                &s,
                &queues,
                AggregateSeed { sequence, ..Default::default() },
                zone,
            )
        });
        let publish = |evidence| sampler.publish(evidence, &state.stop).unwrap();
        let at = now_ms() + 100;
        publish(Evidence {
            at_ms: at,
            process_refresh_started: Some(Instant::now()),
            interfaces: Some(snapshot(at, 100)),
            endpoints: proxy::EndpointSnapshot::default(),
            endpoint_table: None,
            processes: vec![],
            apps: vec![],
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while state.data.read().unwrap().networks.is_empty() && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(!state.data.read().unwrap().networks.is_empty());
        publish(Evidence {
            at_ms: at + 500,
            process_refresh_started: None,
            interfaces: None,
            endpoints: proxy::EndpointSnapshot::default(),
            endpoint_table: None,
            processes: vec![],
            apps: vec![],
        });
        state.stop.store(true, Ordering::Release);
        std::thread::sleep(Duration::from_millis(50));
        publish(Evidence {
            at_ms: at + 1000,
            process_refresh_started: Some(Instant::now()),
            interfaces: Some(snapshot(at + 1000, 125)),
            endpoints: proxy::EndpointSnapshot::default(),
            endpoint_table: None,
            processes: vec![],
            apps: vec![],
        });
        drop(sampler);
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
        while !state.restoring() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        state.maintenance.acknowledge_test_restore();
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
        assert!(!state.restoring());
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
