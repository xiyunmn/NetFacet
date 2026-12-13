//! Explicit SRUM import through system snapshot and ESE APIs.
//! Explicit SRUM import reader. Never opens the live ESE database for data access.
//!
//! Format evidence: libyal/esedb-kb, System Resource Usage Monitor (SRUM).asciidoc,
//! network provider {973F5D5C-1D90-4944-BE8E-24B94231A174} and SruDbIdMapTable.
//! API/ABI evidence: Windows SDK 10.0.26100.0 um/vsbackup.h (IVssBackupComponents),
//! vswriter.h/vss.h, esent.h; Microsoft VSS backup overview and JetGetDatabaseFileInfo.
//! The public format has NO coverage interval. Strict import therefore counts these records as
//! unknown-interval instead of inventing a preceding hour. The iterator preserves the raw report.
use crate::{
    artifacts::{os_error, private_directory, random_id},
    jobs::{JobContext, JobResult, error},
    win::{pcw, wide},
};
use netfacet_protocol::{ApiError, Bytes, ErrorCode, TimeRange};
use std::{
    ffi::c_void,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    marker::PhantomData,
    mem::size_of,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Storage::{
            FileSystem::{GetVolumeNameForVolumeMountPointW, GetVolumePathNameW},
            Jet::*,
            StructuredStorage::{JET_API_PTR, JET_TABLEID},
            Vss::*,
        },
        System::{Com::*, SystemInformation::GetWindowsDirectoryW},
    },
    core::{GUID, HRESULT, IUnknown_Vtbl, Interface, PWSTR},
};

