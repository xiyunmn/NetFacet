//! One-shot UAC elevated admin action runner over an authenticated parent-child named pipe
//! using the SAME trusted `netfacet-app.exe`.
//!
//! Strict security & reliability invariants:
//! - Standard-user UI NEVER silently elevates and NEVER bypasses `NetFacetService` authentication.
//! - Zero action/result JSON files in user-writable directories and zero elevated `fs::write` to
//!   arbitrary user-chosen paths (Backup/Restore stream file chunks over the authenticated pipe so
//!   only the unprivileged parent touches user filesystem paths).
//! - Launch context (`--admin-pipe`, `--admin-parent-pid`, `--admin-parent-ctime`, `--admin-nonce`,
//!   `--admin-digest`) cryptographically binds the confirmed `ElevatedCommand` (SHA-256) and exact
//!   parent/child process identities (PID + creation time + canonical exe path + protected path check).
//! - For job-creating admin commands (`DevicesScan`, `SrumImport`, `StorageBackup`, `StorageRestore`),
//!   the elevated helper keeps its `NetFacetService` pipe open until the job reaches a terminal
//!   `JobState`, streams `JobAccepted` + `JobProgress` back to the parent, and forwards `CancelJob`
//!   over its own service connection without dropping the pipe prematurely.
//! - Any pipe break AFTER a mutating request was transmitted yields `UnknownAfterSend` and NEVER replays.

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

use netfacet_protocol::{
    ApiError, JobAccepted, JobState, JobStatus, MAX_ARTIFACT_CHUNK_BYTES, Outcome, Reply, Request,
};
use serde::{Deserialize, Serialize};

use crate::pipe_client::WakeSignal;

pub const UAC_PIPE_PREFIX: &str = r"\\.\pipe\NetFacet-uac-";
const MAX_UAC_FRAME_BYTES: usize = 256 * 1024;

/// High-level parent UI action awaiting UAC confirmation and execution.
#[derive(Debug, Clone, PartialEq)]
pub enum ElevatedAction {
    SingleRequest { request: Request },
    RunJob { request: Request },
    BackupToPath { dest_path: PathBuf },
    RestoreFromPath { src_path: PathBuf },
}

impl ElevatedAction {
    /// Builds the appropriate elevated action for a protocol `Request`, automatically routing
    /// long-running admin jobs (`DevicesScan`, `SrumImport`) to `RunJob`.
    pub fn from_request(request: Request) -> Self {
        if request_starts_admin_job(&request) {
            Self::RunJob { request }
        } else {
            Self::SingleRequest { request }
        }
    }

    pub fn to_wire_command(&self) -> Result<ElevatedCommand, String> {
        match self {
            Self::SingleRequest { request } => {
                let cmd = ElevatedCommand::SingleRequest {
                    request: request.clone(),
                };
                validate_elevated_command(&cmd)?;
                Ok(cmd)
            }
            Self::RunJob { request } => {
                let cmd = ElevatedCommand::RunJob {
                    request: request.clone(),
                };
                validate_elevated_command(&cmd)?;
                Ok(cmd)
            }
            Self::BackupToPath { dest_path } => {
                if dest_path.as_os_str().is_empty() {
                    return Err("备份保存路径不能为空".into());
                }
                Ok(ElevatedCommand::BackupStream)
            }
            Self::RestoreFromPath { src_path } => {
                let meta = std::fs::metadata(src_path)
                    .map_err(|e| format!("待恢复备份文件不可访问（{}）：{e}", src_path.display()))?;
                if !meta.is_file() {
                    return Err(format!("待恢复备份路径不是普通文件：{}", src_path.display()));
                }
                if meta.len() == 0 {
                    return Err("待恢复备份文件为空".into());
                }
                Ok(ElevatedCommand::RestoreStream {
                    total_bytes: meta.len(),
                })
            }
        }
    }
}

/// Wire command transmitted from parent to elevated child after mutual authentication & SHA-256 digest check.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum ElevatedCommand {
    SingleRequest { request: Request },
    RunJob { request: Request },
    BackupStream,
    RestoreStream { total_bytes: u64 },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum ElevatedOutcome {
    Replied(Outcome),
    JobCompleted {
        status: JobStatus,
    },
    BackupStreamCompleted {
        bytes_sent: u64,
    },
    BackupSaved {
        dest_path: PathBuf,
        bytes_written: u64,
    },
    RestoreCompleted {
        job_id: u64,
        state: JobState,
        error: Option<ApiError>,
    },
    /// User clicked "No" / cancelled the Windows UAC consent dialog (Win32 ERROR_CANCELLED = 1223).
    CancelledByUser,
    /// Failure happened BEFORE sending any mutating request over the pipe (safe, no side effects).
    FailedBeforeSend(String),
    /// Pipe broke AFTER a mutating request was transmitted; write result is unknown and MUST NOT be replayed.
    UnknownAfterSend(String),
}

/// Real-time events streamed from an active UAC helper session back to the GPUI UI thread.
#[derive(Debug, Clone)]
pub enum ElevatedUiEvent {
    JobAccepted(JobAccepted),
    JobProgress(JobStatus),
    CancelResult {
        job_id: u64,
        result: Result<(), ApiError>,
    },
    RestoreUploadProgress {
        sent_bytes: u64,
        total_bytes: u64,
    },
    Finished(ElevatedOutcome),
}

/// Immutable startup context passed via CLI args from parent to elevated child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElevatedLaunchContext {
    pub pipe_name: String,
    pub parent_pid: u32,
    pub parent_ctime: u64,
    pub nonce: String,
    pub digest: String,
}

impl ElevatedLaunchContext {
    pub fn format_cli_args(&self) -> String {
        format!(
            "--admin-pipe \"{}\" --admin-parent-pid {} --admin-parent-ctime {} --admin-nonce {} --admin-digest {}",
            self.pipe_name, self.parent_pid, self.parent_ctime, self.nonce, self.digest
        )
    }

    pub fn validate_basic(&self) -> Result<(), String> {
        if !is_valid_uac_pipe_name(&self.pipe_name) {
            return Err("非法提权管道名称".into());
        }
        if self.parent_pid == 0 || self.parent_ctime == 0 {
            return Err("缺少有效的父进程身份绑定信息".into());
        }
        if self.nonce.len() != 64 || !self.nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("提权会话 nonce 格式无效".into());
        }
        if self.digest.len() != 64 || !self.digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("提权命令摘要格式无效".into());
        }
        Ok(())
    }
}

pub fn is_valid_uac_pipe_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(UAC_PIPE_PREFIX) else {
        return false;
    };
    !rest.is_empty()
        && rest.len() <= 96
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Exact mirror of `netfacet-service::dispatch::requires_admin`.
pub fn request_requires_admin(request: &Request) -> bool {
    matches!(
        request,
        Request::RulesUpsert { .. }
            | Request::RulesDelete { .. }
            | Request::RulesPatchApps { .. }
            | Request::FirewallUpsert { .. }
            | Request::FirewallDelete { .. }
            | Request::FirewallSetEnabled { .. }
            | Request::FirewallSetManagement { .. }
            | Request::FirewallDisableAll { .. }
            | Request::FirewallDeleteAll { .. }
            | Request::DevicesScan(_)
            | Request::DevicesUpdate { .. }
            | Request::DevicesRemove { .. }
            | Request::DevicesMerge { .. }
            | Request::SettingsUpdate { .. }
            | Request::SettingsReset { .. }
            | Request::SettingsRetryStorage
            | Request::SrumImport
            | Request::StorageBackup
            | Request::StorageRestoreBegin { .. }
            | Request::StorageRestoreWrite { .. }
            | Request::StorageRestoreCommit { .. }
    )
}

/// Admin requests that spawn a service-side job bound to the caller's pipe (`DisconnectPolicy::Cancel`).
pub fn request_starts_admin_job(request: &Request) -> bool {
    matches!(request, Request::DevicesScan(_) | Request::SrumImport)
}

/// Human-readable Chinese summary shown to the user before triggering UAC elevation.
pub fn describe_elevated_action(action: &ElevatedAction) -> String {
    match action {
        ElevatedAction::BackupToPath { dest_path } => {
            format!("备份 NetFacet 数据库至 {}", dest_path.display())
        }
        ElevatedAction::RestoreFromPath { src_path } => {
            format!("从 {} 恢复 NetFacet 数据库", src_path.display())
        }
        ElevatedAction::RunJob { request } | ElevatedAction::SingleRequest { request } => {
            match request {
                Request::RulesUpsert { .. } => "保存应用统计规则".into(),
                Request::RulesDelete { .. } => "删除应用统计规则".into(),
                Request::RulesPatchApps { .. } => "批量更新应用规则".into(),
                Request::FirewallUpsert { .. } => "保存 NetFacet 防火墙规则".into(),
                Request::FirewallDelete { .. } => "删除 NetFacet 防火墙规则".into(),
                Request::FirewallSetEnabled { enabled, .. } => {
                    if *enabled {
                        "启用防火墙规则".into()
                    } else {
                        "停用防火墙规则".into()
                    }
                }
                Request::FirewallSetManagement { enabled, .. } => {
                    if *enabled {
                        "开启 NetFacet 防火墙规则管理".into()
                    } else {
                        "停止 NetFacet 防火墙规则管理".into()
                    }
                }
                Request::FirewallDisableAll { .. } => "停用全部 NetFacet 防火墙规则".into(),
                Request::FirewallDeleteAll { .. } => "删除全部 NetFacet 防火墙规则".into(),
                Request::DevicesScan(_) => "执行局域网设备扫描".into(),
                Request::DevicesUpdate { .. } => "更新局域网设备名称/关注状态".into(),
                Request::DevicesRemove { .. } => "移除局域网设备历史记录".into(),
                Request::DevicesMerge { .. } => "合并局域网设备记录".into(),
                Request::SettingsUpdate { .. } => "保存服务端采集/存储/限额/发现/通知设置".into(),
                Request::SettingsReset { .. } => "恢复服务端设置默认值".into(),
                Request::SettingsRetryStorage => "重试服务端存储初始化".into(),
                Request::SrumImport => "执行 Windows SRUM 历史数据导入".into(),
                _ => "执行管理员管理操作".into(),
            }
        }
    }
}

