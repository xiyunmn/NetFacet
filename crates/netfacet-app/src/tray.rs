//! Native Windows system tray (`Shell_NotifyIconW`), native Shell system notifications
//! (`NIF_INFO` + `NIN_BALLOONUSERCLICK`), window show/hide/minimize helpers, and Low-Memory
//! tray notification watching.
//!
//! Uses a lightweight hidden top-level window thread (`GetMessageW` = 0% idle CPU) so the tray
//! icon and native OS notifications stay alive across BOTH Balanced hide (`SW_HIDE`) and
//! Low-Memory hide (destroying the GPUI window & D3D11 surface while `QuitMode::Explicit`
//! keeps the lightweight process alive).
//! Every instance owns its own `(hWnd, uID)` and deterministically calls `NIM_DELETE` on exit.

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicIsize, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::Duration,
};

use netfacet_protocol::{Id, Level, NotificationRow, NotificationsQuery, PageRequest};
use netfacet_view_logic::{format::SizeBase, pages_logic::format_notification};

use crate::pipe_client::{PipeClientHandle, PipeCommand, PipeEvent, WakeSignal};

#[derive(Debug, Clone)]
pub enum TrayEvent {
    ShowWindow,
    OpenNotifications,
    HideToTray,
    SetLowMemoryMode(bool),
    QuitApp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemNotificationLevel {
    Info,
    Warning,
    Error,
}

impl From<Level> for SystemNotificationLevel {
    fn from(level: Level) -> Self {
        match level {
            Level::Info => Self::Info,
            Level::Warning => Self::Warning,
            Level::Error => Self::Error,
        }
    }
}

/// Honest delivery outcome for a Windows system notification request.
/// Explicitly separates OS Shell acceptance from guaranteed desktop toast visibility
/// (Focus Assist / Quiet Hours / Windows notification settings may suppress visual display).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemNotificationDelivery {
    /// `Shell_NotifyIconW(NIM_MODIFY, NIF_INFO)` returned `TRUE`.
    AcceptedByOsShell,
    /// Tray icon is not registered or Explorer `Shell_TrayWnd` host is unavailable.
    UnavailableNoShellHost(String),
    /// Windows Shell explicitly rejected the notification call.
    RejectedByOs { code: u32, detail: String },
    /// Suppressed locally because `win_notifications` preference is disabled.
    SuppressedByPreference,
}