pub const NETWORK_TABLE: &str = "{973F5D5C-1D90-4944-BE8E-24B94231A174}";
pub const MAX_BATCH: usize = 256;
const MAX_COPY_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const MAX_ID_BLOB: usize = 65536;
#[derive(Debug, Clone)]
pub enum SourceIdentity {
    Application { id_type: u8, value: String },
    UserSid(Vec<u8>),
    Unknown,
}
#[derive(Debug, Clone)]
pub struct SourceRecord {
    pub generation_key: String,
    pub auto_id: i64,
    pub record_ms: i64,
    /// Only populated by a future *verified* provider layout that supplies an actual interval.
    pub confirmed_interval: Option<TimeRange>,
    pub application: SourceIdentity,
    pub user: SourceIdentity,
    /// Historical raw identities; these are NOT current adapter/profile IDs.
    pub interface_luid: u64,
    pub l2_profile_id: u32,
    pub bytes: Bytes,
}
#[derive(Debug, Default, Clone)]
pub struct SrumReadStats {
    pub scanned_rows: u64,
    pub eligible_rows: u64,
    pub skipped_cutoff: u64,
    pub skipped_unknown_interval: u64,
    pub unknown_application: u64,
    pub unknown_user: u64,
}
impl SrumReadStats {
    pub fn skipped_rows(&self) -> u64 {
        self.skipped_cutoff + self.skipped_unknown_interval
    }
    pub fn skip_reason(&self) -> Option<&'static str> {
        (self.skipped_unknown_interval != 0).then_some("SRUM network records have a report timestamp but no verifiable complete coverage interval")
    }
}
impl SourceRecord {
    pub fn eligible_before(&self, cutoff_ms: i64) -> bool {
        self.record_ms < cutoff_ms
            && self.confirmed_interval.as_ref().is_some_and(|r| {
                r.start_ms < r.end_ms && r.end_ms <= cutoff_ms && self.record_ms >= r.start_ms
            })
    }
    /// The caller supplies ONLY identities/hours resolved from historical evidence in Store.
    /// This intentionally provides no method that converts a current LUID to a history ID.
    pub fn to_store_record(
        &self,
        cutoff_ms: i64,
        hour_ms: i64,
        app_id: Option<i64>,
        adapter_id: Option<i64>,
        profile_id: Option<i64>,
    ) -> Option<netfacet_core::store::SrumRecord> {
        self.eligible_before(cutoff_ms)
            .then(|| netfacet_core::store::SrumRecord {
                generation_key: self.generation_key.clone(),
                auto_id: self.auto_id,
                record_ms: self.record_ms,
                interval: self.confirmed_interval.clone().unwrap(),
                hour_ms,
                app_id,
                adapter_id,
                profile_id,
                bytes: self.bytes.clone(),
            })
    }
}
fn ese(code: i32) -> JobResult<()> {
    if code < 0 {
        Err(ApiError {
            native_code: Some(i64::from(code)),
            ..error(
                ErrorCode::OsError,
                "System ESE operation failed on private SRUM copy",
            )
        })
    } else {
        Ok(())
    }
}
fn schema_error() -> ApiError {
    error(
        ErrorCode::UnsupportedSrumSchema,
        "SRUM network or identity table has an unsupported column layout",
    )
}
fn file_error(e: std::io::Error) -> ApiError {
    ApiError {
        native_code: e.raw_os_error().map(i64::from),
        ..error(
            ErrorCode::StorageUnavailable,
            "SRUM private-copy operation failed",
        )
    }
}
struct TemporaryDirectory(PathBuf);
impl Drop for TemporaryDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Create/consume/drop on one job worker: COM and ESE sessions are thread-affine.
/// Drop closes the ESE reader before removing the private copy. The VSS snapshot is already
/// deleted once its files have been copied; it never survives into SQLite import batches.
pub struct SrumReader {
    database: EseDatabase,
    network: JET_TABLEID,
    id_map: JET_TABLEID,
    columns: [u32; 8],
    identity_columns: [u32; 3],
    first: bool,
    done: bool,
    generation: String,
    cutoff_ms: i64,
    pub stats: SrumReadStats,
    _temporary: Option<TemporaryDirectory>,
    _thread: PhantomData<Rc<()>>,
}
impl SrumReader {
    pub fn snapshot(
        protected_service_directory: &Path,
        cutoff_ms: i64,
        context: &JobContext,
    ) -> JobResult<Self> {
        context.check_cancelled()?;
        let directory = TemporaryDirectory(private_directory(protected_service_directory, "srum")?);
        let source = system_sru_directory()?;
        context.progress(0, None);
        {
            let _com = ComApartment::new()?;
            let snapshot = VolumeSnapshot::create(&source, context)?;
            copy_snapshot_files(&snapshot.directory(&source)?, &directory.0, context)?;
            snapshot.complete(context)?;
            // snapshot Drop deletes exactly our snapshot set and releases its COM interface.
        }
        context.check_cancelled()?;
        let database = EseDatabase::open_copy(
            &directory.0.join("SRUDB.dat"),
            Some(&source.join("SRUDB.dat")),
            context,
        )?;
        Self::from_database(database, Some(directory), cutoff_ms)
    }
    /// Read an isolated ESE sample. The caller owns this directory; recovery only targets this
    /// directory. Production callers use snapshot(), never pass the Windows SRU path here.
    pub fn open_isolated_copy(
        path: &Path,
        cutoff_ms: i64,
        context: &JobContext,
    ) -> JobResult<Self> {
        let source = system_sru_directory()?.join("SRUDB.dat");
        if path.canonicalize().map_err(file_error)? == source.canonicalize().unwrap_or(source) {
            return Err(error(
                ErrorCode::PermissionDenied,
                "Live SRUM database cannot be opened directly",
            ));
        }
        let database = EseDatabase::open_copy(path, None, context)?;
        Self::from_database(database, None, cutoff_ms)
    }
    fn from_database(
        database: EseDatabase,
        temporary: Option<TemporaryDirectory>,
        cutoff_ms: i64,
    ) -> JobResult<Self> {
        let mut reader = Self {
            generation: database.generation.clone(),
            database,
            network: JET_TABLEID(0),
            id_map: JET_TABLEID(0),
            columns: [0; 8],
            identity_columns: [0; 3],
            first: true,
            done: false,
            cutoff_ms,
            stats: Default::default(),
            _temporary: temporary,
            _thread: PhantomData,
        };
        reader.network = reader.database.table(NETWORK_TABLE)?;
        reader.id_map = reader.database.table("SruDbIdMapTable")?;
        let names = [
            "AutoIncId",
            "TimeStamp",
            "AppId",
            "UserId",
            "InterfaceLuid",
            "L2ProfileId",
            "BytesSent",
            "BytesRecvd",
        ];
        let types = [
            JET_coltypLong,
            JET_coltypDateTime,
            JET_coltypLong,
            JET_coltypLong,
            JET_coltypLongLong,
            JET_coltypLong,
            JET_coltypLongLong,
            JET_coltypLongLong,
        ];
        for (index, (name, expected)) in names.iter().zip(types).enumerate() {
            reader.columns[index] = reader.database.column(reader.network, name, expected)?;
        }
        for (index, (name, expected)) in [
            ("IdType", JET_coltypUnsignedByte),
            ("IdIndex", JET_coltypLong),
            ("IdBlob", JET_coltypLongBinary),
        ]
        .into_iter()
        .enumerate()
        {
            reader.identity_columns[index] =
                reader.database.column(reader.id_map, name, expected)?;
        }
        Ok(reader)
    }
    /// Returns at most MAX_BATCH raw records, including skipped records for accurate diagnostics.
    /// An empty batch means EOF. No all-record/all-identity cache is retained.
    pub fn next_batch(&mut self, context: &JobContext) -> JobResult<Vec<SourceRecord>> {
        let mut records = Vec::with_capacity(MAX_BATCH);
        while records.len() < MAX_BATCH && !self.done {
            context.check_cancelled()?;
            let code = unsafe {
                JetMove(
                    self.database.session,
                    self.network,
                    if self.first { JET_MoveFirst as i32 } else { 1 },
                    0,
                )
            };
            self.first = false;
            if code == JET_errNoCurrentRecord {
                self.done = true;
                break;
            }
            ese(code)?;
            let auto_id =
                i32::from_le_bytes(self.database.fixed(self.network, self.columns[0])?) as i64;
            let timestamp = f64::from_le_bytes(self.database.fixed(self.network, self.columns[1])?);
            let record_ms = ole_date_ms(timestamp)?;
            let app_index = i32::from_le_bytes(self.database.fixed(self.network, self.columns[2])?);
            let user_index =
                i32::from_le_bytes(self.database.fixed(self.network, self.columns[3])?);
            let interface_luid =
                u64::from_le_bytes(self.database.fixed(self.network, self.columns[4])?);
            let l2_profile_id =
                u32::from_le_bytes(self.database.fixed(self.network, self.columns[5])?);
            let tx = i64::from_le_bytes(self.database.fixed(self.network, self.columns[6])?);
            let rx = i64::from_le_bytes(self.database.fixed(self.network, self.columns[7])?);
            if auto_id < 0 || rx < 0 || tx < 0 {
                return Err(schema_error());
            }
            let application = self.identity(app_index, context)?;
            let user = self.identity(user_index, context)?;
            if !matches!(application, SourceIdentity::Application { .. }) {
                self.stats.unknown_application += 1;
            }
            if !matches!(user, SourceIdentity::UserSid(_)) {
                self.stats.unknown_user += 1;
            }
            let record = SourceRecord {
                generation_key: self.generation.clone(),
                auto_id,
                record_ms,
                confirmed_interval: None,
                application,
                user,
                interface_luid,
                l2_profile_id,
                bytes: Bytes {
                    rx: rx as u64,
                    tx: tx as u64,
                },
            };
            self.stats.scanned_rows += 1;
            if record.record_ms >= self.cutoff_ms {
                self.stats.skipped_cutoff += 1;
            } else if !record.eligible_before(self.cutoff_ms) {
                self.stats.skipped_unknown_interval += 1;
            } else {
                self.stats.eligible_rows += 1;
            }
            context.progress(self.stats.scanned_rows, None);
            records.push(record);
        }
        Ok(records)
    }
    fn identity(&self, index: i32, context: &JobContext) -> JobResult<SourceIdentity> {
        // IdIndex is the ESE primary key in observed SRUM layouts. Use it only after schema
        // validation and verify the actual retrieved key. No global identity cache/all-table load.
        unsafe {
            let code = JetSetCurrentIndexW(self.database.session, self.id_map, None);
            ese(code)?;
            ese(JetMakeKey(
                self.database.session,
                self.id_map,
                Some((&index as *const i32).cast()),
                4,
                JET_bitNewKey,
            ))?;
            let code = JetSeek(self.database.session, self.id_map, JET_bitSeekEQ);
            if code == JET_errRecordNotFound {
                return Ok(SourceIdentity::Unknown);
            }
            ese(code)?;
        }
        context.check_cancelled()?;
        let actual =
            i32::from_le_bytes(self.database.fixed(self.id_map, self.identity_columns[1])?);
        if actual != index {
            return Err(schema_error());
        }
        let kind = self
            .database
            .fixed::<1>(self.id_map, self.identity_columns[0])?[0];
        let Some(blob) = self.database.blob(self.id_map, self.identity_columns[2])? else {
            return Ok(SourceIdentity::Unknown);
        };
        match kind {
            0..=2 => {
                if blob.len() % 2 != 0 {
                    return Ok(SourceIdentity::Unknown);
                }
                let units: Vec<_> = blob
                    .chunks_exact(2)
                    .map(|b| u16::from_le_bytes([b[0], b[1]]))
                    .collect();
                let end = units.iter().position(|&c| c == 0).unwrap_or(units.len());
                if units[end..].iter().any(|&c| c != 0) {
                    return Ok(SourceIdentity::Unknown);
                }
                match String::from_utf16(&units[..end]) {
                    Ok(value) if !value.is_empty() => Ok(SourceIdentity::Application {
                        id_type: kind,
                        value,
                    }),
                    _ => Ok(SourceIdentity::Unknown),
                }
            }
            3 => {
                // SID revision/count provide a bounded structural check; raw SID is historical.
                if blob.len() >= 8
                    && blob[0] == 1
                    && blob[1] <= 15
                    && blob.len() == 8 + usize::from(blob[1]) * 4
                {
                    Ok(SourceIdentity::UserSid(blob))
                } else {
                    Ok(SourceIdentity::Unknown)
                }
            }
            _ => Ok(SourceIdentity::Unknown),
        }
    }
}
impl Drop for SrumReader {
    fn drop(&mut self) {
        unsafe {
            if self.network.0 != 0 {
                let _ = JetCloseTable(self.database.session, self.network);
            }
            if self.id_map.0 != 0 {
                let _ = JetCloseTable(self.database.session, self.id_map);
            }
        }
        // Fields drop in declaration order: database closes before _temporary removes files.
    }
}
pub fn ole_date_ms(value: f64) -> JobResult<i64> {
    // ESE DateTime is an OLE Automation date: days since 1899-12-30. SRUM is modern
    // UTC data; negative OLE fractional-date conventions are outside this supported format.
    if !value.is_finite() || !(25569.0..=2_958_465.0).contains(&value) {
        return Err(schema_error());
    }
    Ok(((value - 25569.0) * 86_400_000.0).round() as i64)
}
struct EseDatabase {
    instance: JET_INSTANCE,
    session: JET_SESID,
    dbid: Option<u32>,
    generation: String,
}
impl EseDatabase {
    fn open_copy(path: &Path, original: Option<&Path>, context: &JobContext) -> JobResult<Self> {
        context.check_cancelled()?;
        let directory = path.parent().ok_or_else(|| {
            error(
                ErrorCode::InvalidArgument,
                "Isolated ESE path has no parent",
            )
        })?;
        let filename = wide(&path.to_string_lossy());
        let mut info = JET_DBINFOMISC::default();
        unsafe {
            ese(JetGetDatabaseFileInfoW(
                filename.as_ptr(),
                (&mut info as *mut JET_DBINFOMISC).cast(),
                size_of::<JET_DBINFOMISC>() as u32,
                JET_DbInfoMisc,
            ))?;
        }
        if info.dbstate != JET_dbstateCleanShutdown && info.dbstate != JET_dbstateDirtyShutdown {
            return Err(schema_error());
        }
        let generation = signature_key(&info.signDb);
        // Database page size is process-global and must be configured BEFORE creating an
        // instance (setting it on an existing instance returns JET_errAlreadyInitialized).
        unsafe {
            ese(JetSetSystemParameterW(
                None,
                None,
                JET_paramDatabasePageSize,
                Some(JET_API_PTR(info.cbPageSize as usize)),
                None,
            ))?;
        }
        let mut database = Self {
            instance: JET_INSTANCE(0),
            session: JET_SESID(0),
            dbid: None,
            generation,
        };
        let name = wide(&format!("NetFacet-Srum-{}", random_id()?));
        unsafe {
            ese(JetCreateInstanceW(
                &mut database.instance,
                Some(name.as_ptr()),
            ))?;
        }
        // System/log/temp paths always point to the private copy, including recovery writes.
        let location = wide(&format!(
            "{}\\",
            directory.to_string_lossy().trim_end_matches('\\')
        ));
        for parameter in [JET_paramSystemPath, JET_paramLogFilePath, JET_paramTempPath] {
            unsafe {
                ese(JetSetSystemParameterW(
                    Some(&mut database.instance),
                    None,
                    parameter,
                    None,
                    Some(location.as_ptr()),
                ))?;
            }
        }
        let base = wide("SRU");
        unsafe {
            ese(JetSetSystemParameterW(
                Some(&mut database.instance),
                None,
                JET_paramBaseName,
                None,
                Some(base.as_ptr()),
            ))?;
            ese(JetSetSystemParameterW(
                Some(&mut database.instance),
                None,
                JET_paramCacheSizeMax,
                Some(JET_API_PTR(4096)),
                None,
            ))?;
        }
        context.check_cancelled()?;
        if info.dbstate == JET_dbstateDirtyShutdown {
            let original = original.ok_or_else(|| {
                error(
                    ErrorCode::InvalidArgument,
                    "Dirty isolated ESE sample needs a verified original-path recovery map",
                )
            })?;
            let mut old = wide(&original.to_string_lossy());
            let mut new = filename.clone();
            let mut map = JET_RSTMAP_W {
                szDatabaseName: PWSTR(old.as_mut_ptr()),
                szNewDatabaseName: PWSTR(new.as_mut_ptr()),
            };
            let restore = JET_RSTINFO_W {
                cbStruct: size_of::<JET_RSTINFO_W>() as u32,
                rgrstmap: &mut map,
                crstmap: 1,
                ..Default::default()
            };
            // A supplied restore map suppresses replay into unmapped original databases. Never use
            // JET_bitReplayMissingMapEntryDB, IgnoreLostLogs, or RecoveryWithoutUndo.
            let restore = JET_RSTINFO_W {
                pfnStatus: Some(recovery_progress),
                ..restore
            };
            let _control = RecoveryControl::new(context.cancellation_flag());
            let code = unsafe { JetInit3W(Some(&mut database.instance), Some(&restore), 0) };
            context.check_cancelled()?;
            if _control.expired() {
                return Err(error(ErrorCode::Busy, "ESE private recovery timed out"));
            }
            ese(code)?;
        } else {
            let off = wide("off");
            unsafe {
                ese(JetSetSystemParameterW(
                    Some(&mut database.instance),
                    None,
                    JET_paramRecovery,
                    None,
                    Some(off.as_ptr()),
                ))?;
                ese(JetInit(Some(&mut database.instance)))?;
            }
        }
        context.check_cancelled()?;
        unsafe {
            ese(JetBeginSessionW(
                database.instance,
                &mut database.session,
                None,
                None,
            ))?;
            ese(JetAttachDatabaseW(
                database.session,
                filename.as_ptr(),
                JET_bitDbReadOnly,
            ))?;
            let mut id = 0;
            ese(JetOpenDatabaseW(
                database.session,
                filename.as_ptr(),
                None,
                &mut id,
                JET_bitDbReadOnly,
            ))?;
            database.dbid = Some(id);
        }
        Ok(database)
    }
    fn table(&self, name: &str) -> JobResult<JET_TABLEID> {
        let mut table = JET_TABLEID(0);
        let code = unsafe {
            JetOpenTableW(
                self.session,
                self.dbid.unwrap(),
                wide(name).as_ptr(),
                None,
                0,
                JET_bitTableReadOnly,
                &mut table,
            )
        };
        if code == JET_errObjectNotFound {
            return Err(schema_error());
        }
        ese(code)?;
        Ok(table)
    }
    fn column(&self, table: JET_TABLEID, name: &str, expected: u32) -> JobResult<u32> {
        let mut definition = JET_COLUMNDEF {
            cbStruct: size_of::<JET_COLUMNDEF>() as u32,
            ..Default::default()
        };
        let code = unsafe {
            JetGetTableColumnInfoW(
                self.session,
                table,
                Some(wide(name).as_ptr()),
                (&mut definition as *mut JET_COLUMNDEF).cast(),
                size_of::<JET_COLUMNDEF>() as u32,
                0,
            )
        };
        if code == JET_errColumnNotFound {
            return Err(schema_error());
        }
        ese(code)?;
        if definition.coltyp != expected {
            return Err(schema_error());
        }
        Ok(definition.columnid)
    }
    fn fixed<const N: usize>(&self, table: JET_TABLEID, column: u32) -> JobResult<[u8; N]> {
        let mut buffer = [0u8; N];
        let mut actual = 0;
        let code = unsafe {
            JetRetrieveColumn(
                self.session,
                table,
                column,
                Some(buffer.as_mut_ptr().cast()),
                N as u32,
                Some(&mut actual),
                0,
                None,
            )
        };
        ese(code)?;
        if code != 0 || actual as usize != N {
            return Err(schema_error());
        }
        Ok(buffer)
    }
    fn blob(&self, table: JET_TABLEID, column: u32) -> JobResult<Option<Vec<u8>>> {
        let mut actual = 0;
        let code = unsafe {
            JetRetrieveColumn(
                self.session,
                table,
                column,
                None,
                0,
                Some(&mut actual),
                0,
                None,
            )
        };
        ese(code)?;
        if code == JET_wrnColumnNull as i32 {
            return Ok(None);
        }
        if actual as usize > MAX_ID_BLOB {
            return Ok(None);
        }
        let mut buffer = vec![0u8; actual as usize];
        let code = unsafe {
            JetRetrieveColumn(
                self.session,
                table,
                column,
                Some(buffer.as_mut_ptr().cast()),
                buffer.len() as u32,
                Some(&mut actual),
                0,
                None,
            )
        };
        ese(code)?;
        if code != 0 || actual as usize != buffer.len() {
            return Err(schema_error());
        }
        Ok(Some(buffer))
    }
}
impl Drop for EseDatabase {
    fn drop(&mut self) {
        unsafe {
            if let Some(id) = self.dbid {
                let _ = JetCloseDatabase(self.session, id, 0);
            }
            if self.session.0 != 0 {
                let _ = JetEndSession(self.session, 0);
            }
            if self.instance.0 != 0 {
                let _ = JetTerm(self.instance);
            }
        }
    }
}
fn signature_key(signature: &JET_SIGNATURE) -> String {
    // Packed SDK structure has no padding. Includes creation time/random/computer identity.
    let bytes = unsafe {
        std::slice::from_raw_parts(
            (signature as *const JET_SIGNATURE).cast::<u8>(),
            size_of::<JET_SIGNATURE>(),
        )
    };
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
thread_local! {
    static RECOVERY_CONTROL: std::cell::RefCell<Option<(std::sync::Arc<std::sync::atomic::AtomicBool>, Instant)>> = const { std::cell::RefCell::new(None) };
}
struct RecoveryControl {
    deadline: Instant,
}
impl RecoveryControl {
    fn new(stop: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Self {
        let deadline = Instant::now() + Duration::from_secs(120);
        RECOVERY_CONTROL.with(|slot| *slot.borrow_mut() = Some((stop, deadline)));
        Self { deadline }
    }
    fn expired(&self) -> bool {
        Instant::now() >= self.deadline
    }
}
impl Drop for RecoveryControl {
    fn drop(&mut self) {
        RECOVERY_CONTROL.with(|slot| *slot.borrow_mut() = None);
    }
}
unsafe extern "system" fn recovery_progress(_: JET_SESID, _: u32, _: u32, _: *const c_void) -> i32 {
    RECOVERY_CONTROL.with(|slot| {
        if slot.borrow().as_ref().is_some_and(|(stop, deadline)| {
            stop.load(std::sync::atomic::Ordering::Acquire) || Instant::now() >= *deadline
        }) {
            JET_errCallbackFailed
        } else {
            0
        }
    })
}
fn system_sru_directory() -> JobResult<PathBuf> {
    let mut buffer = [0u16; 32768];
    let length = unsafe { GetWindowsDirectoryW(Some(&mut buffer)) } as usize;
    if length == 0 || length >= buffer.len() {
        return Err(os_error(windows::core::Error::from_thread()));
    }
    Ok(PathBuf::from(String::from_utf16_lossy(&buffer[..length]))
        .join("System32")
        .join("sru"))
}
fn copy_snapshot_files(source: &Path, target: &Path, context: &JobContext) -> JobResult<()> {
    let mut copied = 0u64;
    let mut count = 0;
    let mut have_database = false;
    let mut buffer = vec![0u8; 65536];
    for entry in fs::read_dir(source).map_err(file_error)? {
        context.check_cancelled()?;
        let entry = entry.map_err(file_error)?;
        if !entry.file_type().map_err(file_error)?.is_file() {
            continue;
        }
        let name = entry.file_name();
        let lower = name.to_string_lossy().to_ascii_lowercase();
        if lower != "srudb.dat"
            && !lower.ends_with(".log")
            && !lower.ends_with(".chk")
            && !lower.ends_with(".jrs")
            && !lower.ends_with(".jfm")
        {
            continue;
        }
        count += 1;
        let size = entry.metadata().map_err(file_error)?.len();
        if count > 1024 || size > MAX_COPY_BYTES - copied {
            return Err(error(
                ErrorCode::RangeTooLarge,
                "SRUM snapshot exceeds copy limits",
            ));
        }
        let mut input = File::open(entry.path()).map_err(file_error)?;
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target.join(&name))
            .map_err(file_error)?;
        loop {
            context.check_cancelled()?;
            let n = input.read(&mut buffer).map_err(file_error)?;
            if n == 0 {
                break;
            }
            copied += n as u64;
            if copied > MAX_COPY_BYTES {
                return Err(error(
                    ErrorCode::RangeTooLarge,
                    "SRUM snapshot exceeds copy limits",
                ));
            }
            output.write_all(&buffer[..n]).map_err(file_error)?;
            context.progress(copied, None);
        }
        output.sync_all().map_err(file_error)?;
        have_database |= lower == "srudb.dat";
    }
    if !have_database {
        return Err(error(
            ErrorCode::SourceUnavailable,
            "SRUM database is absent from snapshot",
        ));
    }
    Ok(())
}

struct ComApartment;
impl ComApartment {
    fn new() -> JobResult<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED)
                .ok()
                .map_err(os_error)?;
        }
        // Security is process-wide. Service startup may already have configured it.
        let result = unsafe {
            CoInitializeSecurity(
                None,
                -1,
                None,
                None,
                RPC_C_AUTHN_LEVEL_PKT_PRIVACY,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
                None,
            )
        };
        if let Err(e) = result {
            if e.code().0 != 0x80010119u32 as i32 {
                unsafe {
                    CoUninitialize();
                }
                return Err(os_error(e));
            }
        }
        Ok(Self)
    }
}
impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}