pub fn validate_elevated_command(cmd: &ElevatedCommand) -> Result<(), String> {
    match cmd {
        ElevatedCommand::SingleRequest { request } => {
            if !request_requires_admin(request) {
                return Err("拒绝执行：该请求不属于受控管理员写操作".into());
            }
            if request_starts_admin_job(request)
                || matches!(
                    request,
                    Request::StorageBackup
                        | Request::StorageRestoreBegin { .. }
                        | Request::StorageRestoreWrite { .. }
                        | Request::StorageRestoreCommit { .. }
                )
            {
                return Err("拒绝执行：后台任务与备份恢复必须使用受控流式会话执行，禁止以单次请求退出".into());
            }
            Ok(())
        }
        ElevatedCommand::RunJob { request } => {
            if !request_starts_admin_job(request) {
                return Err("拒绝执行：RunJob 仅允许用于受控管理员后台任务（扫描/SRUM）".into());
            }
            Ok(())
        }
        ElevatedCommand::BackupStream => Ok(()),
        ElevatedCommand::RestoreStream { total_bytes } => {
            if *total_bytes == 0 {
                return Err("待恢复备份文件大小不能为 0".into());
            }
            Ok(())
        }
    }
}

// --- Pure-Rust FIPS 180-4 SHA-256 + Constant-Time Compare + OS CSPRNG ---

pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex_encode(&sha256_bytes(data))
}

pub fn ct_eq_str(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(windows)]
fn generate_random_hex(byte_len: usize) -> Result<String, String> {
    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptGenRandom(
            h_algorithm: *mut std::ffi::c_void,
            pb_buffer: *mut u8,
            cb_buffer: u32,
            dw_flags: u32,
        ) -> i32;
    }
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
    let mut buf = vec![0u8; byte_len];
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            buf.as_mut_ptr(),
            buf.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        return Err(format!("生成安全随机数失败（NTSTATUS 0x{:08x}）", status as u32));
    }
    Ok(hex_encode(&buf))
}

#[cfg(not(windows))]
fn generate_random_hex(byte_len: usize) -> Result<String, String> {
    let _ = byte_len;
    Err("UAC 提权仅支持 Windows 平台".into())
}

// --- Internal Authenticated Parent-Child Pipe Wire Protocol ---

#[derive(Debug, Clone, Serialize, Deserialize)]
enum ParentToChild {
    Execute { command_json: Vec<u8> },
    CancelJob { job_id: u64 },
    RestoreChunk { offset: u64, data: Vec<u8>, eof: bool },
    Abort,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum ChildToParent {
    Hello { nonce: String, child_pid: u32 },
    JobAccepted(JobAccepted),
    JobProgress(JobStatus),
    CancelResult {
        job_id: u64,
        result: Result<(), ApiError>,
    },
    BackupChunk {
        data: Vec<u8>,
        eof: bool,
    },
    ReadyForRestoreChunks,
    RestoreProgress {
        sent_bytes: u64,
        total_bytes: u64,
    },
    Finished(ElevatedOutcome),
}

/// Active handle held by `NetFacetApp` while a UAC elevated helper session is running.
pub struct ElevatedSessionHandle {
    events: Arc<Mutex<VecDeque<ElevatedUiEvent>>>,
    cancel_queue: Arc<Mutex<VecDeque<u64>>>,
    abort_flag: Arc<AtomicBool>,
    #[cfg(windows)]
    ctrl_event: Option<Arc<crate::pipe_client::win_pipe::Handle>>,
    worker: Option<JoinHandle<()>>,
}

impl ElevatedSessionHandle {
    /// Sends a cancel request for `job_id` directly to the active elevated helper over the
    /// authenticated parent-child pipe (never launches a second UAC prompt).
    pub fn cancel_job(&self, job_id: u64) {
        self.cancel_queue.lock().unwrap().push_back(job_id);
        #[cfg(windows)]
        if let Some(ev) = &self.ctrl_event {
            crate::pipe_client::win_pipe::signal_event(ev.0);
        }
    }

    pub fn drain_events(&self) -> Vec<ElevatedUiEvent> {
        self.events.lock().unwrap().drain(..).collect()
    }

    pub fn abort(&self) {
        self.abort_flag.store(true, Ordering::Release);
        #[cfg(windows)]
        if let Some(ev) = &self.ctrl_event {
            crate::pipe_client::win_pipe::signal_event(ev.0);
        }
    }

