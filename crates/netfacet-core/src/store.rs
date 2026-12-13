use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Instant,
};

use netfacet_protocol::*;
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};
use serde::{Deserialize, Serialize};

use crate::{
    CoreError, Result,
    detail::ProcessUsageRow,
    history::{HistoryHour, QuerySnapshot},
    identity::*,
    invalid,
    notifications::NotificationState,
    rules::RuleSet,
    sql_u64, tag,
};

#[cfg(test)]
mod query_reader_tests {
    use super::*;
    use std::time::Duration;
    #[test]
    fn query_store_never_writes_meta_and_actual_snapshot_reader_has_a_budget() {
        let path = std::env::temp_dir().join(format!(
            "netfacet-readonly-{}-{}.db",
            std::process::id(),
            DATABASE_SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        let mut writer = Store::open_file(&path, "UTC").unwrap();
        writer
            .save_setting(
                &SettingsSection::Collection(CollectionSettings::default()),
                0,
                0,
            )
            .unwrap();
        let raw: String = writer
            .conn
            .query_row(
                "SELECT value_json FROM settings WHERE domain='_meta'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let mut queries = Store::open_query_file(&path).unwrap();
        assert_eq!(queries.conn.total_changes(), 0);
        assert!(
            queries
                .conn
                .execute("UPDATE settings SET value_json=value_json", [])
                .is_err()
        );
        let after: String = writer
            .conn
            .query_row(
                "SELECT value_json FROM settings WHERE domain='_meta'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(raw, after);
        let stop = Arc::new(AtomicBool::new(false));
        queries
            .set_query_budget(Instant::now() + Duration::from_millis(20), stop.clone())
            .unwrap();
        let reader = queries.reader().unwrap();
        let start = Instant::now();
        assert!(reader.query_row::<i64, _, _>("WITH RECURSIVE n(x) AS (VALUES(0) UNION ALL SELECT x+1 FROM n WHERE x<100000000) SELECT sum(x) FROM n", [], |r| r.get(0)).is_err());
        assert!(start.elapsed() < Duration::from_secs(1));
        drop(reader);
        queries
            .set_query_budget(Instant::now() + Duration::from_secs(60), stop.clone())
            .unwrap();
        let reader = queries.reader().unwrap();
        stop.store(true, Ordering::Release);
        assert!(reader.query_row::<i64, _, _>("WITH RECURSIVE n(x) AS (VALUES(0) UNION ALL SELECT x+1 FROM n WHERE x<100000000) SELECT sum(x) FROM n", [], |r| r.get(0)).is_err());
        drop(reader);
        drop(queries);
        drop(writer);
        std::fs::remove_file(path).unwrap();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnattributedReason {
    None,
    ProcessUnknown,
    IdentityUnknown,
    ProxyEgressUnmapped,
    LocalEndpointUnresolved,
    CaptureDisabled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageKey {
    pub hour_ms: TimestampMs,
    pub source: DataSource,
    pub scope: Scope,
    pub app_id: Option<Id>,
    pub adapter_id: Option<Id>,
    pub profile_id: Option<Id>,
    pub reason: UnattributedReason,
}

// DataSource deliberately has no Hash in the wire crate. Hash its fixed discriminant here.
impl std::hash::Hash for UsageKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (
            self.hour_ms,
            self.source as u8,
            self.scope,
            self.app_id,
            self.adapter_id,
            self.profile_id,
            self.reason,
        )
            .hash(state);
    }
}

#[derive(Debug, Clone)]
pub struct UsageRow {
    pub key: UsageKey,
    pub bytes: Bytes,
    pub quality_flags: u32,
}

#[derive(Debug, Clone)]
pub struct HostUsage {
    pub hour_ms: TimestampMs,
    pub app_id: Option<Id>,
    pub adapter_id: Option<Id>,
    pub profile_id: Option<Id>,
    pub scope: Scope,
    pub host: String,
    pub remote_ip: String,
    pub evidence: NameEvidence,
    pub bytes: Bytes,
    pub first_ms: TimestampMs,
    pub last_ms: TimestampMs,
    pub quality_flags: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverageSource {
    Etw,
    Interface,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverageState {
    Complete,
    Partial,
    Disabled,
    Failed,
}
#[derive(Debug, Clone)]
pub struct Coverage {
    pub source: CoverageSource,
    pub adapter_id: Option<Id>,
    pub range: TimeRange,
    pub state: CoverageState,
    pub quality_flags: u32,
    /// False for the first segment after a service restart, even at an adjacent UTC boundary.
    pub continue_previous: bool,
}

#[derive(Debug, Clone, Default)]
pub struct UsageBatch {
    /// Global durable sequence: start at Store::last_sequence() + 1 after opening the database.
    pub sequence: u64,
    pub usage: Vec<UsageRow>,
    pub hosts: Vec<HostUsage>,
    pub process_usage: Vec<ProcessUsageRow>,
    pub coverage: Vec<Coverage>,
    pub notifications: Option<NotificationState>,
}

#[derive(Debug, Clone)]
pub struct SrumRecord {
    pub generation_key: String,
    pub auto_id: i64,
    pub record_ms: TimestampMs,
    pub interval: TimeRange,
    pub hour_ms: TimestampMs,
    pub app_id: Option<Id>,
    pub adapter_id: Option<Id>,
    pub profile_id: Option<Id>,
    pub bytes: Bytes,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Meta {
    pub database_id: String,
    pub history_time_zone: String,
    pub cutoff_ms: Option<i64>,
    pub revision: u64,
    pub rule_revision: u64,
    pub firewall_revision: u64,
    pub management_enabled: bool,
    pub sequence: u64,
    pub retention_start_ms: Option<i64>,
    pub notifications: NotificationState,
}

#[derive(Clone)]
pub(crate) struct QueryBudget {
    deadline: Instant,
    stop: Arc<AtomicBool>,
}
impl QueryBudget {
    pub(crate) fn check(&self) -> Result<()> {
        if self.stop.load(Ordering::Acquire) || Instant::now() >= self.deadline {
            Err(CoreError::Busy)
        } else {
            Ok(())
        }
    }
    fn attach(&self, conn: &mut Connection) -> Result<()> {
        let budget = self.clone();
        conn.progress_handler(1000, Some(move || budget.check().is_err()))?;
        Ok(())
    }
}

pub struct Store {
    pub(crate) conn: Connection,
    location: PathBuf,
    uri: bool,
    pub(crate) meta: Meta,
    pub(crate) snapshots: HashMap<String, QuerySnapshot>,
    pub(crate) query_budget: Option<QueryBudget>,
    pub(crate) next_query: u64,
}

static DATABASE_SERIAL: AtomicU64 = AtomicU64::new(1);

impl Store {
    /// Open an existing WAL database for queries without schema creation or metadata writes.
    pub fn open_query_file(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_query_file_inner(path.as_ref(), None)
    }
    pub fn open_query_file_with_budget(
        path: impl AsRef<Path>,
        deadline: Instant,
        stop: Arc<AtomicBool>,
    ) -> Result<Self> {
        Self::open_query_file_inner(path.as_ref(), Some(QueryBudget { deadline, stop }))
    }
    fn open_query_file_inner(path: &Path, query_budget: Option<QueryBudget>) -> Result<Self> {
        let location = path.to_path_buf();
        let mut conn = Connection::open_with_flags(&location, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        if let Some(budget) = &query_budget {
            budget.check()?;
            budget.attach(&mut conn)?;
        }
        conn.execute_batch(
            "PRAGMA query_only=ON; PRAGMA cache_size=-2048; PRAGMA busy_timeout=100;",
        )?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version != 2 {
            return Err(invalid("unsupported database schema"));
        }
        let raw: Option<String> = conn.query_row(
            "SELECT value_json FROM settings WHERE domain='_meta' AND length(CAST(value_json AS BLOB))<=?1",
            [(crate::history::HISTORY_QUERY_BUDGET_BYTES / 4) as i64], |r| r.get(0),
        ).optional()?;
        let raw = raw.ok_or(CoreError::RangeTooLarge)?;
        Ok(Self {
            conn,
            location,
            uri: false,
            meta: serde_json::from_str(&raw)?,
            snapshots: HashMap::new(),
            query_budget,
            next_query: 1,
        })
    }
    pub fn set_query_budget(&mut self, deadline: Instant, stop: Arc<AtomicBool>) -> Result<()> {
        let budget = QueryBudget { deadline, stop };
        budget.attach(&mut self.conn)?;
        self.query_budget = Some(budget);
        Ok(())
    }
    pub fn open_file(path: impl AsRef<Path>, history_time_zone: &str) -> Result<Self> {
        Self::open(path.as_ref().to_path_buf(), false, history_time_zone)
    }
    pub fn open_in_memory(history_time_zone: &str) -> Result<Self> {
        let id = DATABASE_SERIAL.fetch_add(1, Ordering::Relaxed);
        Self::open(
            format!(
                "file:netfacet-{}-{id}?mode=memory&cache=shared",
                std::process::id()
            )
            .into(),
            true,
            history_time_zone,
        )
    }
    fn open(location: PathBuf, uri: bool, time_zone: &str) -> Result<Self> {
        let conn = Connection::open_with_flags(
            &location,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_URI,
        )?;
        configure(&conn)?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version == 0 {
            conn.execute_batch("BEGIN IMMEDIATE")?;
            let schema = include_str!("schema.sql");
            let created =
                conn.execute_batch(&schema[schema.find("CREATE TABLE").expect("schema DDL")..]);
            // journal_mode/synchronous pragmas must be outside the transaction (configured above).
            match created {
                Ok(()) => conn.execute_batch("COMMIT")?,
                Err(e) => {
                    let _ = conn.execute_batch("ROLLBACK");
                    return Err(e.into());
                }
            }
        } else if version == 1 {
            // The v1 facts and metadata remain intact. There is no way to split those
            // app totals retrospectively between their historical processes.
            let tx = conn.unchecked_transaction()?;
            tx.execute_batch(
                include_str!("schema.sql")
                    .split_once("-- schema 2:")
                    .expect("detail migration marker")
                    .1
                    .split_once('\n')
                    .expect("marker line")
                    .1,
            )?;
            // Widen the v1 intent CHECK without changing the stable OS name or any
            // desired/actual evidence. No other table references firewall_rules.
            tx.execute_batch("CREATE TABLE firewall_rules_v2 (
                id INTEGER PRIMARY KEY,
                os_name TEXT NOT NULL UNIQUE,
                spec_json TEXT NOT NULL,
                desired_enabled INTEGER NOT NULL CHECK(desired_enabled IN (0,1)),
                operation TEXT NOT NULL CHECK(operation IN ('upsert','set_enabled','delete')),
                sync_state TEXT NOT NULL CHECK(sync_state IN ('pending','applied','failed','drifted')),
                last_error TEXT,
                updated_ms INTEGER NOT NULL
            ) STRICT;
            INSERT INTO firewall_rules_v2 SELECT id,os_name,spec_json,desired_enabled,operation,sync_state,last_error,updated_ms FROM firewall_rules;
            DROP TABLE firewall_rules;
            ALTER TABLE firewall_rules_v2 RENAME TO firewall_rules;")?;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| invalid("system clock before Unix epoch"))?
                .as_millis();
            tx.execute(
                "UPDATE detail_meta SET process_capture_from_ms=?1 WHERE id=1",
                [i64::try_from(now).map_err(|_| invalid("system clock overflow"))?],
            )?;
            tx.commit()?;
        } else if version != 2 {
            return Err(invalid("unsupported database schema"));
        }
        // Keep ingestion independent of the length of the retained coverage history.
        conn.execute_batch("CREATE INDEX IF NOT EXISTS coverage_latest ON capture_coverage(source,adapter_id,end_ms DESC)")?;
        let saved: Option<String> = conn
            .query_row(
                "SELECT value_json FROM settings WHERE domain='_meta'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let meta = if let Some(saved) = saved {
            serde_json::from_str(&saved)?
        } else {
            Meta {
                database_id: format!(
                    "{}-{}-{}",
                    std::process::id(),
                    DATABASE_SERIAL.fetch_add(1, Ordering::Relaxed),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos()
                ),
                history_time_zone: time_zone.into(),
                cutoff_ms: None,
                revision: 0,
                rule_revision: 0,
                firewall_revision: 0,
                management_enabled: false,
                sequence: 0,
                retention_start_ms: None,
                notifications: NotificationState::default(),
            }
        };
        let mut store = Self {
            conn,
            location,
            uri,
            meta,
            snapshots: HashMap::new(),
            query_budget: None,
            next_query: 1,
        };
        let meta = store.meta.clone();
        store.durable(|tx| save_meta(tx, &meta))?;
        Ok(store)
    }
    pub fn connection(&self) -> &Connection {
        &self.conn
    }
    pub fn history_time_zone(&self) -> &str {
        &self.meta.history_time_zone
    }
    pub fn last_sequence(&self) -> u64 {
        self.meta.sequence
    }
    pub fn cutoff_ms(&self) -> Option<i64> {
        self.meta.cutoff_ms
    }
    pub(crate) fn reader(&self) -> Result<Connection> {
        // SQLite memory databases cannot use WAL. Copy only the test/in-memory database so
        // retaining a read transaction has the same non-blocking writer semantics as file WAL.
        let mut reader = if self.uri {
            let mut reader = Connection::open_in_memory()?;
            {
                let backup = rusqlite::backup::Backup::new(&self.conn, &mut reader)?;
                backup.run_to_completion(128, std::time::Duration::ZERO, None)?;
            }
            reader
        } else {
            Connection::open_with_flags(&self.location, OpenFlags::SQLITE_OPEN_READ_ONLY)?
        };
        if let Some(budget) = &self.query_budget {
            budget.check()?;
            budget.attach(&mut reader)?;
        }
        reader.execute_batch("PRAGMA cache_size=-2048; PRAGMA busy_timeout=100; PRAGMA query_only=ON; BEGIN DEFERRED;")?;
        Ok(reader)
    }
    /// FULL applies only to the low-frequency transaction; a failed COMMIT never updates memory.
    pub(crate) fn durable<T>(
        &mut self,
        write: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        self.conn.pragma_update(None, "synchronous", "FULL")?;
        let result = (|| {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let value = write(&tx)?;
            tx.commit()?;
            Ok(value)
        })();
        let restored = self.conn.pragma_update(None, "synchronous", "NORMAL");
        match result {
            Err(e) => Err(e),
            Ok(v) => {
                restored?;
                Ok(v)
            }
        }
    }
    pub fn add_hours(&mut self, hours: &[HistoryHour]) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for h in hours {
            h.validate()?;
            let overlap: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM history_hours WHERE start_ms < ?1 AND end_ms > ?2 AND NOT(start_ms=?2 AND end_ms=?1 AND local_date=?3 AND local_hour=?4 AND utc_offset_minutes=?5))",
                params![h.range.end_ms,h.range.start_ms,h.local_date,h.local_hour,h.utc_offset_minutes], |r| r.get(0))?;
            if overlap {
                return Err(invalid("overlapping or redefined history hour"));
            }
            tx.execute(
                "INSERT OR IGNORE INTO history_hours VALUES(?1,?2,?3,?4,?5)",
                params![
                    h.range.start_ms,
                    h.range.end_ms,
                    h.local_date,
                    h.local_hour,
                    h.utc_offset_minutes
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn set_capture_cutoff(&mut self, first_hour_ms: i64) -> Result<()> {
        if self.meta.cutoff_ms.is_some() {
            return Ok(());
        }
        let exists: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM history_hours WHERE start_ms=?1)",
            [first_hour_ms],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(CoreError::PrecisionUnavailable);
        }
        let mut meta = self.meta.clone();
        meta.cutoff_ms = Some(first_hour_ms);
        self.durable(|tx| save_meta(tx, &meta))?;
        self.meta = meta;
        Ok(())
    }
    pub fn upsert_app(
        &self,
        app: &AppIdentity,
        relative_exe: Option<&str>,
        now: i64,
    ) -> Result<Id> {
        let key = app_key(app, relative_exe)?;
        let path = app
            .exe_path
            .as_deref()
            .map(normalize_image_path)
            .transpose()?;
        let exe = path
            .as_deref()
            .and_then(|p| p.rsplit('\\').next())
            .filter(|name| name.len() > 4 && name.ends_with(".exe"));
        let msix = app.msix_key.as_deref().map(normalize_msix).transpose()?;
        self.conn.execute("INSERT INTO apps(identity_key,display_name,exe_path,path_key,exe_key,msix_key,app_kind,first_seen_ms,last_seen_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?8) ON CONFLICT(identity_key) DO UPDATE SET display_name=excluded.display_name,exe_path=excluded.exe_path,path_key=excluded.path_key,exe_key=excluded.exe_key,app_kind=excluded.app_kind,last_seen_ms=excluded.last_seen_ms",
            params![key,app.display_name,app.exe_path,path,exe,msix,tag(&app.kind),now])?;
        Ok(self
            .conn
            .query_row("SELECT id FROM apps WHERE identity_key=?1", [key], |r| {
                r.get(0)
            })?)
    }
    pub fn save_process(&self, process: &ProcessIdentity) -> Result<()> {
        self.conn.execute("INSERT INTO processes(pid,start_time_utc,app_id,end_ms) VALUES(?1,?2,?3,?4) ON CONFLICT(pid,start_time_utc) DO UPDATE SET app_id=excluded.app_id,end_ms=excluded.end_ms",
            params![process.key.pid,process.key.start_time_utc,process.app_id,process.end_ms])?;
        Ok(())
    }
    pub fn upsert_network(&self, network: &NetworkRow, now: i64) -> Result<Id> {
        let (kind, key) = network_key(&network.identity)?;
        let (ssid, class) = match &network.identity {
            NetworkIdentity::Profile { ssid_bytes, .. } => (ssid_bytes.as_deref(), None),
            NetworkIdentity::Adapter { class, .. } => (None, Some(tag(class))),
        };
        self.conn.execute("INSERT INTO networks(kind,stable_key,name,ssid,adapter_class,first_seen_ms,last_seen_ms,removed_ms) VALUES(?1,?2,?3,?4,?5,?6,?6,?7) ON CONFLICT(kind,stable_key) DO UPDATE SET name=excluded.name,ssid=excluded.ssid,adapter_class=excluded.adapter_class,last_seen_ms=excluded.last_seen_ms,removed_ms=excluded.removed_ms",
            params![kind,key,network.name,ssid,class,now,network.removed.then_some(now)])?;
        Ok(self.conn.query_row(
            "SELECT id FROM networks WHERE kind=?1 AND stable_key=?2",
            params![kind, key],
            |r| r.get(0),
        )?)
    }
    pub fn bind_network(
        &self,
        adapter: Id,
        profile: Id,
        start_ms: i64,
        end_ms: Option<i64>,
    ) -> Result<()> {
        let valid: bool = self.conn.query_row("SELECT EXISTS(SELECT 1 FROM networks a,networks p WHERE a.id=?1 AND a.kind='adapter' AND p.id=?2 AND p.kind='profile')", params![adapter,profile], |r| r.get(0))?;
        if !valid || end_ms.is_some_and(|e| e <= start_ms) {
            return Err(invalid("invalid network binding"));
        }
        self.conn.execute("INSERT INTO network_bindings VALUES(?1,?2,?3,?4) ON CONFLICT(adapter_id,profile_id,start_ms) DO UPDATE SET end_ms=excluded.end_ms", params![adapter,profile,start_ms,end_ms])?;
        Ok(())
    }
    pub fn load_rules(&self) -> Result<RuleSet> {
        load_rules(&self.conn, self.meta.rule_revision)
    }
    /// Persist a candidate before replacing the authoritative in-memory set.
    pub fn update_rules(
        &mut self,
        rules: &mut RuleSet,
        mutate: impl FnOnce(&mut RuleSet) -> Result<Mutation>,
    ) -> Result<Mutation> {
        if rules.revision() != self.meta.rule_revision {
            return Err(CoreError::Conflict);
        }
        let mut candidate = rules.clone();
        let result = mutate(&mut candidate)?;
        let mut meta = self.meta.clone();
        meta.rule_revision = candidate.revision();
        self.durable(|tx| {
            tx.execute("DELETE FROM app_rules", [])?;
            for r in candidate.rows.values() {
                let (kind, key) = match &r.draft.matcher {
                    RuleMatch::Path(s) => ("path", s),
                    RuleMatch::Msix(s) => ("msix", s),
                    RuleMatch::Exe(s) => ("exe", s),
                };
                let f = r.draft.flags;
                let display = candidate
                    .display_values
                    .get(&r.id)
                    .map(String::as_str)
                    .unwrap_or(key);
                tx.execute(
                    "INSERT INTO app_rules VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                    params![
                        r.id,
                        kind,
                        key,
                        display,
                        f.hide_from_ranking,
                        f.exclude_from_app_total,
                        f.is_proxy_core,
                        f.disable_app_capture,
                        r.updated_ms
                    ],
                )?;
            }
            save_meta(tx, &meta)
        })?;
        self.meta = meta;
        *rules = candidate;
        Ok(result)
    }
    pub fn save_setting(
        &mut self,
        section: &SettingsSection,
        expected: Revision,
        now: i64,
    ) -> Result<Revision> {
        self.save_settings_sections(std::slice::from_ref(section), expected, now)
    }
    /// Patch service setting domains in one durable transaction and one revision.
    pub fn save_settings_sections(
        &mut self,
        sections: &[SettingsSection],
        expected: Revision,
        now: i64,
    ) -> Result<Revision> {
        if expected != self.meta.revision {
            return Err(CoreError::Conflict);
        }
        if sections.is_empty() {
            return Err(invalid("empty settings patch"));
        }
        let mut domains = BTreeSet::new();
        let mut encoded = Vec::new();
        for section in sections {
            let value = serde_json::to_value(section)?;
            let domain = value["domain"].as_str().expect("typed section").to_owned();
            if !domains.insert(domain.clone()) {
                return Err(invalid("duplicate settings domain"));
            }
            encoded.push((domain, serde_json::to_string(&value["value"])?));
        }
        let mut meta = self.meta.clone();
        meta.revision += 1;
        self.durable(|tx| {
            let mut statement=tx.prepare("INSERT INTO settings VALUES(?1,?2,?3,?4) ON CONFLICT(domain) DO UPDATE SET revision=excluded.revision,value_json=excluded.value_json,updated_ms=excluded.updated_ms")?;
            for (domain,value) in encoded { statement.execute(params![domain,sql_u64(meta.revision)?,value,now])?; }
            save_meta(tx,&meta)
        })?;
        self.meta = meta;
        Ok(self.meta.revision)
    }
    pub fn save_firewall_intent(
        &mut self,
        id: Option<Id>,
        spec: &FirewallSpec,
        delete: bool,
        expected: Revision,
        now: i64,
    ) -> Result<Mutation> {
        if expected != self.meta.firewall_revision {
            return Err(CoreError::Conflict);
        }
        let mut meta = self.meta.clone();
        meta.firewall_revision += 1;
        let id = self.durable(|tx| {
            let id = if let Some(id) = id {
                if !tx.query_row("SELECT EXISTS(SELECT 1 FROM firewall_rules WHERE id=?1)",[id],|r| r.get::<_,bool>(0))? { return Err(CoreError::NotFound); } id
            } else { tx.query_row("SELECT COALESCE(MAX(id),0)+1 FROM firewall_rules", [], |r| r.get(0))? };
            let name = format!("NetFacet.{}.{}",meta.database_id,id);
            tx.execute("INSERT INTO firewall_rules VALUES(?1,?2,?3,?4,?5,'pending',NULL,?6) ON CONFLICT(id) DO UPDATE SET spec_json=excluded.spec_json,desired_enabled=excluded.desired_enabled,operation=excluded.operation,sync_state='pending',last_error=NULL,updated_ms=excluded.updated_ms",
                params![id,name,serde_json::to_string(spec)?,spec.enabled,if delete {"delete"} else {"upsert"},now])?;
            save_meta(tx,&meta)?; Ok(id)
        })?;
        self.meta = meta;
        Ok(Mutation {
            revision: self.meta.firewall_revision,
            affected_ids: vec![id],
        })
    }
    pub fn commit_usage_batch(&mut self, batch: &UsageBatch) -> Result<bool> {
        if batch.sequence <= self.meta.sequence {
            return Ok(false);
        }
        let mut meta = self.meta.clone();
        meta.sequence = batch.sequence;
        if let Some(n) = &batch.notifications {
            meta.notifications = n.clone();
        }
        let write = |tx: &Transaction<'_>| -> Result<()> {
            {
                let mut statement = tx.prepare("INSERT INTO process_usage_hourly(hour_ms,scope,app_id,adapter_id,profile_id,reason,pid,start_time_utc,rx_bytes,tx_bytes,quality_flags) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11) ON CONFLICT DO UPDATE SET rx_bytes=excluded.rx_bytes,tx_bytes=excluded.tx_bytes,quality_flags=excluded.quality_flags")?;
                for row in &batch.process_usage {
                    let k = &row.key.usage;
                    if k.source != DataSource::Captured {
                        return Err(invalid("process facts must be captured"));
                    }
                    statement.execute(params![
                        k.hour_ms,
                        tag(&k.scope),
                        k.app_id,
                        k.adapter_id,
                        k.profile_id,
                        tag(&k.reason),
                        row.key.process.pid,
                        row.key.process.start_time_utc,
                        sql_u64(row.bytes.rx)?,
                        sql_u64(row.bytes.tx)?,
                        row.quality_flags
                    ])?;
                }
            }
            {
                let mut statement = tx.prepare("INSERT INTO usage_hourly(hour_ms,source,scope,app_id,adapter_id,profile_id,reason,rx_bytes,tx_bytes,quality_flags) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10) ON CONFLICT DO UPDATE SET rx_bytes=excluded.rx_bytes,tx_bytes=excluded.tx_bytes,quality_flags=excluded.quality_flags")?;
                for row in &batch.usage {
                    let k = &row.key;
                    if k.source == DataSource::CapturedWithSrumBeforeInstall {
                        return Err(invalid("combined source is query-only"));
                    }
                    statement.execute(params![
                        k.hour_ms,
                        tag(&k.source),
                        tag(&k.scope),
                        k.app_id,
                        k.adapter_id,
                        k.profile_id,
                        tag(&k.reason),
                        sql_u64(row.bytes.rx)?,
                        sql_u64(row.bytes.tx)?,
                        row.quality_flags
                    ])?;
                }
            }
            let mut dates = BTreeSet::new();
            {
                let mut host_statement=tx.prepare("INSERT INTO hosts_hourly(hour_ms,app_id,adapter_id,profile_id,scope,host_key,remote_ip,name_evidence,rx_bytes,tx_bytes,first_ms,last_ms,quality_flags) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13) ON CONFLICT DO UPDATE SET rx_bytes=excluded.rx_bytes,tx_bytes=excluded.tx_bytes,first_ms=excluded.first_ms,last_ms=excluded.last_ms,quality_flags=excluded.quality_flags")?;
                let mut hour_statement =
                    tx.prepare("SELECT local_date FROM history_hours WHERE start_ms=?1")?;
                for h in &batch.hosts {
                    host_statement.execute(params![
                        h.hour_ms,
                        h.app_id,
                        h.adapter_id,
                        h.profile_id,
                        tag(&h.scope),
                        h.host,
                        h.remote_ip,
                        tag(&h.evidence),
                        sql_u64(h.bytes.rx)?,
                        sql_u64(h.bytes.tx)?,
                        h.first_ms,
                        h.last_ms,
                        h.quality_flags
                    ])?;
                    dates.insert(hour_statement.query_row([h.hour_ms], |r| r.get::<_, String>(0))?);
                }
            }
            for date in dates {
                rebuild_hosts_daily(tx, &date)?;
            }
            write_coverage(tx, &batch.coverage)?;
            if let Some(n) = &batch.notifications {
                n.write_rows(tx)?;
            }
            save_meta(tx, &meta)
        };
        if batch.notifications.is_some() {
            self.durable(write)?;
        } else {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            write(&tx)?;
            tx.commit()?;
        }
        self.meta = meta;
        Ok(true)
    }
    pub fn load_usage(&self) -> Result<Vec<UsageRow>> {
        read_usage(&self.conn)
    }
    pub fn load_notifications(&self) -> NotificationState {
        self.meta.notifications.clone()
    }
    pub fn save_notifications(&mut self, state: &NotificationState) -> Result<()> {
        let mut meta = self.meta.clone();
        meta.notifications = state.clone();
        self.durable(|tx| {
            state.write_rows(tx)?;
            save_meta(tx, &meta)
        })?;
        self.meta = meta;
        Ok(())
    }
    pub fn import_srum(&mut self, records: &[SrumRecord]) -> Result<(usize, usize)> {
        let cutoff = self
            .meta
            .cutoff_ms
            .ok_or_else(|| invalid("capture cutoff not established"))?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut imported = 0;
        let mut skipped = 0;
        for r in records {
            let hour_end: i64 = tx.query_row(
                "SELECT end_ms FROM history_hours WHERE start_ms=?1",
                [r.hour_ms],
                |row| row.get(0),
            )?;
            if r.generation_key.is_empty()
                || r.interval.start_ms >= r.interval.end_ms
                || r.interval.end_ms > cutoff
                || hour_end > cutoff
                || self.meta.retention_start_ms.is_some_and(|s| r.hour_ms < s)
            {
                skipped += 1;
                continue;
            }
            tx.execute("INSERT INTO srum_records VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9) ON CONFLICT(generation_key,auto_id) DO UPDATE SET record_ms=excluded.record_ms,hour_ms=excluded.hour_ms,app_id=excluded.app_id,adapter_id=excluded.adapter_id,profile_id=excluded.profile_id,rx_bytes=excluded.rx_bytes,tx_bytes=excluded.tx_bytes",
                params![r.generation_key,r.auto_id,r.record_ms,r.hour_ms,r.app_id,r.adapter_id,r.profile_id,sql_u64(r.bytes.rx)?,sql_u64(r.bytes.tx)?])?;
            imported += 1;
        }
        tx.execute("DELETE FROM usage_hourly WHERE source='srum'", [])?;
        tx.execute("INSERT INTO usage_hourly(hour_ms,source,scope,app_id,adapter_id,profile_id,reason,rx_bytes,tx_bytes,quality_flags) SELECT hour_ms,'srum','app',app_id,adapter_id,profile_id,'none',SUM(rx_bytes),SUM(tx_bytes),32 FROM srum_records GROUP BY hour_ms,app_id,adapter_id,profile_id",[])?;
        if let Some(last) = records.last() {
            tx.execute("INSERT INTO srum_state(id,state,generation_key,last_auto_id,last_run_ms,cutoff_ms,imported_rows) VALUES(1,'succeeded',?1,?2,?3,?4,?5) ON CONFLICT(id) DO UPDATE SET state='succeeded',generation_key=excluded.generation_key,last_auto_id=excluded.last_auto_id,last_run_ms=excluded.last_run_ms,cutoff_ms=excluded.cutoff_ms,imported_rows=excluded.imported_rows",
                params![last.generation_key,last.auto_id,last.record_ms,cutoff,imported as i64])?;
        }
        tx.commit()?;
        Ok((imported, skipped))
    }
    /// One bounded idle-time cleanup pass. Repeat on subsequent idle ticks until zero.
    pub fn prune_before(&mut self, local_date: &str, now_ms: i64) -> Result<usize> {
        let start: Option<i64> = self.conn.query_row(
            "SELECT MIN(start_ms) FROM history_hours WHERE local_date>=?1",
            [local_date],
            |r| r.get(0),
        )?;
        let start = start.ok_or(CoreError::PrecisionUnavailable)?;
        let mut meta = self.meta.clone();
        meta.retention_start_ms = Some(start);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut remaining = 5000usize;
        for sql in [
            "DELETE FROM process_usage_hourly WHERE id IN(SELECT id FROM process_usage_hourly WHERE hour_ms<?1 LIMIT ?2)",
            "DELETE FROM usage_hourly WHERE id IN(SELECT id FROM usage_hourly WHERE hour_ms<?1 LIMIT ?2)",
            "DELETE FROM hosts_hourly WHERE id IN(SELECT id FROM hosts_hourly WHERE hour_ms<?1 LIMIT ?2)",
            "DELETE FROM capture_coverage WHERE id IN(SELECT id FROM capture_coverage WHERE end_ms<=?1 LIMIT ?2)",
            "DELETE FROM srum_records WHERE rowid IN(SELECT rowid FROM srum_records WHERE hour_ms<?1 LIMIT ?2)",
            "DELETE FROM history_hours WHERE start_ms IN(SELECT start_ms FROM history_hours WHERE end_ms<=?1 AND NOT EXISTS(SELECT 1 FROM usage_hourly u WHERE u.hour_ms=history_hours.start_ms) AND NOT EXISTS(SELECT 1 FROM hosts_hourly h WHERE h.hour_ms=history_hours.start_ms) AND NOT EXISTS(SELECT 1 FROM srum_records s WHERE s.hour_ms=history_hours.start_ms) AND NOT EXISTS(SELECT 1 FROM process_usage_hourly p WHERE p.hour_ms=history_hours.start_ms) LIMIT ?2)",
            "DELETE FROM processes WHERE rowid IN(SELECT rowid FROM processes WHERE end_ms<?1 AND NOT EXISTS(SELECT 1 FROM process_usage_hourly p WHERE p.pid=processes.pid AND p.start_time_utc=processes.start_time_utc) LIMIT ?2)",
        ] {
            if remaining == 0 {
                break;
            }
            remaining -= tx.execute(sql, params![start, remaining as i64])?;
        }
        if remaining > 0 {
            remaining-=tx.execute("DELETE FROM hosts_daily WHERE id IN(SELECT id FROM hosts_daily WHERE local_date<?1 LIMIT ?2)",params![local_date,remaining as i64])?;
        }
        // Coverage crossing the retained boundary is clipped rather than discarded.
        tx.execute(
            "UPDATE capture_coverage SET start_ms=?1 WHERE start_ms<?1 AND end_ms>?1",
            [start],
        )?;
        if remaining > 0 {
            remaining-=tx.execute("DELETE FROM dns_cache WHERE rowid IN(SELECT rowid FROM dns_cache WHERE expires_ms<?1 LIMIT ?2)",params![now_ms,remaining as i64])?;
        }
        save_meta(&tx, &meta)?;
        tx.commit()?;
        self.meta = meta;
        Ok(5000 - remaining)
    }
    pub fn checkpoint(&self, truncate: bool) -> Result<()> {
        self.conn.execute_batch(if truncate {
            "PRAGMA wal_checkpoint(TRUNCATE)"
        } else {
            "PRAGMA wal_checkpoint(PASSIVE)"
        })?;
        Ok(())
    }
    pub fn integrity_check(&self) -> Result<()> {
        integrity_check(&self.conn)
    }
    pub fn backup_to(&self, target: impl AsRef<Path>) -> Result<()> {
        self.backup_to_with_control(
            target,
            &AtomicBool::new(false),
            Instant::now() + std::time::Duration::from_secs(60),
            4 * 1024 * 1024 * 1024,
        )
    }
    /// Page-bounded online backup, cancellable between every 128 copied pages. The
    /// caller owns cleanup of the partial destination when this returns an error.
    pub fn backup_to_with_control(
        &self,
        target: impl AsRef<Path>,
        stop: &AtomicBool,
        deadline: Instant,
        max_bytes: u64,
    ) -> Result<()> {
        if target.as_ref().exists() {
            return Err(invalid("backup target already exists"));
        }
        let check = || -> Result<()> {
            if stop.load(Ordering::Acquire) || Instant::now() >= deadline {
                return Err(CoreError::Busy);
            }
            let pages: i64 = self
                .conn
                .pragma_query_value(None, "page_count", |r| r.get(0))?;
            let page_size: i64 = self
                .conn
                .pragma_query_value(None, "page_size", |r| r.get(0))?;
            let pages = u64::try_from(pages).map_err(|_| invalid("negative page count"))?;
            let page_size = u64::try_from(page_size).map_err(|_| invalid("negative page size"))?;
            if pages
                .checked_mul(page_size)
                .is_none_or(|bytes| bytes > max_bytes)
            {
                return Err(CoreError::RangeTooLarge);
            }
            Ok(())
        };
        check()?;
        let mut destination = Connection::open(target)?;
        {
            let backup = rusqlite::backup::Backup::new(&self.conn, &mut destination)?;
            loop {
                check()?;
                match backup.step(128)? {
                    rusqlite::backup::StepResult::Done => break,
                    rusqlite::backup::StepResult::More => {}
                    rusqlite::backup::StepResult::Busy | rusqlite::backup::StepResult::Locked => {
                        std::thread::sleep(std::time::Duration::from_millis(1))
                    }
                    _ => return Err(CoreError::Busy),
                }
            }
        }
        check()?;
        let control = QueryBudget {
            deadline,
            stop: Arc::new(AtomicBool::new(false)),
        };
        // SQLite integrity work is also deadline-bounded. The shared stop flag is
        // checked before/after, while copying itself observes it each page batch.
        control.attach(&mut destination)?;
        let result = integrity_check(&destination);
        check()?;
        result
    }
}

fn configure(conn: &Connection) -> Result<()> {
    conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA cache_size=-2048; PRAGMA temp_store=FILE; PRAGMA mmap_size=0; PRAGMA busy_timeout=2000; PRAGMA wal_autocheckpoint=0;")?;
    Ok(())
}
fn integrity_check(conn: &Connection) -> Result<()> {
    let mut s = conn.prepare("PRAGMA integrity_check")?;
    for row in s.query_map([], |r| r.get::<_, String>(0))? {
        if row? != "ok" {
            return Err(CoreError::Storage(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
                Some("integrity_check failed".into()),
            )));
        }
    }
    let violations: bool = conn.prepare("PRAGMA foreign_key_check")?.exists([])?;
    if violations {
        return Err(invalid("foreign key integrity check failed"));
    }
    Ok(())
}
pub(crate) fn save_meta(conn: &Connection, meta: &Meta) -> Result<()> {
    conn.execute("INSERT INTO settings VALUES('_meta',?1,?2,0) ON CONFLICT(domain) DO UPDATE SET revision=excluded.revision,value_json=excluded.value_json",params![sql_u64(meta.revision)?,serde_json::to_string(meta)?])?;
    Ok(())
}
pub(crate) fn load_rules(conn: &Connection, revision: Revision) -> Result<RuleSet> {
    let mut apps = Vec::new();
    let mut stmt =
        conn.prepare("SELECT id,display_name,exe_path,msix_key,app_kind FROM apps ORDER BY id")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get::<_, String>(4)?,
        ))
    })?;
    for row in rows {
        let (id, display_name, exe_path, msix_key, kind) = row?;
        apps.push(AppIdentity {
            id,
            display_name,
            exe_path,
            msix_key,
            kind: serde_json::from_value(serde_json::Value::String(kind))?,
        });
    }
    let mut rules = RuleSet::default();
    rules.revision = revision;
    let mut stmt=conn.prepare("SELECT id,match_kind,match_key,hide_from_ranking,exclude_from_app_total,is_proxy_core,disable_app_capture,updated_ms,display_value FROM app_rules ORDER BY id")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            RuleFlags {
                hide_from_ranking: r.get(3)?,
                exclude_from_app_total: r.get(4)?,
                is_proxy_core: r.get(5)?,
                disable_app_capture: r.get(6)?,
            },
            r.get(7)?,
            r.get::<_, String>(8)?,
        ))
    })?;
    for row in rows {
        let (id, kind, key, flags, updated_ms, display) = row?;
        let matcher = match kind.as_str() {
            "path" => RuleMatch::Path(key),
            "msix" => RuleMatch::Msix(key),
            "exe" => RuleMatch::Exe(key),
            _ => unreachable!("schema CHECK"),
        };
        rules.rows.insert(
            id,
            RuleRow {
                id,
                draft: RuleDraft { matcher, flags },
                updated_ms,
            },
        );
        rules.next_id = id + 1;
        rules.display_values.insert(id, display);
    }
    rules.register_apps(apps);
    Ok(rules)
}
pub(crate) fn read_usage(conn: &Connection) -> Result<Vec<UsageRow>> {
    let mut stmt=conn.prepare("SELECT hour_ms,source,scope,app_id,adapter_id,profile_id,reason,rx_bytes,tx_bytes,quality_flags FROM usage_hourly")?;
    let mut cursor = stmt.query([])?;
    let mut rows = Vec::new();
    while let Some(r) = cursor.next()? {
        let parse = |index| -> Result<serde_json::Value> {
            Ok(serde_json::Value::String(r.get::<_, String>(index)?))
        };
        rows.push(UsageRow {
            key: UsageKey {
                hour_ms: r.get(0)?,
                source: serde_json::from_value(parse(1)?)?,
                scope: serde_json::from_value(parse(2)?)?,
                app_id: r.get(3)?,
                adapter_id: r.get(4)?,
                profile_id: r.get(5)?,
                reason: serde_json::from_value(parse(6)?)?,
            },
            bytes: Bytes {
                rx: row_u64(r, 7)?,
                tx: row_u64(r, 8)?,
            },
            quality_flags: r.get(9)?,
        });
    }
    Ok(rows)
}