// windows 0.101 metadata omits vsbackup.h's C++ interface. This is its exact SDK vtable
// prefix through GetSnapshotProperties; ignored slots are pointer-sized, never called.
// SDK slots (IUnknown 0..2): Initialize 5, SetBackupState 6, GatherMetadata 9, FreeMetadata12,
// Prepare14, Abort15, BackupComplete27, SetContext35, Start36, Add37, Do38, Delete39, Get42.
#[repr(C)]
struct BackupVtable {
    unknown: IUnknown_Vtbl,
    unused_3_4: [usize; 2],
    initialize: unsafe extern "system" fn(*mut c_void, *const u16) -> HRESULT,
    state: unsafe extern "system" fn(*mut c_void, bool, bool, VSS_BACKUP_TYPE, bool) -> HRESULT,
    unused_7_8: [usize; 2],
    metadata: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    unused_10_11: [usize; 2],
    free_metadata: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    unused_13: usize,
    prepare: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    abort: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    unused_16_26: [usize; 11],
    complete: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    unused_28_34: [usize; 7],
    context: unsafe extern "system" fn(*mut c_void, i32) -> HRESULT,
    start: unsafe extern "system" fn(*mut c_void, *mut GUID) -> HRESULT,
    add: unsafe extern "system" fn(*mut c_void, *const u16, GUID, *mut GUID) -> HRESULT,
    snapshot: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    delete: unsafe extern "system" fn(
        *mut c_void,
        GUID,
        VSS_OBJECT_TYPE,
        windows::core::BOOL,
        *mut i32,
        *mut GUID,
    ) -> HRESULT,
    unused_40_41: [usize; 2],
    properties: unsafe extern "system" fn(*mut c_void, GUID, *mut VSS_SNAPSHOT_PROP) -> HRESULT,
}
#[link(name = "vssapi")]
unsafe extern "system" {
    fn CreateVssBackupComponentsInternal(backup: *mut *mut c_void) -> HRESULT;
    fn VssFreeSnapshotPropertiesInternal(properties: *mut VSS_SNAPSHOT_PROP);
}
struct VolumeSnapshot {
    raw: *mut c_void,
    set: GUID,
    snapshot: GUID,
    volume_root: PathBuf,
    complete: bool,
    metadata: bool,
}
impl VolumeSnapshot {
    fn vtable(&self) -> &BackupVtable {
        unsafe { &**self.raw.cast::<*const BackupVtable>() }
    }
    fn create(source: &Path, context: &JobContext) -> JobResult<Self> {
        context.check_cancelled()?;
        let mut root = [0u16; 32768];
        let mut volume = [0u16; 64];
        unsafe {
            GetVolumePathNameW(pcw(&wide(&source.to_string_lossy())), &mut root)
                .map_err(os_error)?;
            GetVolumeNameForVolumeMountPointW(pcw(&root), &mut volume).map_err(os_error)?;
        }
        let end = root.iter().position(|&c| c == 0).ok_or_else(schema_error)?;
        let mut snapshot = Self {
            raw: std::ptr::null_mut(),
            set: GUID::zeroed(),
            snapshot: GUID::zeroed(),
            volume_root: PathBuf::from(String::from_utf16_lossy(&root[..end])),
            complete: false,
            metadata: false,
        };
        unsafe {
            CreateVssBackupComponentsInternal(&mut snapshot.raw)
                .ok()
                .map_err(os_error)?;
        }
        if snapshot.raw.is_null() {
            return Err(error(ErrorCode::OsError, "VSS returned a null requester"));
        }
        unsafe {
            (snapshot.vtable().initialize)(snapshot.raw, std::ptr::null())
                .ok()
                .map_err(os_error)?;
            (snapshot.vtable().context)(snapshot.raw, VSS_CTX_BACKUP.0)
                .ok()
                .map_err(os_error)?;
            (snapshot.vtable().state)(snapshot.raw, false, false, VSS_BT_COPY, false)
                .ok()
                .map_err(os_error)?;
        }
        snapshot.run_async(snapshot.vtable().metadata, context)?;
        snapshot.metadata = true;
        unsafe {
            (snapshot.vtable().start)(snapshot.raw, &mut snapshot.set)
                .ok()
                .map_err(os_error)?;
            (snapshot.vtable().add)(
                snapshot.raw,
                volume.as_ptr(),
                GUID::zeroed(),
                &mut snapshot.snapshot,
            )
            .ok()
            .map_err(os_error)?;
        }
        snapshot.run_async(snapshot.vtable().prepare, context)?;
        snapshot.run_async(snapshot.vtable().snapshot, context)?;
        Ok(snapshot)
    }
    fn run_async(
        &self,
        method: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
        context: &JobContext,
    ) -> JobResult<()> {
        let mut raw = std::ptr::null_mut();
        unsafe {
            method(self.raw, &mut raw).ok().map_err(os_error)?;
        }
        if raw.is_null() {
            return Err(error(
                ErrorCode::OsError,
                "VSS returned a null async operation",
            ));
        }
        let operation = unsafe { IVssAsync::from_raw(raw) };
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            if let Err(e) = context.check_cancelled() {
                unsafe {
                    let _ = operation.Cancel();
                }
                return Err(e);
            }
            if Instant::now() >= deadline {
                unsafe {
                    let _ = operation.Cancel();
                }
                return Err(error(ErrorCode::Busy, "VSS operation timed out"));
            }
            unsafe {
                operation.Wait(100).map_err(os_error)?;
            }
            let mut status = HRESULT(0);
            let mut reserved = 0;
            unsafe {
                operation
                    .QueryStatus(&mut status, &mut reserved)
                    .map_err(os_error)?;
            }
            if status == VSS_S_ASYNC_PENDING {
                continue;
            }
            if status == VSS_S_ASYNC_CANCELLED {
                return Err(error(ErrorCode::Cancelled, "VSS operation cancelled"));
            }
            status.ok().map_err(os_error)?;
            if status != VSS_S_ASYNC_FINISHED && status != HRESULT(0) {
                return Err(error(ErrorCode::OsError, "Unexpected VSS async status"));
            }
            return Ok(());
        }
    }
    fn directory(&self, source: &Path) -> JobResult<PathBuf> {
        let mut properties = VSS_SNAPSHOT_PROP::default();
        unsafe {
            (self.vtable().properties)(self.raw, self.snapshot, &mut properties)
                .ok()
                .map_err(os_error)?;
        }
        let result = (|| {
            if properties.m_pwszSnapshotDeviceObject.is_null() {
                return Err(error(ErrorCode::OsError, "VSS snapshot has no device path"));
            }
            let path = unsafe {
                PWSTR(properties.m_pwszSnapshotDeviceObject)
                    .to_string()
                    .map_err(|_| error(ErrorCode::OsError, "VSS returned an invalid device path"))?
            };
            let relative = source
                .strip_prefix(&self.volume_root)
                .map_err(|_| error(ErrorCode::OsError, "SRUM path is outside snapshot volume"))?;
            Ok(PathBuf::from(format!("{}\\", path.trim_end_matches('\\'))).join(relative))
        })();
        unsafe {
            VssFreeSnapshotPropertiesInternal(&mut properties);
        }
        result
    }
    fn complete(mut self, context: &JobContext) -> JobResult<()> {
        self.run_async(self.vtable().complete, context)?;
        self.complete = true;
        self.cleanup()?;
        Ok(())
    }
    fn cleanup(&mut self) -> JobResult<()> {
        if self.raw.is_null() {
            return Ok(());
        }
        let mut failure = None;
        if !self.complete {
            if let Err(e) = unsafe { (self.vtable().abort)(self.raw).ok() } {
                failure = Some(os_error(e));
            }
        }
        if self.set != GUID::zeroed() {
            let mut count = 0;
            let mut remaining = GUID::zeroed();
            match unsafe {
                (self.vtable().delete)(
                    self.raw,
                    self.set,
                    VSS_OBJECT_SNAPSHOT_SET,
                    true.into(),
                    &mut count,
                    &mut remaining,
                )
                .ok()
            } {
                Ok(()) => self.set = GUID::zeroed(),
                Err(e) => {
                    failure.get_or_insert_with(|| os_error(e));
                }
            }
        }
        if self.metadata {
            match unsafe { (self.vtable().free_metadata)(self.raw).ok() } {
                Ok(()) => self.metadata = false,
                Err(e) => {
                    failure.get_or_insert_with(|| os_error(e));
                }
            }
        }
        if let Some(e) = failure {
            Err(e)
        } else {
            Ok(())
        }
    }
}
impl Drop for VolumeSnapshot {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // Error paths cannot report a second error through Drop. Normal completion calls
            // cleanup explicitly and propagates any failure; provider nonpersistent snapshots
            // are additionally auto-released when this requester releases its final reference.
            let _ = self.cleanup();
            unsafe {
                (self.vtable().unknown.Release)(self.raw);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::offset_of;
    #[test]
    fn sdk_vtable_slots_and_ole_epoch() {
        let width = size_of::<usize>();
        for (offset, slot) in [
            (offset_of!(BackupVtable, initialize), 5),
            (offset_of!(BackupVtable, state), 6),
            (offset_of!(BackupVtable, metadata), 9),
            (offset_of!(BackupVtable, free_metadata), 12),
            (offset_of!(BackupVtable, prepare), 14),
            (offset_of!(BackupVtable, abort), 15),
            (offset_of!(BackupVtable, complete), 27),
            (offset_of!(BackupVtable, context), 35),
            (offset_of!(BackupVtable, start), 36),
            (offset_of!(BackupVtable, add), 37),
            (offset_of!(BackupVtable, snapshot), 38),
            (offset_of!(BackupVtable, delete), 39),
            (offset_of!(BackupVtable, properties), 42),
        ] {
            assert_eq!(offset, slot * width);
        }
        assert_eq!(ole_date_ms(25569.0).unwrap(), 0);
        assert_eq!(ole_date_ms(25569.5).unwrap(), 43_200_000);
        assert!(ole_date_ms(f64::NAN).is_err());
    }
    fn create_sample(path: &Path, wrong_schema: bool) {
        let mut database = EseDatabase {
            instance: JET_INSTANCE(0),
            session: JET_SESID(0),
            dbid: None,
            generation: String::new(),
        };
        unsafe {
            ese(JetSetSystemParameterW(
                None,
                None,
                JET_paramDatabasePageSize,
                Some(JET_API_PTR(8192)),
                None,
            ))
            .unwrap();
            ese(JetCreateInstanceW(
                &mut database.instance,
                Some(wide(&format!("NetFacet-fixture-{}", random_id().unwrap())).as_ptr()),
            ))
            .unwrap();
            let directory = wide(&format!("{}\\", path.parent().unwrap().display()));
            for parameter in [JET_paramSystemPath, JET_paramLogFilePath, JET_paramTempPath] {
                ese(JetSetSystemParameterW(
                    Some(&mut database.instance),
                    None,
                    parameter,
                    None,
                    Some(directory.as_ptr()),
                ))
                .unwrap();
            }
            ese(JetSetSystemParameterW(
                Some(&mut database.instance),
                None,
                JET_paramRecovery,
                None,
                Some(wide("off").as_ptr()),
            ))
            .unwrap();
            ese(JetInit(Some(&mut database.instance))).unwrap();
            ese(JetBeginSessionW(
                database.instance,
                &mut database.session,
                None,
                None,
            ))
            .unwrap();
            let mut dbid = 0;
            ese(JetCreateDatabaseW(
                database.session,
                wide(&path.to_string_lossy()).as_ptr(),
                None,
                &mut dbid,
                0,
            ))
            .unwrap();
            database.dbid = Some(dbid);
            let add = |table, name: &str, kind| {
                let definition = JET_COLUMNDEF {
                    cbStruct: size_of::<JET_COLUMNDEF>() as u32,
                    coltyp: kind,
                    ..Default::default()
                };
                let mut column = 0;
                ese(JetAddColumnW(
                    database.session,
                    table,
                    wide(name).as_ptr(),
                    &definition,
                    None,
                    0,
                    Some(&mut column),
                ))
                .unwrap();
                column
            };
            let mut network = JET_TABLEID(0);
            let mut map = JET_TABLEID(0);
            ese(JetCreateTableW(
                database.session,
                dbid,
                wide(NETWORK_TABLE).as_ptr(),
                1,
                100,
                &mut network,
            ))
            .unwrap();
            let mut columns = Vec::new();
            for (name, kind) in [
                ("AutoIncId", JET_coltypLong),
                (
                    "TimeStamp",
                    if wrong_schema {
                        JET_coltypLongLong
                    } else {
                        JET_coltypDateTime
                    },
                ),
                ("AppId", JET_coltypLong),
                ("UserId", JET_coltypLong),
                ("InterfaceLuid", JET_coltypLongLong),
                ("L2ProfileId", JET_coltypLong),
                ("BytesSent", JET_coltypLongLong),
                ("BytesRecvd", JET_coltypLongLong),
            ] {
                columns.push(add(network, name, kind));
            }
            ese(JetCreateTableW(
                database.session,
                dbid,
                wide("SruDbIdMapTable").as_ptr(),
                1,
                100,
                &mut map,
            ))
            .unwrap();
            let id_type = add(map, "IdType", JET_coltypUnsignedByte);
            let id_index = add(map, "IdIndex", JET_coltypLong);
            let id_blob = add(map, "IdBlob", JET_coltypLongBinary);
            ese(JetCreateIndexA(
                database.session,
                map,
                b"primary\0".as_ptr().cast(),
                JET_bitIndexPrimary | JET_bitIndexUnique,
                b"+IdIndex\0\0",
                100,
            ))
            .unwrap();
            let set = |table, column, data: &[u8]| {
                ese(JetSetColumn(
                    database.session,
                    table,
                    column,
                    Some(data.as_ptr().cast()),
                    data.len() as u32,
                    0,
                    None,
                ))
                .unwrap();
            };
            ese(JetBeginTransaction(database.session)).unwrap();
            for (kind, index, blob) in [
                (
                    0u8,
                    1i32,
                    wide("C:\\Apps\\example.exe")
                        .into_iter()
                        .flat_map(u16::to_le_bytes)
                        .collect::<Vec<_>>(),
                ),
                (3u8, 2i32, vec![1, 0, 0, 0, 0, 0, 0, 5]),
            ] {
                ese(JetPrepareUpdate(database.session, map, JET_prepInsert)).unwrap();
                set(map, id_type, &[kind]);
                set(map, id_index, &index.to_le_bytes());
                set(map, id_blob, &blob);
                ese(JetUpdate(database.session, map, None, 0, None)).unwrap();
            }
            for index in 1..=257i32 {
                ese(JetPrepareUpdate(database.session, network, JET_prepInsert)).unwrap();
                let values = [
                    index.to_le_bytes().to_vec(),
                    45000f64.to_le_bytes().to_vec(),
                    1i32.to_le_bytes().to_vec(),
                    2i32.to_le_bytes().to_vec(),
                    123u64.to_le_bytes().to_vec(),
                    77u32.to_le_bytes().to_vec(),
                    10i64.to_le_bytes().to_vec(),
                    20i64.to_le_bytes().to_vec(),
                ];
                for (column, value) in columns.iter().zip(values) {
                    set(network, *column, &value);
                }
                ese(JetUpdate(database.session, network, None, 0, None)).unwrap();
            }
            ese(JetCommitTransaction(database.session, 0)).unwrap();
            ese(JetCloseTable(database.session, network)).unwrap();
            ese(JetCloseTable(database.session, map)).unwrap();
        }
        drop(database);
    }
    #[test]
    fn isolated_system_esent_batches_identity_schema_and_strict_cutoff() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!("srum-test-{}", random_id().unwrap()));
        fs::create_dir(&path).unwrap();
        let directory = TemporaryDirectory(path);
        let good = directory.0.join("good.dat");
        let bad = directory.0.join("bad.dat");
        create_sample(&good, false);
        create_sample(&bad, true);
        let jobs = crate::jobs::JobManager::new(1, 2).unwrap();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        jobs.submit(1,true,netfacet_protocol::JobKind::SrumImport,None,crate::jobs::DisconnectPolicy::Continue,move |ctx| {
            let mut reader=SrumReader::open_isolated_copy(&good,2_000_000_000_000,&ctx)?;
            let first=reader.next_batch(&ctx)?; assert_eq!(first.len(),256);
            assert_eq!(first[0].bytes,Bytes{rx:20,tx:10});
            assert!(matches!(&first[0].application,SourceIdentity::Application{value,..} if value=="C:\\Apps\\example.exe"));
            assert!(matches!(&first[0].user,SourceIdentity::UserSid(_)));
            assert!(first[0].to_store_record(2_000_000_000_000,0,None,None,None).is_none());
            assert_eq!(reader.next_batch(&ctx)?.len(),1); assert!(reader.next_batch(&ctx)?.is_empty());
            assert_eq!(reader.stats.scanned_rows,257); assert_eq!(reader.stats.skipped_unknown_interval,257);
            assert_eq!(reader.stats.eligible_rows,0); assert_eq!(reader.stats.unknown_application,0);
            assert!(reader.stats.skip_reason().unwrap().contains("coverage interval"));
            let generation=first[0].generation_key.clone(); drop(reader);
            let mut again=SrumReader::open_isolated_copy(&good,1,&ctx)?;
            let records=again.next_batch(&ctx)?; assert_eq!(records[0].generation_key,generation);
            assert_eq!(again.stats.skipped_cutoff,256); drop(again);
            assert!(matches!(SrumReader::open_isolated_copy(&bad,2_000_000_000_000,&ctx),Err(e) if e.code==ErrorCode::UnsupportedSrumSchema));
            ctx.cancellation_flag().store(true,std::sync::atomic::Ordering::Release);
            assert!(matches!(SrumReader::open_isolated_copy(&good,2_000_000_000_000,&ctx),Err(e) if e.code==ErrorCode::Cancelled));
            tx.send(()).unwrap(); Ok(None)
        }).unwrap();
        rx.recv_timeout(Duration::from_secs(15))
            .expect("isolated ESE fixture failed");
        drop(jobs);
        drop(directory);
    }
}