    /// Creates a deterministic in-memory elevated session handle for headless UI tests.
    pub fn controllable(
        wake_ui: Arc<WakeSignal>,
    ) -> (Self, ElevatedSessionTestDriver) {
        let events = Arc::new(Mutex::new(VecDeque::with_capacity(16)));
        let cancel_queue = Arc::new(Mutex::new(VecDeque::with_capacity(8)));
        let abort_flag = Arc::new(AtomicBool::new(false));
        let handle = Self {
            events: Arc::clone(&events),
            cancel_queue: Arc::clone(&cancel_queue),
            abort_flag: Arc::clone(&abort_flag),
            #[cfg(windows)]
            ctrl_event: None,
            worker: None,
        };
        let driver = ElevatedSessionTestDriver {
            events,
            cancel_queue,
            abort_flag,
            wake_ui,
        };
        (handle, driver)
    }
}

impl Drop for ElevatedSessionHandle {
    fn drop(&mut self) {
        self.abort();
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

pub struct ElevatedSessionTestDriver {
    events: Arc<Mutex<VecDeque<ElevatedUiEvent>>>,
    cancel_queue: Arc<Mutex<VecDeque<u64>>>,
    abort_flag: Arc<AtomicBool>,
    wake_ui: Arc<WakeSignal>,
}

impl ElevatedSessionTestDriver {
    pub fn push_event(&self, ev: ElevatedUiEvent) {
        self.events.lock().unwrap().push_back(ev);
        self.wake_ui.notify();
    }

    pub fn drain_cancel_requests(&self) -> Vec<u64> {
        self.cancel_queue.lock().unwrap().drain(..).collect()
    }

    pub fn is_aborted(&self) -> bool {
        self.abort_flag.load(Ordering::Acquire)
    }
}

fn emit_ui_event(
    events: &Arc<Mutex<VecDeque<ElevatedUiEvent>>>,
    wake_ui: &Arc<WakeSignal>,
    ev: ElevatedUiEvent,
) {
    events.lock().unwrap().push_back(ev);
    wake_ui.notify();
}

/// Starts a real one-shot UAC elevated session over an authenticated parent-child named pipe.
/// Returns immediately with an `ElevatedSessionHandle` that streams events via `wake_ui`.
pub fn start_uac_elevated_session(
    action: ElevatedAction,
    wake_ui: Arc<WakeSignal>,
) -> ElevatedSessionHandle {
    let events = Arc::new(Mutex::new(VecDeque::with_capacity(16)));
    let cancel_queue = Arc::new(Mutex::new(VecDeque::with_capacity(8)));
    let abort_flag = Arc::new(AtomicBool::new(false));

    #[cfg(not(windows))]
    {
        emit_ui_event(
            &events,
            &wake_ui,
            ElevatedUiEvent::Finished(ElevatedOutcome::FailedBeforeSend(
                "UAC 提权仅支持 Windows 平台".into(),
            )),
        );
        ElevatedSessionHandle {
            events,
            cancel_queue,
            abort_flag,
            worker: None,
        }
    }

    #[cfg(windows)]
    {
        let ctrl_event = match crate::pipe_client::win_pipe::create_manual_event(false) {
            Ok(ev) => Arc::new(ev),
            Err(e) => {
                emit_ui_event(
                    &events,
                    &wake_ui,
                    ElevatedUiEvent::Finished(ElevatedOutcome::FailedBeforeSend(format!(
                        "创建 UAC 会话控制事件失败：{e}"
                    ))),
                );
                return ElevatedSessionHandle {
                    events,
                    cancel_queue,
                    abort_flag,
                    ctrl_event: None,
                    worker: None,
                };
            }
        };
        let events_bg = Arc::clone(&events);
        let cancel_bg = Arc::clone(&cancel_queue);
        let abort_bg = Arc::clone(&abort_flag);
        let ctrl_bg = Arc::clone(&ctrl_event);
        let wake_bg = Arc::clone(&wake_ui);

        let worker = std::thread::Builder::new()
            .name("netfacet-uac-host".into())
            .spawn(move || {
                win_uac::run_parent_uac_session(
                    action,
                    events_bg,
                    cancel_bg,
                    abort_bg,
                    ctrl_bg,
                    wake_bg,
                );
            })
            .ok();

        ElevatedSessionHandle {
            events,
            cancel_queue,
            abort_flag,
            ctrl_event: Some(ctrl_event),
            worker,
        }
    }
}

/// Entry point executed inside the elevated child (`netfacet-app.exe --admin-pipe ...`).
pub fn run_elevated_cli(ctx: &ElevatedLaunchContext) -> i32 {
    if ctx.validate_basic().is_err() {
        return 2;
    }
    #[cfg(not(windows))]
    {
        3
    }
    #[cfg(windows)]
    {
        win_uac::run_elevated_child_production(ctx)
    }
}

/// Opens Windows Explorer highlighting `exe_path` (`/select,"<path>"`).
pub fn open_file_location(exe_path: &str) -> Result<(), String> {
    let display = netfacet_view_logic::format::clean_display_path(exe_path);
    let p = Path::new(&display);
    if !p.exists() {
        return Err(format!("文件不存在，无法打开位置：{}", p.display()));
    }
    #[cfg(windows)]
    {
        let arg = format!("/select,\"{}\"", p.display());
        std::process::Command::new("explorer.exe")
            .arg(arg)
            .spawn()
            .map_err(|e| format!("启动资源管理器失败：{e}"))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        Err("打开文件位置仅支持 Windows 平台".into())
    }
}

#[cfg(windows)]
mod win_uac {
    use super::*;
    use std::{
        io::{self, Read as _, Write as _},
        time::Instant,
    };
    use windows::{
        Win32::{
            Foundation::*,
            Security::{Authorization::*, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES},
            Storage::FileSystem::*,
            System::{IO::*, Pipes::*, Threading::*},
            UI::{
                Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW},
                WindowsAndMessaging::SW_HIDE,
            },
        },
        core::PCWSTR,
    };

    use crate::pipe_client::win_pipe::{
        ElevatedServicePipe, Handle, SecurityDescriptor, create_manual_event,
        current_user_sid_string, final_path, io_error, is_event_signaled, pcw, process_path,
        process_times, protected_path, read_exact_until, same_path, wide, write_frame_until,
    };
    #[cfg(test)]
    use crate::pipe_client::win_pipe::signal_event;

    pub(super) trait ElevatedServiceBackend {
        fn send_and_recv(
            &mut self,
            req: Request,
            timeout: Duration,
        ) -> Result<Outcome, (bool, String)>;
    }

    impl ElevatedServiceBackend for ElevatedServicePipe {
        fn send_and_recv(
            &mut self,
            req: Request,
            timeout: Duration,
        ) -> Result<Outcome, (bool, String)> {
            ElevatedServicePipe::send_and_recv(self, req, timeout)
        }
    }

    fn encode_uac_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>, String> {
        let payload = serde_json::to_vec(msg).map_err(|e| format!("序列化 UAC 帧失败：{e}"))?;
        if payload.is_empty() || payload.len() > MAX_UAC_FRAME_BYTES {
            return Err("UAC 帧长度超出限制".into());
        }
        let mut frame = Vec::with_capacity(4 + payload.len());
        frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        frame.extend_from_slice(&payload);
        Ok(frame)
    }

    fn send_uac_msg<T: Serialize>(
        pipe: HANDLE,
        msg: &T,
        timeout: Duration,
        stop_ev: HANDLE,
    ) -> io::Result<()> {
        let frame = encode_uac_frame(msg).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        write_frame_until(pipe, &frame, Instant::now() + timeout, stop_ev)
    }

    fn read_uac_msg<T: for<'de> Deserialize<'de>>(
        pipe: HANDLE,
        read_ev: HANDLE,
        stop_ev: HANDLE,
        timeout: Duration,
    ) -> io::Result<T> {
        let deadline = Instant::now() + timeout;
        let mut header = [0u8; 4];
        read_exact_until(pipe, &mut header, deadline, read_ev, stop_ev)?;
        let len = u32::from_le_bytes(header) as usize;
        if len == 0 || len > MAX_UAC_FRAME_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "UAC 管道消息长度非法",
            ));
        }
        let mut body = vec![0u8; len];
        read_exact_until(pipe, &mut body, deadline, read_ev, stop_ev)?;
        serde_json::from_slice(&body)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("解析 UAC 消息失败：{e}")))
    }

    /// Reads the next message from `pipe` while ALSO waking immediately on `ctrl_ev` (e.g. UI cancel)
    /// or `timeout`. Safely cancels & harvests any pending overlapped ReadFile before returning.
    fn poll_uac_msg_or_ctrl<T: for<'de> Deserialize<'de>>(
        pipe: HANDLE,
        read_ev: HANDLE,
        ctrl_ev: HANDLE,
        stop_ev: HANDLE,
        timeout: Duration,
    ) -> io::Result<Option<T>> {
        if is_event_signaled(stop_ev) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
        }
        if is_event_signaled(ctrl_ev) {
            return Ok(None);
        }
        unsafe {
            let _ = ResetEvent(read_ev);
        }
        let mut first = [0u8; 1];
        let mut ov = OVERLAPPED {
            hEvent: read_ev,
            ..Default::default()
        };
        let mut n = 0u32;
        let pending = match unsafe { ReadFile(pipe, Some(&mut first), Some(&mut n), Some(&mut ov)) }
        {
            Ok(()) => false,
            Err(e) if (e.code().0 & 0xffff) as u32 == ERROR_IO_PENDING.0 => true,
            Err(e) => return Err(io_error(e)),
        };
        if pending {
            let handles = [stop_ev, ctrl_ev, read_ev];
            let wait_ms = timeout.as_millis().min(u32::MAX as u128) as u32;
            let wait = unsafe { WaitForMultipleObjects(&handles, false, wait_ms) };
            match finish_uac_poll_read(pipe, &mut ov, wait)? {
                Some(got) => n = got,
                None => return Ok(None),
            }
        }
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut header = [first[0], 0, 0, 0];
        read_exact_until(pipe, &mut header[1..], deadline, read_ev, stop_ev)?;
        let len = u32::from_le_bytes(header) as usize;
        if len == 0 || len > MAX_UAC_FRAME_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "UAC 管道消息长度非法",
            ));
        }
        let mut body = vec![0u8; len];
        read_exact_until(pipe, &mut body, deadline, read_ev, stop_ev)?;
        let msg = serde_json::from_slice(&body)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("解析 UAC 消息失败：{e}")))?;
        Ok(Some(msg))
    }

    fn finish_uac_poll_read(pipe: HANDLE, ov: &mut OVERLAPPED, wait: WAIT_EVENT) -> io::Result<Option<u32>> {
        let mut got = 0;
        if wait == WAIT_EVENT(WAIT_OBJECT_0.0 + 2) {
            unsafe { GetOverlappedResult(pipe, ov, &mut got, true) }.map_err(io_error)?;
            return Ok(Some(got));
        }
        let wait_error = windows::core::Error::from_thread();
        let completed = unsafe {
            let _ = CancelIoEx(pipe, Some(ov));
            GetOverlappedResult(pipe, ov, &mut got, true)
        };
        if wait == WAIT_OBJECT_0 {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
        }
        if wait == WAIT_EVENT(WAIT_OBJECT_0.0 + 1) || wait == WAIT_TIMEOUT {
            return match completed {
                // Control/timeout can win the wait after the kernel already consumed a byte.
                // Preserve that byte and finish this frame before handling control.
                Ok(()) => Ok(Some(got)),
                Err(error) if (error.code().0 & 0xffff) as u32 == ERROR_OPERATION_ABORTED.0 && got == 0 => Ok(None),
                Err(error) => Err(io_error(error)),
            };
        }
        Err(io_error(wait_error))
    }

    pub(super) fn create_authenticated_uac_pipe(pipe_name: &str) -> Result<Handle, String> {
        let user_sid = current_user_sid_string()
            .map_err(|e| format!("获取当前用户 SID 失败：{e}"))?;
        // Restrict pipe strictly to SYSTEM, Built-in Administrators (for UAC elevated token), and current user.
        let sddl = format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{user_sid})");
        let sddl_w = wide(&sddl);
        let mut raw_sd = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                pcw(&sddl_w),
                SDDL_REVISION_1,
                &mut raw_sd,
                None,
            )
            .map_err(|e| format!("构建 UAC 管道安全描述符失败：{e}"))?;
        }
        let _sd_guard = SecurityDescriptor(raw_sd);
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: raw_sd.0,
            bInheritHandle: FALSE,
        };
        let name_w = wide(pipe_name);
        let h = unsafe {
            CreateNamedPipeW(
                pcw(&name_w),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                128 * 1024,
                128 * 1024,
                0,
                Some(&sa),
            )
        };
        if h.is_invalid() {
            let err = windows::core::Error::from_thread();
            return Err(format!("创建一次性 UAC 鉴权管道失败：{err}"));
        }
        Ok(Handle(h))
    }

    enum LaunchError {
        Cancelled,
        Os(String),
    }

    fn launch_elevated_process(exe: &Path, params: &str) -> Result<Handle, LaunchError> {
        let verb = wide("runas");
        let file = wide(&exe.to_string_lossy());
        let args = wide(params);
        let mut sei = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(args.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        if let Err(err) = unsafe { ShellExecuteExW(&mut sei) } {
            let code = (err.code().0 & 0xffff) as u32;
            if code == ERROR_CANCELLED.0 {
                return Err(LaunchError::Cancelled);
            }
            return Err(LaunchError::Os(format!(
                "启动 UAC 管理员提权失败（Win32 错误 {code}）"
            )));
        }
        if sei.hProcess.is_invalid() || sei.hProcess.0.is_null() {
            return Err(LaunchError::Os("未获得提权子进程句柄".into()));
        }
        Ok(Handle(sei.hProcess))
    }

    fn wait_pipe_connect(
        pipe: HANDLE,
        child_proc: Option<HANDLE>,
        stop_ev: HANDLE,
        timeout: Duration,
    ) -> Result<(), String> {
        let conn_ev = create_manual_event(false).map_err(|e| format!("创建连接事件失败：{e}"))?;
        let mut ov = OVERLAPPED {
            hEvent: conn_ev.0,
            ..Default::default()
        };
        match unsafe { ConnectNamedPipe(pipe, Some(&mut ov)) } {
            Ok(()) => Ok(()),
            Err(e) if (e.code().0 & 0xffff) as u32 == ERROR_PIPE_CONNECTED.0 => Ok(()),
            Err(e) if (e.code().0 & 0xffff) as u32 == ERROR_IO_PENDING.0 => {
                let wait_ms = timeout.as_millis().min(u32::MAX as u128) as u32;
                let wait = if let Some(ch) = child_proc {
                    let handles = [stop_ev, ch, conn_ev.0];
                    unsafe { WaitForMultipleObjects(&handles, false, wait_ms) }
                } else {
                    let handles = [stop_ev, conn_ev.0];
                    unsafe { WaitForMultipleObjects(&handles, false, wait_ms) }
                };
                let conn_idx = if child_proc.is_some() { 2 } else { 1 };
                if wait == WAIT_EVENT(WAIT_OBJECT_0.0 + conn_idx) {
                    let mut dummy = 0u32;
                    unsafe { GetOverlappedResult(pipe, &ov, &mut dummy, true) }
                        .map_err(|e| format!("等待提权子进程连接失败：{e}"))?;
                    Ok(())
                } else {
                    let mut dummy = 0u32;
                    unsafe {
                        let _ = CancelIoEx(pipe, Some(&ov));
                        let _ = GetOverlappedResult(pipe, &ov, &mut dummy, true);
                    }
                    if wait == WAIT_OBJECT_0 {
                        Err("提权会话已中止".into())
                    } else if child_proc.is_some() && wait == WAIT_EVENT(WAIT_OBJECT_0.0 + 1) {
                        Err("提权子进程在建立鉴权管道前已退出（可能未通过可信路径/身份校验）".into())
                    } else {
                        Err("等待提权子进程建立鉴权管道超时".into())
                    }
                }
            }
            Err(e) => Err(format!("ConnectNamedPipe 失败：{e}")),
        }
    }

    pub(super) fn run_parent_uac_session(
        action: ElevatedAction,
        events: Arc<Mutex<VecDeque<ElevatedUiEvent>>>,
        cancel_queue: Arc<Mutex<VecDeque<u64>>>,
        abort_flag: Arc<AtomicBool>,
        ctrl_ev: Arc<Handle>,
        wake_ui: Arc<WakeSignal>,
    ) {
        let cmd = match action.to_wire_command() {
            Ok(c) => c,
            Err(err) => {
                emit_ui_event(
                    &events,
                    &wake_ui,
                    ElevatedUiEvent::Finished(ElevatedOutcome::FailedBeforeSend(err)),
                );
                return;
            }
        };
        let command_json = match serde_json::to_vec(&cmd) {
            Ok(b) => b,
            Err(e) => {
                emit_ui_event(
                    &events,
                    &wake_ui,
                    ElevatedUiEvent::Finished(ElevatedOutcome::FailedBeforeSend(format!(
                        "序列化管理命令失败：{e}"
                    ))),
                );
                return;
            }
        };
        let digest = sha256_hex(&command_json);

        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                emit_ui_event(
                    &events,
                    &wake_ui,
                    ElevatedUiEvent::Finished(ElevatedOutcome::FailedBeforeSend(format!(
                        "无法获取当前可执行文件路径：{e}"
                    ))),
                );
                return;
            }
        };
        let parent_exe_final = match final_path(&exe) {
            Ok(p) => p,
            Err(e) => {
                emit_ui_event(
                    &events,
                    &wake_ui,
                    ElevatedUiEvent::Finished(ElevatedOutcome::FailedBeforeSend(format!(
                        "无法解析当前可执行文件规范路径：{e}"
                    ))),
                );
                return;
            }
        };
        let parent_pid = std::process::id();
        let parent_ctime = match process_times(unsafe { GetCurrentProcess() }) {
            Ok((start, _)) => start as u64,
            Err(e) => {
                emit_ui_event(
                    &events,
                    &wake_ui,
                    ElevatedUiEvent::Finished(ElevatedOutcome::FailedBeforeSend(format!(
                        "无法获取父进程创建时间：{e}"
                    ))),
                );
                return;
            }
        };
        let pipe_tag = match generate_random_hex(12) {
            Ok(h) => h,
            Err(e) => {
                emit_ui_event(
                    &events,
                    &wake_ui,
                    ElevatedUiEvent::Finished(ElevatedOutcome::FailedBeforeSend(e)),
                );
                return;
            }
        };
        let nonce = match generate_random_hex(32) {
            Ok(h) => h,
            Err(e) => {
                emit_ui_event(
                    &events,
                    &wake_ui,
                    ElevatedUiEvent::Finished(ElevatedOutcome::FailedBeforeSend(e)),
                );
                return;
            }
        };
        let pipe_name = format!("{UAC_PIPE_PREFIX}{parent_pid}-{pipe_tag}");
        let pipe = match create_authenticated_uac_pipe(&pipe_name) {
            Ok(p) => p,
            Err(e) => {
                emit_ui_event(
                    &events,
                    &wake_ui,
                    ElevatedUiEvent::Finished(ElevatedOutcome::FailedBeforeSend(e)),
                );
                return;
            }
        };

        let ctx = ElevatedLaunchContext {
            pipe_name,
            parent_pid,
            parent_ctime,
            nonce: nonce.clone(),
            digest,
        };
        let params = ctx.format_cli_args();

        let child_proc = match launch_elevated_process(&exe, &params) {
            Ok(h) => h,
            Err(LaunchError::Cancelled) => {
                emit_ui_event(
                    &events,
                    &wake_ui,
                    ElevatedUiEvent::Finished(ElevatedOutcome::CancelledByUser),
                );
                return;
            }
            Err(LaunchError::Os(msg)) => {
                emit_ui_event(
                    &events,
                    &wake_ui,
                    ElevatedUiEvent::Finished(ElevatedOutcome::FailedBeforeSend(msg)),
                );
                return;
            }
        };

        let expected_child_pid = unsafe { GetProcessId(child_proc.0) };
        let expected_child_ctime = match process_times(child_proc.0) {
            Ok((start, _)) => start as u64,
            Err(e) => {
                emit_ui_event(
                    &events,
                    &wake_ui,
                    ElevatedUiEvent::Finished(ElevatedOutcome::FailedBeforeSend(format!(
                        "无法获取提权子进程创建时间：{e}"
                    ))),
                );
                return;
            }
        };

        let stop_ev = match create_manual_event(false) {
            Ok(ev) => ev,
            Err(e) => {
                emit_ui_event(
                    &events,
                    &wake_ui,
                    ElevatedUiEvent::Finished(ElevatedOutcome::FailedBeforeSend(format!(
                        "创建停止事件失败：{e}"
                    ))),
                );
                return;
            }
        };

        if let Err(err) = wait_pipe_connect(
            pipe.0,
            Some(child_proc.0),
            stop_ev.0,
            Duration::from_secs(15),
        ) {
            emit_ui_event(
                &events,
                &wake_ui,
                ElevatedUiEvent::Finished(ElevatedOutcome::FailedBeforeSend(err)),
            );
            return;
        }

        let outcome = run_parent_protocol_over_connected_pipe(
            pipe.0,
            expected_child_pid,
            expected_child_ctime,
            &parent_exe_final,
            &nonce,
            command_json,
            &action,
            &events,
            &cancel_queue,
            &abort_flag,
            ctrl_ev.0,
            stop_ev.0,
            &wake_ui,
        );
        emit_ui_event(&events, &wake_ui, ElevatedUiEvent::Finished(outcome));

        unsafe {
            let _ = WaitForSingleObject(child_proc.0, 5_000);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_parent_protocol_over_connected_pipe(
        pipe: HANDLE,
        expected_child_pid: u32,
        expected_child_ctime: u64,
        expected_exe_final: &Path,
        expected_nonce: &str,
        command_json: Vec<u8>,
        action: &ElevatedAction,
        events: &Arc<Mutex<VecDeque<ElevatedUiEvent>>>,
        cancel_queue: &Arc<Mutex<VecDeque<u64>>>,
        abort_flag: &Arc<AtomicBool>,
        ctrl_ev: HANDLE,
        stop_ev: HANDLE,
        wake_ui: &Arc<WakeSignal>,
    ) -> ElevatedOutcome {
        // 1. Kernel-level client PID + creation time + exact image path check BEFORE accepting Hello.
        let mut client_pid = 0u32;
        if let Err(e) = unsafe { GetNamedPipeClientProcessId(pipe, &mut client_pid) } {
            return ElevatedOutcome::FailedBeforeSend(format!("校验提权子进程 PID 失败：{e}"));
        }
        if client_pid == 0 || client_pid != expected_child_pid {
            return ElevatedOutcome::FailedBeforeSend(format!(
                "拒绝未授权管道连接：客户端 PID {client_pid} 与已启动提权子进程 {expected_child_pid} 不匹配"
            ));
        }
        let child_check = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, client_pid) } {
            Ok(h) => Handle(h),
            Err(e) => {
                return ElevatedOutcome::FailedBeforeSend(format!(
                    "无法查询已连接提权子进程身份：{e}"
                ));
            }
        };
        let child_times = match process_times(child_check.0) {
            Ok(t) => t,
            Err(e) => {
                return ElevatedOutcome::FailedBeforeSend(format!(
                    "无法读取提权子进程创建时间：{e}"
                ));
            }
        };
        if (child_times.0 as u64) != expected_child_ctime || child_times.1.is_some() {
            return ElevatedOutcome::FailedBeforeSend(
                "拒绝连接：提权子进程创建时间不匹配或已退出".into(),
            );
        }
        let child_img_final = match process_path(child_check.0).and_then(|p| final_path(&p)) {
            Ok(p) => p,
            Err(e) => {
                return ElevatedOutcome::FailedBeforeSend(format!(
                    "无法校验提权子进程映像路径：{e}"
                ));
            }
        };
        if !same_path(&child_img_final, expected_exe_final) {
            return ElevatedOutcome::FailedBeforeSend(
                "拒绝连接：提权子进程映像路径与当前程序不一致".into(),
            );
        }

        let read_ev = match create_manual_event(false) {
            Ok(ev) => ev,
            Err(e) => return ElevatedOutcome::FailedBeforeSend(format!("创建读事件失败：{e}")),
        };

        // 2. Authenticate child Hello nonce.
        match read_uac_msg::<ChildToParent>(pipe, read_ev.0, stop_ev, Duration::from_secs(10)) {
            Ok(ChildToParent::Hello { nonce, child_pid })
                if ct_eq_str(&nonce, expected_nonce) && child_pid == expected_child_pid => {}
            Ok(_) => {
                return ElevatedOutcome::FailedBeforeSend(
                    "提权子进程握手 nonce 或 PID 校验失败，已中止发送命令".into(),
                );
            }
            Err(e) => {
                return ElevatedOutcome::FailedBeforeSend(format!(
                    "读取提权子进程握手失败：{e}"
                ));
            }
        }

        // 3. Transmit bound command JSON once. From here on, pipe failure is UnknownAfterSend!
        if let Err(e) = send_uac_msg(
            pipe,
            &ParentToChild::Execute { command_json },
            Duration::from_secs(10),
            stop_ev,
        ) {
            return ElevatedOutcome::FailedBeforeSend(format!("发送管理命令至提权子进程失败：{e}"));
        }

        // Unprivileged parent-owned backup temp file (elevated child NEVER writes user paths!).
        struct ParentBackupWriter {
            dest_path: PathBuf,
            tmp_path: PathBuf,
            file: Option<std::fs::File>,
            written: u64,
            finalized: bool,
        }
        let mut backup_writer = match action {
            ElevatedAction::BackupToPath { dest_path } => Some(ParentBackupWriter {
                dest_path: dest_path.clone(),
                tmp_path: dest_path.with_extension("netfacet.part"),
                file: None,
                written: 0,
                finalized: false,
            }),
            _ => None,
        };

        // 4. Stream progress/chunks/cancel until terminal `Finished`.
        loop {
            if abort_flag.load(Ordering::Acquire) {
                let _ = send_uac_msg(pipe, &ParentToChild::Abort, Duration::from_secs(2), stop_ev);
                if let Some(bw) = backup_writer.as_mut() {
                    bw.file = None;
                    let _ = std::fs::remove_file(&bw.tmp_path);
                }
                return ElevatedOutcome::UnknownAfterSend(
                    "前端正在关闭，已向提权子进程发出中止信号；请刷新确认实际状态".into(),
                );
            }

            // Drain any UI cancel requests immediately.
            let cancels: Vec<u64> = cancel_queue.lock().unwrap().drain(..).collect();
            unsafe {
                let _ = ResetEvent(ctrl_ev);
            }
            for job_id in cancels {
                let _ = send_uac_msg(
                    pipe,
                    &ParentToChild::CancelJob { job_id },
                    Duration::from_secs(5),
                    stop_ev,
                );
            }

            match poll_uac_msg_or_ctrl::<ChildToParent>(
                pipe,
                read_ev.0,
                ctrl_ev,
                stop_ev,
                Duration::from_millis(150),
            ) {
                Ok(None) => continue,
                Ok(Some(ChildToParent::JobAccepted(job))) => {
                    emit_ui_event(events, wake_ui, ElevatedUiEvent::JobAccepted(job));
                }
                Ok(Some(ChildToParent::JobProgress(st))) => {
                    emit_ui_event(events, wake_ui, ElevatedUiEvent::JobProgress(st));
                }
                Ok(Some(ChildToParent::CancelResult { job_id, result })) => {
                    emit_ui_event(
                        events,
                        wake_ui,
                        ElevatedUiEvent::CancelResult { job_id, result },
                    );
                }
                Ok(Some(ChildToParent::RestoreProgress {
                    sent_bytes,
                    total_bytes,
                })) => {
                    emit_ui_event(
                        events,
                        wake_ui,
                        ElevatedUiEvent::RestoreUploadProgress {
                            sent_bytes,
                            total_bytes,
                        },
                    );
                }
                Ok(Some(ChildToParent::ReadyForRestoreChunks)) => {
                    let ElevatedAction::RestoreFromPath { src_path } = action else {
                        let _ = send_uac_msg(pipe, &ParentToChild::Abort, Duration::from_secs(2), stop_ev);
                        return ElevatedOutcome::FailedBeforeSend("收到非预期的恢复分片请求".into());
                    };
                    let mut file = match std::fs::File::open(src_path) {
                        Ok(f) => f,
                        Err(e) => {
                            let _ = send_uac_msg(pipe, &ParentToChild::Abort, Duration::from_secs(2), stop_ev);
                            return ElevatedOutcome::FailedBeforeSend(format!(
                                "父进程打开备份文件失败：{e}"
                            ));
                        }
                    };
                    let mut buf = vec![0u8; MAX_ARTIFACT_CHUNK_BYTES as usize];
                    let mut offset = 0u64;
                    loop {
                        match file.read(&mut buf) {
                            Ok(0) => {
                                if let Err(e) = send_uac_msg(
                                    pipe,
                                    &ParentToChild::RestoreChunk {
                                        offset,
                                        data: Vec::new(),
                                        eof: true,
                                    },
                                    Duration::from_secs(15),
                                    stop_ev,
                                ) {
                                    return ElevatedOutcome::UnknownAfterSend(format!(
                                        "发送恢复结束标记中断：{e}"
                                    ));
                                }
                                break;
                            }
                            Ok(n) => {
                                if let Err(e) = send_uac_msg(
                                    pipe,
                                    &ParentToChild::RestoreChunk {
                                        offset,
                                        data: buf[..n].to_vec(),
                                        eof: false,
                                    },
                                    Duration::from_secs(15),
                                    stop_ev,
                                ) {
                                    return ElevatedOutcome::UnknownAfterSend(format!(
                                        "发送恢复分片中断：{e}"
                                    ));
                                }
                                offset = offset.saturating_add(n as u64);
                                // Pace against child's per-chunk progress ack to prevent bidirectional
                                // pipe buffer deadlock on large (>100 MiB) DB backups and stream UI progress live.
                                match read_uac_msg::<ChildToParent>(
                                    pipe,
                                    read_ev.0,
                                    stop_ev,
                                    Duration::from_secs(30),
                                ) {
                                    Ok(ChildToParent::RestoreProgress {
                                        sent_bytes,
                                        total_bytes,
                                    }) => {
                                        emit_ui_event(
                                            events,
                                            wake_ui,
                                            ElevatedUiEvent::RestoreUploadProgress {
                                                sent_bytes,
                                                total_bytes,
                                            },
                                        );
                                    }
                                    Ok(ChildToParent::Finished(outcome)) => {
                                        return outcome;
                                    }
                                    Ok(_) => {
                                        return ElevatedOutcome::UnknownAfterSend(
                                            "恢复上传过程中收到非预期子进程帧".into(),
                                        );
                                    }
                                    Err(e) => {
                                        return ElevatedOutcome::UnknownAfterSend(format!(
                                            "等待恢复分片确认中断：{e}"
                                        ));
                                    }
                                }
                            }
                            Err(e) => {
                                let _ = send_uac_msg(pipe, &ParentToChild::Abort, Duration::from_secs(2), stop_ev);
                                return ElevatedOutcome::FailedBeforeSend(format!(
                                    "父进程读取备份文件失败：{e}"
                                ));
                            }
                        }
                    }
                }
                Ok(Some(ChildToParent::BackupChunk { data, eof })) => {
                    let Some(bw) = backup_writer.as_mut() else {
                        let _ = send_uac_msg(pipe, &ParentToChild::Abort, Duration::from_secs(2), stop_ev);
                        return ElevatedOutcome::FailedBeforeSend("收到非预期的备份数据块".into());
                    };
                    if bw.file.is_none() {
                        if let Some(parent) = bw.dest_path.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        match std::fs::File::create(&bw.tmp_path) {
                            Ok(f) => bw.file = Some(f),
                            Err(e) => {
                                let _ = send_uac_msg(pipe, &ParentToChild::Abort, Duration::from_secs(2), stop_ev);
                                return ElevatedOutcome::FailedBeforeSend(format!(
                                    "创建本地备份文件失败：{e}"
                                ));
                            }
                        }
                    }
                    if !data.is_empty() {
                        if let Some(f) = bw.file.as_mut() {
                            if let Err(e) = f.write_all(&data) {
                                bw.file = None;
                                let _ = std::fs::remove_file(&bw.tmp_path);
                                let _ = send_uac_msg(pipe, &ParentToChild::Abort, Duration::from_secs(2), stop_ev);
                                return ElevatedOutcome::FailedBeforeSend(format!(
                                    "写入本地备份文件失败：{e}"
                                ));
                            }
                            bw.written = bw.written.saturating_add(data.len() as u64);
                        }
                    }
                    if eof {
                        if let Some(mut f) = bw.file.take() {
                            let _ = f.flush();
                        }
                        if let Err(e) = std::fs::rename(&bw.tmp_path, &bw.dest_path).or_else(|_| {
                            let _ = std::fs::remove_file(&bw.dest_path);
                            std::fs::rename(&bw.tmp_path, &bw.dest_path)
                        }) {
                            let _ = std::fs::remove_file(&bw.tmp_path);
                            return ElevatedOutcome::FailedBeforeSend(format!(
                                "保存本地备份文件失败：{e}"
                            ));
                        }
                        bw.finalized = true;
                    }
                }
                Ok(Some(ChildToParent::Finished(outcome))) => {
                    if let Some(bw) = backup_writer.as_mut() {
                        if matches!(outcome, ElevatedOutcome::BackupStreamCompleted { .. }) {
                            if !bw.finalized {
                                bw.file = None;
                                let _ = std::fs::remove_file(&bw.tmp_path);
                                return ElevatedOutcome::FailedBeforeSend(
                                    "备份流未完整落盘".into(),
                                );
                            }
                            return ElevatedOutcome::BackupSaved {
                                dest_path: bw.dest_path.clone(),
                                bytes_written: bw.written,
                            };
                        } else if !bw.finalized {
                            bw.file = None;
                            let _ = std::fs::remove_file(&bw.tmp_path);
                        }
                    }
                    return outcome;
                }
                Ok(Some(ChildToParent::Hello { .. })) => {
                    return ElevatedOutcome::UnknownAfterSend("提权管道收到重复握手帧".into());
                }
                Err(e) => {
                    if let Some(bw) = backup_writer.as_mut() {
                        if !bw.finalized {
                            bw.file = None;
                            let _ = std::fs::remove_file(&bw.tmp_path);
                        }
                    }
                    return ElevatedOutcome::UnknownAfterSend(format!(
                        "提权子进程管道中断（{e}）；操作结果未知，已停止重放，请刷新界面确认实际状态"
                    ));
                }
            }
        }
    }

    pub(super) fn run_elevated_child_production(ctx: &ElevatedLaunchContext) -> i32 {
        let outcome = run_elevated_child_with_backend(
            ctx,
            true,
            || ElevatedServicePipe::connect(),
        );
        match outcome {
            Ok(
                ElevatedOutcome::Replied(Outcome::Ok(_))
                | ElevatedOutcome::BackupStreamCompleted { .. }
                | ElevatedOutcome::JobCompleted {
                    status:
                        JobStatus {
                            state: JobState::Succeeded,
                            ..
                        },
                }
                | ElevatedOutcome::RestoreCompleted {
                    state: JobState::Succeeded,
                    ..
                },
            ) => 0,
            Ok(_) => 1,
            Err(_) => 2,
        }
    }

    pub(super) fn run_elevated_child_with_backend<B, F>(
        ctx: &ElevatedLaunchContext,
        require_protected_exe: bool,
        connect_service: F,
    ) -> Result<ElevatedOutcome, String>
    where
        B: ElevatedServiceBackend,
        F: FnOnce() -> Result<B, String>,
    {
        ctx.validate_basic()?;

        // 1. Verify our own exe path (and protected ACL in production).
        let self_exe = std::env::current_exe().map_err(|e| format!("无法获取自身路径：{e}"))?;
        let self_exe_final = if require_protected_exe {
            protected_path(&self_exe)
                .map_err(|e| format!("拒绝在非受保护安装路径运行提权助手：{e}"))?
        } else {
            final_path(&self_exe).map_err(|e| format!("无法解析自身规范路径：{e}"))?
        };

        // 2. Open parent's one-shot pipe with strict identification SQOS.
        let pipe_w = wide(&ctx.pipe_name);
        let pipe = Handle(
            unsafe {
                CreateFileW(
                    pcw(&pipe_w),
                    GENERIC_READ.0 | GENERIC_WRITE.0,
                    FILE_SHARE_MODE(0),
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    None,
                )
            }
            .map_err(|e| format!("打开父进程 UAC 鉴权管道失败：{e}"))?,
        );

        // 3. Verify pipe server PID + creation time + image path == our own trusted exe BEFORE sending Hello!
        let mut server_pid = 0u32;
        unsafe { GetNamedPipeServerProcessId(pipe.0, &mut server_pid) }
            .map_err(|e| format!("读取管道服务端 PID 失败：{e}"))?;
        if server_pid == 0 || server_pid != ctx.parent_pid {
            return Err(format!(
                "拒绝连接：管道服务端 PID {server_pid} 与启动上下文父 PID {} 不匹配",
                ctx.parent_pid
            ));
        }
        let parent_proc = Handle(
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, server_pid) }
                .map_err(|e| format!("打开父进程校验身份失败：{e}"))?,
        );
        let (p_start, p_exit) =
            process_times(parent_proc.0).map_err(|e| format!("读取父进程创建时间失败：{e}"))?;
        if (p_start as u64) != ctx.parent_ctime || p_exit.is_some() {
            return Err("拒绝连接：父进程创建时间不匹配或已退出".into());
        }
        let parent_img_final = process_path(parent_proc.0)
            .and_then(|p| final_path(&p))
            .map_err(|e| format!("读取父进程路径失败：{e}"))?;
        if !same_path(&parent_img_final, &self_exe_final) {
            return Err("拒绝连接：父进程映像路径与当前可信可执行文件不一致".into());
        }

        let stop_ev = create_manual_event(false).map_err(|e| format!("创建停止事件失败：{e}"))?;
        let read_ev = create_manual_event(false).map_err(|e| format!("创建读事件失败：{e}"))?;
        let dummy_ctrl = create_manual_event(false).map_err(|e| format!("创建事件失败：{e}"))?;

        // 4. Send Hello with nonce + child_pid.
        send_uac_msg(
            pipe.0,
            &ChildToParent::Hello {
                nonce: ctx.nonce.clone(),
                child_pid: std::process::id(),
            },
            Duration::from_secs(10),
            stop_ev.0,
        )
        .map_err(|e| format!("发送子进程握手失败：{e}"))?;

        // 5. Receive bound Execute command and verify SHA-256 digest BEFORE parsing!
        let cmd_json = match read_uac_msg::<ParentToChild>(
            pipe.0,
            read_ev.0,
            stop_ev.0,
            Duration::from_secs(10),
        ) {
            Ok(ParentToChild::Execute { command_json }) => command_json,
            Ok(_) => {
                let out = ElevatedOutcome::FailedBeforeSend("未收到有效执行指令".into());
                let _ = send_uac_msg(pipe.0, &ChildToParent::Finished(out.clone()), Duration::from_secs(5), stop_ev.0);
                return Ok(out);
            }
            Err(e) => return Err(format!("读取执行指令失败：{e}")),
        };

        let actual_digest = sha256_hex(&cmd_json);
        if !ct_eq_str(&actual_digest, &ctx.digest) {
            let out = ElevatedOutcome::FailedBeforeSend(
                "安全校验失败：接收到的管理命令与 UAC 确认摘要不一致，已拒绝执行".into(),
            );
            let _ = send_uac_msg(pipe.0, &ChildToParent::Finished(out.clone()), Duration::from_secs(5), stop_ev.0);
            return Ok(out);
        }

        let cmd: ElevatedCommand = match serde_json::from_slice(&cmd_json) {
            Ok(c) => c,
            Err(e) => {
                let out = ElevatedOutcome::FailedBeforeSend(format!("管理动作载荷格式无效：{e}"));
                let _ = send_uac_msg(pipe.0, &ChildToParent::Finished(out.clone()), Duration::from_secs(5), stop_ev.0);
                return Ok(out);
            }
        };
        if let Err(err) = validate_elevated_command(&cmd) {
            let out = ElevatedOutcome::FailedBeforeSend(err);
            let _ = send_uac_msg(pipe.0, &ChildToParent::Finished(out.clone()), Duration::from_secs(5), stop_ev.0);
            return Ok(out);
        }

        // 6. Connect to NetFacetService (verifies service identity + manage_machine == true).
        let mut svc = match connect_service() {
            Ok(s) => s,
            Err(err) => {
                let out = ElevatedOutcome::FailedBeforeSend(err);
                let _ = send_uac_msg(pipe.0, &ChildToParent::Finished(out.clone()), Duration::from_secs(5), stop_ev.0);
                return Ok(out);
            }
        };

        // Helper: keep service connection alive, poll job until terminal, stream progress, forward CancelJob.
        let poll_job_until_terminal =
            |svc: &mut B, job_id: u64| -> Result<JobStatus, ElevatedOutcome> {
                let mut last_sent: Option<JobStatus> = None;
                loop {
                    // Check parent pipe for CancelJob or Abort during poll interval (120ms).
                    match poll_uac_msg_or_ctrl::<ParentToChild>(
                        pipe.0,
                        read_ev.0,
                        dummy_ctrl.0,
                        stop_ev.0,
                        Duration::from_millis(120),
                    ) {
                        Ok(Some(ParentToChild::CancelJob { job_id: cid })) if cid == job_id => {
                            let cancel_res = match svc.send_and_recv(
                                Request::JobsCancel { job_id },
                                Duration::from_secs(10),
                            ) {
                                Ok(Outcome::Ok(Reply::Ack)) => Ok(()),
                                Ok(Outcome::Error(err)) => Err(err),
                                Ok(_) => Err(ApiError {
                                    code: netfacet_protocol::ErrorCode::Internal,
                                    message: "取消任务响应类型异常".into(),
                                    native_code: None,
                                    related_job_id: Some(job_id),
                                }),
                                Err((_, msg)) => Err(ApiError {
                                    code: netfacet_protocol::ErrorCode::OsError,
                                    message: msg,
                                    native_code: None,
                                    related_job_id: Some(job_id),
                                }),
                            };
                            let _ = send_uac_msg(
                                pipe.0,
                                &ChildToParent::CancelResult {
                                    job_id,
                                    result: cancel_res,
                                },
                                Duration::from_secs(5),
                                stop_ev.0,
                            );
                            // NEVER exit on Cancel Ack or Error — keep polling until real terminal JobState!
                        }
                        Ok(Some(ParentToChild::Abort)) | Err(_) => {
                            let _ = svc.send_and_recv(
                                Request::JobsCancel { job_id },
                                Duration::from_secs(3),
                            );
                            return Err(ElevatedOutcome::UnknownAfterSend(
                                "与主界面管道断开，已尝试中止提权任务".into(),
                            ));
                        }
                        Ok(Some(_)) | Ok(None) => {}
                    }

                    match svc.send_and_recv(Request::JobsGet { job_id }, Duration::from_secs(10)) {
                        Ok(Outcome::Ok(Reply::JobStatus(st))) => {
                            let changed = last_sent.as_ref() != Some(&st);
                            if changed {
                                last_sent = Some(st.clone());
                                let _ = send_uac_msg(
                                    pipe.0,
                                    &ChildToParent::JobProgress(st.clone()),
                                    Duration::from_secs(5),
                                    stop_ev.0,
                                );
                            }
                            match st.state {
                                JobState::Queued | JobState::Running => continue,
                                JobState::Succeeded | JobState::Failed | JobState::Cancelled => {
                                    return Ok(st);
                                }
                            }
                        }
                        Ok(Outcome::Error(err)) => {
                            return Err(ElevatedOutcome::Replied(Outcome::Error(err)));
                        }
                        Ok(_) => {
                            return Err(ElevatedOutcome::UnknownAfterSend(
                                "轮询任务状态返回异常类型".into(),
                            ));
                        }
                        Err((_, msg)) => {
                            return Err(ElevatedOutcome::UnknownAfterSend(format!(
                                "轮询任务状态中断：{msg}"
                            )));
                        }
                    }
                }
            };

        let outcome = match cmd {
            ElevatedCommand::SingleRequest { request } => {
                match svc.send_and_recv(request, Duration::from_secs(15)) {
                    Ok(outcome) => ElevatedOutcome::Replied(outcome),
                    Err((false, msg)) => ElevatedOutcome::FailedBeforeSend(msg),
                    Err((true, msg)) => ElevatedOutcome::UnknownAfterSend(msg),
                }
            }
            ElevatedCommand::RunJob { request } => {
                match svc.send_and_recv(request, Duration::from_secs(15)) {
                    Ok(Outcome::Ok(Reply::Job(accepted))) => {
                        let _ = send_uac_msg(
                            pipe.0,
                            &ChildToParent::JobAccepted(accepted.clone()),
                            Duration::from_secs(5),
                            stop_ev.0,
                        );
                        match poll_job_until_terminal(&mut svc, accepted.job_id) {
                            Ok(status) => ElevatedOutcome::JobCompleted { status },
                            Err(out) => out,
                        }
                    }
                    Ok(other) => ElevatedOutcome::Replied(other),
                    Err((false, msg)) => ElevatedOutcome::FailedBeforeSend(msg),
                    Err((true, msg)) => ElevatedOutcome::UnknownAfterSend(msg),
                }
            }
            ElevatedCommand::BackupStream => {
                match svc.send_and_recv(Request::StorageBackup, Duration::from_secs(15)) {
                    Ok(Outcome::Ok(Reply::Job(accepted))) => {
                        let _ = send_uac_msg(
                            pipe.0,
                            &ChildToParent::JobAccepted(accepted.clone()),
                            Duration::from_secs(5),
                            stop_ev.0,
                        );
                        match poll_job_until_terminal(&mut svc, accepted.job_id) {
                            Ok(status) if status.state == JobState::Succeeded => {
                                let Some(artifact_id) = status.artifact_id else {
                                    let out = ElevatedOutcome::FailedBeforeSend(
                                        "备份任务完成但未返回 artifact_id".into(),
                                    );
                                    let _ = send_uac_msg(pipe.0, &ChildToParent::Finished(out.clone()), Duration::from_secs(5), stop_ev.0);
                                    return Ok(out);
                                };
                                // Stream artifact chunks directly to unprivileged parent (NEVER write files elevated!).
                                let mut offset = 0u64;
                                let stream_res = loop {
                                    match svc.send_and_recv(
                                        Request::ArtifactsRead {
                                            artifact_id: artifact_id.clone(),
                                            offset,
                                            max_bytes: MAX_ARTIFACT_CHUNK_BYTES,
                                        },
                                        Duration::from_secs(15),
                                    ) {
                                        Ok(Outcome::Ok(Reply::Artifact(chunk))) => {
                                            let n = chunk.data.len() as u64;
                                            let eof = chunk.eof;
                                            if let Err(e) = send_uac_msg(
                                                pipe.0,
                                                &ChildToParent::BackupChunk {
                                                    data: chunk.data,
                                                    eof,
                                                },
                                                Duration::from_secs(15),
                                                stop_ev.0,
                                            ) {
                                                break ElevatedOutcome::FailedBeforeSend(format!(
                                                    "回传备份数据块至主界面失败：{e}"
                                                ));
                                            }
                                            offset = offset.saturating_add(n);
                                            if eof {
                                                break ElevatedOutcome::BackupStreamCompleted {
                                                    bytes_sent: offset,
                                                };
                                            }
                                        }
                                        Ok(Outcome::Error(err)) => {
                                            break ElevatedOutcome::Replied(Outcome::Error(err));
                                        }
                                        _ => {
                                            break ElevatedOutcome::UnknownAfterSend(
                                                "读取服务端备份流中断".into(),
                                            );
                                        }
                                    }
                                };
                                let _ = svc.send_and_recv(
                                    Request::ArtifactsRelease { artifact_id },
                                    Duration::from_secs(5),
                                );
                                stream_res
                            }
                            Ok(status) => ElevatedOutcome::JobCompleted { status },
                            Err(out) => out,
                        }
                    }
                    Ok(other) => ElevatedOutcome::Replied(other),
                    Err((false, msg)) => ElevatedOutcome::FailedBeforeSend(msg),
                    Err((true, msg)) => ElevatedOutcome::UnknownAfterSend(msg),
                }
            }
            ElevatedCommand::RestoreStream { total_bytes } => {
                match svc.send_and_recv(
                    Request::StorageRestoreBegin {
                        size_bytes: total_bytes,
                    },
                    Duration::from_secs(15),
                ) {
                    Ok(Outcome::Ok(Reply::Upload(up))) => {
                        let upload_id = up.upload_id;
                        if let Err(e) = send_uac_msg(
                            pipe.0,
                            &ChildToParent::ReadyForRestoreChunks,
                            Duration::from_secs(10),
                            stop_ev.0,
                        ) {
                            ElevatedOutcome::FailedBeforeSend(format!("请求恢复数据块失败：{e}"))
                        } else {
                            let mut sent_bytes = 0u64;
                            let upload_err: Option<ElevatedOutcome> = loop {
                                match read_uac_msg::<ParentToChild>(
                                    pipe.0,
                                    read_ev.0,
                                    stop_ev.0,
                                    Duration::from_secs(30),
                                ) {
                                    Ok(ParentToChild::RestoreChunk { offset, data, eof }) => {
                                        if !data.is_empty() {
                                            let n = data.len() as u64;
                                            match svc.send_and_recv(
                                                Request::StorageRestoreWrite {
                                                    upload_id: upload_id.clone(),
                                                    offset,
                                                    data,
                                                },
                                                Duration::from_secs(15),
                                            ) {
                                                Ok(Outcome::Ok(Reply::Upload(_))) => {
                                                    sent_bytes = sent_bytes.saturating_add(n);
                                                    let _ = send_uac_msg(
                                                        pipe.0,
                                                        &ChildToParent::RestoreProgress {
                                                            sent_bytes,
                                                            total_bytes,
                                                        },
                                                        Duration::from_secs(5),
                                                        stop_ev.0,
                                                    );
                                                }
                                                Ok(Outcome::Error(err)) => {
                                                    break Some(ElevatedOutcome::Replied(
                                                        Outcome::Error(err),
                                                    ));
                                                }
                                                Err((_, msg)) => {
                                                    break Some(ElevatedOutcome::UnknownAfterSend(
                                                        msg,
                                                    ));
                                                }
                                                Ok(_) => {
                                                    break Some(ElevatedOutcome::UnknownAfterSend(
                                                        "上传恢复分片响应异常".into(),
                                                    ));
                                                }
                                            }
                                        }
                                        if eof {
                                            break None;
                                        }
                                    }
                                    Ok(ParentToChild::Abort) => {
                                        break Some(ElevatedOutcome::FailedBeforeSend(
                                            "恢复上传已中止".into(),
                                        ));
                                    }
                                    Ok(_) => {
                                        break Some(ElevatedOutcome::FailedBeforeSend(
                                            "恢复上传收到非法控制帧".into(),
                                        ));
                                    }
                                    Err(e) => {
                                        break Some(ElevatedOutcome::UnknownAfterSend(format!(
                                            "接收父进程恢复分片失败：{e}"
                                        )));
                                    }
                                }
                            };
                            if let Some(err_out) = upload_err {
                                err_out
                            } else {
                                match svc.send_and_recv(
                                    Request::StorageRestoreCommit { upload_id },
                                    Duration::from_secs(20),
                                ) {
                                    Ok(Outcome::Ok(Reply::Job(accepted))) => {
                                        let _ = send_uac_msg(
                                            pipe.0,
                                            &ChildToParent::JobAccepted(accepted.clone()),
                                            Duration::from_secs(5),
                                            stop_ev.0,
                                        );
                                        match poll_job_until_terminal(&mut svc, accepted.job_id) {
                                            Ok(st) => ElevatedOutcome::RestoreCompleted {
                                                job_id: accepted.job_id,
                                                state: st.state,
                                                error: st.error,
                                            },
                                            Err(out) => out,
                                        }
                                    }
                                    Ok(Outcome::Error(err)) => {
                                        ElevatedOutcome::Replied(Outcome::Error(err))
                                    }
                                    Err((_, msg)) => ElevatedOutcome::UnknownAfterSend(msg),
                                    Ok(_) => ElevatedOutcome::UnknownAfterSend(
                                        "提交恢复任务响应异常".into(),
                                    ),
                                }
                            }
                        }
                    }
                    Ok(other) => ElevatedOutcome::Replied(other),
                    Err((false, msg)) => ElevatedOutcome::FailedBeforeSend(msg),
                    Err((true, msg)) => ElevatedOutcome::UnknownAfterSend(msg),
                }
            }
        };

        let _ = send_uac_msg(
            pipe.0,
            &ChildToParent::Finished(outcome.clone()),
            Duration::from_secs(5),
            stop_ev.0,
        );
        Ok(outcome)
    }

    #[cfg(test)]
    pub(super) mod test_helpers {
        use super::*;

        #[test]
        fn control_wakeup_preserves_a_completed_first_byte_and_next_frame() {
            let name = format!("{UAC_PIPE_PREFIX}{}-race-{}", std::process::id(), generate_random_hex(8).unwrap());
            let server = create_authenticated_uac_pipe(&name).unwrap();
            let client = Handle(unsafe {
                CreateFileW(pcw(&wide(&name)), 0x0012_0083, FILE_SHARE_MODE(0), None, OPEN_EXISTING, FILE_FLAG_OVERLAPPED, None).unwrap()
            });
            let read_ev = create_manual_event(false).unwrap();
            let stop_ev = create_manual_event(false).unwrap();
            let ctrl_ev = create_manual_event(false).unwrap();
            let mut first = [0u8; 1];
            let mut ov = OVERLAPPED { hEvent: read_ev.0, ..Default::default() };
            let mut got = 0;
            let error = unsafe { ReadFile(server.0, Some(&mut first), Some(&mut got), Some(&mut ov)) }.unwrap_err();
            assert_eq!((error.code().0 & 0xffff) as u32, ERROR_IO_PENDING.0);
            let mut frames = encode_uac_frame(&"progress").unwrap();
            frames.extend(encode_uac_frame(&"finished").unwrap());
            write_frame_until(client.0, &frames, Instant::now() + Duration::from_secs(1), stop_ev.0).unwrap();
            assert_eq!(unsafe { WaitForSingleObject(read_ev.0, 1000) }, WAIT_OBJECT_0);
            signal_event(ctrl_ev.0);
            let wait = unsafe { WaitForMultipleObjects(&[stop_ev.0, ctrl_ev.0, read_ev.0], false, 1000) };
            assert_eq!(wait, WAIT_EVENT(WAIT_OBJECT_0.0 + 1));
            assert_eq!(finish_uac_poll_read(server.0, &mut ov, wait).unwrap(), Some(1));
            let deadline = Instant::now() + Duration::from_secs(1);
            let mut header = [first[0], 0, 0, 0];
            read_exact_until(server.0, &mut header[1..], deadline, read_ev.0, stop_ev.0).unwrap();
            let mut body = vec![0; u32::from_le_bytes(header) as usize];
            read_exact_until(server.0, &mut body, deadline, read_ev.0, stop_ev.0).unwrap();
            assert_eq!(serde_json::from_slice::<String>(&body).unwrap(), "progress");
            assert_eq!(read_uac_msg::<String>(server.0, read_ev.0, stop_ev.0, Duration::from_secs(1)).unwrap(), "finished");
        }

        pub fn run_isolated_pair<B, F>(
            action: ElevatedAction,
            override_cmd_json: Option<Vec<u8>>,
            override_nonce: Option<String>,
            override_parent_pid: Option<u32>,
            cancel_on_job_accepted: Option<u64>,
            make_backend: F,
        ) -> (ElevatedOutcome, Vec<ElevatedUiEvent>)
        where
            B: ElevatedServiceBackend + Send + 'static,
            F: FnOnce() -> Result<B, String> + Send + 'static,
        {
            let cmd = action.to_wire_command().unwrap();
            let orig_json = serde_json::to_vec(&cmd).unwrap();
            let digest = sha256_hex(&orig_json);
            let sent_json = override_cmd_json.unwrap_or(orig_json);

            let pid = std::process::id();
            let ctime = process_times(unsafe { GetCurrentProcess() }).unwrap().0 as u64;
            let exe_final = final_path(&std::env::current_exe().unwrap()).unwrap();
            let nonce = generate_random_hex(32).unwrap();
            let tag = generate_random_hex(8).unwrap();
            let pipe_name = format!("{UAC_PIPE_PREFIX}{pid}-test-{tag}");
            let server_pipe = create_authenticated_uac_pipe(&pipe_name).unwrap();

            let ctx = ElevatedLaunchContext {
                pipe_name: pipe_name.clone(),
                parent_pid: override_parent_pid.unwrap_or(pid),
                parent_ctime: ctime,
                nonce: override_nonce.unwrap_or_else(|| nonce.clone()),
                digest,
            };

            let child_thread = std::thread::spawn(move || {
                run_elevated_child_with_backend(&ctx, false, make_backend)
            });

            let stop_ev = create_manual_event(false).unwrap();
            let ctrl_ev = create_manual_event(false).unwrap();
            let events = Arc::new(Mutex::new(VecDeque::new()));
            let cancel_queue = Arc::new(Mutex::new(VecDeque::new()));
            let abort_flag = Arc::new(AtomicBool::new(false));
            let wake = WakeSignal::new();

            if let Some(cancel_jid) = cancel_on_job_accepted {
                let events_obs = Arc::clone(&events);
                let cancel_obs = Arc::clone(&cancel_queue);
                let ctrl_raw = ctrl_ev.0.0 as isize;
                std::thread::spawn(move || {
                    for _ in 0..200 {
                        std::thread::sleep(Duration::from_millis(15));
                        let seen = events_obs
                            .lock()
                            .unwrap()
                            .iter()
                            .any(|e| matches!(e, ElevatedUiEvent::JobAccepted(j) if j.job_id == cancel_jid));
                        if seen {
                            cancel_obs.lock().unwrap().push_back(cancel_jid);
                            signal_event(HANDLE(ctrl_raw as *mut std::ffi::c_void));
                            break;
                        }
                    }
                });
            }

            wait_pipe_connect(server_pipe.0, None, stop_ev.0, Duration::from_secs(5)).unwrap();
            let outcome = run_parent_protocol_over_connected_pipe(
                server_pipe.0,
                pid,
                ctime,
                &exe_final,
                &nonce,
                sent_json,
                &action,
                &events,
                &cancel_queue,
                &abort_flag,
                ctrl_ev.0,
                stop_ev.0,
                &wake,
            );
            // Rejected handshakes leave the child waiting for a command until the pipe closes.
            drop(server_pipe);
            let _ = child_thread.join().unwrap();
            let collected = events.lock().unwrap().drain(..).collect();
            (outcome, collected)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use netfacet_protocol::{DeviceScan, ErrorCode, JobKind, PageRequest};

    #[test]
    fn sha256_matches_nist_standard_test_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn elevated_command_validation_rejects_readonly_and_single_request_jobs() {
        // Read-only requests rejected
        let read_cmd = ElevatedCommand::SingleRequest {
            request: Request::FirewallList {
                page: PageRequest {
                    limit: 50,
                    cursor: None,
                },
            },
        };
        assert!(validate_elevated_command(&read_cmd).is_err());

        // JobsCancel is owner-accessible read-only permission, NEVER an admin UAC request!
        assert!(!request_requires_admin(&Request::JobsCancel { job_id: 1 }));
        assert!(
            validate_elevated_command(&ElevatedCommand::SingleRequest {
                request: Request::JobsCancel { job_id: 1 },
            })
            .is_err()
        );

        // DevicesScan / SrumImport MUST use RunJob, NOT SingleRequest (prevents early pipe close!)
        let scan_single = ElevatedCommand::SingleRequest {
            request: Request::DevicesScan(DeviceScan {
                adapter_id: 11,
                ipv4_cidr: None,
            }),
        };
        assert!(validate_elevated_command(&scan_single).is_err());
        let scan_job = ElevatedCommand::RunJob {
            request: Request::DevicesScan(DeviceScan {
                adapter_id: 11,
                ipv4_cidr: None,
            }),
        };
        assert!(validate_elevated_command(&scan_job).is_ok());
        assert!(validate_elevated_command(&ElevatedCommand::RunJob {
            request: Request::SrumImport,
        })
        .is_ok());

        // Synchronous admin mutation accepted in SingleRequest
        let write_cmd = ElevatedCommand::SingleRequest {
            request: Request::FirewallSetManagement {
                enabled: false,
                expected_revision: 1,
            },
        };
        assert!(validate_elevated_command(&write_cmd).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn authenticated_uac_pipe_rejects_tampered_action_digest_and_wrong_nonce() {
        struct PanicBackend;
        impl win_uac::ElevatedServiceBackend for PanicBackend {
            fn send_and_recv(&mut self, _: Request, _: Duration) -> Result<Outcome, (bool, String)> {
                panic!("service backend MUST NEVER be called when digest/nonce check fails");
            }
        }

        let action = ElevatedAction::SingleRequest {
            request: Request::FirewallSetManagement {
                enabled: false,
                expected_revision: 1,
            },
        };
        // Swap the command JSON after computing the launch digest (simulates tampering during UAC wait).
        let swapped = serde_json::to_vec(&ElevatedCommand::SingleRequest {
            request: Request::FirewallDeleteAll {
                expected_revision: 1,
            },
        })
        .unwrap();
        let (out_tamper, _) = win_uac::test_helpers::run_isolated_pair(
            action.clone(),
            Some(swapped),
            None,
            None,
            None,
            || Ok(PanicBackend),
        );
        assert!(
            matches!(out_tamper, ElevatedOutcome::FailedBeforeSend(ref m) if m.contains("摘要")),
            "tampered command must fail digest check before service call, got {out_tamper:?}"
        );

        // Wrong nonce must fail handshake before parent sends command.
        let wrong_nonce = "0".repeat(64);
        let (out_nonce, _) = win_uac::test_helpers::run_isolated_pair(
            action,
            None,
            Some(wrong_nonce),
            None,
            None,
            || Ok(PanicBackend),
        );
        assert!(
            matches!(out_nonce, ElevatedOutcome::FailedBeforeSend(_)),
            "wrong nonce must fail before sending command, got {out_nonce:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn elevated_run_job_keeps_connection_streams_progress_and_forwards_cancel_to_terminal() {
        struct MockScanBackend {
            polls: u32,
            cancel_received: bool,
            fail_first_cancel: bool,
        }
        impl win_uac::ElevatedServiceBackend for MockScanBackend {
            fn send_and_recv(
                &mut self,
                req: Request,
                _timeout: Duration,
            ) -> Result<Outcome, (bool, String)> {
                match req {
                    Request::DevicesScan(_) => Ok(Outcome::Ok(Reply::Job(JobAccepted {
                        job_id: 77,
                        kind: JobKind::DeviceScan,
                    }))),
                    Request::JobsCancel { job_id: 77 } => {
                        if self.fail_first_cancel {
                            self.fail_first_cancel = false;
                            return Ok(Outcome::Error(ApiError {
                                code: ErrorCode::Conflict,
                                message: "transient".into(),
                                native_code: None,
                                related_job_id: Some(77),
                            }));
                        }
                        self.cancel_received = true;
                        Ok(Outcome::Ok(Reply::Ack))
                    }
                    Request::JobsGet { job_id: 77 } => {
                        self.polls += 1;
                        let state = if self.cancel_received && self.polls >= 3 {
                            JobState::Cancelled
                        } else {
                            JobState::Running
                        };
                        Ok(Outcome::Ok(Reply::JobStatus(JobStatus {
                            job_id: 77,
                            kind: JobKind::DeviceScan,
                            state,
                            completed_units: u64::from(self.polls * 20),
                            total_units: Some(100),
                            artifact_id: None,
                            error: None,
                        })))
                    }
                    other => panic!("unexpected request: {other:?}"),
                }
            }
        }

        let action = ElevatedAction::RunJob {
            request: Request::DevicesScan(DeviceScan {
                adapter_id: 11,
                ipv4_cidr: Some("192.168.1.0/24".into()),
            }),
        };
        let (outcome, events) = win_uac::test_helpers::run_isolated_pair(
            action,
            None,
            None,
            None,
            Some(77),
            || {
                Ok(MockScanBackend {
                    polls: 0,
                    cancel_received: false,
                    fail_first_cancel: false,
                })
            },
        );
        assert!(
            matches!(
                outcome,
                ElevatedOutcome::JobCompleted {
                    status: JobStatus {
                        job_id: 77,
                        state: JobState::Cancelled,
                        ..
                    }
                }
            ),
            "helper must keep connection open until real Cancelled terminal state, got {outcome:?}"
        );
        assert!(events.iter().any(|e| matches!(e, ElevatedUiEvent::JobAccepted(j) if j.job_id == 77)));
        assert!(events.iter().any(|e| matches!(e, ElevatedUiEvent::JobProgress(_))));
        assert!(events.iter().any(|e| matches!(
            e,
            ElevatedUiEvent::CancelResult {
                job_id: 77,
                result: Ok(())
            }
        )));
    }

    #[cfg(windows)]
    #[test]
    fn elevated_backup_streams_chunks_to_unprivileged_parent_without_elevated_file_write() {
        struct MockBackupBackend {
            released: bool,
        }
        impl win_uac::ElevatedServiceBackend for MockBackupBackend {
            fn send_and_recv(
                &mut self,
                req: Request,
                _timeout: Duration,
            ) -> Result<Outcome, (bool, String)> {
                match req {
                    Request::StorageBackup => Ok(Outcome::Ok(Reply::Job(JobAccepted {
                        job_id: 88,
                        kind: JobKind::Backup,
                    }))),
                    Request::JobsGet { job_id: 88 } => Ok(Outcome::Ok(Reply::JobStatus(JobStatus {
                        job_id: 88,
                        kind: JobKind::Backup,
                        state: JobState::Succeeded,
                        completed_units: 1,
                        total_units: Some(1),
                        artifact_id: Some("art-bk-88".into()),
                        error: None,
                    }))),
                    Request::ArtifactsRead { offset: 0, .. } => {
                        Ok(Outcome::Ok(Reply::Artifact(netfacet_protocol::ArtifactChunk {
                            artifact_id: "art-bk-88".into(),
                            name: "backup.db".into(),
                            total_bytes: 12,
                            offset: 0,
                            data: b"SQLite-demo!".to_vec(),
                            eof: true,
                        })))
                    }
                    Request::ArtifactsRelease { .. } => {
                        self.released = true;
                        Ok(Outcome::Ok(Reply::Ack))
                    }
                    other => panic!("unexpected backup request: {other:?}"),
                }
            }
        }

        let dir = std::env::temp_dir().join(format!("netfacet_uac_bk_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("backup.db");

        let (outcome, _) = win_uac::test_helpers::run_isolated_pair(
            ElevatedAction::BackupToPath {
                dest_path: dest.clone(),
            },
            None,
            None,
            None,
            None,
            || Ok(MockBackupBackend { released: false }),
        );
        assert_eq!(
            outcome,
            ElevatedOutcome::BackupSaved {
                dest_path: dest.clone(),
                bytes_written: 12
            }
        );
        assert_eq!(std::fs::read(&dest).unwrap(), b"SQLite-demo!");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn elevated_post_send_pipe_break_returns_unknown_after_send_without_replay() {
        struct DropAfterSendBackend {
            calls: usize,
        }
        impl win_uac::ElevatedServiceBackend for DropAfterSendBackend {
            fn send_and_recv(
                &mut self,
                _req: Request,
                _timeout: Duration,
            ) -> Result<Outcome, (bool, String)> {
                self.calls += 1;
                assert_eq!(self.calls, 1, "MUST NEVER replay after post-send failure");
                Err((true, "simulated pipe broken after write".into()))
            }
        }

        let (outcome, _) = win_uac::test_helpers::run_isolated_pair(
            ElevatedAction::SingleRequest {
                request: Request::FirewallSetManagement {
                    enabled: false,
                    expected_revision: 1,
                },
            },
            None,
            None,
            None,
            None,
            || Ok(DropAfterSendBackend { calls: 0 }),
        );
        assert!(
            matches!(outcome, ElevatedOutcome::UnknownAfterSend(_)),
            "post-send break must return UnknownAfterSend, got {outcome:?}"
        );
    }
}
