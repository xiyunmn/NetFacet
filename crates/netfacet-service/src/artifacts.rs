//! Protected artifact and restore-upload lifecycle.
//! Service-owned files. No API accepts a client path; IDs only index this process's registry.
use crate::{
    jobs::{JobContext, JobResult, authorize, error},
    security,
    win::{pcw, wide},
};
use netfacet_protocol::{ApiError, ArtifactChunk, Diagnostics, ErrorCode, UploadProgress};
use rusqlite::{Connection, OpenFlags};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use windows::Win32::{
    Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom},
    Storage::FileSystem::{CreateDirectoryW, GetDiskFreeSpaceExW},
};

pub const CHUNK_BYTES: usize = 64 * 1024;
pub const MAX_UPLOAD_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const MAX_FILES: usize = 16;
pub const MAX_RESERVED_BYTES: u64 = 8 * 1024 * 1024 * 1024;
pub const LIFETIME: Duration = Duration::from_secs(3600);
fn io_error(e: io::Error) -> ApiError {
    ApiError {
        native_code: e.raw_os_error().map(i64::from),
        ..error(
            ErrorCode::StorageUnavailable,
            "Private file operation failed",
        )
    }
}
pub(crate) fn os_error(e: windows::core::Error) -> ApiError {
    ApiError {
        native_code: Some(i64::from(e.code().0)),
        ..error(ErrorCode::OsError, "Windows operation failed")
    }
}
pub(crate) fn random_id() -> JobResult<String> {
    let mut bytes = [0u8; 24];
    unsafe {
        BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG)
            .ok()
            .map_err(os_error)?;
    }
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
/// Parent must already be an administrator-protected service directory. Creates a fresh child
/// with a protected DACL, then verifies path/ancestor protection before returning it.
pub(crate) fn private_directory(parent: &Path, prefix: &str) -> JobResult<PathBuf> {
    security::protected_path(parent).map_err(os_error)?;
    let path = parent.join(format!("{prefix}-{}", random_id()?));
    let descriptor = security::Descriptor::new(security::DATA_SDDL).map_err(os_error)?;
    let attributes = descriptor.attributes();
    unsafe {
        CreateDirectoryW(pcw(&wide(&path.to_string_lossy())), Some(&attributes))
            .map_err(os_error)?;
    }
    if let Err(e) = security::protected_path(&path) {
        let _ = fs::remove_dir(&path);
        return Err(os_error(e));
    }
    Ok(path)
}
struct Entry {
    owner: u64,
    path: PathBuf,
    name: String,
    created: Instant,
    reserved: u64,
    bytes: u64,
    next_read: u64,
    ready: bool,
    upload: bool,
    restore_guard: bool,
}
struct Registry {
    directory: PathBuf,
    entries: HashMap<String, Entry>,
}
impl Drop for Registry {
    fn drop(&mut self) {
        for entry in self.entries.values() {
            let _ = fs::remove_file(&entry.path);
        }
        let _ = fs::remove_dir_all(&self.directory);
    }
}
#[derive(Clone)]
pub struct ArtifactStore {
    registry: Arc<Mutex<Registry>>,
}
impl ArtifactStore {
    #[cfg(test)]
    pub(crate) fn for_test(directory: PathBuf) -> Self {
        Self::from_directory(directory)
    }

