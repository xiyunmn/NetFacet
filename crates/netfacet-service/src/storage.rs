//! One SQLite writer and one bounded read worker. History never occupies the persistence mailbox.
use crate::framing::error;
use netfacet_core::{history::HistoryHour, identity::ProcessIdentity, rules::RuleSet, store::*};
use netfacet_protocol::{proxy_catalog::match_proxy_core, *};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    time::{Duration, Instant},
};

pub const PENDING_BUDGET: usize = 32 * 1024 * 1024;
const QUERY_TIMEOUT: Duration = Duration::from_secs(5);

/// Pending mutations can be withdrawn; after the writer accepts one, cancellation must
/// report Conflict instead of claiming a transaction was undone.
#[derive(Clone, Default)]
pub struct RequestControl {
    pub cancelled: Arc<AtomicBool>,
    pub epoch: Option<String>,
    phase: Arc<Mutex<u8>>,
}
impl RequestControl {
    pub fn cancel(&self) -> Result<(), ApiError> {
        let phase = self.phase.lock().unwrap();
        if *phase != 0 {
            return Err(error(
                ErrorCode::Conflict,
                "Request has entered its commit phase or completed",
            ));
        }
        self.cancelled.store(true, Ordering::Release);
        Ok(())
    }
    pub fn check(&self) -> Result<(), ApiError> {
        if self.cancelled.load(Ordering::Acquire) {
            Err(error(ErrorCode::Cancelled, "Request cancelled"))
        } else {
            Ok(())
        }
    }
    pub fn commit(&self) -> Result<(), ApiError> {
        let mut phase = self.phase.lock().unwrap();
        self.check()?;
        *phase = 1;
        Ok(())
    }
    pub fn finish(&self) {
        *self.phase.lock().unwrap() = 2;
    }
}

struct CompletedHistory {
    owner: u64,
    created: Instant,
    result: HistoryResult,
    rows: Vec<HistoryRow>,
    fingerprint: String,
    active: bool,
    _reservation: SnapshotReservation,
}
pub struct HistoryExportLease {
    cache: CompletedHistory,
    pub(crate) deadline: Instant,
}
impl HistoryExportLease {
    fn check(&self) -> Result<(), ApiError> {
        if Instant::now() >= self.deadline {
            Err(error(
                ErrorCode::QueryExpired,
                "Export lease exceeded 60 seconds including queue time",
            ))
        } else {
            Ok(())
        }
    }
}
type ReadWork = Box<dyn FnOnce(Result<&mut Store, ApiError>) + Send>;
enum QueryCommand {
    Stop,
    Request {
        owner: u64,
        query: HistoryQuery,
        deadline: Instant,
        reply: SyncSender<Result<Reply, ApiError>>,
        control: RequestControl,
    },
    Work {
        deadline: Instant,
        control: RequestControl,
        work: ReadWork,
    },
    ReserveExport {
        owner: u64,
        query_id: String,
        reply: SyncSender<Result<HistoryExportLease, ApiError>>,
    },
    ReleaseHistoryPage {
        owner: u64,
        query_id: String,
        reply: SyncSender<Result<(), ApiError>>,
    },
    Reopen(SyncSender<()>),
    Release(u64),
}

fn query_stopped() -> ApiError {
    error(ErrorCode::StorageUnavailable, "Read worker stopped")
}

fn query_send_error(err: mpsc::TrySendError<QueryCommand>, full: &str) -> ApiError {
    match err {
        mpsc::TrySendError::Full(_) => error(ErrorCode::Busy, full),
        mpsc::TrySendError::Disconnected(_) => query_stopped(),
    }
}

fn query_reply_error(err: mpsc::RecvTimeoutError, deadline: &str) -> ApiError {
    match err {
        mpsc::RecvTimeoutError::Timeout => error(ErrorCode::Busy, deadline),
        mpsc::RecvTimeoutError::Disconnected => query_stopped(),
    }
}

pub struct Seed {
    pub usage: Vec<UsageRow>,
    pub hosts: Vec<HostUsage>,
    pub process_usage: Vec<netfacet_core::detail::ProcessUsageRow>,
    pub rules: RuleSet,
    pub settings: SettingsSnapshot,
    pub sequence: u64,
    pub apps: Vec<AppIdentity>,
    pub networks: Vec<NetworkRow>,
}
pub struct Register {
    pub app: Option<AppIdentity>,
    pub relative: Option<String>,
    pub process: ProcessIdentity,
}
pub enum Command {
    FirewallPrepare {
        request: Request,
        control: RequestControl,
        reply: SyncSender<
            Result<
                (
                    Option<Mutation>,
                    Vec<netfacet_core::management::FirewallIntent>,
                    bool,
                ),
                ApiError,
            >,
        >,
    },
    FirewallResults {
        results: Vec<crate::firewall::FirewallResult>,
        reply: SyncSender<Result<(), ApiError>>,
    },
    DeviceScan {
        report: crate::devices::ScanReport,
        reply: SyncSender<Result<(), ApiError>>,
    },
    NotificationSummary(SyncSender<Result<(u64, Option<Id>), ApiError>>),
    DeviceResume,
    ImportSrum {
        records: Vec<SrumRecord>,
        reply: SyncSender<Result<(usize, usize), ApiError>>,
    },
    Restore {
        prepared: crate::artifacts::PreparedRestore,
        reply: SyncSender<Result<(), ApiError>>,
    },
    Rules(SyncSender<Result<RuleSet, ApiError>>),
    Request {
        owner: u64,
        request: Request,
        uptime: u64,
        reply: SyncSender<Result<Reply, ApiError>>,
        control: RequestControl,
    },
    Register {
        processes: Vec<Register>,
        networks: crate::interfaces::Snapshot,
        reply: SyncSender<Result<(Vec<Register>, crate::interfaces::Snapshot), ApiError>>,
    },
    Release(u64),
    Stop,
}
pub struct Batch {
    pub batch: Arc<UsageBatch>,
    pub hours: Vec<HistoryHour>,
    pub ack: SyncSender<Result<i64, ApiError>>,
    pub cutoff: Option<i64>,
}
#[derive(Default, Clone)]
pub struct Status {
    pub failed: Option<ApiError>,
    pub last_commit: Option<i64>,
    pub pending_bytes: u64,
    pub gaps: Vec<TimeRange>,
}
#[derive(Clone)]
pub struct Storage {
    pub commands: SyncSender<Command>,
    pub batches: SyncSender<Batch>,
    pub status: Arc<Mutex<Status>>,
    pub recovered: Arc<Mutex<Option<Seed>>>,
    pub started: Instant,
    queries: SyncSender<QueryCommand>,
    query_worker: Weak<()>,
    pub path: PathBuf,
    pub readers: Arc<Mutex<()>>,
    pub notification_version: Arc<std::sync::atomic::AtomicU64>,
}

pub const SNAPSHOT_BUDGET: usize = 64 * 1024 * 1024;
static SNAPSHOT_BYTES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub struct SnapshotReservation {
    bytes: usize,
    #[cfg(test)]
    pub(crate) released: Option<Arc<AtomicBool>>,
}
impl SnapshotReservation {
    pub fn new(bytes: usize) -> Result<Self, ApiError> {
        SNAPSHOT_BYTES
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                n.checked_add(bytes).filter(|n| *n <= SNAPSHOT_BUDGET)
            })
            .map_err(|_| {
                error(
                    ErrorCode::Busy,
                    "Combined page and completed export cache budget reached",
                )
            })?;
        Ok(Self {
            bytes,
            #[cfg(test)]
            released: None,
        })
    }
}
impl Drop for SnapshotReservation {
    fn drop(&mut self) {
        SNAPSHOT_BYTES.fetch_sub(self.bytes, Ordering::AcqRel);
        #[cfg(test)]
        if let Some(flag) = &self.released {
            flag.store(true, Ordering::Release);
        }
    }
}