impl SystemNotificationDelivery {
    pub fn summary(&self) -> String {
        match self {
            Self::AcceptedByOsShell => {
                "系统通知已提交至 Windows Shell（是否桌面弹窗受系统通知设置与专注助手影响）".into()
            }
            Self::UnavailableNoShellHost(reason) => {
                format!("系统通知不可用（无任务栏宿主）：{reason}")
            }
            Self::RejectedByOs { code, detail } => {
                format!("Windows 拒绝了系统通知（0x{code:08x}）：{detail}")
            }
            Self::SuppressedByPreference => "已按本地偏好关闭 Windows 系统通知".into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TrayStatusSnapshot {
    pub window_visible: bool,
    pub low_memory_mode: bool,
    pub demo_mode: bool,
}

impl Default for TrayStatusSnapshot {
    fn default() -> Self {
        Self {
            window_visible: true,
            low_memory_mode: false,
            demo_mode: false,
        }
    }
}

pub type CustomNotifierFn =
    Arc<dyn Fn(&str, &str, SystemNotificationLevel) -> SystemNotificationDelivery + Send + Sync>;

#[cfg(windows)]
#[derive(Debug)]
struct BalloonDispatchRequest {
    title: String,
    body: String,
    level: SystemNotificationLevel,
    reply_tx: mpsc::SyncSender<SystemNotificationDelivery>,
}

#[derive(Clone)]
enum SystemNotifierInner {
    #[cfg(windows)]
    Win32Tray {
        msg_hwnd_raw: Arc<AtomicIsize>,
        icon_registered: Arc<AtomicBool>,
        registration_error: Arc<Mutex<Option<String>>>,
        balloon_queue: Arc<Mutex<VecDeque<BalloonDispatchRequest>>>,
    },
    Custom(CustomNotifierFn),
    Unavailable(String),
}

/// Cloneable handle for sending native Windows Shell system notifications (`NIF_INFO`).
/// Shared between `NetFacetApp` (foreground / Balanced hide) and `TrayNotificationWatcher`
/// (Low-Memory mode when the GPUI window & Entity have been destroyed).
#[derive(Clone)]
pub struct SystemNotifier {
    inner: SystemNotifierInner,
}

impl SystemNotifier {
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            inner: SystemNotifierInner::Unavailable(reason.into()),
        }
    }

    pub fn custom<F>(f: F) -> Self
    where
        F: Fn(&str, &str, SystemNotificationLevel) -> SystemNotificationDelivery
            + Send
            + Sync
            + 'static,
    {
        Self {
            inner: SystemNotifierInner::Custom(Arc::new(f)),
        }
    }

    pub fn is_shell_ready(&self) -> bool {
        match &self.inner {
            #[cfg(windows)]
            SystemNotifierInner::Win32Tray {
                msg_hwnd_raw,
                icon_registered,
                ..
            } => msg_hwnd_raw.load(Ordering::Acquire) != 0 && icon_registered.load(Ordering::Acquire),
            SystemNotifierInner::Custom(_) => true,
            SystemNotifierInner::Unavailable(_) => false,
        }
    }

    pub fn unavailable_reason(&self) -> Option<String> {
        match &self.inner {
            #[cfg(windows)]
            SystemNotifierInner::Win32Tray {
                msg_hwnd_raw,
                icon_registered,
                registration_error,
                ..
            } => {
                if msg_hwnd_raw.load(Ordering::Acquire) != 0
                    && icon_registered.load(Ordering::Acquire)
                {
                    None
                } else {
                    Some(
                        registration_error
                            .lock()
                            .unwrap()
                            .clone()
                            .unwrap_or_else(|| {
                                "托盘图标未注册（当前会话可能无 Explorer 任务栏宿主）".into()
                            }),
                    )
                }
            }
            SystemNotifierInner::Custom(_) => None,
            SystemNotifierInner::Unavailable(reason) => Some(reason.clone()),
        }
    }

    pub fn notify(
        &self,
        title: &str,
        body: &str,
        level: SystemNotificationLevel,
    ) -> SystemNotificationDelivery {
        match &self.inner {
            #[cfg(windows)]
            SystemNotifierInner::Win32Tray {
                msg_hwnd_raw,
                icon_registered,
                registration_error,
                balloon_queue,
            } => {
                let hwnd = msg_hwnd_raw.load(Ordering::Acquire);
                if hwnd == 0 || !icon_registered.load(Ordering::Acquire) {
                    let reason = registration_error
                        .lock()
                        .unwrap()
                        .clone()
                        .unwrap_or_else(|| "托盘图标未注册（当前会话可能无 Explorer 任务栏宿主）".into());
                    return SystemNotificationDelivery::UnavailableNoShellHost(reason);
                }
                let (reply_tx, reply_rx) = mpsc::sync_channel(1);
                {
                    let mut q = balloon_queue.lock().unwrap();
                    if q.len() >= 16 {
                        q.pop_front();
                    }
                    q.push_back(BalloonDispatchRequest {
                        title: title.to_string(),
                        body: body.to_string(),
                        level,
                        reply_tx,
                    });
                }
                if !win_tray::post_show_balloon(hwnd) {
                    return SystemNotificationDelivery::UnavailableNoShellHost(
                        "托盘消息窗口已关闭，无法投递系统通知".into(),
                    );
                }
                match reply_rx.recv_timeout(Duration::from_secs(2)) {
                    Ok(delivery) => delivery,
                    Err(_) => SystemNotificationDelivery::RejectedByOs {
                        code: 1460, // ERROR_TIMEOUT
                        detail: "等待 Windows 托盘线程执行 Shell_NotifyIconW(NIF_INFO) 超时".into(),
                    },
                }
            }
            SystemNotifierInner::Custom(f) => f(title, body, level),
            SystemNotifierInner::Unavailable(reason) => {
                SystemNotificationDelivery::UnavailableNoShellHost(reason.clone())
            }
        }
    }
}

/// Shared deduplication & preference cursor across `NetFacetApp` and `TrayNotificationWatcher`.
/// Prevents double notifications across Balanced/Low-Memory transitions and prevents flooding
/// historical notifications on initial connection.
#[derive(Debug, Clone)]
pub struct NotificationDedupState {
    pub enabled: bool,
    pub baseline_initialized: bool,
    pub last_notified_id: Option<Id>,
    pub last_delivery: Option<SystemNotificationDelivery>,
    pub size_base: SizeBase,
    pub app_names: HashMap<Id, String>,
    pub device_names: HashMap<Id, String>,
}

impl NotificationDedupState {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            baseline_initialized: false,
            last_notified_id: None,
            last_delivery: None,
            size_base: SizeBase::Iec1024,
            app_names: HashMap::new(),
            device_names: HashMap::new(),
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn update_context(
        &mut self,
        size_base: SizeBase,
        app_names: HashMap<Id, String>,
        device_names: HashMap<Id, String>,
    ) {
        self.size_base = size_base;
        self.app_names = app_names;
        self.device_names = device_names;
    }