    pub fn open(protected_service_directory: &Path) -> JobResult<Self> {
        Ok(Self::from_directory(private_directory(
            protected_service_directory,
            "artifacts",
        )?))
    }
    fn from_directory(directory: PathBuf) -> Self {
        Self {
            registry: Arc::new(Mutex::new(Registry {
                directory,
                entries: HashMap::new(),
            })),
        }
    }
    pub fn reserve(&self, owner: u64, name: &str, max_bytes: u64) -> JobResult<ArtifactWriter> {
        if name.is_empty()
            || name.len() > 128
            || name.contains(['/', '\\', '\0', '\r', '\n'])
            || !(1..=MAX_UPLOAD_BYTES).contains(&max_bytes)
        {
            return Err(error(
                ErrorCode::InvalidArgument,
                "Invalid artifact name or size limit",
            ));
        }
        let mut registry = self.registry.lock().unwrap();
        sweep(&mut registry);
        let reserved: u64 = registry.entries.values().map(|e| e.reserved).sum();
        if registry.entries.len() >= MAX_FILES || max_bytes > MAX_RESERVED_BYTES - reserved {
            return Err(error(ErrorCode::Busy, "Artifact quota reached"));
        }
        let path = registry.directory.clone();
        ensure_space(&path, max_bytes)?;
        let id = random_id()?;
        let path = path.join(&id);
        registry.entries.insert(
            id.clone(),
            Entry {
                owner,
                path: path.clone(),
                name: name.into(),
                created: Instant::now(),
                reserved: max_bytes,
                bytes: 0,
                next_read: 0,
                ready: false,
                upload: false,
                restore_guard: false,
            },
        );
        Ok(ArtifactWriter {
            registry: self.registry.clone(),
            id,
            path,
            max_bytes,
            written: 0,
            file: None,
            published: false,
            cancel: None,
        })
    }
    pub fn read(
        &self,
        owner: u64,
        administrator: bool,
        id: &str,
        offset: u64,
        max_bytes: u32,
    ) -> JobResult<ArtifactChunk> {
        if max_bytes == 0 || max_bytes as usize > CHUNK_BYTES {
            return Err(error(
                ErrorCode::InvalidArgument,
                "Artifact chunks must be 1..65536 bytes",
            ));
        }
        let mut registry = self.registry.lock().unwrap();
        sweep(&mut registry);
        let entry = registry
            .entries
            .get_mut(id)
            .ok_or_else(|| error(ErrorCode::NotFound, "Artifact not found or expired"))?;
        authorize(owner, administrator, entry.owner)?;
        if !entry.ready || entry.upload {
            return Err(error(ErrorCode::Conflict, "Artifact is not ready"));
        }
        if offset != entry.next_read || offset > entry.bytes {
            return Err(error(
                ErrorCode::InvalidArgument,
                "Artifact reads require the next sequential offset",
            ));
        }
        let len = (entry.bytes - offset).min(u64::from(max_bytes)) as usize;
        let mut file = File::open(&entry.path).map_err(io_error)?;
        file.seek(SeekFrom::Start(offset)).map_err(io_error)?;
        let mut data = vec![0u8; len];
        file.read_exact(&mut data).map_err(io_error)?;
        entry.next_read += len as u64;
        Ok(ArtifactChunk {
            artifact_id: id.into(),
            name: entry.name.clone(),
            total_bytes: entry.bytes,
            offset,
            data,
            eof: entry.next_read == entry.bytes,
        })
    }
    pub fn release(&self, owner: u64, administrator: bool, id: &str) -> JobResult<()> {
        let mut registry = self.registry.lock().unwrap();
        let entry = registry
            .entries
            .get(id)
            .ok_or_else(|| error(ErrorCode::NotFound, "Artifact not found"))?;
        authorize(owner, administrator, entry.owner)?;
        if entry.restore_guard {
            return Err(error(
                ErrorCode::Conflict,
                "Restore validation or swap is active",
            ));
        }
        fs::remove_file(&entry.path).map_err(io_error)?;
        registry.entries.remove(id);
        Ok(())
    }
    pub fn begin_upload(
        &self,
        owner: u64,
        administrator: bool,
        size: u64,
    ) -> JobResult<UploadProgress> {
        if !administrator {
            return Err(error(
                ErrorCode::PermissionDenied,
                "Administrator permission required",
            ));
        }
        if size == 0 || size > MAX_UPLOAD_BYTES {
            return Err(error(
                ErrorCode::RangeTooLarge,
                "Restore upload must be 1 byte..4 GiB",
            ));
        }
        let mut writer = self.reserve(owner, "restore.db", size)?;
        writer.open_file().map_err(io_error)?;
        writer.file.take();
        let mut registry = self.registry.lock().unwrap();
        registry.entries.get_mut(&writer.id).unwrap().upload = true;
        writer.published = true; // registry owns the incomplete upload until commit/disconnect/expiry
        Ok(UploadProgress {
            upload_id: writer.id.clone(),
            next_offset: 0,
        })
    }
    pub fn write_upload(
        &self,
        owner: u64,
        administrator: bool,
        id: &str,
        offset: u64,
        data: &[u8],
    ) -> JobResult<UploadProgress> {
        if !administrator {
            return Err(error(
                ErrorCode::PermissionDenied,
                "Administrator permission required",
            ));
        }
        if data.is_empty() || data.len() > CHUNK_BYTES {
            return Err(error(
                ErrorCode::InvalidArgument,
                "Invalid upload chunk size",
            ));
        }
        let mut registry = self.registry.lock().unwrap();
        sweep(&mut registry);
        let entry = registry
            .entries
            .get_mut(id)
            .ok_or_else(|| error(ErrorCode::NotFound, "Upload not found or expired"))?;
        authorize(owner, false, entry.owner)?; // uploading cannot change owners, even through another admin connection
        if !entry.upload
            || entry.ready
            || offset != entry.bytes
            || data.len() as u64 > entry.reserved - entry.bytes
        {
            return Err(error(
                ErrorCode::InvalidArgument,
                "Upload offset or length is invalid",
            ));
        }
        let mut file = OpenOptions::new()
            .write(true)
            .open(&entry.path)
            .map_err(io_error)?;
        file.seek(SeekFrom::Start(offset)).map_err(io_error)?;
        file.write_all(data).map_err(io_error)?;
        entry.bytes += data.len() as u64;
        Ok(UploadProgress {
            upload_id: id.into(),
            next_offset: entry.bytes,
        })
    }
    /// Validation runs on a job worker. The returned guard owns the file. Central storage must
    /// quiesce capture, drain and close ALL SQLite connections before consuming its path.
    pub fn prepare_restore(
        &self,
        owner: u64,
        administrator: bool,
        id: &str,
        expected_schema_version: i64,
        context: &JobContext,
    ) -> JobResult<PreparedRestore> {
        if !administrator {
            return Err(error(
                ErrorCode::PermissionDenied,
                "Administrator permission required",
            ));
        }
        context.check_cancelled()?;
        let (path, directory) = {
            let mut registry = self.registry.lock().unwrap();
            sweep(&mut registry);
            let entry = registry
                .entries
                .get_mut(id)
                .ok_or_else(|| error(ErrorCode::NotFound, "Upload not found or expired"))?;
            authorize(owner, false, entry.owner)?;
            if !entry.upload || entry.bytes != entry.reserved {
                return Err(error(ErrorCode::Conflict, "Restore upload is incomplete"));
            }
            let path = entry.path.clone();
            File::options()
                .write(true)
                .open(&path)
                .and_then(|f| f.sync_all())
                .map_err(io_error)?;
            entry.upload = false; // validation/central swap owns it; no further upload writes
            entry.restore_guard = true;
            (path, registry.directory.clone())
        };
        let mut prepared = PreparedRestore {
            path,
            directory,
            database_id: String::new(),
            registry: self.registry.clone(),
            id: id.into(),
        };
        prepared.database_id =
            validate_restore(&prepared.path, expected_schema_version, context)
                .map_err(|failure| context.check_cancelled().err().unwrap_or(failure))?;
        context.check_cancelled()?;
        Ok(prepared)
    }
    pub fn cleanup_expired(&self) {
        sweep(&mut self.registry.lock().unwrap());
    }
    pub fn disconnect(&self, owner: u64) {
        let mut registry = self.registry.lock().unwrap();
        let ids: Vec<_> = registry
            .entries
            .iter()
            .filter(|(_, e)| e.owner == owner && !e.restore_guard)
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            if let Some(e) = registry.entries.remove(&id) {
                let _ = fs::remove_file(e.path);
            }
        }
    }
    pub fn backup(
        &self,
        owner: u64,
        store: &netfacet_core::store::Store,
        context: &JobContext,
    ) -> JobResult<String> {
        context.check_cancelled()?;
        let writer = self.reserve(owner, "NetFacet-backup.db", MAX_UPLOAD_BYTES)?;
        // Store owns Online Backup API and integrity validation. Destination must not yet exist.
        store
            .backup_to_with_control(
                writer.path(),
                &context.cancellation_flag(),
                Instant::now() + Duration::from_secs(60),
                MAX_UPLOAD_BYTES,
            )
            .map_err(|e| {
                context
                    .check_cancelled()
                    .err()
                    .unwrap_or_else(|| e.api_error())
            })?;
        context.check_cancelled()?;
        writer.publish()
    }
    /// Must execute against the Store that owns the pinned query, on that query worker.
    pub fn export_history(
        &self,
        owner: u64,
        store: &mut netfacet_core::store::Store,
        query_id: &str,
        columns: &[String],
        now_monotonic_ms: u64,
        context: &JobContext,
    ) -> JobResult<String> {
        let mut writer = self.reserve(owner, "NetFacet-history.csv", 256 * 1024 * 1024)?;
        writer.cancel = Some(context.cancellation_flag());
        context.check_cancelled()?;
        store
            .export_history_csv(owner, query_id, columns, now_monotonic_ms, &mut writer)
            .map_err(|e| {
                context
                    .check_cancelled()
                    .err()
                    .unwrap_or_else(|| e.api_error())
            })?;
        context.check_cancelled()?;
        writer.publish()
    }
    /// Redacts free-form errors/log messages entirely; keeps only service-log timestamps and a
    /// small known event vocabulary. Never reads app.log or scans any interactive user's files.
    pub fn export_diagnostics(
        &self,
        owner: u64,
        diagnostics: &Diagnostics,
        context: &JobContext,
    ) -> JobResult<String> {
        context.check_cancelled()?;
        let mut safe = diagnostics.clone();
        safe.service_epoch = "[redacted]".into();
        for component in &mut safe.components {
            component.last_error = component.last_error.as_ref().map(|_| "[redacted]".into());
        }
        let log_path = self
            .registry
            .lock()
            .unwrap()
            .directory
            .parent()
            .ok_or_else(|| {
                error(
                    ErrorCode::Internal,
                    "Artifact directory has no service root",
                )
            })?
            .join("Logs")
            .join("service.log");
        let log = redacted_service_log(&log_path, context)?;
        let payload = serde_json::json!({"diagnostics":safe,"service_log":log});
        let mut writer = self.reserve(owner, "NetFacet-diagnostics.json", 4 * 1024 * 1024)?;
        writer.cancel = Some(context.cancellation_flag());
        serde_json::to_writer_pretty(&mut writer, &payload)
            .map_err(|_| error(ErrorCode::StorageUnavailable, "Diagnostics export failed"))?;
        context.check_cancelled()?;
        writer.publish()
    }
}
fn redacted_service_log(path: &Path, context: &JobContext) -> JobResult<serde_json::Value> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(serde_json::json!({"available":false,"lines":[]}));
        }
        Err(e) => return Err(io_error(e)),
    };
    let length = file.metadata().map_err(io_error)?.len();
    let start = length.saturating_sub(1024 * 1024);
    file.seek(SeekFrom::Start(start)).map_err(io_error)?;
    let mut bytes = Vec::new();
    file.take(1024 * 1024)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut lines = Vec::new();
    for (index, line) in text.lines().enumerate() {
        context.check_cancelled()?;
        if start != 0 && index == 0 {
            continue;
        }
        let Some((timestamp, message)) = line.split_once(' ') else {
            continue;
        };
        if timestamp.is_empty()
            || timestamp.len() > 16
            || !timestamp.bytes().all(|b| b.is_ascii_digit())
        {
            continue;
        }
        let event = [
            "Service failed",
            "RegisterServiceCtrlHandlerEx failed",
            "SCM status update failed",
            "Final SCM status failed",
            "Storage commit failed",
            "ETW failed",
        ]
        .into_iter()
        .find(|known| message.starts_with(known))
        .unwrap_or("service event");
        lines.push(format!("{timestamp} {event}: [redacted]"));
        if lines.len() == 10000 {
            break;
        }
    }
    Ok(serde_json::json!({"available":true,"truncated":start!=0,"lines":lines}))
}
fn ensure_space(directory: &Path, bytes: u64) -> JobResult<()> {
    let mut free = 0;
    unsafe {
        GetDiskFreeSpaceExW(
            pcw(&wide(&directory.to_string_lossy())),
            Some(&mut free),
            None,
            None,
        )
        .map_err(os_error)?;
    }
    if free < bytes.saturating_add(64 * 1024 * 1024) {
        return Err(error(
            ErrorCode::StorageUnavailable,
            "Insufficient disk space for private file",
        ));
    }
    Ok(())
}
fn sweep(registry: &mut Registry) {
    let expired: Vec<_> = registry
        .entries
        .iter()
        .filter(|(_, e)| !e.restore_guard && e.created.elapsed() >= LIFETIME)
        .map(|(id, _)| id.clone())
        .collect();
    for id in expired {
        if let Some(e) = registry.entries.remove(&id) {
            let _ = fs::remove_file(e.path);
        }
    }
}
pub struct ArtifactWriter {
    registry: Arc<Mutex<Registry>>,
    id: String,
    path: PathBuf,
    max_bytes: u64,
    written: u64,
    file: Option<File>,
    published: bool,
    cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
}
impl ArtifactWriter {
    /// Service-only destination, never returned over IPC. Suitable for Store::backup_to.
    pub fn path(&self) -> &Path {
        &self.path
    }
    fn open_file(&mut self) -> io::Result<&mut File> {
        if self.file.is_none() {
            self.file = Some(
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&self.path)?,
            );
        }
        Ok(self.file.as_mut().unwrap())
    }
    pub fn publish(mut self) -> JobResult<String> {
        if let Some(file) = self.file.take() {
            file.sync_all().map_err(io_error)?;
        }
        let size = fs::metadata(&self.path).map_err(io_error)?.len();
        if size > self.max_bytes {
            return Err(error(
                ErrorCode::RangeTooLarge,
                "Artifact exceeds its limit",
            ));
        }
        let mut registry = self.registry.lock().unwrap();
        let entry = registry.entries.get_mut(&self.id).ok_or_else(|| {
            error(
                ErrorCode::Cancelled,
                "Artifact expired or connection closed",
            )
        })?;
        if entry.created.elapsed() >= LIFETIME {
            return Err(error(ErrorCode::Cancelled, "Artifact expired"));
        }
        entry.bytes = size;
        entry.reserved = size;
        entry.ready = true;
        self.published = true;
        Ok(self.id.clone())
    }
}
impl Write for ArtifactWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self
            .cancel
            .as_ref()
            .is_some_and(|f| f.load(std::sync::atomic::Ordering::Acquire))
        {
            // write_all retries Interrupted indefinitely; cancellation must terminate it.
            return Err(io::Error::other("Export cancelled"));
        }
        if bytes.len() as u64 > self.max_bytes - self.written {
            return Err(io::Error::other("Artifact size limit reached"));
        }
        let written = self.open_file()?.write(bytes)?;
        self.written += written as u64;
        Ok(written)
    }
    fn flush(&mut self) -> io::Result<()> {
        if let Some(file) = &mut self.file {
            file.flush()?;
        }
        Ok(())
    }
}
impl Drop for ArtifactWriter {
    fn drop(&mut self) {
        self.file.take();
        if !self.published {
            self.registry.lock().unwrap().entries.remove(&self.id);
            let _ = fs::remove_file(&self.path);
        }
    }
}
pub struct PreparedRestore {
    path: PathBuf,
    directory: PathBuf,
    pub database_id: String,
    registry: Arc<Mutex<Registry>>,
    id: String,
}
impl PreparedRestore {
    pub fn path(&self) -> &Path {
        &self.path
    }
    /// The central swap must retain this guard until rename/rollback finishes. It must first
    /// disable restored firewall management and mark restored intents drifted before reconcile.
    pub fn directory(&self) -> &Path {
        &self.directory
    }
    /// Modifies only the already validated, private upload. Do this before the central swap;
    /// restored firewall intents remain visible but cannot run automatically after reopen.
    pub fn suspend_firewall_intents(&self) -> JobResult<()> {
        let mut database =
            Connection::open_with_flags(&self.path, OpenFlags::SQLITE_OPEN_READ_WRITE)
                .map_err(sql_error)?;
        database.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON; PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL;").map_err(sql_error)?;
        let transaction = database.transaction().map_err(sql_error)?;
        let raw: String = transaction
            .query_row(
                "SELECT value_json FROM settings WHERE domain='_meta'",
                [],
                |r| r.get(0),
            )
            .map_err(sql_error)?;
        let mut meta: serde_json::Value = serde_json::from_str(&raw)
            .map_err(|_| error(ErrorCode::InvalidArgument, "Invalid restore metadata"))?;
        meta["management_enabled"] = false.into();
        transaction
            .execute(
                "UPDATE settings SET value_json=?1 WHERE domain='_meta'",
                [meta.to_string()],
            )
            .map_err(sql_error)?;
        transaction
            .execute(
                "UPDATE firewall_rules SET sync_state='drifted',last_error=NULL",
                [],
            )
            .map_err(sql_error)?;
        transaction.commit().map_err(sql_error)?;
        File::options()
            .write(true)
            .open(&self.path)
            .and_then(|f| f.sync_all())
            .map_err(io_error)
    }
}
impl Drop for PreparedRestore {
    fn drop(&mut self) {
        self.registry.lock().unwrap().entries.remove(&self.id);
        let _ = fs::remove_file(&self.path);
    }
}
fn validate_restore(path: &Path, expected_version: i64, context: &JobContext) -> JobResult<String> {
    let mut connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(sql_error)?;
    // Bound lock waits before any PRAGMA can touch the uploaded database.
    connection
        .busy_timeout(Duration::from_millis(100))
        .map_err(sql_error)?;
    let stop = context.cancellation_flag();
    let deadline = Instant::now() + Duration::from_secs(60);
    connection
        .progress_handler(
            1000,
            Some(move || {
                stop.load(std::sync::atomic::Ordering::Acquire) || Instant::now() >= deadline
            }),
        )
        .map_err(sql_error)?;
    connection.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; PRAGMA mmap_size=0; PRAGMA cache_size=-2048; PRAGMA temp_store=FILE;").map_err(sql_error)?;
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(sql_error)?;
    if version != expected_version {
        return Err(error(
            ErrorCode::InvalidArgument,
            "Unsupported NetFacet schema version",
        ));
    }
    let foreign_objects: bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type IN ('trigger','view') OR (type='table' AND sql LIKE '%VIRTUAL TABLE%'))", [], |r| r.get(0)).map_err(sql_error)?;
    if foreign_objects {
        return Err(error(
            ErrorCode::InvalidArgument,
            "Restore contains unsupported schema objects",
        ));
    }
    // Compare table/column/constraint and index definitions to this exact core build. A random
    // SQLite file with a forged _meta row is not sufficient to pass the product schema check.
    let reference =
        netfacet_core::store::Store::open_in_memory("UTC").map_err(|e| e.api_error())?;
    let schema = |db: &Connection| -> JobResult<Vec<(String, String, String)>> {
        let mut statement = db.prepare("SELECT type,name,sql FROM sqlite_schema WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%' ORDER BY type,name").map_err(sql_error)?;
        let rows = statement
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get::<_, String>(2)?
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .replace('"', ""),
                ))
            })
            .map_err(sql_error)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)
    };
    let actual = schema(&connection)?;
    let mut expected = schema(reference.connection())?;
    // Older v2 backups lack this derived index. Store::open recreates it on restore.
    // If it is present, its definition must match exactly.
    if !actual.iter().any(|(_, name, _)| name == "coverage_latest") {
        expected.retain(|(_, name, _)| name != "coverage_latest");
    }
    if actual != expected {
        return Err(error(
            ErrorCode::InvalidArgument,
            "Database schema does not match NetFacet",
        ));
    }
    let raw: String = connection
        .query_row(
            "SELECT value_json FROM settings WHERE domain='_meta' AND length(CAST(value_json AS BLOB))<=?1",
            [(netfacet_core::history::HISTORY_QUERY_BUDGET_BYTES / 4) as i64],
            |r| r.get(0),
        )
        .map_err(sql_error)?;
    let meta: serde_json::Value = serde_json::from_str(&raw).map_err(|_| {
        error(
            ErrorCode::InvalidArgument,
            "Invalid NetFacet database metadata",
        )
    })?;
    let id = meta
        .get("database_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or_else(|| {
            error(
                ErrorCode::InvalidArgument,
                "NetFacet database ID is missing",
            )
        })?;
    for key in [
        "history_time_zone",
        "revision",
        "rule_revision",
        "firewall_revision",
        "management_enabled",
        "sequence",
        "notifications",
    ] {
        if meta.get(key).is_none() {
            return Err(error(
                ErrorCode::InvalidArgument,
                "NetFacet database metadata is incomplete",
            ));
        }
    }
    let mut check = connection
        .prepare("PRAGMA integrity_check")
        .map_err(sql_error)?;
    let mut rows = check.query([]).map_err(sql_error)?;
    while let Some(row) = rows.next().map_err(sql_error)? {
        context.check_cancelled()?;
        if row.get::<_, String>(0).map_err(sql_error)? != "ok" {
            return Err(error(
                ErrorCode::InvalidArgument,
                "Restore integrity check failed",
            ));
        }
    }
    if connection
        .prepare("PRAGMA foreign_key_check")
        .map_err(sql_error)?
        .exists([])
        .map_err(sql_error)?
    {
        return Err(error(
            ErrorCode::InvalidArgument,
            "Restore foreign key check failed",
        ));
    }
    Ok(id.into())
}
fn sql_error(e: rusqlite::Error) -> ApiError {
    netfacet_core::CoreError::Storage(e).api_error()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::{DisconnectPolicy, JobManager};
    use netfacet_protocol::JobKind;
    fn temporary_store() -> ArtifactStore {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!("artifact-test-{}", random_id().unwrap()));
        fs::create_dir(&directory).unwrap();
        ArtifactStore::from_directory(directory)
    }
    #[test]
    fn cancellation_during_restore_validation_keeps_cancelled_job_state() {
        let artifacts = temporary_store();
        let directory = artifacts.registry.lock().unwrap().directory.clone();
        let source = directory.join("source.db");
        drop(netfacet_core::store::Store::open_file(&source, "UTC").unwrap());
        let bytes = fs::read(&source).unwrap();
        fs::remove_file(&source).unwrap();
        let upload = artifacts.begin_upload(7, true, bytes.len() as u64).unwrap();
        for (index, chunk) in bytes.chunks(CHUNK_BYTES).enumerate() {
            artifacts
                .write_upload(
                    7,
                    true,
                    &upload.upload_id,
                    (index * CHUNK_BYTES) as u64,
                    chunk,
                )
                .unwrap();
        }
        let path = artifacts.registry.lock().unwrap().entries[&upload.upload_id]
            .path
            .clone();
        // An exclusive lock makes the validation's actual SQLite read fail while cancelled.
        // Wait for restore_guard to prove prepare_restore passed its initial cancellation check.
        let blocker = Connection::open(&path).unwrap();
        blocker
            .execute_batch("PRAGMA journal_mode=DELETE; BEGIN EXCLUSIVE;")
            .unwrap();
        let jobs = JobManager::new(1, 1).unwrap();
        let worker = artifacts.clone();
        let upload_id = upload.upload_id.clone();
        let accepted = jobs
            .submit(
                7,
                true,
                JobKind::Restore,
                None,
                DisconnectPolicy::Cancel,
                move |context| {
                    worker
                        .prepare_restore(7, true, &upload_id, 2, &context)
                        .map(|_| None)
                },
            )
            .unwrap();
        let started = Instant::now();
        loop {
            if artifacts
                .registry
                .lock()
                .unwrap()
                .entries
                .get(&upload.upload_id)
                .is_some_and(|entry| entry.restore_guard)
            {
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "validation did not start"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        jobs.cancel(7, true, accepted.job_id).unwrap();
        let status = loop {
            let status = jobs.get(7, true, accepted.job_id).unwrap();
            if matches!(
                status.state,
                netfacet_protocol::JobState::Cancelled
                    | netfacet_protocol::JobState::Failed
                    | netfacet_protocol::JobState::Succeeded
            ) {
                break status;
            }
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "validation did not finish"
            );
            std::thread::sleep(Duration::from_millis(1));
        };
        blocker.execute_batch("ROLLBACK;").unwrap();
        drop(blocker);
        drop(jobs);
        if path.exists() {
            fs::remove_file(path).unwrap();
        }
        drop(artifacts);
        if directory.exists() {
            fs::remove_dir(directory).unwrap();
        }
        assert_eq!(status.state, netfacet_protocol::JobState::Cancelled);
        assert_eq!(status.error.unwrap().code, ErrorCode::Cancelled);
    }

    #[test]
    fn artifact_upload_owner_offsets_quota_expiry_and_cleanup() {
        let store = temporary_store();
        let directory = store.registry.lock().unwrap().directory.clone();
        let mut writer = store.reserve(10, "history.csv", 16).unwrap();
        writer.write_all(b"123456789").unwrap();
        let id = writer.publish().unwrap();
        assert_eq!(
            store.read(11, false, &id, 0, 4).unwrap_err().code,
            ErrorCode::PermissionDenied
        );
        assert_eq!(
            store.read(10, false, &id, 1, 4).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(store.read(10, false, &id, 0, 4).unwrap().data, b"1234");
        assert!(store.read(11, true, &id, 4, 65536).unwrap().eof);
        assert_eq!(
            store.read(10, false, &id, 9, 65537).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        store.release(11, true, &id).unwrap();
        let upload = store.begin_upload(10, true, 9).unwrap();
        assert_eq!(
            store
                .write_upload(10, true, &upload.upload_id, 1, b"1")
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            store
                .write_upload(11, true, &upload.upload_id, 0, b"1")
                .unwrap_err()
                .code,
            ErrorCode::PermissionDenied
        );
        store
            .write_upload(10, true, &upload.upload_id, 0, b"123456789")
            .unwrap();
        assert_eq!(
            store
                .write_upload(10, true, &upload.upload_id, 9, b"x")
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            store
                .begin_upload(10, true, MAX_UPLOAD_BYTES + 1)
                .unwrap_err()
                .code,
            ErrorCode::RangeTooLarge
        );
        store
            .registry
            .lock()
            .unwrap()
            .entries
            .get_mut(&upload.upload_id)
            .unwrap()
            .created = Instant::now() - LIFETIME;
        store.cleanup_expired();
        assert!(store.registry.lock().unwrap().entries.is_empty());
        for _ in 0..MAX_FILES {
            store.begin_upload(10, true, 1).unwrap();
        }
        assert!(store.begin_upload(10, true, 1).is_err());
        store.disconnect(10);
        assert!(store.registry.lock().unwrap().entries.is_empty());
        drop(store);
        assert!(!directory.exists());
    }
    #[test]
    fn real_backup_restore_validates_and_suspends_firewall() {
        for legacy in [false, true] {
            check_backup_restore(legacy);
        }
    }
    fn check_backup_restore(legacy: bool) {
        let store = temporary_store();
        let directory = store.registry.lock().unwrap().directory.clone();
        let mut source = netfacet_core::store::Store::open_in_memory("UTC").unwrap();
        if legacy {
            source.connection().execute_batch("DROP INDEX coverage_latest").unwrap();
        }
        let mut notifications = source.load_notifications();
        for index in 0..256 {
            notifications.record(
                format!("capture:{index}"),
                netfacet_protocol::NotificationKind::CollectionIssue,
                netfacet_protocol::Level::Info,
                netfacet_protocol::NotificationPayload::CollectionIssue {
                    component: "test".into(),
                    detail: "capture".repeat(64),
                },
                index,
            );
        }
        source.save_notifications(&notifications).unwrap();
        let metadata_bytes: i64 = source
            .connection()
            .query_row(
                "SELECT length(CAST(value_json AS BLOB)) FROM settings WHERE domain='_meta'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(metadata_bytes > 65_536);
        source.connection().execute("UPDATE settings SET value_json=json_set(value_json,'$.management_enabled',json('true')) WHERE domain='_meta'",[]).unwrap();
        source.connection().execute("INSERT INTO firewall_rules VALUES(1,'NetFacet-test','{}',1,'upsert','applied',NULL,0)",[]).unwrap();
        let expected_version = source
            .connection()
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap();
        let path = directory.join("source.db");
        source.backup_to(&path).unwrap();
        let bytes = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        let upload = store.begin_upload(7, true, bytes.len() as u64).unwrap();
        for (index, chunk) in bytes.chunks(CHUNK_BYTES).enumerate() {
            store
                .write_upload(
                    7,
                    true,
                    &upload.upload_id,
                    (index * CHUNK_BYTES) as u64,
                    chunk,
                )
                .unwrap();
        }
        let manager = JobManager::new(1, 2).unwrap();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let worker = store.clone();
        manager
            .submit(
                7,
                true,
                JobKind::Restore,
                None,
                DisconnectPolicy::Continue,
                move |context| {
                    let prepared = worker.prepare_restore(
                        7,
                        true,
                        &upload.upload_id,
                        expected_version,
                        &context,
                    )?;
                    prepared.suspend_firewall_intents()?;
                    let restored = netfacet_core::store::Store::open_file(prepared.path(), "UTC")
                        .map_err(|e| e.api_error())?;
                    assert!(!restored.firewall_management_enabled());
                    assert!(restored.connection().query_row(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index' AND name='coverage_latest')",
                        [], |r| r.get::<_, bool>(0)).unwrap());
                    let state: String = restored
                        .connection()
                        .query_row(
                            "SELECT sync_state FROM firewall_rules WHERE id=1",
                            [],
                            |r| r.get(0),
                        )
                        .unwrap();
                    assert_eq!(state, "drifted");
                    restored.integrity_check().map_err(|e| e.api_error())?;
                    drop(restored);
                    drop(prepared);
                    tx.send(()).unwrap();
                    Ok(None)
                },
            )
            .unwrap();
        rx.recv_timeout(Duration::from_secs(5))
            .expect("restore failed");
        drop(manager);
        // Source was not modified by staged-restore sanitization.
        let raw: String = source
            .connection()
            .query_row(
                "SELECT value_json FROM settings WHERE domain='_meta'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&raw).unwrap()["management_enabled"],
            true
        );
        assert!(store.registry.lock().unwrap().entries.is_empty());
        drop(source);
        drop(store);
        assert!(!directory.exists());
    }
    #[test]
    fn cancellation_redaction_and_forged_restore_are_rejected() {
        let store = temporary_store();
        let directory = store.registry.lock().unwrap().directory.clone();
        let mut cancelled = store.reserve(3, "cancelled.csv", 8).unwrap();
        cancelled.cancel = Some(Arc::new(std::sync::atomic::AtomicBool::new(true)));
        assert!(cancelled.write_all(b"abc").is_err());
        drop(cancelled);
        let log = directory.join("sensitive.log");
        fs::write(&log,"2000000000000 Service failed: C:\\Users\\secret\\token.exe 192.168.1.5 Bearer token\n2000000000001 password=123\ninvalid 192.168.1.8").unwrap();
        let fake = directory.join("fake.db");
        let db = Connection::open(&fake).unwrap();
        db.execute_batch("CREATE TABLE settings(domain TEXT,value_json TEXT); INSERT INTO settings VALUES('_meta','{\"database_id\":\"forged\"}'); PRAGMA user_version=2;").unwrap();
        drop(db);
        let bytes = fs::read(&fake).unwrap();
        fs::remove_file(fake).unwrap();
        let upload = store.begin_upload(3, true, bytes.len() as u64).unwrap();
        for (index, chunk) in bytes.chunks(CHUNK_BYTES).enumerate() {
            store
                .write_upload(
                    3,
                    true,
                    &upload.upload_id,
                    (index * CHUNK_BYTES) as u64,
                    chunk,
                )
                .unwrap();
        }
        let jobs = JobManager::new(1, 1).unwrap();
        let worker = store.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        jobs.submit(3,true,JobKind::Restore,None,DisconnectPolicy::Continue,move |context| {
            let redacted=redacted_service_log(&log,&context)?.to_string();
            assert!(redacted.contains("Service failed"));
            for secret in ["secret","token.exe","192.168.1","password=123","Bearer"] { assert!(!redacted.contains(secret)); }
            assert!(matches!(worker.prepare_restore(3,true,&upload.upload_id,2,&context),Err(e) if e.code==ErrorCode::InvalidArgument));
            tx.send(()).unwrap(); Ok(None)
        }).unwrap();
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        drop(jobs);
        assert!(store.registry.lock().unwrap().entries.is_empty());
    }
}