pub(crate) fn row_u64(row: &rusqlite::Row<'_>, idx: usize) -> Result<u64> {
    let v: i64 = row.get(idx)?;
    u64::try_from(v).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(idx, v).into())
}
fn write_coverage(tx: &Transaction<'_>, rows: &[Coverage]) -> Result<()> {
    if rows.is_empty() { return Ok(()); }
    let mut latest = tx.prepare(
        "SELECT id,start_ms,end_ms,state,quality_flags FROM capture_coverage
         WHERE source=?1 AND adapter_id IS ?2 ORDER BY end_ms DESC, id ASC LIMIT 1",
    )?;
    let mut extend = tx.prepare("UPDATE capture_coverage SET end_ms=MAX(end_ms,?1) WHERE id=?2")?;
    let mut insert = tx.prepare(
        "INSERT INTO capture_coverage(source,adapter_id,start_ms,end_ms,state,quality_flags)
         VALUES(?1,?2,?3,?4,?5,?6)",
    )?;
    for c in rows {
        if c.range.end_ms <= c.range.start_ms {
            return Err(invalid("empty coverage"));
        }
        let source = tag(&c.source);
        let state = tag(&c.state);
        if c.continue_previous {
            let last: Option<(i64, i64, i64, String, u32)> = latest.query_row(params![source,c.adapter_id], |r| {
                Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))
            }).optional()?;
            if let Some((id, start, end, old_state, flags)) = last
                && old_state == state
                && flags == c.quality_flags
                && c.range.start_ms <= end
                && c.range.start_ms >= start
            {
                extend.execute(params![c.range.end_ms, id])?;
                continue;
            }
        }
        insert.execute(params![source,c.adapter_id,c.range.start_ms,c.range.end_ms,state,c.quality_flags])?;
    }
    Ok(())
}
fn rebuild_hosts_daily(tx: &Transaction<'_>, local_date: &str) -> Result<()> {
    tx.execute("DELETE FROM hosts_daily WHERE local_date=?1", [local_date])?;
    // quality flags require bitwise OR, not MAX or SUM; bounded v1 flags are folded individually.
    tx.execute("INSERT INTO hosts_daily(local_date,app_id,adapter_id,profile_id,scope,host_key,remote_ip,name_evidence,rx_bytes,tx_bytes,first_ms,last_ms,quality_flags) SELECT h.local_date,u.app_id,u.adapter_id,u.profile_id,u.scope,u.host_key,u.remote_ip,u.name_evidence,SUM(u.rx_bytes),SUM(u.tx_bytes),MIN(u.first_ms),MAX(u.last_ms),MAX(u.quality_flags&1)|MAX(u.quality_flags&2)|MAX(u.quality_flags&4)|MAX(u.quality_flags&8)|MAX(u.quality_flags&16)|MAX(u.quality_flags&32) FROM hosts_hourly u JOIN history_hours h ON h.start_ms=u.hour_ms WHERE h.local_date=?1 GROUP BY h.local_date,u.app_id,u.adapter_id,u.profile_id,u.scope,u.host_key,u.remote_ip,u.name_evidence",[local_date])?;
    Ok(())
}