    /// Seeds baseline without emitting notifications on first list load, or returns strictly new
    /// unread notifications (`id > last_notified_id`) sorted oldest-to-newest (capped at 3/burst)
    /// along with formatted `(title, body, level)` payloads.
    pub fn take_new_formatted(
        &mut self,
        rows: &[NotificationRow],
    ) -> (bool, Vec<(String, String, SystemNotificationLevel)>) {
        let max_id = rows.iter().map(|r| r.id).max();
        if !self.baseline_initialized {
            self.baseline_initialized = true;
            if let Some(m) = max_id {
                self.last_notified_id = Some(self.last_notified_id.map_or(m, |prev| prev.max(m)));
            }
            return (self.enabled, Vec::new());
        }
        let cursor = self.last_notified_id.unwrap_or(0);
        let mut fresh: Vec<NotificationRow> = rows
            .iter()
            .filter(|r| !r.read && r.id > cursor)
            .cloned()
            .collect();
        if let Some(m) = max_id {
            self.last_notified_id = Some(cursor.max(m));
        }
        if !self.enabled || fresh.is_empty() {
            return (self.enabled, Vec::new());
        }
        fresh.sort_by_key(|r| r.id);
        let skipped = fresh.len().saturating_sub(3);
        let batch = if skipped > 0 {
            fresh.split_off(skipped)
        } else {
            fresh
        };
        let mut out = Vec::with_capacity(batch.len());
        for (ix, row) in batch.iter().enumerate() {
            let fmt = format_notification(row, &self.app_names, &self.device_names, self.size_base);
            let body = if ix == 0 && skipped > 0 {
                format!("（另有 {skipped} 条未读提醒）{}", fmt.summary)
            } else {
                fmt.summary
            };
            out.push((fmt.title, body, SystemNotificationLevel::from(row.level)));
        }
        (self.enabled, out)
    }
}

/// Dispatches any newly-arrived unread notifications in `rows` through `notifier` using shared
/// `dedup` state, returning the latest `SystemNotificationDelivery` outcome (if any dispatched
/// or suppressed).
pub fn dispatch_system_notifications(
    dedup: &Arc<Mutex<NotificationDedupState>>,
    notifier: &SystemNotifier,
    rows: &[NotificationRow],
) -> Option<SystemNotificationDelivery> {
    let (enabled, fresh) = {
        let mut guard = dedup.lock().unwrap();
        guard.take_new_formatted(rows)
    };
    if fresh.is_empty() {
        if !enabled && rows.iter().any(|r| !r.read) {
            let mut guard = dedup.lock().unwrap();
            guard.last_delivery = Some(SystemNotificationDelivery::SuppressedByPreference);
            return guard.last_delivery.clone();
        }
        return None;
    }
    let mut last = None;
    for (title, body, level) in fresh {
        let delivery = notifier.notify(&title, &body, level);
        last = Some(delivery);
    }
    if let Some(ref d) = last {
        dedup.lock().unwrap().last_delivery = Some(d.clone());
    }
    last
}

/// Lightweight service notification watcher owned by the desktop tray shell during Low-Memory
/// hide (when `NetFacetApp` Entity and GPUI window are destroyed).
///
/// Connects to `NetFacetService` ONLY to watch `WatchNotifications { enabled: true }` and fetch
/// unread notifications when `NotificationsChanged` arrives—zero 1Hz live stream, zero GPU/UI.
pub struct TrayNotificationWatcher {
    pipe: Option<PipeClientHandle>,
    wake: Arc<WakeSignal>,
    dedup: Arc<Mutex<NotificationDedupState>>,
    notifier: SystemNotifier,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    query_seq: u64,
}

impl TrayNotificationWatcher {
    /// Spawns a production Low-Memory tray watcher using a real `NetFacetService` named-pipe client.
    pub fn spawn_live(
        dedup: Arc<Mutex<NotificationDedupState>>,
        notifier: SystemNotifier,
    ) -> Self {
        let wake = WakeSignal::new();
        let pipe = PipeClientHandle::spawn(Arc::clone(&wake));
        pipe.send(PipeCommand::Connect);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let wake_bg = Arc::clone(&wake);
        let dedup_bg = Arc::clone(&dedup);
        let notifier_bg = notifier.clone();

        let (pipe_slot_tx, pipe_slot_rx) = mpsc::sync_channel(1);
        let _ = pipe_slot_tx.send(pipe);

        let worker = std::thread::Builder::new()
            .name("netfacet-tray-notif".into())
            .spawn(move || {
                let Ok(pipe) = pipe_slot_rx.recv() else {
                    return;
                };
                let mut seq = 1u64;
                while !stop_bg.load(Ordering::Acquire) {
                    let events = pipe.drain_events();
                    if events.is_empty() {
                        wake_bg.wait_blocking_timeout(Duration::from_millis(250));
                        continue;
                    }
                    Self::handle_events(&pipe, &dedup_bg, &notifier_bg, &mut seq, events);
                }
                drop(pipe);
            })
            .ok();

        Self {
            pipe: None,
            wake,
            dedup,
            notifier,
            stop,
            worker,
            query_seq: 1,
        }
    }

    /// Creates a deterministic, thread-free watcher backed by a controllable `PipeClientHandle`
    /// for isolated testing of Low-Memory notification delivery without real OS service pipes.
    pub fn with_pipe_for_test(
        pipe: PipeClientHandle,
        wake: Arc<WakeSignal>,
        dedup: Arc<Mutex<NotificationDedupState>>,
        notifier: SystemNotifier,
    ) -> Self {
        pipe.send(PipeCommand::Connect);
        Self {
            pipe: Some(pipe),
            wake,
            dedup,
            notifier,
            stop: Arc::new(AtomicBool::new(false)),
            worker: None,
            query_seq: 1,
        }
    }