fn query_loop(
    path: PathBuf,
    commands: Receiver<QueryCommand>,
    stop: Arc<AtomicBool>,
    started: Instant,
    active: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    readers: Arc<Mutex<()>>,
) {
    let mut store: Option<Store> = None;
    let mut completed = HashMap::<String, CompletedHistory>::new();
    while !stop.load(Ordering::Acquire) {
        let lease = Duration::from_secs(10);
        let command = if let Some(oldest) = completed.values().map(|entry| entry.created).min() {
            let result = commands.recv_timeout(lease.saturating_sub(oldest.elapsed()));
            completed.retain(|_, entry| entry.created.elapsed() < lease);
            match result {
                Ok(command) => command,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => break,
            }
        } else {
            let Ok(command) = commands.recv() else { break };
            command
        };
        match command {
            QueryCommand::Stop => break,
            QueryCommand::ReleaseHistoryPage {
                owner,
                query_id,
                reply,
            } => {
                let result = match completed.get(&query_id) {
                    Some(cache) if cache.owner != owner => Err(error(
                        ErrorCode::PermissionDenied,
                        "History snapshot belongs to another connection",
                    )),
                    Some(cache) if cache.active => {
                        completed.remove(&query_id);
                        Ok(())
                    }
                    // Finished results remain available for export. Reserved exports already
                    // moved their cache out of this map.
                    _ => Ok(()),
                };
                let _ = reply.send(result);
            }
            QueryCommand::Release(owner) => {
                completed.retain(|_, v| v.owner != owner);
                if let Some(s) = &mut store {
                    s.release_queries(owner);
                }
            }
            QueryCommand::Reopen(reply) => {
                store = None;
                completed.clear();
                let _ = reply.send(());
            }
            QueryCommand::Work {
                deadline,
                control,
                work,
            } => {
                *active.lock().unwrap() = Some(control.cancelled.clone());
                let reader = readers.try_lock();
                let opened = (|| {
                    if reader.is_err() {
                        return Err(error(
                            ErrorCode::Busy,
                            "Backup currently occupies the second read connection",
                        ));
                    }
                    control.check()?;
                    if stop.load(Ordering::Acquire) || Instant::now() >= deadline {
                        return Err(error(ErrorCode::Busy, "Read query deadline exceeded"));
                    }
                    if store.is_none() {
                        store = Some(core(Store::open_query_file_with_budget(
                            &path,
                            deadline,
                            control.cancelled.clone(),
                        ))?);
                    }
                    core(
                        store
                            .as_mut()
                            .unwrap()
                            .set_query_budget(deadline, control.cancelled.clone()),
                    )?;
                    Ok(())
                })()
                .map(|()| store.as_mut().unwrap());
                work(opened);
                *active.lock().unwrap() = None;
            }
            QueryCommand::ReserveExport {
                owner,
                query_id,
                reply,
            } => {
                let result = (|| {
                    completed
                        .get(&query_id)
                        .filter(|v| {
                            v.owner == owner && v.created.elapsed() < Duration::from_secs(10)
                        })
                        .ok_or_else(|| {
                            error(
                                ErrorCode::QueryExpired,
                                "Completed history result expired or belongs to another connection",
                            )
                        })?;
                    Ok(HistoryExportLease {
                        cache: completed.remove(&query_id).unwrap(),
                        deadline: Instant::now() + Duration::from_secs(60),
                    })
                })();
                let _ = reply.send(result);
            }
            QueryCommand::Request {
                owner,
                query,
                deadline,
                reply,
                control,
            } => {
                *active.lock().unwrap() = Some(control.cancelled.clone());
                let result = (|| {
                    control.check()?;
                    let reader = if query.page.cursor.is_none() {
                        Some(readers.try_lock().map_err(|_| {
                            error(
                                ErrorCode::Busy,
                                "Backup currently occupies the second read connection",
                            )
                        })?)
                    } else {
                        None
                    };
                    let _reader = reader;
                    if stop.load(Ordering::Acquire) || Instant::now() >= deadline {
                        return Err(error(ErrorCode::Busy, "History query deadline exceeded"));
                    }
                    let mut fingerprint_query = query.clone();
                    fingerprint_query.page.cursor = None;
                    let fingerprint =
                        serde_json::to_string(&fingerprint_query).expect("typed query");
                    let (id, offset) = if let Some(cursor) = &query.page.cursor {
                        let (id, index) = cursor
                            .rsplit_once(':')
                            .ok_or_else(|| error(ErrorCode::InvalidArgument, "Invalid cursor"))?;
                        (
                            id.to_owned(),
                            index.parse::<usize>().map_err(|_| {
                                error(ErrorCode::InvalidArgument, "Invalid cursor offset")
                            })?,
                        )
                    } else {
                        if completed.values().filter(|v| v.active).count() >= 2 {
                            return Err(error(
                                ErrorCode::Busy,
                                "Two read snapshots already active",
                            ));
                        }
                        if store.is_none() {
                            store = Some(core(Store::open_query_file_with_budget(
                                &path,
                                deadline,
                                control.cancelled.clone(),
                            ))?);
                        }
                        let s = store.as_mut().unwrap();
                        core(s.set_query_budget(deadline, control.cancelled.clone()))?;
                        let mut q = query.clone();
                        q.page = PageRequest {
                            limit: 500,
                            cursor: None,
                        };
                        let mut zone = None;
                        let mut result = core(s.history_query_with_calendar(
                            owner,
                            &q,
                            started.elapsed().as_millis() as u64,
                            |zone_id, gap| {
                                let zone = match &zone {
                                    Some(zone) => zone,
                                    None => {
                                        zone.insert(crate::timezone::Zone::named(zone_id).map_err(
                                            |_| netfacet_core::CoreError::PrecisionUnavailable,
                                        )?)
                                    }
                                };
                                zone.history_hours(gap, || {
                                    if control.cancelled.load(Ordering::Acquire)
                                        || Instant::now() >= deadline
                                    {
                                        Err(netfacet_core::CoreError::Busy)
                                    } else {
                                        Ok(())
                                    }
                                })
                            },
                        ))?;
                        let id = result.query_id.clone();
                        let fetched = (|| {
                            let mut rows = std::mem::take(&mut result.page.rows);
                            let mut next = result.page.next_cursor.take();
                            while let Some(cursor) = next {
                                control.check()?;
                                q.page.cursor = Some(cursor);
                                let page = core(s.history_query(
                                    owner,
                                    &q,
                                    started.elapsed().as_millis() as u64,
                                ))?;
                                rows.extend(page.page.rows);
                                next = page.page.next_cursor;
                            }
                            let bytes = std::mem::size_of::<CompletedHistory>()
                                + 2 * fingerprint.len()
                                + 2 * serde_json::to_vec(&result).expect("typed result").len()
                                + rows.len() * std::mem::size_of::<HistoryRow>()
                                + 2 * serde_json::to_vec(&rows).expect("typed rows").len();
                            let reservation = SnapshotReservation::new(bytes)?;
                            Ok(CompletedHistory {
                                owner,
                                created: Instant::now(),
                                result,
                                rows,
                                fingerprint: fingerprint.clone(),
                                active: true,
                                _reservation: reservation,
                            })
                        })();
                        let _ = s.cancel_query(owner, &id);
                        completed.insert(id.clone(), fetched?);
                        (id, 0)
                    };
                    let cache = completed
                        .get_mut(&id)
                        .filter(|v| {
                            v.owner == owner
                                && v.fingerprint == fingerprint
                                && v.created.elapsed() < Duration::from_secs(10)
                        })
                        .ok_or_else(|| {
                            error(
                                ErrorCode::QueryExpired,
                                "History result expired or query changed",
                            )
                        })?;
                    if offset > cache.rows.len() || offset % usize::from(query.page.limit) != 0 {
                        return Err(error(ErrorCode::InvalidArgument, "Invalid cursor offset"));
                    }
                    let end = (offset + usize::from(query.page.limit)).min(cache.rows.len());
                    let mut result = cache.result.clone();
                    result.page.rows = cache.rows[offset..end].to_vec();
                    result.page.next_cursor =
                        (end < cache.rows.len()).then(|| format!("{id}:{end}"));
                    if result.page.next_cursor.is_none() {
                        cache.active = false;
                    }
                    control.check()?;
                    Ok(Reply::History(result))
                })();
                let result = if Instant::now() >= deadline || stop.load(Ordering::Acquire) {
                    Err(error(
                        ErrorCode::Busy,
                        "History query deadline or service shutdown",
                    ))
                } else if control.cancelled.load(Ordering::Acquire) {
                    Err(error(ErrorCode::Cancelled, "History query cancelled"))
                } else {
                    result
                };
                *active.lock().unwrap() = None;
                let _ = reply.send(result);
            }
        }
    }
}
fn export_rows(
    rows: &[HistoryRow],
    columns: &[String],
    context: &crate::jobs::JobContext,
    writer: &mut impl std::io::Write,
    deadline: Instant,
) -> Result<(), ApiError> {
    let default = [
        "local_label",
        "label",
        "rx_bytes",
        "tx_bytes",
        "total_bytes",
        "availability",
        "quality_flags",
    ];
    let columns: Vec<&str> = if columns.is_empty() {
        default.to_vec()
    } else {
        columns.iter().map(String::as_str).collect()
    };
    if columns.iter().any(|c| {
        !matches!(
            *c,
            "start_ms"
                | "end_ms"
                | "local_label"
                | "label"
                | "rx_bytes"
                | "tx_bytes"
                | "total_bytes"
                | "availability"
                | "quality_flags"
                | "utc_offset_minutes"
        )
    }) {
        return Err(error(ErrorCode::InvalidArgument, "Unknown CSV column"));
    }
    let mut write = |cells: Vec<String>| -> Result<(), ApiError> {
        let line = cells
            .iter()
            .map(|v| netfacet_core::history::csv_cell(v))
            .collect::<Vec<_>>()
            .join(",")
            + "\r\n";
        writer
            .write_all(line.as_bytes())
            .map_err(|_| error(ErrorCode::StorageUnavailable, "CSV write failed"))
    };
    write(columns.iter().map(|c| (*c).to_owned()).collect())?;
    for (index, r) in rows.iter().enumerate() {
        context.check_cancelled()?;
        if Instant::now() >= deadline {
            return Err(error(ErrorCode::QueryExpired, "Export exceeded 60 seconds"));
        }
        write(
            columns
                .iter()
                .map(|c| match *c {
                    "start_ms" => r.interval.start_ms.to_string(),
                    "end_ms" => r.interval.end_ms.to_string(),
                    "local_label" => r.local_label.clone(),
                    "label" => r.label.clone().unwrap_or_default(),
                    "rx_bytes" => r.amount.bytes.rx.to_string(),
                    "tx_bytes" => r.amount.bytes.tx.to_string(),
                    "total_bytes" => r.amount.bytes.total().to_string(),
                    "availability" => serde_json::to_value(r.amount.availability)
                        .unwrap()
                        .as_str()
                        .unwrap()
                        .to_owned(),
                    "quality_flags" => r.amount.quality_flags.to_string(),
                    "utc_offset_minutes" => r.utc_offset_minutes.to_string(),
                    _ => unreachable!(),
                })
                .collect(),
        )?;
        context.progress(index as u64 + 1, Some(rows.len() as u64));
    }
    Ok(())
}
fn core<T>(r: netfacet_core::Result<T>) -> Result<T, ApiError> {
    r.map_err(|e| e.api_error())
}
pub(crate) fn current_cutoff(store: &mut Store) -> Result<Option<i64>, ApiError> {
    // Reused query connections can predate the first capture cutoff.
    let raw: String = store
        .connection()
        .query_row(
            "SELECT value_json FROM settings WHERE domain='_meta'",
            [],
            |r| r.get(0),
        )
        .map_err(|e| netfacet_core::CoreError::Storage(e).api_error())?;
    let meta: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|_| error(ErrorCode::StorageUnavailable, "Invalid capture metadata"))?;
    Ok(meta["cutoff_ms"].as_i64())
}
pub(crate) fn settings(store: &Store) -> netfacet_core::Result<SettingsSnapshot> {
    let meta: String = store.connection().query_row(
        "SELECT value_json FROM settings WHERE domain='_meta'",
        [],
        |r| r.get(0),
    )?;
    let meta: serde_json::Value = serde_json::from_str(&meta)?;
    let revision = meta["revision"].as_u64().ok_or_else(|| {
        netfacet_core::CoreError::InvalidArgument("invalid settings revision".into())
    })?;
    let mut value = SettingsSnapshot {
        revision,
        history_time_zone: store.history_time_zone().into(),
        collection: CollectionSettings::default(),
        storage: StorageSettings::default(),
        limits: LimitsSettings::default(),
        discovery: DiscoverySettings::default(),
        notifications: NotificationSettings::default(),
    };
    let mut query = store
        .connection()
        .prepare("SELECT domain,value_json FROM settings WHERE domain<>'_meta'")?;
    let rows = query.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (domain, json) = row?;
        match domain.as_str() {
            "collection" => value.collection = serde_json::from_str(&json)?,
            "storage" => value.storage = serde_json::from_str(&json)?,
            "limits" => value.limits = serde_json::from_str(&json)?,
            "discovery" => value.discovery = serde_json::from_str(&json)?,
            "notifications" => value.notifications = serde_json::from_str(&json)?,
            "_device_resume" => {}
            _ => {
                return Err(netfacet_core::CoreError::InvalidArgument(
                    "unknown persisted settings domain".into(),
                ));
            }
        }
    }
    Ok(value)
}
fn seed(store: &Store, now: i64) -> netfacet_core::Result<Seed> {
    let mut query = store.connection().prepare("SELECT hour_ms,source,scope,app_id,adapter_id,profile_id,reason,rx_bytes,tx_bytes,quality_flags FROM usage_hourly WHERE hour_ms>=?1")?;
    let rows = query.query_map([now - 7_200_000], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<Id>>(3)?,
            r.get::<_, Option<Id>>(4)?,
            r.get::<_, Option<Id>>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, i64>(7)?,
            r.get::<_, i64>(8)?,
            r.get::<_, u32>(9)?,
        ))
    })?;
    let mut usage = Vec::new();
    for row in rows {
        let (hour_ms, source, scope, app_id, adapter_id, profile_id, reason, rx, tx, quality_flags) =
            row?;
        let parse = |s: String| serde_json::from_value(serde_json::Value::String(s));
        let source = parse(source)?;
        let scope = serde_json::from_value(serde_json::Value::String(scope))?;
        let reason = serde_json::from_value(serde_json::Value::String(reason))?;
        let checked = |v: i64| {
            u64::try_from(v).map_err(|_| {
                netfacet_core::CoreError::InvalidArgument("negative stored traffic".into())
            })
        };
        usage.push(UsageRow {
            key: UsageKey {
                hour_ms,
                source,
                scope,
                app_id,
                adapter_id,
                profile_id,
                reason,
            },
            bytes: Bytes {
                rx: checked(rx)?,
                tx: checked(tx)?,
            },
            quality_flags,
        });
        if usage.len() * std::mem::size_of::<UsageRow>() > PENDING_BUDGET {
            return Err(netfacet_core::CoreError::Busy);
        }
    }
    let mut apps = Vec::new();
    let mut q = store
        .connection()
        .prepare("SELECT id,display_name,exe_path,msix_key,app_kind FROM apps")?;
    for row in q.query_map([], |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get::<_, String>(4)?,
        ))
    })? {
        let (id, display_name, exe_path, msix_key, kind) = row?;
        apps.push(AppIdentity {
            id,
            display_name,
            exe_path,
            msix_key,
            kind: serde_json::from_value(serde_json::Value::String(kind))?,
        });
    }
    let mut networks = Vec::new();
    let mut q = store
        .connection()
        .prepare("SELECT id,kind,stable_key,name,ssid,adapter_class,removed_ms FROM networks")?;
    for row in q.query_map([], |r| {
        Ok((
            r.get(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get(3)?,
            r.get::<_, Option<Vec<u8>>>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, Option<i64>>(6)?,
        ))
    })? {
        let (id, kind, key, name, ssid, class, removed) = row?;
        let identity = match kind.as_str() {
            "profile" => NetworkIdentity::Profile {
                profile_guid: key,
                ssid_bytes: ssid,
            },
            "adapter" => NetworkIdentity::Adapter {
                interface_guid: key,
                class: serde_json::from_value(serde_json::Value::String(class.ok_or_else(
                    || netfacet_core::CoreError::InvalidArgument("missing adapter class".into()),
                )?))?,
            },
            _ => {
                return Err(netfacet_core::CoreError::InvalidArgument(
                    "unknown network kind".into(),
                ));
            }
        };
        networks.push(NetworkRow {
            id,
            name,
            identity,
            connected: false,
            removed: removed.is_some(),
            linked_ids: Vec::new(),
        });
    }
    Ok(Seed {
        usage,
        hosts: store.load_hosts_since(now - 7_200_000)?,
        process_usage: store.load_process_usage_since(now - 7_200_000)?,
        rules: store.load_rules()?,
        settings: settings(store)?,
        sequence: store.last_sequence(),
        apps,
        networks,
    })
}
impl Storage {
    pub(crate) fn query_worker_finished(&self) -> bool {
        self.query_worker.strong_count() == 0
    }