    /// Drives one synchronous event batch for thread-free test instances created via `with_pipe_for_test`.
    pub fn poll_once(&mut self) {
        if let Some(pipe) = self.pipe.as_ref() {
            let events = pipe.drain_events();
            Self::handle_events(
                pipe,
                &self.dedup,
                &self.notifier,
                &mut self.query_seq,
                events,
            );
        }
    }

    fn handle_events(
        pipe: &PipeClientHandle,
        dedup: &Arc<Mutex<NotificationDedupState>>,
        notifier: &SystemNotifier,
        seq: &mut u64,
        events: Vec<PipeEvent>,
    ) {
        for ev in events {
            match ev {
                PipeEvent::Connected(_) => {
                    pipe.send(PipeCommand::WatchNotifications { enabled: true });
                    *seq = seq.saturating_add(1);
                    pipe.send(PipeCommand::FetchNotifications {
                        query_seq: *seq,
                        query: NotificationsQuery {
                            unread_only: true,
                            kinds: vec![],
                            page: PageRequest {
                                limit: 20,
                                cursor: None,
                            },
                        },
                    });
                }
                PipeEvent::NotificationsChanged { .. } => {
                    *seq = seq.saturating_add(1);
                    pipe.send(PipeCommand::FetchNotifications {
                        query_seq: *seq,
                        query: NotificationsQuery {
                            unread_only: true,
                            kinds: vec![],
                            page: PageRequest {
                                limit: 20,
                                cursor: None,
                            },
                        },
                    });
                }
                PipeEvent::NotificationsLoaded {
                    result: Ok(snap),
                    ..
                } => {
                    let _ = dispatch_system_notifications(dedup, notifier, &snap.page.rows);
                }
                _ => {}
            }
        }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.wake.notify();
        self.pipe = None;
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for TrayNotificationWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

pub struct TrayController {
    events: Arc<Mutex<VecDeque<TrayEvent>>>,
    status: Arc<Mutex<TrayStatusSnapshot>>,
    wake_ui: Arc<WakeSignal>,
    icon_registered: Arc<AtomicBool>,
    registration_error: Arc<Mutex<Option<String>>>,
    #[cfg(windows)]
    msg_hwnd_raw: Arc<AtomicIsize>,
    #[cfg(windows)]
    balloon_queue: Arc<Mutex<VecDeque<BalloonDispatchRequest>>>,
    thread: Option<JoinHandle<()>>,
}

impl TrayController {
    pub fn spawn(
        initial_status: TrayStatusSnapshot,
        wake_ui: Arc<WakeSignal>,
    ) -> Result<Self, String> {
        let events = Arc::new(Mutex::new(VecDeque::with_capacity(16)));
        let status = Arc::new(Mutex::new(initial_status));
        let icon_registered = Arc::new(AtomicBool::new(false));
        let registration_error = Arc::new(Mutex::new(None));

        #[cfg(windows)]
        {
            let balloon_queue = Arc::new(Mutex::new(VecDeque::with_capacity(8)));
            let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<isize, String>>(1);
            let ev_bg = Arc::clone(&events);
            let st_bg = Arc::clone(&status);
            let wk_bg = Arc::clone(&wake_ui);
            let reg_bg = Arc::clone(&icon_registered);
            let err_bg = Arc::clone(&registration_error);
            let bq_bg = Arc::clone(&balloon_queue);

            let thread = std::thread::Builder::new()
                .name("netfacet-tray".into())
                .spawn(move || {
                    win_tray::run_tray_loop(ready_tx, ev_bg, st_bg, wk_bg, reg_bg, err_bg, bq_bg);
                })
                .map_err(|e| format!("创建托盘线程失败：{e}"))?;

            let msg_hwnd_raw = ready_rx
                .recv()
                .map_err(|_| "托盘线程异常退出".to_string())??;

            Ok(Self {
                events,
                status,
                wake_ui,
                icon_registered,
                registration_error,
                msg_hwnd_raw: Arc::new(AtomicIsize::new(msg_hwnd_raw)),
                balloon_queue,
                thread: Some(thread),
            })
        }

        #[cfg(not(windows))]
        {
            Ok(Self {
                events,
                status,
                wake_ui,
                icon_registered,
                registration_error,
                thread: None,
            })
        }
    }

    pub fn system_notifier(&self) -> SystemNotifier {
        #[cfg(windows)]
        {
            SystemNotifier {
                inner: SystemNotifierInner::Win32Tray {
                    msg_hwnd_raw: Arc::clone(&self.msg_hwnd_raw),
                    icon_registered: Arc::clone(&self.icon_registered),
                    registration_error: Arc::clone(&self.registration_error),
                    balloon_queue: Arc::clone(&self.balloon_queue),
                },
            }
        }
        #[cfg(not(windows))]
        {
            SystemNotifier::unavailable("非 Windows 平台无托盘通知宿主")
        }
    }

    pub fn is_icon_registered(&self) -> bool {
        self.icon_registered.load(Ordering::Acquire)
    }

    pub fn registration_error(&self) -> Option<String> {
        self.registration_error.lock().unwrap().clone()
    }

    pub fn update_status(&self, window_visible: bool, low_memory_mode: bool, demo_mode: bool) {
        let mut st = self.status.lock().unwrap();
        st.window_visible = window_visible;
        st.low_memory_mode = low_memory_mode;
        st.demo_mode = demo_mode;
    }

    pub fn drain_events(&self) -> Vec<TrayEvent> {
        let mut guard = self.events.lock().unwrap();
        guard.drain(..).collect()
    }

    pub fn wake_signal(&self) -> Arc<WakeSignal> {
        Arc::clone(&self.wake_ui)
    }

    pub fn shutdown(&mut self) {
        #[cfg(windows)]
        {
            let hwnd = self.msg_hwnd_raw.swap(0, Ordering::AcqRel);
            if hwnd != 0 {
                win_tray::post_close(hwnd);
            }
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for TrayController {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(windows)]
pub fn window_hwnd(window: &gpui_kit::Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

#[cfg(not(windows))]
pub fn window_hwnd(_window: &gpui_kit::Window) -> Option<isize> {
    None
}

#[cfg(windows)]
pub fn hide_hwnd(hwnd: isize) {
    use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::*};
    if hwnd != 0 {
        unsafe {
            // Do not synchronously reenter GPUI's window callbacks while App is borrowed.
            let _ = ShowWindowAsync(HWND(hwnd as *mut std::ffi::c_void), SW_HIDE);
        }
    }
}

#[cfg(not(windows))]
pub fn hide_hwnd(_hwnd: isize) {}

#[cfg(windows)]
pub fn show_hwnd_async(hwnd: isize) {
    use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::*};
    if hwnd != 0 {
        let h = HWND(hwnd as *mut std::ffi::c_void);
        unsafe {
            let command = if IsIconic(h).as_bool() { SW_RESTORE } else { SW_SHOW };
            let _ = ShowWindowAsync(h, command);
            // The caller activates through GPUI, whose Windows implementation schedules
            // focus outside the current mutable App borrow.
        }
    }
}

#[cfg(not(windows))]
pub fn show_hwnd_async(_hwnd: isize) {}

#[cfg(windows)]
pub fn is_hwnd_minimized(hwnd: isize) -> bool {
    use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::IsIconic};
    if hwnd == 0 {
        return false;
    }
    unsafe { IsIconic(HWND(hwnd as *mut std::ffi::c_void)).as_bool() }
}

#[cfg(not(windows))]
pub fn is_hwnd_minimized(_hwnd: isize) -> bool {
    false
}

#[cfg(windows)]
mod win_tray {
    use super::*;
    use std::mem::size_of;
    use windows::{
        Win32::{
            Foundation::*,
            System::LibraryLoader::GetModuleHandleW,
            UI::{Shell::*, WindowsAndMessaging::*},
        },
        core::PCWSTR,
    };

    const WM_TRAYICON: u32 = WM_APP + 101;
    const WM_TRAY_SHOW_BALLOON: u32 = WM_APP + 102;
    const TRAY_UID: u32 = 1;
    const CMD_TOGGLE_VISIBILITY: usize = 1001;
    const CMD_MODE_BALANCED: usize = 1002;
    const CMD_MODE_LOW_MEM: usize = 1003;
    const CMD_QUIT: usize = 1004;

    struct TrayWndState {
        events: Arc<Mutex<VecDeque<TrayEvent>>>,
        status: Arc<Mutex<TrayStatusSnapshot>>,
        wake_ui: Arc<WakeSignal>,
        icon_registered: Arc<AtomicBool>,
        registration_error: Arc<Mutex<Option<String>>>,
        balloon_queue: Arc<Mutex<VecDeque<BalloonDispatchRequest>>>,
        taskbar_created_msg: u32,
        icon: HICON,
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn copy_utf16_nul(dst: &mut [u16], src: &str) {
        dst.fill(0);
        if dst.is_empty() {
            return;
        }
        let max_units = dst.len() - 1;
        let mut written = 0usize;
        for ch in src.chars() {
            let mut buf = [0u16; 2];
            let units = ch.encode_utf16(&mut buf);
            if written + units.len() > max_units {
                break;
            }
            dst[written..written + units.len()].copy_from_slice(units);
            written += units.len();
        }
    }

    pub fn post_close(hwnd_raw: isize) {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(hwnd_raw as *mut std::ffi::c_void)),
                WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }

    pub fn post_show_balloon(hwnd_raw: isize) -> bool {
        if hwnd_raw == 0 {
            return false;
        }
        unsafe {
            PostMessageW(
                Some(HWND(hwnd_raw as *mut std::ffi::c_void)),
                WM_TRAY_SHOW_BALLOON,
                WPARAM(0),
                LPARAM(0),
            )
            .is_ok()
        }
    }

    fn make_nid(hwnd: HWND, icon: HICON, demo_mode: bool) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_UID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAYICON,
            hIcon: icon,
            ..Default::default()
        };
        let tip = if demo_mode {
            "NetFacet（演示模式）"
        } else {
            "NetFacet"
        };
        copy_utf16_nul(&mut nid.szTip, tip);
        nid
    }

    fn add_tray_icon(hwnd: HWND, state: &TrayWndState) -> bool {
        let demo = state.status.lock().unwrap().demo_mode;
        let nid = make_nid(hwnd, state.icon, demo);
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() };
        state.icon_registered.store(ok, Ordering::Release);
        if ok {
            *state.registration_error.lock().unwrap() = None;
        }
        ok
    }