    pub fn start(
        path: PathBuf,
        time_zone: String,
    ) -> (
        Self,
        Receiver<Result<Seed, ApiError>>,
        std::thread::JoinHandle<()>,
    ) {
        let (commands, command_rx) = mpsc::sync_channel(16);
        let (batches, batch_rx) = mpsc::sync_channel(1);
        let (ready_tx, ready) = mpsc::sync_channel(1);
        let (queries, query_rx) = mpsc::sync_channel(2);
        let query_lifetime = Arc::new(());
        let query_worker = Arc::downgrade(&query_lifetime);
        let query_stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(Status::default()));
        let state = status.clone();
        let notification_version = Arc::new(std::sync::atomic::AtomicU64::new(1));
        let notification_updates = notification_version.clone();
        let recovered = Arc::new(Mutex::new(None));
        let recovery_slot = recovered.clone();
        let started = Instant::now();
        let query_path = path.clone();
        let storage_path = path.clone();
        let query_shutdown = query_stop.clone();
        let active_read = Arc::new(Mutex::new(None::<Arc<AtomicBool>>));
        let query_active = active_read.clone();
        let readers = Arc::new(Mutex::new(()));
        let query_readers = readers.clone();
        let query_sender = queries.clone();
        let join = std::thread::spawn(move || {
            let opened = Store::open_file(&path, &time_zone);
            let mut store = match opened {
                Ok(store) => Some(store),
                Err(e) => {
                    state.lock().unwrap().failed = Some(e.api_error());
                    None
                }
            };
            if let Some(s) = store.as_mut() {
                if let Ok(value) = settings(s) {
                    if let Err(e) = s.device_resume(
                        crate::win::now_ms(),
                        i64::from(value.discovery.missing_after_minutes) * 60_000,
                    ) {
                        state.lock().unwrap().failed = Some(e.api_error());
                    }
                }
            }
            let initial = store.as_ref().map_or_else(
                || Err(state.lock().unwrap().failed.clone().unwrap()),
                |s| core(seed(s, crate::win::now_ms())),
            );
            if let Err(e) = &initial {
                state.lock().unwrap().failed = Some(e.clone());
            }
            let mut rules = initial.as_ref().ok().map(|s| s.rules.clone());
            let mut proxy_candidates: HashMap<Id, Option<String>> = initial
                .as_ref()
                .map(|s| {
                    s.apps
                        .iter()
                        .map(|app| (app.id, proxy_candidate(app)))
                        .collect()
                })
                .unwrap_or_default();
            let query_join = std::thread::spawn(move || {
                // The writer owns the join handle. Only this thread keeps the token alive.
                let _lifetime = query_lifetime;
                query_loop(
                    query_path,
                    query_rx,
                    query_shutdown,
                    started,
                    query_active,
                    query_readers,
                )
            });
            let _ = ready_tx.send(initial);
            let mut bindings: HashMap<Id, (Id, i64)> = HashMap::new();
            let mut last_checkpoint = Instant::now();
            let mut last_retention = Instant::now();
            loop {
                if let Some(s) = store.as_mut() {
                    s.expire_queries(started.elapsed().as_millis() as u64);
                    if last_checkpoint.elapsed() >= Duration::from_secs(30) {
                        if let Err(e) = s.checkpoint(false) {
                            crate::service::log(&format!("WAL checkpoint failed: {e}"));
                        }
                        last_checkpoint = Instant::now();
                    }
                }
                // Commit at most one batch before servicing control/query requests.
                if let Ok(batch) = batch_rx.try_recv() {
                    let batch: Batch = batch;
                    let result = if state.lock().unwrap().failed.is_some() {
                        Err(error(
                            ErrorCode::StorageUnavailable,
                            "Storage recovery requires settings.retry_storage",
                        ))
                    } else if let Some(s) = store.as_mut() {
                        core((|| {
                            s.add_hours(&batch.hours)?;
                            if s.cutoff_ms().is_none() {
                                if let Some(hour) = batch.cutoff {
                                    s.set_capture_cutoff(hour)?;
                                }
                            }
                            let settings = settings(s)?;
                            let mut usage = (*batch.batch).clone();
                            let mut notifications = crate::notifications::evaluate_limits(
                                s,
                                &usage,
                                &settings,
                                rules.as_ref().unwrap(),
                                crate::win::now_ms(),
                            )?;
                            for detail in &usage.process_usage {
                                if detail.bytes.total() == 0 {
                                    continue;
                                }
                                let Some(app) = detail.key.usage.app_id else {
                                    continue;
                                };
                                let candidate = proxy_candidates.get(&app).and_then(Option::as_ref);
                                if settings.notifications.new_app {
                                    let key = if settings.notifications.merge_processes {
                                        format!("app:{app}")
                                    } else {
                                        format!(
                                            "app:{app}:{}:{}",
                                            detail.key.process.pid,
                                            detail.key.process.start_time_utc
                                        )
                                    };
                                    if !notifications.contains_key(&key) {
                                        let already_observed: bool = if settings
                                            .notifications
                                            .merge_processes
                                        {
                                            s.connection().query_row("SELECT EXISTS(SELECT 1 FROM usage_hourly WHERE source='captured' AND app_id=?1 AND (rx_bytes>0 OR tx_bytes>0))",[app],|r|r.get(0))?
                                        } else {
                                            s.connection().query_row("SELECT EXISTS(SELECT 1 FROM process_usage_hourly WHERE pid=?1 AND start_time_utc=?2 AND (rx_bytes>0 OR tx_bytes>0))",rusqlite::params![detail.key.process.pid,detail.key.process.start_time_utc],|r|r.get(0))?
                                        };
                                        if !already_observed {
                                            crate::notifications::app_seen(
                                                &mut notifications,
                                                &settings,
                                                app,
                                                detail.key.process,
                                                crate::win::now_ms(),
                                            );
                                        }
                                    }
                                }
                                if let Some(path) = candidate.filter(|_| {
                                    settings.collection.proxy_suggestions
                                        && settings.notifications.proxy_suggestion
                                        && !rules.as_ref().unwrap().flags(app).is_proxy_core
                                }) {
                                    let key = format!("proxy-suggestion:1:{app}");
                                    if !notifications.contains_key(&key) {
                                        notifications.record(
                                            key,
                                            NotificationKind::ProxySuggestion,
                                            Level::Info,
                                            NotificationPayload::ProxySuggestion {
                                                app_id: app,
                                                suggested_match: RuleMatch::Path(path.clone()),
                                            },
                                            crate::win::now_ms(),
                                        );
                                    }
                                }
                            }
                            if usage.coverage.iter().any(|c| {
                                c.quality_flags
                                    & (quality_flags::ETW_LOSS | quality_flags::DECODE_LOSS)
                                    != 0
                            }) {
                                notifications.record("collection:etw".into(),NotificationKind::CollectionIssue,Level::Warning,NotificationPayload::CollectionIssue{component:"etw".into(),detail:"Observed ETW loss or unsupported event decoding; recorded traffic is incomplete".into()},crate::win::now_ms());
                            }
                            let changed = serde_json::to_vec(&notifications)?
                                != serde_json::to_vec(&s.load_notifications())?;
                            usage.notifications = Some(notifications);
                            s.commit_usage_batch(&usage)?;
                            if changed {
                                notification_updates.fetch_add(1, Ordering::AcqRel);
                            }
                            Ok(crate::win::now_ms())
                        })())
                    } else {
                        Err(error(
                            ErrorCode::StorageUnavailable,
                            "Storage is unavailable",
                        ))
                    };
                    match &result {
                        Ok(at) => state.lock().unwrap().last_commit = Some(*at),
                        Err(e) => {
                            crate::service::log(&format!("SQLite batch failed: {e:?}"));
                            state.lock().unwrap().failed = Some(e.clone());
                        }
                    }
                    let _ = batch.ack.send(result);
                }
                let command = match command_rx.recv_timeout(Duration::from_millis(20)) {
                    Ok(c) => c,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if last_checkpoint.elapsed() >= Duration::from_secs(30) {
                            if let Some(s) = store.as_ref() {
                                if let Err(e) = s.checkpoint(false) {
                                    crate::service::log(&format!("WAL checkpoint failed: {e}"));
                                }
                            }
                            last_checkpoint = Instant::now();
                        }
                        if last_retention.elapsed() >= Duration::from_secs(1) {
                            if let Some(s) = store.as_mut() {
                                if let Ok(settings) = settings(s) {
                                    if let Some(days) = settings.storage.retention_days {
                                        let cutoff=s.connection().query_row("SELECT date(local_date,?2) FROM history_hours WHERE start_ms<=?1 AND end_ms>?1",rusqlite::params![crate::win::now_ms(),format!("-{days} days")],|r|r.get::<_,String>(0));
                                        if let Ok(date) = cutoff {
                                            if let Err(e) =
                                                s.prune_before(&date, crate::win::now_ms())
                                            {
                                                crate::service::log(&format!(
                                                    "Retention pass failed: {e}"
                                                ));
                                            }
                                        }
                                    }
                                }
                            }
                            last_retention = Instant::now();
                        }
                        continue;
                    }
                    Err(_) => break,
                };
                match command {
                    Command::DeviceResume => {
                        if let Some(s) = store.as_mut() {
                            if let Ok(value) = settings(s) {
                                if let Err(e) = s.device_resume(
                                    crate::win::now_ms(),
                                    i64::from(value.discovery.missing_after_minutes) * 60_000,
                                ) {
                                    crate::service::log(&format!(
                                        "Device resume barrier failed: {e}"
                                    ));
                                }
                            }
                        }
                    }
                    Command::NotificationSummary(reply) => {
                        let result = store
                            .as_ref()
                            .ok_or_else(|| {
                                error(ErrorCode::StorageUnavailable, "Storage unavailable")
                            })
                            .map(|s| {
                                let state = s.load_notifications();
                                (state.unread_count(), state.last_id())
                            });
                        let _ = reply.send(result);
                    }
                    Command::FirewallPrepare {
                        request,
                        control,
                        reply,
                    } => {
                        let result = (|| {
                            let s = store.as_mut().ok_or_else(|| {
                                error(ErrorCode::StorageUnavailable, "Storage unavailable")
                            })?;
                            let list = matches!(request, Request::FirewallList { .. });
                            let enable_all = matches!(
                                request,
                                Request::FirewallSetManagement { enabled: true, .. }
                            );
                            if !list {
                                control.commit()?;
                            }
                            let (mutation, force) = firewall_prepare(s, request)?;
                            let apply = force || s.firewall_management_enabled();
                            let mut intents = core(s.firewall_intents())?;
                            if apply && !enable_all {
                                if let Some(mutation) = &mutation {
                                    intents.retain(|i| mutation.affected_ids.contains(&i.id));
                                }
                            }
                            Ok((mutation, intents, apply))
                        })();
                        let _ = reply.send(result);
                    }
                    Command::FirewallResults { results, reply } => {
                        let result = (|| {
                            let s = store.as_mut().ok_or_else(|| {
                                error(ErrorCode::StorageUnavailable, "Storage unavailable")
                            })?;
                            for result in results {
                                core(s.firewall_record_result(
                                    &result.intent,
                                    result.actual.as_ref(),
                                    result.error.as_deref(),
                                ))?;
                            }
                            Ok(())
                        })();
                        let _ = reply.send(result);
                    }
                    Command::DeviceScan { report, reply } => {
                        let result = (|| {
                            let s = store.as_mut().ok_or_else(|| {
                                error(ErrorCode::StorageUnavailable, "Storage unavailable")
                            })?;
                            let settings = core(settings(s))?;
                            core(s.device_record_scan_with_notifications(
                                report.network_id,
                                report.connected,
                                report.succeeded && !report.cancelled && report.covers_network,
                                &report.observations,
                                crate::win::now_ms(),
                                &settings,
                            ))?;
                            notification_updates.fetch_add(1, Ordering::AcqRel);
                            Ok(())
                        })();
                        let _ = reply.send(result);
                    }
                    Command::ImportSrum { records, reply } => {
                        let result = store
                            .as_mut()
                            .ok_or_else(|| {
                                error(ErrorCode::StorageUnavailable, "Storage unavailable")
                            })
                            .and_then(|s| core(s.import_srum(&records)));
                        let _ = reply.send(result);
                    }
                    Command::Restore { prepared, reply } => {
                        let result = (|| {
                            prepared.suspend_firewall_intents()?;
                            let (ack, closed) = mpsc::sync_channel(1);
                            query_sender
                                .send(QueryCommand::Reopen(ack))
                                .map_err(|_| query_stopped())?;
                            closed.recv_timeout(Duration::from_secs(6)).map_err(|e| {
                                query_reply_error(e, "Read connections did not close")
                            })?;
                            if let Some(s) = store.as_ref() {
                                let busy: i64 = s
                                    .connection()
                                    .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))
                                    .map_err(|e| {
                                        netfacet_core::CoreError::Storage(e).api_error()
                                    })?;
                                if busy != 0 {
                                    return Err(error(
                                        ErrorCode::Busy,
                                        "Database checkpoint is still busy",
                                    ));
                                }
                            }
                            let rollback = path.with_extension("restore-rollback.db");
                            if rollback.exists() {
                                return Err(error(
                                    ErrorCode::StorageUnavailable,
                                    "A previous restore rollback is still present",
                                ));
                            }
                            drop(store.take());
                            if let Err(e) =
                                replace_database_file(&path, prepared.path(), Some(&rollback))
                            {
                                if rollback.exists() {
                                    if path.exists() {
                                        replace_database_file(&path, &rollback, None)?;
                                    } else {
                                        std::fs::rename(&rollback, &path).map_err(|_| {
                                            error(
                                                ErrorCode::StorageUnavailable,
                                                "Atomic restore rollback failed",
                                            )
                                        })?;
                                    }
                                }
                                if path.exists() {
                                    store = Store::open_file(&path, &time_zone).ok();
                                }
                                return Err(e);
                            }
                            let replaced = (|| {
                                let mut s = core(Store::open_file(&path, &time_zone))?;
                                core(s.integrity_check())?;
                                let value = core(settings(&s))?;
                                core(s.device_resume(
                                    crate::win::now_ms(),
                                    i64::from(value.discovery.missing_after_minutes) * 60_000,
                                ))?;
                                let next = core(seed(&s, crate::win::now_ms()))?;
                                rules = Some(next.rules.clone());
                                proxy_candidates = next
                                    .apps
                                    .iter()
                                    .map(|app| (app.id, proxy_candidate(app)))
                                    .collect();
                                store = Some(s);
                                *recovery_slot.lock().unwrap() = Some(next);
                                Ok(())
                            })();
                            if let Err(e) = replaced {
                                for suffix in ["-wal", "-shm"] {
                                    let file = PathBuf::from(format!("{}{suffix}", path.display()));
                                    if file.exists() {
                                        std::fs::remove_file(file).map_err(|_|error(ErrorCode::StorageUnavailable,"Cannot remove rejected restore journal before rollback"))?;
                                    }
                                }
                                replace_database_file(&path, &rollback, None)?;
                                store = Some(core(Store::open_file(&path, &time_zone))?);
                                return Err(e);
                            }
                            if let Err(e) = std::fs::remove_file(rollback) {
                                crate::service::log(&format!(
                                    "Restore committed; rollback cleanup failed: {e}"
                                ));
                            }
                            state.lock().unwrap().failed = None;
                            notification_updates.fetch_add(1, Ordering::AcqRel);
                            Ok(())
                        })();
                        if store.is_none() {
                            state.lock().unwrap().failed = Some(error(
                                ErrorCode::StorageUnavailable,
                                "Restore did not leave an open database",
                            ));
                        }
                        let _ = reply.send(result);
                    }
                    Command::Rules(reply) => {
                        let _ = reply.send(rules.clone().ok_or_else(|| {
                            error(ErrorCode::StorageUnavailable, "Rules unavailable")
                        }));
                    }
                    Command::Stop => break,
                    Command::Release(owner) => {
                        if let Err(e) = query_sender.try_send(QueryCommand::Release(owner)) {
                            let failure = query_send_error(
                                e,
                                "History release queue full; snapshot lease remains bounded to 10 seconds",
                            );
                            crate::service::log(&failure.message);
                        }
                    }
                    Command::Register {
                        mut processes,
                        mut networks,
                        reply,
                    } => {
                        let mut registered_apps = Vec::new();
                        let mut invalid_images = 0;
                        let result = (|| {
                            let s = store.as_mut().ok_or_else(|| {
                                error(ErrorCode::StorageUnavailable, "Storage unavailable")
                            })?;
                            if state.lock().unwrap().failed.is_some() {
                                return Err(error(
                                    ErrorCode::StorageUnavailable,
                                    "Storage unavailable",
                                ));
                            }
                            let mut next_bindings = bindings.clone();
                            let tx = core(s.connection().unchecked_transaction().map_err(Into::into))?;
                            for p in &mut processes {
                                if let Some(app) = &mut p.app {
                                    match s.upsert_app(
                                        app,
                                        p.relative.as_deref(),
                                        crate::win::now_ms(),
                                    ) {
                                        Ok(id) => {
                                            app.id = id;
                                            p.process.app_id = Some(id);
                                            registered_apps.push(app.clone());
                                        }
                                        Err(netfacet_core::CoreError::InvalidArgument(_)) => {
                                            // An unresolved image still has a known process lifetime.
                                            p.app = None;
                                            p.relative = None;
                                            p.process.app_id = None;
                                            invalid_images += 1;
                                        }
                                        Err(e) => return Err(e.api_error()),
                                    }
                                }
                                core(s.save_process(&p.process))?;
                            }
                            for a in &mut networks.adapters {
                                a.network.id = core(s.upsert_network(&a.network, networks.at_ms))?;
                                if let Some(p) = &mut a.profile {
                                    p.id = core(s.upsert_network(p, networks.at_ms))?;
                                    if next_bindings
                                        .get(&a.network.id)
                                        .is_none_or(|(id, _)| *id != p.id)
                                    {
                                        if let Some((old, start)) = next_bindings.remove(&a.network.id) {
                                            core(s.bind_network(
                                                a.network.id,
                                                old,
                                                start,
                                                Some(networks.at_ms),
                                            ))?;
                                        }
                                        core(s.bind_network(
                                            a.network.id,
                                            p.id,
                                            networks.at_ms,
                                            None,
                                        ))?;
                                        next_bindings.insert(a.network.id, (p.id, networks.at_ms));
                                    }
                                    a.network.linked_ids = vec![p.id];
                                    p.linked_ids.push(a.network.id);
                                } else if let Some((old, start)) = next_bindings.remove(&a.network.id) {
                                    core(s.bind_network(
                                        a.network.id,
                                        old,
                                        start,
                                        Some(networks.at_ms),
                                    ))?;
                                }
                            }
                            core(tx.commit().map_err(Into::into))?;
                            bindings = next_bindings;
                            for app in &registered_apps {
                                proxy_candidates.insert(app.id, proxy_candidate(app));
                            }
                            if let Some(r) = &mut rules {
                                r.register_apps(registered_apps);
                            }
                            if networks.at_ms > 0 {
                                let connected: std::collections::HashSet<_> = networks
                                    .adapters
                                    .iter()
                                    .filter(|a| a.network.connected)
                                    .flat_map(|a| {
                                        std::iter::once(a.network.id)
                                            .chain(a.profile.as_ref().map(|p| p.id))
                                    })
                                    .collect();
                                let old: Vec<Id> = {
                                    let mut q=s.connection().prepare("SELECT network_id FROM device_network_scans WHERE connected=1").map_err(|e|netfacet_core::CoreError::Storage(e).api_error())?;
                                    q.query_map([], |r| r.get(0))
                                        .map_err(|e| {
                                            netfacet_core::CoreError::Storage(e).api_error()
                                        })?
                                        .collect::<Result<_, _>>()
                                        .map_err(|e| {
                                            netfacet_core::CoreError::Storage(e).api_error()
                                        })?
                                };
                                for network in old.into_iter().filter(|id| !connected.contains(id))
                                {
                                    core(s.device_record_scan(
                                        network,
                                        false,
                                        false,
                                        &[],
                                        networks.at_ms,
                                        0,
                                    ))?;
                                }
                            }
                            Ok((processes, networks))
                        })();
                        if invalid_images > 0 {
                            crate::service::log(&format!(
                                "Process images without a valid application identity: {invalid_images}"
                            ));
                        }
                        if let Err(e) = &result {
                            crate::service::log(&format!("Identity persistence failed: {e:?}"));
                        }
                        let _ = reply.send(result);
                    }
                    Command::Request {
                        owner,
                        request,
                        uptime,
                        reply,
                        control,
                    } => {
                        if matches!(request, Request::SettingsRetryStorage) {
                            match Store::open_file(&path, &time_zone).and_then(|s| {
                                let recovered = seed(&s, crate::win::now_ms())?;
                                rules = Some(recovered.rules.clone());
                                proxy_candidates = recovered
                                    .apps
                                    .iter()
                                    .map(|app| (app.id, proxy_candidate(app)))
                                    .collect();
                                *recovery_slot.lock().unwrap() = Some(recovered);
                                store = Some(s);
                                Ok(())
                            }) {
                                Ok(()) => {
                                    state.lock().unwrap().failed = None;
                                    let _ = reply.send(Ok(Reply::Ack));
                                }
                                Err(e) => {
                                    state.lock().unwrap().failed = Some(e.api_error());
                                    let _ = reply.send(Err(e.api_error()));
                                }
                            }
                            continue;
                        }
                        if let Request::HistoryQuery(query) = request {
                            let command = QueryCommand::Request {
                                owner,
                                query,
                                deadline: Instant::now() + QUERY_TIMEOUT,
                                reply,
                                control,
                            };
                            match query_sender.try_send(command) {
                                Err(mpsc::TrySendError::Full(QueryCommand::Request {
                                    reply, ..
                                })) => {
                                    let _ = reply.send(Err(error(
                                        ErrorCode::Busy,
                                        "History query queue is full",
                                    )));
                                }
                                Err(mpsc::TrySendError::Disconnected(QueryCommand::Request {
                                    reply, ..
                                })) => {
                                    let _ = reply.send(Err(query_stopped()));
                                }
                                _ => {}
                            }
                            continue;
                        }
                        let notices = matches!(
                            request,
                            Request::NotificationsMarkRead { .. }
                                | Request::NotificationsDismiss { .. }
                        );
                        let result = match (store.as_mut(), rules.as_mut()) {
                            (Some(s), Some(r)) if state.lock().unwrap().failed.is_none() => control
                                .commit()
                                .and_then(|()| handle(s, r, owner, request, uptime)),
                            _ => Err(error(ErrorCode::StorageUnavailable, "Storage unavailable")),
                        };
                        if notices && result.is_ok() {
                            notification_updates.fetch_add(1, Ordering::AcqRel);
                        }
                        let _ = reply.send(result);
                    }
                }
            }
            query_stop.store(true, Ordering::Release);
            let _ = query_sender.try_send(QueryCommand::Stop);
            if let Some(active) = active_read.lock().unwrap().as_ref() {
                active.store(true, Ordering::Release);
            }
            if query_join.join().is_err() {
                crate::service::log("History query worker panicked during shutdown");
            }
            if let Some(s) = store {
                if let Err(e) = s.checkpoint(true) {
                    crate::service::log(&format!("Final WAL checkpoint failed: {e}"));
                }
            }
        });
        (
            Self {
                commands,
                batches,
                status,
                recovered,
                started,
                queries,
                query_worker,
                path: storage_path,
                readers,
                notification_version,
            },
            ready,
            join,
        )
    }
    pub fn request(&self, owner: u64, request: Request, uptime: u64) -> Result<Reply, ApiError> {
        self.request_control(owner, request, uptime, RequestControl::default())
    }
    pub fn request_control(
        &self,
        owner: u64,
        request: Request,
        uptime: u64,
        control: RequestControl,
    ) -> Result<Reply, ApiError> {
        control.check()?;
        let (reply, rx) = mpsc::sync_channel(1);
        if let Request::HistoryQuery(query) = request {
            if self.status.lock().unwrap().failed.is_some() {
                return Err(error(ErrorCode::StorageUnavailable, "Storage unavailable"));
            }
            self.queries
                .try_send(QueryCommand::Request {
                    owner,
                    query,
                    deadline: Instant::now() + QUERY_TIMEOUT,
                    reply,
                    control: control.clone(),
                })
                .map_err(|e| query_send_error(e, "Read query queue full"))?;
            return rx
                .recv_timeout(QUERY_TIMEOUT + Duration::from_secs(1))
                .map_err(|e| query_reply_error(e, "Read worker deadline"))?;
        }
        self.commands
            .try_send(Command::Request {
                owner,
                request,
                uptime,
                reply,
                control,
            })
            .map_err(|_| error(ErrorCode::Busy, "Storage request queue full"))?;
        rx.recv_timeout(Duration::from_secs(30))
            .map_err(|_| error(ErrorCode::Busy, "Storage request deadline"))?
    }
    pub fn read<T: Send + 'static>(
        &self,
        control: RequestControl,
        work: impl FnOnce(&mut Store) -> Result<T, ApiError> + Send + 'static,
    ) -> Result<T, ApiError> {
        let (tx, rx) = mpsc::sync_channel(1);
        let checked = control.clone();
        self.queries
            .try_send(QueryCommand::Work {
                deadline: Instant::now() + QUERY_TIMEOUT,
                control,
                work: Box::new(move |opened| {
                    let result = opened.and_then(work);
                    let result = checked.check().and_then(|()| result);
                    let _ = tx.send(result);
                }),
            })
            .map_err(|e| query_send_error(e, "Read query queue full"))?;
        rx.recv_timeout(QUERY_TIMEOUT + Duration::from_secs(1))
            .map_err(|e| query_reply_error(e, "Read worker deadline"))?
    }
    pub fn reserve_history_export(
        &self,
        owner: u64,
        query_id: String,
    ) -> Result<HistoryExportLease, ApiError> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.queries
            .try_send(QueryCommand::ReserveExport {
                owner,
                query_id,
                reply,
            })
            .map_err(|e| query_send_error(e, "Export reservation queue full"))?;
        rx.recv_timeout(QUERY_TIMEOUT + Duration::from_secs(1))
            .map_err(|e| query_reply_error(e, "Export reservation deadline"))?
    }
    pub fn release_history_page(&self, owner: u64, query_id: String) -> Result<(), ApiError> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.queries
            .try_send(QueryCommand::ReleaseHistoryPage {
                owner,
                query_id,
                reply,
            })
            .map_err(|e| query_send_error(e, "Read query queue full"))?;
        rx.recv_timeout(QUERY_TIMEOUT + Duration::from_secs(1))
            .map_err(|e| query_reply_error(e, "Read worker deadline"))?
    }
    pub fn export_history(
        &self,
        owner: u64,
        lease: HistoryExportLease,
        columns: Vec<String>,
        artifacts: crate::artifacts::ArtifactStore,
        context: crate::jobs::JobContext,
    ) -> Result<String, ApiError> {
        context.check_cancelled()?;
        lease.check()?;
        if lease.cache.owner != owner {
            return Err(error(
                ErrorCode::PermissionDenied,
                "Export belongs to another connection",
            ));
        }
        let mut writer = artifacts.reserve(owner, "NetFacet-history.csv", 256 * 1024 * 1024)?;
        export_rows(
            &lease.cache.rows,
            &columns,
            &context,
            &mut writer,
            lease.deadline,
        )?;
        context.check_cancelled()?;
        lease.check()?;
        writer.publish()
    }
}
fn handle(
    s: &mut Store,
    rules: &mut RuleSet,
    _owner: u64,
    request: Request,
    _uptime: u64,
) -> Result<Reply, ApiError> {
    match request {
        Request::RulesList => Ok(Reply::Rules(rules.snapshot())),
        Request::RulesPreview { id, draft } => {
            core(rules.preview(id, draft)).map(Reply::RulePreview)
        }
        Request::RulesUpsert {
            id,
            draft,
            expected_revision,
        } => core(s.update_rules(rules, |r| {
            r.upsert(id, draft, expected_revision, crate::win::now_ms())
        }))
        .map(Reply::Mutation),
        Request::RulesDelete {
            ids,
            expected_revision,
        } => {
            core(s.update_rules(rules, |r| r.delete(&ids, expected_revision))).map(Reply::Mutation)
        }
        Request::RulesPatchApps {
            app_ids,
            patch,
            expected_revision,
        } => core(s.update_rules(rules, |r| {
            r.patch_apps(&app_ids, &patch, expected_revision, crate::win::now_ms())
        }))
        .map(Reply::Mutation),
        Request::SettingsGet => core(settings(s)).map(Reply::Settings),
        Request::SettingsUpdate {
            section,
            expected_revision,
        } => {
            crate::notifications::validate_settings(&section)?;
            core(s.save_setting(&section, expected_revision, crate::win::now_ms()))?;
            core(settings(s)).map(Reply::Settings)
        }
        Request::SettingsReset {
            domain,
            expected_revision,
        } => {
            core(s.save_settings_sections(
                &crate::notifications::default_sections(domain),
                expected_revision,
                crate::win::now_ms(),
            ))?;
            core(settings(s)).map(Reply::Settings)
        }
        Request::NotificationsList(query) => {
            let state = s.load_notifications();
            let rows = state
                .rows()
                .into_iter()
                .filter(|r| {
                    (!query.unread_only || !r.read)
                        && (query.kinds.is_empty() || query.kinds.contains(&r.kind))
                })
                .collect();
            let page = core(netfacet_core::management::management_page(
                rows,
                &query.page,
                crate::win::now_ms(),
            ))?;
            Ok(Reply::Notifications(NotificationsSnapshot {
                unread_count: state.unread_count(),
                page,
            }))
        }
        Request::NotificationsMarkRead { selection, read } => {
            let mut state = s.load_notifications();
            state.mark_read(&selection, read, crate::win::now_ms());
            core(s.save_notifications(&state))?;
            Ok(Reply::Ack)
        }
        Request::NotificationsDismiss { selection } => {
            let mut state = s.load_notifications();
            state.dismiss(&selection, crate::win::now_ms());
            core(s.save_notifications(&state))?;
            Ok(Reply::Ack)
        }
        Request::DevicesList(query) => core(
            s.devices_list(
                &query,
                crate::win::now_ms(),
                i64::from(
                    settings(s)
                        .map_err(|e| e.api_error())?
                        .discovery
                        .missing_after_minutes,
                ) * 60_000,
            ),
        )
        .map(Reply::Devices),
        Request::DevicesUpdate { id, label, watched } => {
            core(s.device_update(id, Some(&label), Some(watched)))?;
            Ok(Reply::Ack)
        }
        Request::DevicesRemove { ids } => {
            core(s.device_remove_many(&ids))?;
            Ok(Reply::Ack)
        }
        Request::DevicesMerge {
            keep_id,
            remove_ids,
        } => {
            core(s.device_merge_many(keep_id, &remove_ids))?;
            Ok(Reply::Ack)
        }
        _ => Err(error(
            ErrorCode::Internal,
            "Request routed to the wrong storage handler",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_proxy_names_are_not_suggested_again() {
        let app = AppIdentity {
            id: 1,
            display_name: "Mihomo".into(),
            exe_path: Some(r"C:\Apps\MIHOMO.exe".into()),
            msix_key: None,
            kind: AppKind::Desktop,
        };
        assert!(proxy_candidate(&app).is_none());
    }

    #[test]
    fn completed_history_page_chains_release_reader_slots() {
        let path = std::env::temp_dir().join(format!(
            "netfacet-query-lifecycle-{}-{}.db",
            std::process::id(),
            crate::win::now_ms()
        ));
        let mut db = Store::open_file(&path, "UTC").unwrap();
        let hours =
            netfacet_core::history::generate_hours(&[netfacet_core::history::OffsetSegment {
                range: TimeRange {
                    start_ms: 0,
                    end_ms: 3 * 3_600_000,
                },
                utc_offset_minutes: 0,
            }])
            .unwrap();
        db.add_hours(&hours).unwrap();
        drop(db);
        let (storage, ready, join) = Storage::start(path.clone(), "UTC".into());
        ready.recv().unwrap().unwrap();
        let mut query = HistoryQuery {
            traffic: TrafficFilter {
                scope: Scope::App,
                networks: NetworkSelection::AllEligible {},
                app_ids: vec![],
                direction: Direction::Total,
            },
            range: TimeRange {
                start_ms: 0,
                end_ms: 3 * 3_600_000,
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
                limit: 1,
                cursor: None,
            },
        };
        let history = |query: HistoryQuery| -> HistoryResult {
            match storage.request(1, Request::HistoryQuery(query), 0).unwrap() {
                Reply::History(result) => result,
                other => panic!("unexpected reply: {other:?}"),
            }
        };
        let retained = history(query.clone());
        for _ in 0..4 {
            let abandoned = history(query.clone());
            assert!(abandoned.page.next_cursor.is_some());
            assert_eq!(
                storage
                    .release_history_page(2, abandoned.query_id.clone())
                    .unwrap_err()
                    .code,
                ErrorCode::PermissionDenied,
            );
            storage
                .release_history_page(1, abandoned.query_id.clone())
                .unwrap();
            storage.release_history_page(1, abandoned.query_id).unwrap();
        }
        let replay_cursor = retained.page.next_cursor.clone();
        let mut retained_page = retained;
        while let Some(cursor) = retained_page.page.next_cursor.take() {
            query.page.cursor = Some(cursor);
            retained_page = history(query.clone());
        }
        // Replaying an earlier page after EOF cannot turn the completed result back into a lease.
        query.page.cursor = replay_cursor;
        assert!(history(query.clone()).page.next_cursor.is_some());
        storage
            .release_history_page(1, retained_page.query_id.clone())
            .unwrap();
        let lease = storage
            .reserve_history_export(1, retained_page.query_id.clone())
            .unwrap();
        storage
            .release_history_page(1, retained_page.query_id)
            .unwrap();
        assert_eq!(lease.cache.rows.len(), 3);
        drop(lease);

        // More than two complete queries within the ten-second lease must remain usable.
        for _ in 0..4 {
            query.page.cursor = None;
            let first = history(query.clone());
            let id = first.query_id.clone();
            let mut page = first;
            let mut count = page.page.rows.len();
            while let Some(cursor) = page.page.next_cursor {
                query.page.cursor = Some(cursor);
                page = history(query.clone());
                assert_eq!(page.query_id, id);
                count += page.page.rows.len();
            }
            assert_eq!(count, 3);
        }
        // A one-page query must release its reader immediately as well.
        query.page.limit = 500;
        query.page.cursor = None;
        for _ in 0..4 {
            assert!(history(query.clone()).page.next_cursor.is_none());
        }
        storage.commands.send(Command::Stop).unwrap();
        join.join().unwrap();
        drop(storage);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn busy_history_reader_does_not_block_writer_and_shutdown_interrupts_it() {
        let path = std::env::temp_dir().join(format!(
            "netfacet-query-worker-{}-{}.db",
            std::process::id(),
            crate::win::now_ms()
        ));
        let db = Store::open_file(&path, "UTC").unwrap();
        // A deliberately expensive read-only query source exercises the real history reader and
        // its progress handler without creating millions of persistent fixture rows.
        db.connection()
            .execute_batch(
                "ALTER TABLE history_hours RENAME TO saved_hours;
            CREATE VIEW history_hours AS WITH RECURSIVE seq(x) AS
            (VALUES(0) UNION ALL SELECT x+1 FROM seq WHERE x<100000000)
            SELECT x*3600000 AS start_ms,(x+1)*3600000 AS end_ms,
            '1970-01-01' AS local_date,0 AS local_hour,0 AS utc_offset_minutes FROM seq;",
            )
            .unwrap();
        drop(db);
        let (storage, ready, join) = Storage::start(path.clone(), "UTC".into());
        ready.recv().unwrap().unwrap();
        let query = HistoryQuery {
            traffic: TrafficFilter {
                scope: Scope::App,
                networks: NetworkSelection::AllEligible {},
                app_ids: vec![],
                direction: Direction::Total,
            },
            range: TimeRange {
                start_ms: 0,
                end_ms: 3_600_000,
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
                limit: 10,
                cursor: None,
            },
        };
        let (reply, result) = mpsc::sync_channel(1);
        storage
            .queries
            .send(QueryCommand::Request {
                owner: 1,
                query: query.clone(),
                deadline: Instant::now() + Duration::from_millis(300),
                reply,
                control: RequestControl::default(),
            })
            .unwrap();
        std::thread::sleep(Duration::from_millis(30));
        let start = Instant::now();
        assert!(matches!(
            storage.request(2, Request::SettingsGet, 0).unwrap(),
            Reply::Settings(_)
        ));
        let (ack, committed) = mpsc::sync_channel(1);
        storage
            .batches
            .send(Batch {
                batch: Arc::new(UsageBatch {
                    sequence: 1,
                    usage: vec![],
                    hosts: vec![],
                    coverage: vec![],
                    notifications: None,
                    ..UsageBatch::default()
                }),
                hours: vec![],
                ack,
                cutoff: None,
            })
            .unwrap();
        committed
            .recv_timeout(Duration::from_millis(200))
            .unwrap()
            .unwrap();
        assert!(start.elapsed() < Duration::from_millis(250));
        assert_eq!(
            result
                .recv_timeout(Duration::from_secs(1))
                .unwrap()
                .unwrap_err()
                .code,
            ErrorCode::Busy
        );
        let (reply, result) = mpsc::sync_channel(1);
        storage
            .queries
            .send(QueryCommand::Request {
                owner: 1,
                query,
                deadline: Instant::now() + QUERY_TIMEOUT,
                reply,
                control: RequestControl::default(),
            })
            .unwrap();
        std::thread::sleep(Duration::from_millis(30));
        let start = Instant::now();
        storage.commands.send(Command::Stop).unwrap();
        join.join().unwrap();
        assert!(start.elapsed() < Duration::from_secs(1));
        assert_eq!(
            result
                .recv_timeout(Duration::from_secs(1))
                .unwrap()
                .unwrap_err()
                .code,
            ErrorCode::Busy
        );
        std::fs::remove_file(path).unwrap();
    }
}

fn firewall_prepare(s: &mut Store, request: Request) -> Result<(Option<Mutation>, bool), ApiError> {
    use netfacet_core::management::FirewallChange;
    let now = crate::win::now_ms();
    let mutation = match request {
        Request::FirewallList { .. } => return Ok((None, false)),
        Request::FirewallUpsert {
            id,
            spec,
            expected_revision,
        } => {
            crate::firewall::validate_target(s, &spec)?;
            core(s.firewall_upsert(id, &spec, expected_revision, now))?
        }
        Request::FirewallSetManagement {
            enabled,
            expected_revision,
        } => core(s.firewall_set_management(enabled, expected_revision))?,
        Request::FirewallDelete {
            ids,
            expected_revision,
        } => {
            return core(s.firewall_change(FirewallChange::Delete(ids), expected_revision, now))
                .map(|m| (Some(m), true));
        }
        Request::FirewallSetEnabled {
            ids,
            enabled,
            expected_revision,
        } => {
            return core(s.firewall_change(
                FirewallChange::SetEnabled(ids, enabled),
                expected_revision,
                now,
            ))
            .map(|m| (Some(m), true));
        }
        Request::FirewallDisableAll { expected_revision } => {
            return core(s.firewall_change(FirewallChange::DisableAll, expected_revision, now))
                .map(|m| (Some(m), true));
        }
        Request::FirewallDeleteAll { expected_revision } => {
            return core(s.firewall_change(FirewallChange::DeleteAll, expected_revision, now))
                .map(|m| (Some(m), true));
        }
        _ => return Err(error(ErrorCode::Internal, "Wrong firewall command")),
    };
    Ok((Some(mutation), false))
}

#[cfg(test)]
mod integration_tests {
    use super::*;

    #[test]
    fn history_calendar_keeps_retained_facts_and_reports_uncovered_days() {
        use netfacet_core::history::{OffsetSegment, days_from_civil, generate_hours};

        const HOUR: i64 = 3_600_000;
        const DAY: i64 = 24 * HOUR;
        let start_ms = days_from_civil(2026, 12, 4) * DAY - 8 * HOUR;
        let captured_ms = start_ms + 6 * DAY + 20 * HOUR;
        let path = fixture("sparse-history-calendar");
        let mut db = Store::open_file(&path, "China Standard Time").unwrap();
        let day = |start_ms| {
            generate_hours(&[OffsetSegment {
                range: TimeRange {
                    start_ms,
                    end_ms: start_ms + DAY,
                },
                utc_offset_minutes: 480,
            }])
            .unwrap()
        };
        db.add_hours(&day(start_ms)).unwrap();
        db.add_hours(&day(start_ms + 4 * DAY)).unwrap();
        db.add_hours(&day(start_ms + 6 * DAY)).unwrap();
        let app_id = db
            .upsert_app(
                &AppIdentity {
                    id: 0,
                    display_name: "Calendar fixture".into(),
                    exe_path: Some(r"C:\Apps\calendar-fixture.exe".into()),
                    msix_key: None,
                    kind: AppKind::Desktop,
                },
                None,
                captured_ms,
            )
            .unwrap();
        db.commit_usage_batch(&UsageBatch {
            sequence: 1,
            usage: vec![UsageRow {
                key: UsageKey {
                    hour_ms: captured_ms,
                    source: DataSource::Captured,
                    scope: Scope::App,
                    app_id: Some(app_id),
                    adapter_id: None,
                    profile_id: None,
                    reason: UnattributedReason::None,
                },
                bytes: Bytes { rx: 42, tx: 11 },
                quality_flags: 0,
            }],
            coverage: vec![Coverage {
                source: CoverageSource::Etw,
                adapter_id: None,
                range: TimeRange {
                    start_ms: captured_ms,
                    end_ms: captured_ms + HOUR,
                },
                state: CoverageState::Complete,
                quality_flags: 0,
                continue_previous: false,
            }],
            ..Default::default()
        })
        .unwrap();
        db.prune_before("2026-12-08", captured_ms).unwrap();
        drop(db);

        // The reader must use the stored zone even when the current service zone differs.
        let (storage, ready, writer) = Storage::start(path.clone(), "UTC".into());
        ready.recv().unwrap().unwrap();
        let mut query = HistoryQuery {
            traffic: TrafficFilter {
                scope: Scope::App,
                networks: NetworkSelection::AllEligible {},
                app_ids: vec![],
                direction: Direction::Total,
            },
            range: TimeRange {
                start_ms,
                end_ms: start_ms + 7 * DAY,
            },
            daily_hours: None,
            source: DataSource::Captured,
            view: HistoryView::Trend,
            grain: Grain::Auto,
            group_by: GroupBy::App,
            week_start: WeekStart::Monday,
            top_n: None,
            sort: vec![],
            page: PageRequest {
                limit: 500,
                cursor: None,
            },
        };
        let run_query = |query: &HistoryQuery| -> Result<HistoryResult, ApiError> {
            match storage.request(1, Request::HistoryQuery(query.clone()), 0)? {
                Reply::History(result) => Ok(result),
                other => panic!("unexpected reply: {other:?}"),
            }
        };
        let result = run_query(&query).unwrap();
        assert_eq!(result.resolved_grain, Grain::Day);
        assert_eq!(result.effective_windows, vec![query.range]);
        assert_eq!(result.summary.requested_ms, (7 * DAY) as u64);
        assert_eq!(result.summary.covered_ms, HOUR as u64);
        assert_eq!(result.summary.net.bytes, Bytes { rx: 42, tx: 11 });
        assert_eq!(result.summary.net.availability, Availability::Partial);
        assert_eq!(result.page.rows.len(), 7);
        for (i, row) in result.page.rows.iter().enumerate() {
            assert_eq!(row.local_label, format!("2026-12-{:02}", 4 + i));
            assert_eq!(row.utc_offset_minutes, 480);
            let expected = if i == 6 {
                Availability::Partial
            } else {
                Availability::NoData
            };
            assert_eq!(row.amount.availability, expected);
        }

        query.view = HistoryView::Calendar;
        query.daily_hours = Some(DailyHours {
            from_hour: 20,
            to_hour: 21,
        });
        let calendar = run_query(&query).unwrap();
        assert_eq!(calendar.page.rows.len(), 7);
        assert_eq!(calendar.summary.requested_ms, (7 * HOUR) as u64);
        assert_eq!(
            calendar.page.rows[0].amount.availability,
            Availability::NoData
        );
        assert_eq!(
            calendar.page.rows[5].amount.availability,
            Availability::NoData
        );
        assert_eq!(
            calendar.page.rows[6].amount.availability,
            Availability::Complete
        );
        assert_eq!(calendar.page.rows[6].amount.bytes, Bytes { rx: 42, tx: 11 });
        let mut before_retention = query.clone();
        before_retention.range.end_ms = start_ms + 4 * DAY;
        let empty = run_query(&before_retention).unwrap();
        assert_eq!(empty.summary.net.availability, Availability::NoData);
        assert_eq!(empty.summary.covered_ms, 0);
        assert_eq!(empty.summary.requested_ms, (4 * HOUR) as u64);
        assert_eq!(empty.page.rows.len(), 4);

        query.range.start_ms += 60_000;
        assert_eq!(
            run_query(&query).unwrap_err().code,
            ErrorCode::PrecisionUnavailable
        );
        query.range.start_ms = captured_ms + 60_000;
        assert_eq!(
            run_query(&query).unwrap_err().code,
            ErrorCode::PrecisionUnavailable
        );
        let rows: i64 = storage
            .read(Default::default(), |s| {
                core(
                    s.connection()
                        .query_row("SELECT COUNT(*) FROM history_hours", [], |r| r.get(0))
                        .map_err(netfacet_core::CoreError::Storage),
                )
            })
            .unwrap();
        assert_eq!(rows, 48);
        storage.commands.send(Command::Stop).unwrap();
        writer.join().unwrap();
        drop(storage);
        std::fs::remove_file(path).unwrap();
    }

    fn fixture(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "netfacet-central-{label}-{}-{}.db",
            std::process::id(),
            crate::win::now_ms()
        ))
    }

    #[test]
    fn query_worker_exit_is_visible_while_writer_is_running() {
        let path = fixture("query-exit");
        let (storage, ready, writer) = Storage::start(path.clone(), "UTC".into());
        ready.recv().unwrap().unwrap();
        assert!(!storage.query_worker_finished());
        storage.queries.send(QueryCommand::Stop).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !storage.query_worker_finished() && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(storage.query_worker_finished());
        assert!(!writer.is_finished());
        assert_eq!(
            storage.read(Default::default(), |_| Ok(())).unwrap_err().code,
            ErrorCode::StorageUnavailable
        );
        storage.commands.send(Command::Stop).unwrap();
        writer.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn query_worker_pressure_and_disconnect_have_distinct_errors() {
        let (tx, rx) = mpsc::sync_channel(1);
        tx.try_send(QueryCommand::Release(1)).unwrap();
        let send = || query_send_error(tx.try_send(QueryCommand::Release(2)).unwrap_err(), "full");
        assert_eq!(send().code, ErrorCode::Busy);
        drop(rx);
        assert_eq!(send().code, ErrorCode::StorageUnavailable);

        let (reply, result) = mpsc::sync_channel::<()>(1);
        let wait = || query_reply_error(result.recv_timeout(Duration::ZERO).unwrap_err(), "timeout");
        assert_eq!(wait().code, ErrorCode::Busy);
        drop(reply);
        assert_eq!(wait().code, ErrorCode::StorageUnavailable);
    }

    #[test]
    fn reused_srum_reader_observes_cutoff_committed_after_its_first_query() {
        let path = fixture("late-cutoff");
        let (storage, ready, writer) = Storage::start(path.clone(), "UTC".into());
        ready.recv().unwrap().unwrap();
        assert_eq!(
            storage.read(Default::default(), current_cutoff).unwrap(),
            None
        );
        let hours =
            netfacet_core::history::generate_hours(&[netfacet_core::history::OffsetSegment {
                range: TimeRange {
                    start_ms: 0,
                    end_ms: 3_600_000,
                },
                utc_offset_minutes: 0,
            }])
            .unwrap();
        let (ack, done) = mpsc::sync_channel(1);
        storage
            .batches
            .send(Batch {
                batch: Arc::new(UsageBatch {
                    sequence: 1,
                    ..Default::default()
                }),
                hours,
                ack,
                cutoff: Some(0),
            })
            .unwrap();
        done.recv().unwrap().unwrap();
        let (cached, current) = storage
            .read(Default::default(), |s| {
                Ok((s.cutoff_ms(), current_cutoff(s)?))
            })
            .unwrap();
        assert_eq!(
            cached, None,
            "fixture must retain the old constructor metadata"
        );
        assert_eq!(current, Some(0));
        storage.commands.send(Command::Stop).unwrap();
        writer.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn firewall_failures_persist_intent_and_return_os_error_without_retrying() {
        let path = fixture("firewall-failure");
        let mut db = Store::open_file(&path, "UTC").unwrap();
        db.firewall_set_management(true, 0).unwrap();
        let spec = FirewallSpec {
            name: "fixture".into(),
            target: FirewallTarget::Path("C:\\Fixture\\test.exe".into()),
            action: FirewallAction::Block,
            direction: FirewallDirection::Outbound,
            protocol: FirewallProtocol::Any,
            local_ports: vec![],
            remote_ports: vec![],
            remote_cidrs: vec![],
            profile_mask: 7,
            enabled: true,
        };
        for i in 0..3 {
            db.firewall_upsert(
                None,
                &FirewallSpec {
                    name: format!("fixture-{i}"),
                    ..spec.clone()
                },
                db.firewall_revision(),
                i,
            )
            .unwrap();
        }
        let items = db.firewall_intents().unwrap();
        db.firewall_record_result(&items[0], Some(&items[0].desired), None)
            .unwrap();
        db.firewall_record_result(&items[1], Some(&items[1].desired), None)
            .unwrap();
        let mut drift = items[1].desired.clone();
        drift.remote_cidrs = vec!["192.0.2.0/24".into()];
        db.firewall_record_result(&items[1], Some(&drift), None)
            .unwrap();
        let revision = db.firewall_revision();
        drop(db);
        let (storage, ready, writer) = Storage::start(path.clone(), "UTC".into());
        ready.recv().unwrap().unwrap();
        let (reply, done) = mpsc::sync_channel(1);
        storage
            .commands
            .send(Command::FirewallPrepare {
                request: Request::FirewallSetManagement {
                    enabled: true,
                    expected_revision: revision,
                },
                control: Default::default(),
                reply,
            })
            .unwrap();
        let (mutation, intents, apply) = done.recv().unwrap().unwrap();
        assert!(apply);
        assert!(mutation.is_some());
        assert_eq!(
            intents.iter().map(|i| i.state).collect::<Vec<_>>(),
            vec![SyncState::Applied, SyncState::Drifted, SyncState::Pending]
        );
        let failed = crate::firewall::FirewallResult {
            intent: intents[2].clone(),
            actual: None,
            error: Some("controlled COM E_ACCESSDENIED".into()),
        };
        let (reply, done) = mpsc::sync_channel(1);
        storage
            .commands
            .send(Command::FirewallResults {
                results: vec![failed.clone()],
                reply,
            })
            .unwrap();
        done.recv().unwrap().unwrap();
        let error = crate::dispatch::firewall_mutation_result(&[failed]).unwrap_err();
        assert_eq!(error.code, ErrorCode::OsError);
        assert!(error.message.contains("intent saved"));
        let saved = storage
            .read(Default::default(), |s| {
                s.firewall_intents().map_err(|e| e.api_error())
            })
            .unwrap();
        assert_eq!(saved[2].state, SyncState::Failed);
        assert!(
            saved[2]
                .last_error
                .as_ref()
                .unwrap()
                .contains("E_ACCESSDENIED")
        );
        assert_eq!(saved[2].desired, intents[2].desired);
        storage.commands.send(Command::Stop).unwrap();
        writer.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn all_settings_reset_is_single_revision_and_keeps_rules_and_history() {
        let path = fixture("settings");
        let mut db = Store::open_file(&path, "UTC").unwrap();
        db.add_hours(
            &netfacet_core::history::generate_hours(&[netfacet_core::history::OffsetSegment {
                range: TimeRange {
                    start_ms: 0,
                    end_ms: 86_400_000,
                },
                utc_offset_minutes: 0,
            }])
            .unwrap(),
        )
        .unwrap();
        let mut rules = db.load_rules().unwrap();
        db.update_rules(&mut rules, |r| {
            r.upsert(
                None,
                RuleDraft {
                    matcher: RuleMatch::Exe("kept.exe".into()),
                    flags: RuleFlags {
                        hide_from_ranking: true,
                        ..Default::default()
                    },
                },
                0,
                0,
            )
        })
        .unwrap();
        drop(db);
        let (storage, ready, join) = Storage::start(path.clone(), "UTC".into());
        ready.recv().unwrap().unwrap();
        let mut revision = 0;
        for section in [
            SettingsSection::Collection(CollectionSettings {
                dns_enabled: true,
                etw_enabled: false,
                ..Default::default()
            }),
            SettingsSection::Storage(StorageSettings {
                retention_days: None,
            }),
            SettingsSection::Limits(LimitsSettings {
                daily_bytes: Some(100),
                ..Default::default()
            }),
            SettingsSection::Discovery(DiscoverySettings {
                enabled: false,
                mdns: true,
                ..Default::default()
            }),
            SettingsSection::Notifications(NotificationSettings {
                new_app: true,
                ..Default::default()
            }),
        ] {
            let Reply::Settings(settings) = storage
                .request(
                    1,
                    Request::SettingsUpdate {
                        section,
                        expected_revision: revision,
                    },
                    0,
                )
                .unwrap()
            else {
                panic!()
            };
            revision = settings.revision;
        }
        let Reply::Settings(saved) = storage.request(1, Request::SettingsGet, 0).unwrap() else {
            panic!()
        };
        assert!(saved.discovery.mdns);
        assert!(!saved.discovery.enabled);
        let Reply::Settings(reset) = storage
            .request(
                1,
                Request::SettingsReset {
                    domain: SettingsDomain::All,
                    expected_revision: revision,
                },
                0,
            )
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(reset.revision, revision + 1);
        assert_eq!(reset.collection, CollectionSettings::default());
        assert_eq!(reset.storage, StorageSettings::default());
        assert_eq!(reset.limits, LimitsSettings::default());
        assert_eq!(reset.discovery, DiscoverySettings::default());
        assert_eq!(reset.notifications, NotificationSettings::default());
        let Reply::Rules(rules) = storage.request(1, Request::RulesList, 0).unwrap() else {
            panic!()
        };
        assert_eq!(rules.rows.len(), 1);
        storage.commands.send(Command::Stop).unwrap();
        join.join().unwrap();
        let db = Store::open_query_file(&path).unwrap();
        assert_eq!(
            db.connection()
                .query_row("SELECT COUNT(*) FROM history_hours", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            24
        );
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn cancel_interrupts_running_sql_and_does_not_claim_writer_rollback() {
        let path = fixture("cancel");
        let (storage, ready, join) = Storage::start(path.clone(), "UTC".into());
        ready.recv().unwrap().unwrap();
        let control = RequestControl::default();
        let request_control = control.clone();
        let reader = storage.clone();
        let (started, entered) = mpsc::sync_channel(1);
        let thread = std::thread::spawn(move || {
            reader.read(request_control,move|s|{
            started.send(()).unwrap();
            s.connection().query_row("WITH RECURSIVE seq(x) AS(VALUES(0) UNION ALL SELECT x+1 FROM seq WHERE x<100000000) SELECT SUM(x) FROM seq",[],|r|r.get::<_,i64>(0)).map_err(|e|netfacet_core::CoreError::Storage(e).api_error())
        })
        });
        entered.recv_timeout(Duration::from_secs(2)).unwrap();
        let at = Instant::now();
        control.cancel().unwrap();
        assert_eq!(
            thread.join().unwrap().unwrap_err().code,
            ErrorCode::Cancelled
        );
        assert!(at.elapsed() < Duration::from_secs(1));
        let mutation = RequestControl::default();
        mutation.commit().unwrap();
        assert_eq!(mutation.cancel().unwrap_err().code, ErrorCode::Conflict);
        let cancelled = RequestControl::default();
        cancelled.cancel().unwrap();
        assert_eq!(
            storage
                .request_control(
                    1,
                    Request::SettingsReset {
                        domain: SettingsDomain::All,
                        expected_revision: 0
                    },
                    0,
                    cancelled
                )
                .unwrap_err()
                .code,
            ErrorCode::Cancelled
        );
        let Reply::Settings(settings) = storage.request(1, Request::SettingsGet, 0).unwrap() else {
            panic!()
        };
        assert_eq!(settings.revision, 0);
        storage.commands.send(Command::Stop).unwrap();
        join.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn completed_history_exports_after_releasing_its_reader_and_checks_owner() {
        let path = fixture("export");
        let mut db = Store::open_file(&path, "UTC").unwrap();
        db.add_hours(
            &netfacet_core::history::generate_hours(&[netfacet_core::history::OffsetSegment {
                range: TimeRange {
                    start_ms: 0,
                    end_ms: 3 * 3_600_000,
                },
                utc_offset_minutes: 0,
            }])
            .unwrap(),
        )
        .unwrap();
        drop(db);
        let (storage, ready, join) = Storage::start(path.clone(), "UTC".into());
        ready.recv().unwrap().unwrap();
        let query = HistoryQuery {
            traffic: TrafficFilter {
                scope: Scope::App,
                networks: NetworkSelection::AllEligible {},
                app_ids: vec![],
                direction: Direction::Total,
            },
            range: TimeRange {
                start_ms: 0,
                end_ms: 3 * 3_600_000,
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
        };
        let mut id = String::new();
        for _ in 0..4 {
            let Reply::History(result) = storage
                .request(1, Request::HistoryQuery(query.clone()), 0)
                .unwrap()
            else {
                panic!()
            };
            if id.is_empty() {
                id = result.query_id;
            }
            assert!(result.page.next_cursor.is_none());
        }
        let directory = path.with_extension("artifacts");
        std::fs::create_dir(&directory).unwrap();
        let artifacts = crate::artifacts::ArtifactStore::for_test(directory);
        let mut jobs = crate::jobs::JobManager::new(1, 4).unwrap();
        assert!(matches!(
            storage.reserve_history_export(2, id),
            Err(ApiError {
                code: ErrorCode::QueryExpired,
                ..
            })
        ));
        let Reply::History(result) = storage
            .request(1, Request::HistoryQuery(query.clone()), 0)
            .unwrap()
        else {
            panic!()
        };
        let work_storage = storage.clone();
        let work_artifacts = artifacts.clone();
        let mut lease = storage.reserve_history_export(1, result.query_id).unwrap();
        let accepted_at = lease.deadline - Duration::from_secs(60);
        // Simulate the original 10-second page expiry while an accepted job is still queued.
        lease.cache.created = accepted_at - Duration::from_secs(11);
        let (started, ready) = mpsc::sync_channel(1);
        let (resume, blocked) = mpsc::sync_channel(1);
        jobs.submit(
            1,
            false,
            JobKind::DiagnosticsExport,
            None,
            crate::jobs::DisconnectPolicy::Cancel,
            move |_| {
                started.send(()).unwrap();
                blocked.recv().unwrap();
                Ok(None)
            },
        )
        .unwrap();
        ready.recv().unwrap();
        let accepted = jobs
            .submit_bound(
                1,
                false,
                JobKind::HistoryExport,
                None,
                crate::jobs::DisconnectPolicy::Cancel,
                None,
                Some(lease.deadline),
                move |context| {
                    work_storage
                        .export_history(1, lease, vec![], work_artifacts, context)
                        .map(Some)
                },
            )
            .unwrap();
        assert_eq!(
            jobs.get(1, false, accepted.job_id).unwrap().state,
            JobState::Queued
        );
        resume.send(()).unwrap();
        let artifact = loop {
            let status = jobs.get(1, false, accepted.job_id).unwrap();
            match status.state {
                JobState::Succeeded => break status.artifact_id.unwrap(),
                JobState::Failed => panic!("{:?}", status.error),
                _ => std::thread::yield_now(),
            }
        };
        let data = artifacts.read(1, false, &artifact, 0, 65536).unwrap();
        let csv = String::from_utf8(data.data).unwrap();
        assert_eq!(csv.lines().count(), 4);
        assert!(csv.contains("local_label"));
        assert_eq!(
            artifacts.read(2, false, &artifact, 0, 1).unwrap_err().code,
            ErrorCode::PermissionDenied
        );
        let Reply::History(result) = storage.request(1, Request::HistoryQuery(query), 0).unwrap()
        else {
            panic!()
        };
        let mut expired = storage.reserve_history_export(1, result.query_id).unwrap();
        expired.deadline = Instant::now() - Duration::from_secs(1);
        let released = Arc::new(AtomicBool::new(false));
        expired.cache._reservation.released = Some(released.clone());
        let work_storage = storage.clone();
        let work_artifacts = artifacts.clone();
        let accepted = jobs
            .submit_bound(
                1,
                false,
                JobKind::HistoryExport,
                None,
                crate::jobs::DisconnectPolicy::Cancel,
                None,
                Some(expired.deadline),
                move |context| {
                    work_storage
                        .export_history(1, expired, vec![], work_artifacts, context)
                        .map(Some)
                },
            )
            .unwrap();
        jobs.cleanup_expired();
        loop {
            let status = jobs.get(1, false, accepted.job_id).unwrap();
            if status.state == JobState::Failed {
                assert_eq!(status.error.unwrap().code, ErrorCode::QueryExpired);
                break;
            }
            assert_ne!(status.state, JobState::Succeeded);
            std::thread::yield_now();
        }
        assert!(
            released.load(Ordering::Acquire),
            "expired accepted export releases the global reservation"
        );
        jobs.shutdown();
        drop(artifacts);
        storage.commands.send(Command::Stop).unwrap();
        join.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }
}

fn replace_database_file(
    current: &std::path::Path,
    replacement: &std::path::Path,
    backup: Option<&std::path::Path>,
) -> Result<(), ApiError> {
    use windows::{
        Win32::Storage::FileSystem::{REPLACE_FILE_FLAGS, ReplaceFileW},
        core::PCWSTR,
    };
    let current = crate::win::wide(&current.to_string_lossy());
    let replacement = crate::win::wide(&replacement.to_string_lossy());
    let backup = backup.map(|p| crate::win::wide(&p.to_string_lossy()));
    unsafe {
        ReplaceFileW(
            crate::win::pcw(&current),
            crate::win::pcw(&replacement),
            backup
                .as_ref()
                .map_or(PCWSTR::null(), |p| crate::win::pcw(p)),
            REPLACE_FILE_FLAGS(0),
            None,
            None,
        )
    }
    .map_err(|e| ApiError {
        code: ErrorCode::StorageUnavailable,
        message: "Atomic NetFacet database replacement failed".into(),
        native_code: Some(i64::from(e.code().0)),
        related_job_id: None,
    })
}

#[cfg(test)]
mod retention_restore_tests {
    use super::*;
    #[test]
    fn retention_setting_runs_on_idle_ticks_and_keeps_current_usage() {
        let path = std::env::temp_dir().join(format!(
            "netfacet-retention-{}-{}.db",
            std::process::id(),
            crate::win::now_ms()
        ));
        let now = crate::win::now_ms();
        let current = now.div_euclid(3_600_000) * 3_600_000;
        let old = current - 3 * 86_400_000;
        let mut s = Store::open_file(&path, "UTC").unwrap();
        for at in [old, current] {
            s.add_hours(
                &netfacet_core::history::generate_hours(&[netfacet_core::history::OffsetSegment {
                    range: TimeRange {
                        start_ms: at,
                        end_ms: at + 3_600_000,
                    },
                    utc_offset_minutes: 0,
                }])
                .unwrap(),
            )
            .unwrap();
        }
        let row = |hour, bytes| UsageRow {
            key: UsageKey {
                hour_ms: hour,
                source: DataSource::Captured,
                scope: Scope::Physical,
                app_id: None,
                adapter_id: None,
                profile_id: None,
                reason: UnattributedReason::None,
            },
            bytes: Bytes { rx: bytes, tx: 0 },
            quality_flags: 0,
        };
        s.commit_usage_batch(&UsageBatch {
            sequence: 1,
            usage: vec![row(old, 5), row(current, 9)],
            ..Default::default()
        })
        .unwrap();
        s.save_setting(
            &SettingsSection::Storage(StorageSettings {
                retention_days: None,
            }),
            0,
            now,
        )
        .unwrap();
        drop(s);
        let (storage, ready, writer) = Storage::start(path.clone(), "UTC".into());
        ready.recv().unwrap().unwrap();
        std::thread::sleep(Duration::from_millis(1100));
        let count = storage
            .read(Default::default(), move |s| {
                s.connection()
                    .query_row(
                        "SELECT COUNT(*) FROM usage_hourly WHERE hour_ms=?1",
                        [old],
                        |r| r.get::<_, i64>(0),
                    )
                    .map_err(|e| netfacet_core::CoreError::Storage(e).api_error())
            })
            .unwrap();
        assert_eq!(count, 1);
        storage
            .request(
                1,
                Request::SettingsUpdate {
                    section: SettingsSection::Storage(StorageSettings {
                        retention_days: Some(1),
                    }),
                    expected_revision: 1,
                },
                0,
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let count = storage
                .read(Default::default(), move |s| {
                    s.connection()
                        .query_row(
                            "SELECT COUNT(*) FROM usage_hourly WHERE hour_ms=?1",
                            [old],
                            |r| r.get::<_, i64>(0),
                        )
                        .map_err(|e| netfacet_core::CoreError::Storage(e).api_error())
                })
                .unwrap();
            if count == 0 {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(
            storage
                .read(Default::default(), move |s| s
                    .connection()
                    .query_row(
                        "SELECT rx_bytes FROM usage_hourly WHERE hour_ms=?1",
                        [current],
                        |r| r.get::<_, i64>(0)
                    )
                    .map_err(|e| netfacet_core::CoreError::Storage(e).api_error()))
                .unwrap(),
            9
        );
        storage.commands.send(Command::Stop).unwrap();
        writer.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn windows_replace_preserves_original_for_atomic_rollback() {
        let root = std::env::temp_dir().join(format!(
            "netfacet-atomic-swap-{}-{}",
            std::process::id(),
            crate::win::now_ms()
        ));
        std::fs::create_dir(&root).unwrap();
        let active = root.join("data.db");
        let upload = root.join("upload.db");
        let backup = root.join("rollback.db");
        std::fs::write(&active, b"original").unwrap();
        std::fs::write(&upload, b"replacement").unwrap();
        replace_database_file(&active, &upload, Some(&backup)).unwrap();
        assert_eq!(std::fs::read(&active).unwrap(), b"replacement");
        assert_eq!(std::fs::read(&backup).unwrap(), b"original");
        assert!(!upload.exists());
        replace_database_file(&active, &backup, None).unwrap();
        assert_eq!(std::fs::read(&active).unwrap(), b"original");
        assert!(!backup.exists());
        std::fs::remove_file(active).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

fn proxy_candidate(app: &AppIdentity) -> Option<String> {
    let path = app.exe_path.as_ref()?;
    let name = path.rsplit(['\\', '/']).next()?;
    // A user override can opt out of built-in classification without prompting again.
    let legacy_candidate = [
        "clash.exe",
        "mihomo.exe",
        "sing-box.exe",
        "xray.exe",
        "v2ray.exe",
        "hysteria.exe",
    ]
    .iter()
    .any(|candidate| candidate.eq_ignore_ascii_case(name));
    (legacy_candidate && match_proxy_core(name).is_none()).then(|| path.clone())
}