    fn remove_tray_icon(hwnd: HWND, state: &TrayWndState) {
        let nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_UID,
            ..Default::default()
        };
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
        state.icon_registered.store(false, Ordering::Release);
    }

    fn dispatch_queued_balloons(hwnd: HWND, state: &TrayWndState) {
        let items: Vec<BalloonDispatchRequest> = {
            let mut q = state.balloon_queue.lock().unwrap();
            q.drain(..).collect()
        };
        for req in items {
            if !state.icon_registered.load(Ordering::Acquire) {
                let reason = state
                    .registration_error
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_else(|| "托盘图标未注册（可能无 Explorer 任务栏宿主）".into());
                let _ = req
                    .reply_tx
                    .send(SystemNotificationDelivery::UnavailableNoShellHost(reason));
                continue;
            }
            let mut nid = NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: TRAY_UID,
                uFlags: NIF_INFO,
                dwInfoFlags: match req.level {
                    SystemNotificationLevel::Info => NIIF_INFO,
                    SystemNotificationLevel::Warning => NIIF_WARNING,
                    SystemNotificationLevel::Error => NIIF_ERROR,
                } | NIIF_RESPECT_QUIET_TIME,
                ..Default::default()
            };
            copy_utf16_nul(&mut nid.szInfoTitle, &req.title);
            copy_utf16_nul(&mut nid.szInfo, &req.body);
            let ok = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() };
            let delivery = if ok {
                SystemNotificationDelivery::AcceptedByOsShell
            } else {
                let err = unsafe { GetLastError().0 };
                SystemNotificationDelivery::RejectedByOs {
                    code: err,
                    detail: "Shell_NotifyIconW(NIM_MODIFY, NIF_INFO) 返回失败".into(),
                }
            };
            let _ = req.reply_tx.send(delivery);
        }
    }

    fn push_tray_event(state: &TrayWndState, ev: TrayEvent) {
        {
            let mut guard = state.events.lock().unwrap();
            if guard.len() >= 32 {
                guard.pop_front();
            }
            guard.push_back(ev);
        }
        state.wake_ui.notify();
    }

    fn show_context_menu(hwnd: HWND, state: &TrayWndState) {
        let snap = state.status.lock().unwrap().clone();
        unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            let toggle_text = wide(if snap.window_visible {
                "隐藏至托盘"
            } else {
                "显示 NetFacet"
            });
            let bal_text = wide(if !snap.low_memory_mode {
                "✓ 托盘模式：平衡（快速唤醒）"
            } else {
                "  托盘模式：平衡（快速唤醒）"
            });
            let low_text = wide(if snap.low_memory_mode {
                "✓ 托盘模式：低内存优先（释放界面）"
            } else {
                "  托盘模式：低内存优先（释放界面）"
            });
            let quit_text = wide("退出 NetFacet");

            let _ = AppendMenuW(
                menu,
                MF_STRING,
                CMD_TOGGLE_VISIBILITY,
                PCWSTR(toggle_text.as_ptr()),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                CMD_MODE_BALANCED,
                PCWSTR(bal_text.as_ptr()),
            );
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                CMD_MODE_LOW_MEM,
                PCWSTR(low_text.as_ptr()),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, PCWSTR(quit_text.as_ptr()));

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_LEFTALIGN | TPM_NONOTIFY | TPM_RETURNCMD,
                pt.x,
                pt.y,
                Some(0),
                hwnd,
                None,
            );
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);

            match cmd.0 as usize {
                CMD_TOGGLE_VISIBILITY => {
                    if snap.window_visible {
                        push_tray_event(state, TrayEvent::HideToTray);
                    } else {
                        push_tray_event(state, TrayEvent::ShowWindow);
                    }
                }
                CMD_MODE_BALANCED => {
                    push_tray_event(state, TrayEvent::SetLowMemoryMode(false));
                }
                CMD_MODE_LOW_MEM => {
                    push_tray_event(state, TrayEvent::SetLowMemoryMode(true));
                }
                CMD_QUIT => {
                    push_tray_event(state, TrayEvent::QuitApp);
                }
                _ => {}
            }
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TrayWndState };
        if !ptr.is_null() {
            let state = unsafe { &*ptr };
            if msg == WM_TRAYICON {
                let mouse_msg = (lparam.0 & 0xffff) as u32;
                match mouse_msg {
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                        push_tray_event(state, TrayEvent::ShowWindow);
                        return LRESULT(0);
                    }
                    NIN_BALLOONUSERCLICK => {
                        push_tray_event(state, TrayEvent::OpenNotifications);
                        return LRESULT(0);
                    }
                    WM_RBUTTONUP | WM_CONTEXTMENU => {
                        show_context_menu(hwnd, state);
                        return LRESULT(0);
                    }
                    _ => {}
                }
            } else if msg == WM_TRAY_SHOW_BALLOON {
                dispatch_queued_balloons(hwnd, state);
                return LRESULT(0);
            } else if state.taskbar_created_msg != 0 && msg == state.taskbar_created_msg {
                add_tray_icon(hwnd, state);
                return LRESULT(0);
            } else if msg == WM_CLOSE {
                remove_tray_icon(hwnd, state);
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return LRESULT(0);
            } else if msg == WM_DESTROY {
                remove_tray_icon(hwnd, state);
                unsafe {
                    PostQuitMessage(0);
                }
                return LRESULT(0);
            }
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    pub fn run_tray_loop(
        ready_tx: mpsc::SyncSender<Result<isize, String>>,
        events: Arc<Mutex<VecDeque<TrayEvent>>>,
        status: Arc<Mutex<TrayStatusSnapshot>>,
        wake_ui: Arc<WakeSignal>,
        icon_registered: Arc<AtomicBool>,
        registration_error: Arc<Mutex<Option<String>>>,
        balloon_queue: Arc<Mutex<VecDeque<BalloonDispatchRequest>>>,
    ) {
        let hinstance: HINSTANCE = match unsafe { GetModuleHandleW(None) } {
            Ok(m) => m.into(),
            Err(e) => {
                let _ = ready_tx.send(Err(format!("GetModuleHandleW 失败：{e}")));
                return;
            }
        };

        let class_name = wide(&format!("NetFacetTrayWindow_{}", std::process::id()));
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        let atom = unsafe { RegisterClassW(&wc) };
        if atom == 0 {
            let _ = ready_tx.send(Err("RegisterClassW 失败".into()));
            return;
        }

        // Use a hidden top-level window (`parent = None`, never shown) rather than `HWND_MESSAGE`:
        // Windows `Shell_NotifyIconW` and `TaskbarCreated` broadcasts require a top-level HWND.
        let hwnd = match unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_name.as_ptr()),
                PCWSTR(class_name.as_ptr()),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance),
                None,
            )
        } {
            Ok(h) => h,
            Err(e) => {
                unsafe {
                    let _ = UnregisterClassW(PCWSTR(class_name.as_ptr()), Some(hinstance));
                }
                let _ = ready_tx.send(Err(format!("创建托盘消息窗口失败：{e}")));
                return;
            }
        };

        let (icon, icon_owned) = crate::brand::load_tray_hicon();
        let tb_name = wide("TaskbarCreated");
        let taskbar_created_msg = unsafe { RegisterWindowMessageW(PCWSTR(tb_name.as_ptr())) };

        let state = Box::new(TrayWndState {
            events,
            status,
            wake_ui,
            icon_registered,
            registration_error: Arc::clone(&registration_error),
            balloon_queue,
            taskbar_created_msg,
            icon,
        });
        let state_ptr = Box::into_raw(state);
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        }

        let state_ref = unsafe { &*state_ptr };
        let added = add_tray_icon(hwnd, state_ref);
        if !added {
            let err = unsafe { GetLastError() };
            *registration_error.lock().unwrap() = Some(format!(
                "Shell_NotifyIconW(NIM_ADD) 失败（Win32 错误 0x{:08x}，可能当前桌面无 Shell_TrayWnd 任务栏宿主）",
                err.0
            ));
            // Keep the hidden top-level window alive so `TaskbarCreated` can auto-register if Explorer starts.
        }

        let _ = ready_tx.send(Ok(hwnd.0 as isize));

        let mut msg = MSG::default();
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = UnregisterClassW(PCWSTR(class_name.as_ptr()), Some(hinstance));
            drop(Box::from_raw(state_ptr));
            if icon_owned && !icon.is_invalid() {
                let _ = DestroyIcon(icon);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use netfacet_protocol::{
        Hello, MAX_FRAME_BYTES, NotificationKind, NotificationPayload, NotificationsSnapshot, Page,
        Permissions,
    };

    fn sample_notif(id: Id, app_id: Id, read: bool) -> NotificationRow {
        NotificationRow {
            id,
            kind: NotificationKind::NewApp,
            level: Level::Warning,
            first_ms: 1_796_890_000_000 + id * 1000,
            last_ms: 1_796_890_000_000 + id * 1000,
            occurrences: 1,
            read,
            payload: NotificationPayload::App {
                app_id,
                process: None,
            },
        }
    }

    fn sample_hello() -> Hello {
        Hello {
            protocol_version: netfacet_protocol::PROTOCOL_VERSION,
            service_version: "0.1.0".into(),
            service_epoch: "epoch-1".into(),
            now_ms: 1_796_890_000_000,
            history_time_zone: "China Standard Time".into(),
            permissions: Permissions {
                read: true,
                manage_machine: false,
            },
            max_frame_bytes: MAX_FRAME_BYTES,
            components: vec![],
        }
    }

    #[test]
    fn dedup_and_low_memory_watcher_prevent_double_delivery_and_surface_honest_status() {
        let delivered = Arc::new(Mutex::new(Vec::<(String, String, SystemNotificationLevel)>::new()));
        let delivered_bg = Arc::clone(&delivered);
        let notifier = SystemNotifier::custom(move |title, body, level| {
            delivered_bg
                .lock()
                .unwrap()
                .push((title.to_string(), body.to_string(), level));
            SystemNotificationDelivery::AcceptedByOsShell
        });
        let dedup = Arc::new(Mutex::new(NotificationDedupState::new(true)));
        dedup.lock().unwrap().app_names.insert(101, "AlphaApp".into());
        dedup.lock().unwrap().app_names.insert(102, "BetaApp".into());

        // 1. Initial load in foreground/Balanced seeds baseline (id=10) without spamming old items
        let res0 = dispatch_system_notifications(
            &dedup,
            &notifier,
            &[sample_notif(10, 100, false)],
        );
        assert!(res0.is_none());
        assert!(delivered.lock().unwrap().is_empty());

        // 2. Window enters Low-Memory mode -> TrayNotificationWatcher takes over with shared dedup!
        let wake = WakeSignal::new();
        let (pipe, driver) = PipeClientHandle::controllable(Arc::clone(&wake));
        let mut watcher = TrayNotificationWatcher::with_pipe_for_test(
            pipe,
            wake,
            Arc::clone(&dedup),
            notifier.clone(),
        );
        let cmds0 = driver.drain_commands();
        assert!(matches!(cmds0.as_slice(), [PipeCommand::Connect]));

        driver.push_event(PipeEvent::Connected(sample_hello()));
        watcher.poll_once();
        let cmds1 = driver.drain_commands();
        assert!(cmds1
            .iter()
            .any(|c| matches!(c, PipeCommand::WatchNotifications { enabled: true })));
        assert!(cmds1
            .iter()
            .any(|c| matches!(c, PipeCommand::FetchNotifications { .. })));

        // New notification #11 arrives while UI window is destroyed!
        driver.push_event(PipeEvent::NotificationsChanged {
            unread_count: 2,
            last_id: Some(11),
        });
        watcher.poll_once();
        let cmds2 = driver.drain_commands();
        assert!(cmds2
            .iter()
            .any(|c| matches!(c, PipeCommand::FetchNotifications { .. })));

        driver.push_event(PipeEvent::NotificationsLoaded {
            query_seq: 3,
            result: Ok(NotificationsSnapshot {
                unread_count: 2,
                page: Page {
                    snapshot_id: "n-snap-1".into(),
                    as_of_ms: 1_796_890_011_000,
                    rows: vec![sample_notif(11, 101, false), sample_notif(10, 100, false)],
                    next_cursor: None,
                },
            }),
        });
        watcher.poll_once();
        assert_eq!(delivered.lock().unwrap().len(), 1);
        assert!(
            delivered.lock().unwrap()[0].0.contains("AlphaApp")
                || delivered.lock().unwrap()[0].1.contains("AlphaApp"),
            "notification text should mention AlphaApp: {:?}",
            delivered.lock().unwrap()[0]
        );
        assert_eq!(
            dedup.lock().unwrap().last_delivery,
            Some(SystemNotificationDelivery::AcceptedByOsShell)
        );

        // 3. User restores window -> watcher stops, pipe drops, and UI re-reads same snapshot -> NO duplicate!
        watcher.stop();
        assert!(driver.is_handle_dropped());
        let dup_res = dispatch_system_notifications(
            &dedup,
            &notifier,
            &[sample_notif(11, 101, false), sample_notif(10, 100, false)],
        );
        assert!(dup_res.is_none());
        assert_eq!(
            delivered.lock().unwrap().len(),
            1,
            "must never double-notify on restore"
        );

        // 4. Unavailable shell host surfaces explicit non-success delivery (never lies)
        let unavailable = SystemNotifier::unavailable("无 Explorer 宿主");
        let err_res = dispatch_system_notifications(
            &dedup,
            &unavailable,
            &[sample_notif(12, 102, false)],
        );
        assert!(matches!(
            err_res,
            Some(SystemNotificationDelivery::UnavailableNoShellHost(ref m)) if m.contains("Explorer")
        ));
    }
}
