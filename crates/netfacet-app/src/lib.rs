//! Root window, navigation, and service event handling.

pub mod autostart;
pub mod app_log;
pub mod brand;
pub mod elevation;
pub mod icons;
pub mod package_sid;
pub mod pipe_client;
pub mod proxy_trace;
#[cfg(debug_assertions)]
pub mod service_smoke;
pub mod shell;
pub mod state;
pub mod theme;
pub mod timezone;
pub mod tray;
pub mod views;

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use gpui_kit::{
    Bounds, ClipboardItem, Context, DismissEvent, Entity, EntityId,
    FocusHandle, Focusable, FontWeight, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, ScrollHandle, Subscription, Task, TestSupportExt as _, Window,
    WindowAppearance, actions,
    assets::IconName,
    component::{
        Sizable as _, TitleBar,
        button::{Button, ButtonVariants as _},
        calendar::{CalendarState, Date as KitDate},
        h_flex,
        input::{InputEvent, InputState},
        menu::PopupMenu,
        popover::Popover,
        slider::{SliderEvent, SliderState},
        table::{TableEvent, TableState},
        v_flex,
    },
    div, img, point, prelude::*, px,
};
use jiff::civil;
use netfacet_protocol::{
    AppGrouping, AppIdentity, AppKind, AppRow, AppSegment, AppsQuery, Availability,
    ConnectionRow, ConnectionsQuery, DataSource, DevicePresence, DeviceRow, DeviceScan,
    DevicesQuery, Direction, ErrorCode, FirewallRow, FirewallSpec, Grain, GroupBy, HistoryQuery,
    HistoryResult, HistoryView as ProtoHistoryView, HostsQuery, Id, JobKind, JobState, JobStatus,
    LiveSubscribe, NetworkSelection, NotificationKind, NotificationSelection, NotificationsQuery,
    Outcome, PageRequest, PortKind, PortRow, PortsQuery, Reply, Request, RuleDraft, RuleFlags,
    RuleMatch, RulePatch, RuleRow, Scope, SettingsSection, Sort, SortField, TimeRange,
    TrafficFilter, Transport, WeekStart as ProtoWeekStart,
};
use netfacet_view_logic::{
    detail_state::DetailTarget,
    format::{clean_display_path, fmt_rate, fmt_size},
    history_nav::{
        Granularity, HistoryBucketKey, HistoryCsvOptions, HistoryDataset, HistoryDatasetQuery,
        HistoryQuerySnapshot, HistoryView, WeekStart, history_export_columns,
        is_network_eligible_for_scope, parse_and_validate_daily_hours,
        parse_and_validate_exact_hours, yyyymmdd_to_ymd,
    },
    overview_pie::{OverviewSliceKey, scope_supports_app_breakdown},
    pages_logic::{
        NotificationNavTarget, RealtimeConnSortField, ScanAdapterResolution,
        format_diagnostics_raw_report, format_notification, resolve_scan_adapter_candidates,
        service_supports_connection_route, validate_scan_ipv4_cidr,
    },
    rules_eval::TriState,
    selection::RowKey as LogicRowKey,
};

use crate::{
    autostart::AutostartController,
    brand::{brand_icon_small, ui_icon},
    elevation::{
        ElevatedAction, ElevatedOutcome, ElevatedSessionHandle, ElevatedUiEvent,
        open_file_location, request_requires_admin, start_uac_elevated_session,
    },
    icons::ExeIconCache,
    pipe_client::{
        HistoryPartKind, JobPurpose, MutationKind, PageKind, PipeClientHandle, PipeCommand,
        PipeEvent, ServiceConnectionState, ServiceSessionInfo, WakeSignal,
    },
    state::{
        AcceptedLiveStream, ActiveJobEntry, AppsQueryBindKey, BackendMode, ConnectionsSubTab,
        DEFAULT_CONN_ACTIVE_COLUMNS, DEFAULT_CONN_HOSTS_COLUMNS, DateSelection, FocusChartKind,
        HistorySectionSnapshot, JobOwner, LiveStreamKey, NavTab, NetFacetViewModel,
        OverviewEditDrag, OverviewLayoutPrefs, OverviewQueryKey, OverviewResizeEdge,
        OverviewWidgetId, OverviewWidgetLayout, PeriodPreset, Preferences, ProxyCatalogFilter,
        ProxyCatalogTab, QuickReturnContext, build_history_section_query,
        build_overview_trend_query, current_service_today_day, default_prefs_path,
        detail_target_for_app, make_detail_source_ctx, row_key_for_app_row,
    },
    theme::{Palette, ThemeMode, TypeToken, UiScale, sync_kit_theme, text_rem, ui_font},
    timezone::HistoryTimeZone,
    tray::{
        NotificationDedupState, SystemNotificationDelivery, SystemNotifier,
        dispatch_system_notifications,
    },
    views::{
        apps_page::{
            AppsPageHandlers, AppsTableDelegate, AppsVisibleRow, CtxCopyAppName, CtxCopyAppPath,
            CtxCreateFirewallRule, CtxEditAppRule, CtxOpenFileLocation,
            CtxToggleDisableCapture, CtxToggleExcludeFromTotal, CtxToggleHideFromRanking,
            CtxToggleProxyCore, CtxViewConnections, CtxViewDetails, render_apps_page,
        },
        connections_page::{
            ConnActiveDelegate, ConnHostsDelegate, ConnectionsHandlers, render_connections_page,
        },
        devices_page::{DevicesHandlers, render_devices_page},
        dialogs::{
            open_app_rule_dialog, open_confirm_dialog, open_device_merge_dialog,
            open_device_rename_dialog, open_firewall_rule_dialog, open_uac_confirm_dialog,
        },
        firewall_page::{FirewallHandlers, render_firewall_page},
        focus_chart_overlay::{FocusOverlayHandlers, render_focus_chart_overlay},
        history_page::{
            HistoryHandlers, HistoryScrollTracker, HistoryTimeInputs, build_history_dataset_result,
            render_history_page, scope_label,
        },
        live_waveform_panel::{LiveWaveConfig, LiveWaveEvent, LiveWaveformPanel},
        notifications_page::{NotificationsHandlers, render_notifications_page},
        other_pages::{
            DetailPanelHandlers, OverviewEditBounds, OverviewHandlers, OverviewPieHoverCheck,
            OverviewScrollHandles, build_overview_app_breakdown, render_about_page,
            render_detail_panel, render_overview_page,
        },
        overview_pie_panel::{OverviewPieEvent, OverviewPiePanel},
        overview_trend_chart::{
            OverviewTrendBucket, OverviewTrendHandlers, OverviewTrendModel,
            build_overview_trend_model,
        },
        proxy_catalog_modal::{ProxyCatalogModalHandlers, render_proxy_catalog_modal},
        settings_page::{SettingsHandlers, SettingsScrollTracker, SettingsSearchAction, render_settings_page},
        ui_kit::{SharedCalendarRange, nav_icon_for_tab, render_quick_return_pill, status_pill},
    },
};

actions!(netfacet, [CloseOverlay, QuitApp, ResetUiScale]);

pub type PipeClientFactory = Box<dyn Fn(Arc<WakeSignal>) -> PipeClientHandle>;
pub type ElevatedSessionFactory =
    Box<dyn Fn(&ElevatedAction, Arc<WakeSignal>) -> ElevatedSessionHandle>;

#[derive(Debug, Clone)]
struct PendingHistoryExport {
    dest_path: PathBuf,
    view: HistoryView,
    fingerprint: HistoryQuery,
    waiting_query_seq: Option<u64>,
    submitted_query_id: Option<String>,
    refreshed_once: bool,
}

#[derive(Debug, Clone)]
struct HistoryWaveSlot {
    primary: HistoryView,
    mirrors: Vec<HistoryView>,
    fingerprint: HistoryQuery,
    staged: Option<HistoryResult>,
}

#[derive(Debug, Clone)]
struct ActiveHistoryWave {
    query_seq: u64,
    pending_mask: u8,
    trend: Option<HistoryWaveSlot>,
    composition: Option<HistoryWaveSlot>,
    calendar: Option<HistoryWaveSlot>,
}

impl ActiveHistoryWave {
    fn slot(&self, part: HistoryPartKind) -> Option<&HistoryWaveSlot> {
        match part {
            HistoryPartKind::Trend => self.trend.as_ref(),
            HistoryPartKind::Composition => self.composition.as_ref(),
            HistoryPartKind::Calendar => self.calendar.as_ref(),
        }
    }

    fn slot_mut(&mut self, part: HistoryPartKind) -> Option<&mut HistoryWaveSlot> {
        match part {
            HistoryPartKind::Trend => self.trend.as_mut(),
            HistoryPartKind::Composition => self.composition.as_mut(),
            HistoryPartKind::Calendar => self.calendar.as_mut(),
        }
    }

    fn all_views(&self) -> Vec<HistoryView> {
        let mut out = Vec::new();
        for slot in [&self.trend, &self.composition, &self.calendar]
            .into_iter()
            .flatten()
        {
            out.push(slot.primary);
            out.extend_from_slice(&slot.mirrors);
        }
        out
    }
}

/// Serial two-scope fetch phase for `AppsList` (respecting `PipeClient`'s single `latest_apps_seq`
/// slot without expanding protocol or mixing `Scope::App` bytes under Proxy Core).
#[derive(Debug, Clone)]
enum AppsFetchPhase {
    Idle,
    ProxyOnly {
        bind_key: AppsQueryBindKey,
    },
    AppScope {
        bind_key: AppsQueryBindKey,
        frozen_query: AppsQuery,
    },
    ProxyFollowUp {
        bind_key: AppsQueryBindKey,
        regular_rows: Vec<AppRow>,
    },
}

/// Atomic dual-source staging buffer for one generation of unified real-time connections
/// (`connections.live` + `ports.local`), preventing mixed-generation table rebuilds.
#[derive(Debug, Clone)]
struct PendingRealtimeRefresh {
    gen_seq: u64,
    service_epoch: String,
    connections_result: Option<Result<Vec<ConnectionRow>, String>>,
    ports_result: Option<Result<Vec<PortRow>, String>>,
    connections_truncated_rows: Option<usize>,
    ports_truncated_rows: Option<usize>,
}

/// Captured context & generation for an async proxy controller detect/fileRead operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyConfigOpContext {
    pub op_gen: u64,
    pub connection_id: Option<u64>,
    pub row_id: Option<String>,
    pub service_epoch: Option<String>,
}

pub struct NetFacetApp {
    pub vm: NetFacetViewModel,
    pub focus: FocusHandle,
    pub apps_search_input: Entity<InputState>,
    pub apps_table: Entity<TableState<AppsTableDelegate>>,
    pub conn_search_input: Entity<InputState>,
    pub proxy_trace_addr_input: Entity<InputState>,
    pub proxy_trace_secret_input: Entity<InputState>,
    pub conn_active_table: Entity<TableState<ConnActiveDelegate>>,
    pub conn_hosts_table: Entity<TableState<ConnHostsDelegate>>,
    pub dev_search_input: Entity<InputState>,
    pub dev_scan_cidr_input: Entity<InputState>,
    pub overview_calendar: Entity<CalendarState>,
    pub apps_calendar: Entity<CalendarState>,
    pub hosts_calendar: Entity<CalendarState>,
    pub history_calendar: Entity<CalendarState>,
    pub hist_exact_from_input: Entity<InputState>,
    pub hist_exact_to_input: Entity<InputState>,
    pub hist_daily_from_input: Entity<InputState>,
    pub hist_daily_to_input: Entity<InputState>,
    pub overview_scroll: ScrollHandle,
    pub overview_ranking_scroll: ScrollHandle,
    pub overview_physical_scroll: ScrollHandle,
    pub overview_virtual_scroll: ScrollHandle,
    pub history_scroll: ScrollHandle,
    pub history_trend_scroll: ScrollHandle,
    pub history_tracker: Rc<RefCell<HistoryScrollTracker>>,
    pub history_trend_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub settings_search_input: Entity<InputState>,
    settings_highlight_task: Option<Task<()>>,
    pub builtin_proxy_search_input: Entity<InputState>,
    pub ui_scale_slider: Entity<SliderState>,
    pub settings_scroll: ScrollHandle,
    pub settings_tracker: Rc<RefCell<SettingsScrollTracker>>,
    pub proxy_catalog_scroll: ScrollHandle,
    pub wave_canvas_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub live_waveform_panel: Entity<LiveWaveformPanel>,
    pub focus_waveform_panel: Entity<LiveWaveformPanel>,
    pub pie_canvas_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub overview_pie_panel: Entity<OverviewPiePanel>,
    pub overview_edit_bounds: OverviewEditBounds,
    pub last_click_modifiers: Rc<Cell<Modifiers>>,
    pub last_apps_table_click_row: Rc<Cell<Option<usize>>>,
    pub apps_table_width: Rc<Cell<f32>>,
    pub conn_table_width: Rc<Cell<f32>>,
    last_table_layout_sig: (i32, bool, i32, bool, i32, u8),
    apps_pending_phase: AppsFetchPhase,
    apps_app_scope_seq: Option<u64>,
    apps_proxy_scope_seq: Option<u64>,
    pending_realtime_refresh: Option<PendingRealtimeRefresh>,
    last_published_realtime_gen: Option<u64>,
    conn_active_pending_sync_rows: VecDeque<usize>,
    conn_active_pending_clears: u32,
    apps_table_last_cursor_row: Option<usize>,
    apps_table_pending_sync_rows: VecDeque<usize>,
    apps_table_pending_clears: u32,
    pub icon_cache: Rc<RefCell<ExeIconCache>>,
    icon_tasks: HashMap<String, Task<()>>,
    pub autostart: AutostartController,
    dragging_sidebar_split: bool,
    dragging_detail_split: bool,
    needs_service_today_widget_sync: bool,
    pending_settings_section_scroll: Option<&'static str>,
    system_notifier: SystemNotifier,
    notif_dedup: Arc<Mutex<NotificationDedupState>>,
    awaiting_apps_root_menu: Rc<Cell<bool>>,
    pending_breakdown_scope: Option<Scope>,
    today_status: Option<(TimeRange, Scope, u64)>,
    today_request: Option<(u64, TimeRange, Scope)>,
    today_ticks: u8,
    apps_context_menu_id: Option<EntityId>,
    apps_context_menu_subs: Vec<Subscription>,
    prefs_path: Option<PathBuf>,
    prefs_corrupt_pending_backup: bool,
    show_demo_badge: bool,
    window_hidden: bool,
    pipe_factory: Option<PipeClientFactory>,
    pipe: Option<PipeClientHandle>,
    pipe_task: Option<Task<()>>,
    refresh_task: Option<Task<()>>,
    elevated_session_factory: Option<ElevatedSessionFactory>,
    elevated_session: Option<ElevatedSessionHandle>,
    elevated_task: Option<Task<()>>,
    proxy_trace_endpoint: Option<proxy_trace::ControllerEndpoint>,
    proxy_trace_cancel: Option<proxy_trace::TraceCancellation>,
    proxy_trace_task: Option<Task<()>>,
    proxy_detect_task: Option<Task<()>>,
    pending_history_export: Option<PendingHistoryExport>,
    history_export_freshness_ttl: Duration,
    next_history_wire_seq: u64,
    active_history_primary_wave: Option<ActiveHistoryWave>,
    active_history_bg_wave: Option<ActiveHistoryWave>,
    overview_periodic_ticks: u8,
    _date_picker_subs: Vec<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl Drop for NetFacetApp {
    fn drop(&mut self) {
        self.icon_tasks.clear();
        self.pipe_task = None;
        self.refresh_task = None;
        self.elevated_task = None;
        if let Some(cancel) = self.proxy_trace_cancel.take() {
            cancel.cancel();
        }
        self.proxy_trace_task = None;
        self.proxy_detect_task = None;
        self.proxy_trace_endpoint = None;
        self.elevated_session = None;
        self.pipe = None;
    }
}

fn appearance_to_theme(app: WindowAppearance) -> ThemeMode {
    match app {
        WindowAppearance::Dark | WindowAppearance::VibrantDark => ThemeMode::Dark,
        WindowAppearance::Light | WindowAppearance::VibrantLight => ThemeMode::Light,
    }
}

fn yyyymmdd_to_civil(day: i32) -> civil::Date {
    let (y, m, d) = yyyymmdd_to_ymd(day);
    civil::date(y as i16, m as i8, d as i8)
}

fn default_export_dir() -> PathBuf {
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let docs = PathBuf::from(profile).join("Documents");
        if docs.is_dir() {
            return docs;
        }
    }
    std::env::current_dir().unwrap_or_else(|_| std::env::temp_dir())
}

fn app_rule_editor_target(vm: &NetFacetViewModel, app: &AppIdentity) -> (Option<Id>, RuleDraft) {
    let data = &vm.data;
    let active = data.apps.iter().chain(data.apps_proxy_rows.iter().flatten())
        .find(|row| row.app.id == app.id && row.rule.revision == data.rule_revision)
        .map(|row| row.rule);
    if let Some(id) = active.and_then(|rule| rule.rule_id) {
        if let Some(rule) = data.rules.iter().find(|r| r.id == id) {
            return (Some(id), rule.draft.clone());
        }
    }
    // A detail can outlive the list it came from, including a filter change.
    let normalize = |path: &str| clean_display_path(&path.replace('/', "\\").to_lowercase());
    let path = app.exe_path.as_deref().map(normalize);
    let filename = path.as_deref().and_then(|p| p.rsplit('\\').next());
    let matched = data.rules.iter().filter_map(|row| {
        let priority = match &row.draft.matcher {
            RuleMatch::Path(p) if path.as_ref() == Some(&normalize(p)) => 0,
            RuleMatch::Msix(m) if app.msix_key.as_ref().is_some_and(|s| s.eq_ignore_ascii_case(m)) => 1,
            RuleMatch::Exe(e) if filename.is_some_and(|s| s == e.to_lowercase()) => 2,
            _ => return None,
        };
        Some((priority, row))
    }).min_by_key(|(priority, _)| *priority);
    if let Some((_, row)) = matched {
        return (Some(row.id), row.draft.clone());
    }
    let mut draft = default_draft_for_app(Some(app));
    if let Some(rule) = active {
        draft.flags = rule.flags;
    }
    (None, draft)
}

#[cfg(test)]
#[test]
fn rule_editor_resolves_verbatim_path_before_filename() {
    let mut vm = NetFacetViewModel::new();
    let mut app = vm.data.apps[0].app.clone();
    app.exe_path = Some(r"\\?\D:\工具\FlClashCore.exe".into());
    vm.data.apps.clear();
    vm.data.rules = [RuleMatch::Exe("flclashcore.exe".into()),
        RuleMatch::Path(r"d:\工具\flclashcore.exe".into())].into_iter()
        .enumerate().map(|(i, matcher)| RuleRow {
            id: (i + 1) as Id, updated_ms: 0,
            draft: RuleDraft { matcher, flags: RuleFlags { is_proxy_core: i == 1, ..Default::default() } },
        }).collect();
    let (id, draft) = app_rule_editor_target(&vm, &app);
    assert_eq!(id, Some(2));
    assert!(draft.flags.is_proxy_core);
}

fn default_draft_for_app(app: Option<&AppIdentity>) -> RuleDraft {
    let matcher = if let Some(a) = app {
        if let Some(p) = &a.exe_path {
            RuleMatch::Path(clean_display_path(p))
        } else if let Some(m) = &a.msix_key {
            RuleMatch::Msix(m.clone())
        } else {
            RuleMatch::Exe(format!("{}.exe", a.display_name))
        }
    } else {
        RuleMatch::Exe(String::new())
    };
    RuleDraft {
        matcher,
        flags: RuleFlags::default(),
    }
}

fn purpose_to_job_kind(purpose: JobPurpose) -> JobKind {
    match purpose {
        JobPurpose::DeviceScan => JobKind::DeviceScan,
        JobPurpose::SrumImport => JobKind::SrumImport,
        JobPurpose::HistoryExport => JobKind::HistoryExport,
        JobPurpose::DiagnosticsExport => JobKind::DiagnosticsExport,
        JobPurpose::Backup => JobKind::Backup,
        JobPurpose::Restore => JobKind::Restore,
    }
}

impl NetFacetApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::with_prefs_path_and_mode(
            default_prefs_path(),
            BackendMode::LiveService,
            false,
            window,
            cx,
        )
    }

    pub fn new_demo(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::with_prefs_path_and_mode(
            default_prefs_path(),
            BackendMode::DemoMock,
            true,
            window,
            cx,
        )
    }

    pub fn with_prefs_path(
        prefs_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_prefs_path_and_mode(prefs_path, BackendMode::DemoMock, false, window, cx)
    }

    pub fn with_prefs_path_and_mode(
        prefs_path: PathBuf,
        mode: BackendMode,
        show_demo_badge: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let outcome = Preferences::load_from_path(&prefs_path);
        Self::build_with_options(
            outcome.prefs,
            mode,
            show_demo_badge,
            Some(prefs_path),
            outcome.corrupt_source_preserved,
            outcome.warning,
            window,
            cx,
        )
    }

    pub fn with_preferences(
        prefs: Preferences,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build_with_options(
            prefs,
            BackendMode::DemoMock,
            false,
            None,
            false,
            None,
            window,
            cx,
        )
    }

    pub fn with_preferences_and_mode(
        prefs: Preferences,
        mode: BackendMode,
        show_demo_badge: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build_with_options(prefs, mode, show_demo_badge, None, false, None, window, cx)
    }

    #[cfg(feature = "ui-tests")]
    pub fn set_pipe_factory<F>(&mut self, factory: F)
    where
        F: Fn(Arc<WakeSignal>) -> PipeClientHandle + 'static,
    {
        self.pipe_factory = Some(Box::new(factory));
    }

    #[cfg(feature = "ui-tests")]
    pub fn set_elevated_session_factory<F>(&mut self, factory: F)
    where
        F: Fn(&ElevatedAction, Arc<WakeSignal>) -> ElevatedSessionHandle + 'static,
    {
        self.elevated_session_factory = Some(Box::new(factory));
    }

    /// Attaches the shared native Windows system notifier and dedup cursor from `DesktopShell`.
    pub fn set_system_notifier(
        &mut self,
        notifier: SystemNotifier,
        dedup: Arc<Mutex<NotificationDedupState>>,
    ) {
        self.system_notifier = notifier;
        {
            let mut g = dedup.lock().unwrap();
            g.set_enabled(self.vm.prefs.win_notifications);
            g.update_context(
                self.vm.prefs.size_base,
                self.vm.data.app_names_map(),
                self.vm.data.device_names_map(),
            );
            if g.last_delivery.is_none() && self.vm.prefs.win_notifications {
                if let Some(reason) = self.system_notifier.unavailable_reason() {
                    g.last_delivery =
                        Some(SystemNotificationDelivery::UnavailableNoShellHost(reason));
                }
            }
            self.vm.view.last_system_notification_status = g.last_delivery.clone();
        }
        self.notif_dedup = dedup;
    }

    #[cfg(feature = "ui-tests")]
    /// Allows tests to shorten the 8s pre-export freshness threshold without real sleeps.
    pub fn set_history_export_ttl_for_test(&mut self, ttl: Duration) {
        self.history_export_freshness_ttl = ttl;
    }

    #[allow(clippy::too_many_arguments)]
    fn build_with_options(
        prefs: Preferences,
        mode: BackendMode,
        show_demo_badge: bool,
        prefs_path: Option<PathBuf>,
        prefs_corrupt_pending_backup: bool,
        startup_warning: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let sys_theme = appearance_to_theme(window.appearance());
        let eff_theme = prefs.effective_theme(sys_theme);
        sync_kit_theme(eff_theme, prefs.accent, prefs.ui_scale, window, cx);

        let mut vm = NetFacetViewModel::with_preferences_and_mode(prefs, mode);
        vm.view.system_theme = sys_theme;
        if let Some(warn) = startup_warning {
            vm.view.status_toast = Some(warn);
        }

        // Only query real HKCU Run key in production LiveService mode with file-backed prefs;
        // tests and DemoMock stay strictly isolated in memory and never touch user registry.
        let autostart = if mode == BackendMode::LiveService && prefs_path.is_some() {
            AutostartController::system_default()
        } else {
            AutostartController::in_memory(None, PathBuf::from(r"C:\Test\netfacet-app.exe"))
        };
        // Read-only query on startup: never writes to registry automatically.
        vm.view.autostart_status = autostart.query_status();

        let pal = Palette::resolve(eff_theme, vm.prefs.accent);
        let icon_cache = Rc::new(RefCell::new(ExeIconCache::default()));

        let apps_search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("搜索应用或进程…"));
        let conn_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("进程、PID、地址、端口或状态")
        });
        let proxy_trace_addr_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(r"127.0.0.1:9090 或 \\.\pipe\...")
                .default_value("127.0.0.1:9090")
        });
        let proxy_trace_secret_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("未设置可留空")
                .masked(true)
        });
        let dev_search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("设备、IP、MAC 或厂商"));
        let dev_scan_cidr_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("可选子网（如 192.168.1.0/24）"));
        let hist_exact_from_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("起(0-23)"));
        let hist_exact_to_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("止(0-24)"));
        let hist_daily_from_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("起(0-23)"));
        let hist_daily_to_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("止(0-24)"));
        let settings_search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("搜索设置"));
        let builtin_proxy_search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("内核、客户端或进程名"));
        let initial_scale_pct = vm.prefs.ui_scale.pct() as f32;
        let ui_scale_slider = cx.new(|_| {
            SliderState::new()
                .min(UiScale::MIN_PCT as f32)
                .max(UiScale::MAX_PCT as f32)
                .step(1.0)
                .default_value(initial_scale_pct)
        });

        let initial_from = yyyymmdd_to_civil(vm.query.history_from_day);
        let initial_to = yyyymmdd_to_civil(vm.query.history_to_day);
        let initial_today_day = current_service_today_day(&vm).unwrap_or(vm.query.history_to_day);
        let initial_today_civil = yyyymmdd_to_civil(initial_today_day);

        let make_range_calendar =
            |from_c: civil::Date, to_c: civil::Date, window: &mut Window, cx: &mut Context<Self>| {
                cx.new(|cx| {
                    let mut cal = CalendarState::new(window, cx);
                    cal.set_number_of_months(2, window, cx);
                    cal.set_date(KitDate::Range(Some(from_c), Some(to_c)), window, cx);
                    cal
                })
            };

        let overview_calendar =
            make_range_calendar(initial_today_civil, initial_today_civil, window, cx);
        let apps_calendar =
            make_range_calendar(initial_today_civil, initial_today_civil, window, cx);
        let hosts_calendar =
            make_range_calendar(initial_today_civil, initial_today_civil, window, cx);
        let history_calendar = make_range_calendar(initial_from, initial_to, window, cx);

        let weak_self = cx.entity().downgrade();
        let last_click_modifiers = Rc::new(Cell::new(Modifiers::default()));
        let last_apps_table_click_row = Rc::new(Cell::new(None));
        let initial_table_w = Self::estimate_table_width(
            f32::from(window.viewport_size().width),
            vm.view.sidebar_collapsed,
            vm.view.sidebar_width,
            false,
            vm.view.detail_width,
            vm.prefs.metrics().page_pad_x,
        );
        let apps_table_width = Rc::new(Cell::new(initial_table_w));
        let conn_table_width = Rc::new(Cell::new(initial_table_w));
        let awaiting_apps_root_menu = Rc::new(Cell::new(false));

        let delegate = Self::build_apps_delegate(
            &vm,
            pal,
            icon_cache.clone(),
            weak_self.clone(),
            last_click_modifiers.clone(),
            last_apps_table_click_row.clone(),
            awaiting_apps_root_menu.clone(),
            initial_table_w,
        );
        let apps_table = cx.new(|cx| {
            TableState::new(delegate, window, cx)
                .sortable(true)
                .col_resizable(true)
                .col_movable(true)
                .row_selectable(true)
                .select_on_modifier_click(true)
        });

        let conn_active_delegate = Self::build_conn_active_delegate(
            &vm,
            pal,
            icon_cache.clone(),
            weak_self.clone(),
            initial_table_w,
        );
        let conn_active_table = cx.new(|cx| {
            TableState::new(conn_active_delegate, window, cx)
                .sortable(true)
                .col_resizable(true)
                .col_movable(true)
                .row_selectable(true)
        });
        let conn_hosts_delegate =
            Self::build_conn_hosts_delegate(&vm, pal, weak_self.clone(), initial_table_w);
        let conn_hosts_table = cx.new(|cx| {
            TableState::new(conn_hosts_delegate, window, cx)
                .sortable(true)
                .col_resizable(true)
                .col_movable(true)
                .row_selectable(true)
        });

        // Observe OS light/dark theme transitions so `follow_system_theme` reacts live
        let weak_appear = weak_self.clone();
        let s_appearance = window.observe_window_appearance(move |window, cx| {
            let sys = appearance_to_theme(window.appearance());
            let _ = weak_appear.update(cx, |this, cx| {
                this.vm.view.system_theme = sys;
                if this.vm.prefs.follow_system_theme {
                    sync_kit_theme(sys, this.vm.prefs.accent, this.vm.prefs.ui_scale, window, cx);
                    this.sync_all_tables(cx);
                    this.sync_live_waveform_panels(cx);
                    cx.notify();
                }
            });
        });

        let s_ui_scale_slider = cx.subscribe_in(
            &ui_scale_slider,
            window,
            |this, _slider, ev: &SliderEvent, window, cx| match ev {
                SliderEvent::Change(_) => cx.notify(),
                SliderEvent::Release(val) => {
                    let next_scale = UiScale::new(val.end().round() as u8);
                    if this.vm.prefs.ui_scale != next_scale {
                        this.vm.prefs.set_ui_scale(next_scale);
                        let eff = this.vm.prefs.effective_theme(this.vm.view.system_theme);
                        sync_kit_theme(
                            eff,
                            this.vm.prefs.accent,
                            this.vm.prefs.ui_scale,
                            window,
                            cx,
                        );
                        this.sync_all_tables(cx);
                        this.sync_live_waveform_panels(cx);
                    }
                    this.save_preferences();
                    cx.notify();
                }
            },
        );

        let awaiting_obs = awaiting_apps_root_menu.clone();
        let weak_menu = weak_self.clone();
        let s_menu_lifecycle = cx.observe_new::<PopupMenu>(move |menu, _window, cx| {
            let entity = cx.entity();
            if awaiting_obs.replace(false) && !menu.is_empty() {
                let weak = weak_menu.clone();
                let menu_entity = entity.clone();
                cx.defer(move |cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.attach_apps_context_menu(&menu_entity, cx);
                    });
                });
            }
        });

        let s_apps = cx.subscribe(&apps_search_input, |this, input, ev, cx| {
            if matches!(ev, InputEvent::Change) {
                this.vm.query.apps_search = input.read(cx).value().to_string();
                this.request_apps_if_live();
                this.sync_apps_table(cx);
                cx.notify();
            }
        });

        let s_conn_search = cx.subscribe(&conn_search_input, |this, input, ev, cx| {
            if matches!(ev, InputEvent::Change) {
                this.vm.query.connections_search = input.read(cx).value().to_string();
                // Active connections search is purely client-side; only Hosts queries wire `search`.
                if this.vm.query.connections_subtab == ConnectionsSubTab::Hosts {
                    this.request_connections_current_subtab();
                }
                this.sync_connections_tables(cx);
                cx.notify();
            }
        });

        let s_dev_search = cx.subscribe(&dev_search_input, |this, input, ev, cx| {
            if matches!(ev, InputEvent::Change) {
                this.vm.query.devices_search = input.read(cx).value().to_string();
                cx.notify();
            }
        });

        let s_dev_cidr = cx.subscribe(&dev_scan_cidr_input, |this, input, ev, cx| {
            if matches!(ev, InputEvent::Change) {
                this.vm.query.devices_scan_cidr = input.read(cx).value().to_string();
                this.vm.view.devices_scan_cidr_error = None;
                cx.notify();
            }
        });

        let s_settings = cx.subscribe(&settings_search_input, |this, input, ev, cx| {
            if matches!(ev, InputEvent::Change) {
                let next = input.read(cx).value().to_string();
                this.vm.view.settings_search_open = !next.trim().is_empty()
                    && this.vm.view.active_tab == NavTab::Settings;
                this.vm.view.settings_search_index = 0;
                this.vm.view.settings_search = next;
                cx.notify();
            } else if matches!(ev, InputEvent::Blur) && this.vm.view.settings_search_open {
                this.vm.view.settings_search_open = false;
                cx.notify();
            }
        });

        // Observe CalendarState entities so every day click (both Start and End) live-updates
        // the controlled Popover's phase cue, selected summary, and Apply button enabled state.
        let s_ov_date = cx.observe(&overview_calendar, |_, _, cx| cx.notify());
        let s_apps_date = cx.observe(&apps_calendar, |_, _, cx| cx.notify());
        let s_hosts_date = cx.observe(&hosts_calendar, |_, _, cx| cx.notify());
        let s_date = cx.observe(&history_calendar, |_, _, cx| cx.notify());

        let s_table = cx.subscribe_in(
            &apps_table,
            window,
            |this, table, ev: &TableEvent, _window, cx| match ev {
                TableEvent::SelectRow(row_ix) => {
                    if this.apps_table_pending_sync_rows.front() == Some(row_ix) {
                        this.apps_table_pending_sync_rows.pop_front();
                        return;
                    }
                    let clicked_row = this.last_apps_table_click_row.take();
                    let is_mouse_click = clicked_row == Some(*row_ix);
                    let (ordered, row_opt, nearest_item_ix) = {
                        let d = table.read(cx).delegate();
                        let moving_down = this
                            .apps_table_last_cursor_row
                            .is_none_or(|prev| *row_ix >= prev);
                        (
                            d.ordered_row_keys(),
                            d.row_at(*row_ix).cloned(),
                            d.find_nearest_item_index(*row_ix, moving_down),
                        )
                    };
                    match row_opt {
                        Some(AppsVisibleRow::ProxyGroupHeader { .. }) => {
                            if is_mouse_click {
                                this.vm.view.proxy_group_collapsed =
                                    !this.vm.view.proxy_group_collapsed;
                                this.sync_apps_table(cx);
                                cx.notify();
                            } else if let Some(target_ix) = nearest_item_ix {
                                if let Some(AppsVisibleRow::Item(item)) =
                                    table.read(cx).delegate().row_at(target_ix).cloned()
                                {
                                    this.select_apps_item_row(&item, false, false, &ordered, cx);
                                }
                            } else {
                                this.sync_apps_table_selection_cursor(cx);
                                cx.notify();
                            }
                        }
                        Some(AppsVisibleRow::RegularGroupHeader { .. }) => {
                            if is_mouse_click {
                                // Section headers are non-selectable: restore TableState cursor to the real selected app.
                                this.sync_apps_table_selection_cursor(cx);
                                cx.notify();
                            } else if let Some(target_ix) = nearest_item_ix {
                                if let Some(AppsVisibleRow::Item(item)) =
                                    table.read(cx).delegate().row_at(target_ix).cloned()
                                {
                                    this.select_apps_item_row(&item, false, false, &ordered, cx);
                                }
                            } else {
                                this.sync_apps_table_selection_cursor(cx);
                                cx.notify();
                            }
                        }
                        Some(AppsVisibleRow::Item(item)) => {
                            let (ctrl, shift) = if is_mouse_click {
                                let mods = this.last_click_modifiers.get();
                                (mods.control || mods.platform, mods.shift)
                            } else {
                                (false, false)
                            };
                            this.select_apps_item_row(&item, ctrl, shift, &ordered, cx);
                        }
                        None => {}
                    }
                }
                TableEvent::ClearSelection => {
                    if this.apps_table_pending_clears > 0 {
                        this.apps_table_pending_clears -= 1;
                        return;
                    }
                    this.vm.view.apps_selection.clear();
                    this.apps_table_last_cursor_row = None;
                    this.sync_apps_table(cx);
                    cx.notify();
                }
                TableEvent::DoubleClickedRow(row_ix) => {
                    let row_opt = table.read(cx).delegate().row_at(*row_ix).cloned();
                    if let Some(AppsVisibleRow::Item(item)) = row_opt {
                        let ctx = make_detail_source_ctx(
                            this.vm.query.apps_period,
                            this.vm.data.history_timezone.as_ref(),
                            this.vm.data.now_ms,
                            this.vm.data.mode == BackendMode::LiveService,
                            "全部可用网络",
                        );
                        let app_id = item.app.id;
                        this.vm
                            .view
                            .detail
                            .open_explicit(detail_target_for_app(&item), ctx);
                        this.request_detail_hosts(app_id);
                        cx.notify();
                    }
                }
                TableEvent::RightClickedRow(Some(row_ix)) => {
                    this.prepare_apps_context_target(*row_ix, cx);
                }
                TableEvent::ColumnWidthsChanged(widths) => {
                    this.vm.view.apps_columns_user_resized = true;
                    let keys: Vec<&'static str> = table
                        .read(cx)
                        .delegate()
                        .visible_columns
                        .iter()
                        .map(|(d, _)| d.key)
                        .collect();
                    for (key, width) in keys.into_iter().zip(widths.iter()) {
                        this.vm
                            .prefs
                            .apps_table_layout
                            .column_widths
                            .insert(key.to_string(), f32::from(*width));
                    }
                    // Live-update delegate column widths so app-name multi-badge collapsing
                    // responds immediately during and after column resizing.
                    table.update(cx, |t, cx| {
                        for (col_entry, width) in
                            t.delegate_mut().visible_columns.iter_mut().zip(widths.iter())
                        {
                            col_entry.1 = f32::from(*width);
                        }
                        cx.notify();
                    });
                    this.save_preferences();
                    cx.notify();
                }
                TableEvent::MoveColumn(from_ix, to_ix) => {
                    this.vm
                        .prefs
                        .apps_table_layout
                        .move_visible_column(*from_ix, *to_ix);
                    this.save_preferences();
                    cx.notify();
                }
                _ => {}
            },
        );

        let s_builtin_proxy = cx.subscribe(&builtin_proxy_search_input, |this, input, ev, cx| {
            if matches!(ev, InputEvent::Change) {
                this.vm.view.builtin_proxy_search = input.read(cx).value().to_string();
                cx.notify();
            }
        });

        let s_conn_active = cx.subscribe(
            &conn_active_table,
            |this, table, ev: &TableEvent, cx| match ev {
                TableEvent::ColumnWidthsChanged(widths) => {
                    let keys = table.read(cx).delegate().col_keys();
                    for (k, w) in keys.into_iter().zip(widths.iter()) {
                        this.vm
                            .prefs
                            .conn_active_layout
                            .column_widths
                            .insert(k, f32::from(*w));
                    }
                    this.save_preferences();
                }
                TableEvent::MoveColumn(from_ix, to_ix) => {
                    this.vm.prefs.conn_active_layout.move_visible_column_for(
                        &DEFAULT_CONN_ACTIVE_COLUMNS,
                        "app",
                        *from_ix,
                        *to_ix,
                    );
                    this.save_preferences();
                    this.sync_connections_tables_with_columns(cx);
                    cx.notify();
                }
                TableEvent::SelectRow(row_ix) => {
                    if this.conn_active_pending_sync_rows.front() == Some(row_ix) {
                        this.conn_active_pending_sync_rows.pop_front();
                        return;
                    }
                    let row = table.read(cx).delegate().row_at(*row_ix).cloned();
                    let row_epoch = row.as_ref().and_then(|_| {
                        this.vm
                            .data
                            .connections_snapshot_epoch
                            .clone()
                            .or_else(|| this.current_service_epoch())
                    });
                    let next_id = row.as_ref().and_then(|r| r.connection_id);
                    let row_identity_changed = this
                        .vm
                        .view
                        .selected_realtime_conn
                        .as_ref()
                        .map(|r| r.row_id.as_str())
                        != row.as_ref().map(|r| r.row_id.as_str())
                        || this.vm.view.selected_realtime_conn_epoch != row_epoch
                        || this.vm.view.conn_route_trace.connection_id != next_id;
                    if row_identity_changed {
                        this.clear_connection_route_trace(false);
                        this.vm.view.conn_route_trace.connection_id = next_id;
                        this.vm.view.conn_route_trace.selected_row = row.clone();
                    }
                    this.vm.view.selected_realtime_conn = row;
                    this.vm.view.selected_realtime_conn_epoch = row_epoch;
                    cx.notify();
                }
                TableEvent::ClearSelection => {
                    if this.conn_active_pending_clears > 0 {
                        this.conn_active_pending_clears -= 1;
                        return;
                    }
                    this.vm.view.selected_realtime_conn = None;
                    this.vm.view.selected_realtime_conn_epoch = None;
                    this.clear_connection_route_trace(true);
                    cx.notify();
                }
                TableEvent::DoubleClickedRow(row_ix) => {
                    if let Some(row) = table.read(cx).delegate().row_at(*row_ix).cloned() {
                        if let Some(aid) = row.app_id {
                            let target = match row.process {
                                Some(pk) => DetailTarget::Process {
                                    app_id: aid,
                                    pid: pk.pid,
                                    start_time_utc: pk.start_time_utc,
                                },
                                None => DetailTarget::App { app_id: aid },
                            };
                            let ctx = make_detail_source_ctx(
                                DateSelection::Preset(PeriodPreset::Today),
                                this.vm.data.history_timezone.as_ref(),
                                this.vm.data.now_ms,
                                this.vm.data.mode == BackendMode::LiveService,
                                "实时连接",
                            );
                            this.vm.view.detail.open_explicit(target, ctx);
                            this.request_detail_hosts(aid);
                            cx.notify();
                        }
                    }
                }
                _ => {}
            },
        );

        let s_conn_hosts = cx.subscribe_in(
            &conn_hosts_table,
            window,
            |this, table, ev: &TableEvent, _window, cx| match ev {
                TableEvent::ColumnWidthsChanged(widths) => {
                    let keys = table.read(cx).delegate().col_keys();
                    for (k, w) in keys.into_iter().zip(widths.iter()) {
                        this.vm
                            .prefs
                            .conn_hosts_layout
                            .column_widths
                            .insert(k, f32::from(*w));
                    }
                    this.save_preferences();
                }
                TableEvent::MoveColumn(from_ix, to_ix) => {
                    this.vm.prefs.conn_hosts_layout.move_visible_column_for(
                        &DEFAULT_CONN_HOSTS_COLUMNS,
                        "host",
                        *from_ix,
                        *to_ix,
                    );
                    this.save_preferences();
                    this.sync_connections_tables_with_columns(cx);
                    cx.notify();
                }
                _ => {}
            },
        );

        let win_notif_enabled = vm.prefs.win_notifications;
        let pie_canvas_bounds = Rc::new(Cell::new(Bounds::default()));
        let init_pal = Palette::resolve(eff_theme, vm.prefs.accent);
        let make_wave_cb = |weak: gpui_kit::WeakEntity<Self>| {
            Rc::new(
                move |ev: LiveWaveEvent, window: &mut Window, cx: &mut Context<LiveWaveformPanel>| {
                    let source_id = cx.entity_id();
                    let _ = weak.update(cx, |this, cx| match ev {
                        LiveWaveEvent::StateChanged {
                            state,
                            needs_resubscribe,
                        } => {
                            this.vm.view.live_chart = state;
                            if needs_resubscribe {
                                this.request_live_subscribe_if_live();
                            }
                            this.sync_live_waveform_panels_except(Some(source_id), cx);
                            cx.notify();
                        }
                        LiveWaveEvent::OpenFocus => {
                            this.vm.view.focus_chart = Some(FocusChartKind::LiveWaveform);
                            this.focus.focus(window, cx);
                            this.sync_live_waveform_panels_except(Some(source_id), cx);
                            cx.notify();
                        }
                        LiveWaveEvent::CopiedReadout(msg) => {
                            this.vm.view.status_toast = Some(msg);
                            cx.notify();
                        }
                    });
                },
            )
        };
        let init_wave_state = vm.view.live_chart.clone();
        let live_waveform_panel = cx.new(|_| {
            LiveWaveformPanel::new(
                "ov-live",
                init_wave_state.clone(),
                make_wave_cb(weak_self.clone()),
            )
        });
        let focus_waveform_panel = cx.new(|_| {
            LiveWaveformPanel::new(
                "focus-live",
                init_wave_state,
                make_wave_cb(weak_self.clone()),
            )
        });

        let weak_for_pie = weak_self.clone();
        let overview_pie_panel = cx.new(|_| {
            OverviewPiePanel::new(
                pie_canvas_bounds.clone(),
                init_pal,
                Rc::new(move |ev: OverviewPieEvent, _window, cx| {
                    let _ = weak_for_pie.update(cx, |this, cx| match ev {
                        OverviewPieEvent::HoverChanged {
                            slice_key,
                            hover_pos,
                        } => {
                            if this.vm.view.overview_pie_hovered != slice_key
                                || this.vm.view.overview_pie_hover_pos != hover_pos
                            {
                                this.vm.view.overview_pie_hovered = slice_key;
                                this.vm.view.overview_pie_hover_pos = hover_pos;
                                cx.notify();
                            }
                        }
                        OverviewPieEvent::SliceActivated { slice_key, .. } => {
                            // Requirement 2: Pie chart supports single-click selection ONLY;
                            // double-click and single-click on pie slices NEVER open Detail panel.
                            if this.vm.view.overview_pie_selected == Some(slice_key) {
                                this.vm.view.overview_pie_selected = None;
                            } else {
                                this.vm.view.overview_pie_selected = Some(slice_key);
                            }
                            cx.notify();
                        }
                        OverviewPieEvent::ClearSelection => {
                            if this.vm.view.overview_pie_selected.take().is_some() {
                                cx.notify();
                            }
                        }
                    });
                }),
            )
        });
        cx.bind_keys([
            gpui_kit::KeyBinding::new("escape", CloseOverlay, Some("NetFacetApp")),
            gpui_kit::KeyBinding::new("ctrl-0", ResetUiScale, Some("NetFacetApp")),
        ]);
        let focus = cx.focus_handle();
        focus.focus(window, cx);

        let mut app = Self {
            vm,
            focus,
            apps_search_input,
            apps_table,
            conn_search_input,
            proxy_trace_addr_input,
            proxy_trace_secret_input,
            conn_active_table,
            conn_hosts_table,
            dev_search_input,
            dev_scan_cidr_input,
            overview_calendar,
            apps_calendar,
            hosts_calendar,
            history_calendar,
            hist_exact_from_input,
            hist_exact_to_input,
            hist_daily_from_input,
            hist_daily_to_input,
            overview_scroll: ScrollHandle::new(),
            overview_ranking_scroll: ScrollHandle::new(),
            overview_physical_scroll: ScrollHandle::new(),
            overview_virtual_scroll: ScrollHandle::new(),
            history_scroll: ScrollHandle::new(),
            history_trend_scroll: ScrollHandle::new(),
            history_tracker: Rc::new(RefCell::new(HistoryScrollTracker::default())),
            history_trend_bounds: Rc::new(Cell::new(Bounds::default())),
            settings_search_input,
            settings_highlight_task: None,
            builtin_proxy_search_input,
            ui_scale_slider,
            settings_scroll: ScrollHandle::new(),
            settings_tracker: Rc::new(RefCell::new(SettingsScrollTracker::default())),
            proxy_catalog_scroll: ScrollHandle::new(),
            wave_canvas_bounds: Rc::new(Cell::new(Bounds::default())),
            live_waveform_panel,
            focus_waveform_panel,
            pie_canvas_bounds,
            overview_pie_panel,
            overview_edit_bounds: OverviewEditBounds::default(),
            last_click_modifiers,
            last_apps_table_click_row,
            apps_table_width,
            conn_table_width,
            last_table_layout_sig: (0, false, 0, false, 0, 0),
            apps_pending_phase: AppsFetchPhase::Idle,
            apps_app_scope_seq: None,
            apps_proxy_scope_seq: None,
            pending_realtime_refresh: None,
            last_published_realtime_gen: None,
            conn_active_pending_sync_rows: VecDeque::new(),
            conn_active_pending_clears: 0,
            apps_table_last_cursor_row: None,
            apps_table_pending_sync_rows: VecDeque::new(),
            apps_table_pending_clears: 0,
            icon_cache,
            icon_tasks: HashMap::new(),
            autostart,
            dragging_sidebar_split: false,
            dragging_detail_split: false,
            needs_service_today_widget_sync: false,
            pending_settings_section_scroll: None,
            system_notifier: SystemNotifier::unavailable("未绑定 Windows 托盘通知宿主"),
            notif_dedup: Arc::new(Mutex::new(NotificationDedupState::new(win_notif_enabled))),
            awaiting_apps_root_menu,
            pending_breakdown_scope: None,
            today_status: None,
            today_request: None,
            today_ticks: 0,
            apps_context_menu_id: None,
            apps_context_menu_subs: Vec::new(),
            prefs_path,
            prefs_corrupt_pending_backup,
            show_demo_badge,
            window_hidden: false,
            pipe_factory: None,
            pipe: None,
            pipe_task: None,
            refresh_task: None,
            elevated_session_factory: None,
            elevated_session: None,
            elevated_task: None,
            proxy_trace_endpoint: None,
            proxy_trace_cancel: None,
            proxy_trace_task: None,
            proxy_detect_task: None,
            pending_history_export: None,
            history_export_freshness_ttl: Duration::from_secs(8),
            next_history_wire_seq: 0,
            active_history_primary_wave: None,
            active_history_bg_wave: None,
            overview_periodic_ticks: 0,
            _date_picker_subs: vec![s_ov_date, s_apps_date, s_hosts_date, s_date],
            _subscriptions: vec![
                s_appearance,
                s_ui_scale_slider,
                s_menu_lifecycle,
                s_apps,
                s_conn_search,
                s_dev_search,
                s_dev_cidr,
                s_settings,
                s_builtin_proxy,
                s_table,
                s_conn_active,
                s_conn_hosts,
            ],
        };
        app.sync_live_waveform_panels(cx);
        app
    }

    fn rebuild_date_pickers(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        // `Calendar::first_day_of_week` reads `vm.prefs.week_start` directly on every render.
        cx.notify();
    }

    fn estimate_table_width(
        viewport_width: f32,
        sidebar_collapsed: bool,
        sidebar_width: f32,
        detail_visible: bool,
        detail_width: f32,
        page_pad_x: f32,
    ) -> f32 {
        let side_w = if sidebar_collapsed {
            54.0
        } else {
            sidebar_width + 4.0
        };
        let det_w = if detail_visible {
            detail_width + 4.0
        } else {
            0.0
        };
        // Subtract page horizontal padding (`2 * page_pad_x`) + 2px card borders.
        (viewport_width - side_w - det_w - (page_pad_x * 2.0 + 2.0)).max(320.0)
    }

    fn current_palette(&self) -> Palette {
        let mode = self.vm.prefs.effective_theme(self.vm.view.system_theme);
        Palette::resolve(mode, self.vm.prefs.accent)
    }

    /// Spawns bounded background extraction tasks (`MAX_ICON_IN_FLIGHT = 4`) for visible rows
    /// queued during render. Render itself NEVER calls Shell32 or disk I/O synchronously.
    pub fn pump_icon_loads(&mut self, cx: &mut Context<Self>) {
        let batch = self.icon_cache.borrow_mut().take_next_loads();
        if batch.is_empty() {
            return;
        }
        let extractor = self.icon_cache.borrow().extractor();
        for (key, path) in batch {
            let ext = Arc::clone(&extractor);
            let bg = cx.background_executor().spawn(async move { ext(&path) });
            let key_done = key.clone();
            let ui_task = cx.spawn(async move |this, cx| {
                let image = bg.await;
                let _ = this.update(cx, |app, cx| {
                    app.icon_tasks.remove(&key_done);
                    app.icon_cache.borrow_mut().finish_load(&key_done, image);
                    app.pump_icon_loads(cx);
                    // Notify both root view (Overview/Detail) and independent TableState entities
                    // so newly decoded Windows EXE icons repaint immediately without waiting for data refresh.
                    app.apps_table.update(cx, |_, cx| cx.notify());
                    app.conn_active_table.update(cx, |_, cx| cx.notify());
                    cx.notify();
                });
            });
            self.icon_tasks.insert(key, ui_task);
        }
    }

    pub fn save_preferences(&mut self) {
        let Some(path) = self.prefs_path.clone() else {
            return;
        };
        let backup = self.prefs_corrupt_pending_backup;
        match self.vm.prefs.save_to_path(&path, backup) {
            Ok(()) => {
                self.prefs_corrupt_pending_backup = false;
            }
            Err(err) => {
                self.vm.view.status_toast = Some(err);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_apps_delegate(
        vm: &NetFacetViewModel,
        pal: Palette,
        icon_cache: Rc<RefCell<ExeIconCache>>,
        weak: gpui_kit::WeakEntity<Self>,
        last_click_modifiers: Rc<Cell<Modifiers>>,
        last_click_row: Rc<Cell<Option<usize>>>,
        awaiting_root_menu: Rc<Cell<bool>>,
        container_width: f32,
    ) -> AppsTableDelegate {
        let mut delegate =
            AppsTableDelegate::from_vm_with_width(vm, pal, icon_cache, container_width);
        delegate.last_click_modifiers = last_click_modifiers;
        delegate.last_click_row = last_click_row;
        delegate.awaiting_root_menu = awaiting_root_menu;
        let weak_sort = weak.clone();
        delegate.on_sort_changed = Some(Box::new(move |field, desc, _window, cx| {
            let weak_inner = weak_sort.clone();
            cx.defer(move |cx| {
                let _ = weak_inner.update(cx, |this, cx| {
                    this.apply_apps_sort(field, desc, cx);
                });
            });
        }));
        delegate.on_icon_enqueued = Some(Box::new(move |cx| {
            let weak_inner = weak.clone();
            cx.defer(move |cx| {
                let _ = weak_inner.update(cx, |this, cx| {
                    this.pump_icon_loads(cx);
                });
            });
        }));
        delegate
    }

    fn build_conn_active_delegate(
        vm: &NetFacetViewModel,
        pal: Palette,
        icon_cache: Rc<RefCell<ExeIconCache>>,
        weak: gpui_kit::WeakEntity<Self>,
        container_width: f32,
    ) -> ConnActiveDelegate {
        let mut d = ConnActiveDelegate::from_vm_with_width(vm, pal, icon_cache, container_width);
        let weak_sort = weak.clone();
        d.on_sort_changed = Some(Box::new(move |field, desc, _, cx| {
            let w = weak_sort.clone();
            cx.defer(move |cx| {
                let _ = w.update(cx, |this, cx| {
                    this.vm.query.connections_sort_field = field;
                    this.vm.query.connections_sort_desc = desc;
                    // Real-time Active table sorting is purely client-side across fused
                    // connections + ports; do not trigger redundant IPC refetches.
                    this.sync_connections_tables_with_columns(cx);
                    cx.notify();
                });
            });
        }));
        d.on_icon_enqueued = Some(Box::new(move |cx| {
            let w = weak.clone();
            cx.defer(move |cx| {
                let _ = w.update(cx, |this, cx| {
                    this.pump_icon_loads(cx);
                });
            });
        }));
        d
    }

    fn build_conn_hosts_delegate(
        vm: &NetFacetViewModel,
        pal: Palette,
        weak: gpui_kit::WeakEntity<Self>,
        container_width: f32,
    ) -> ConnHostsDelegate {
        let mut d = ConnHostsDelegate::from_vm_with_width(vm, pal, container_width);
        d.on_sort_changed = Some(Box::new(move |field, desc, _, cx| {
            let w = weak.clone();
            cx.defer(move |cx| {
                let _ = w.update(cx, |this, cx| {
                    this.vm.query.hosts_sort_field = field;
                    this.vm.query.hosts_sort_desc = desc;
                    this.request_connections_current_subtab();
                    this.sync_connections_tables_with_columns(cx);
                    cx.notify();
                });
            });
        }));
        d
    }

    fn sync_all_tables(&mut self, cx: &mut Context<Self>) {
        self.sync_apps_table(cx);
        self.sync_connections_tables(cx);
    }

    fn current_service_epoch(&self) -> Option<String> {
        match self.vm.data.mode {
            BackendMode::DemoMock => Some("mock-epoch-1".to_string()),
            BackendMode::LiveService => match &self.vm.data.connection {
                ServiceConnectionState::Connected(info) => Some(info.service_epoch.clone()),
                _ => None,
            },
        }
    }

    /// Clears selected real-time connection row, epoch binding, table visual selection, and route
    /// trace panel/in-flight requests in one atomic step.
    pub fn clear_realtime_connection_selection_and_trace(&mut self, cx: &mut Context<Self>) {
        self.vm.view.selected_realtime_conn = None;
        self.vm.view.selected_realtime_conn_epoch = None;
        self.clear_connection_route_trace(true);
        let had_sel = self.conn_active_table.read(cx).selected_row().is_some();
        if had_sel {
            self.conn_active_pending_clears = self.conn_active_pending_clears.saturating_add(1);
            self.conn_active_table.update(cx, |t, cx| t.clear_selection(cx));
        }
    }

    /// Reconciles `selected_realtime_conn` + `conn_active_table` visual cursor + `conn_route_trace`
    /// against the latest delegate rows and active `service_epoch`:
    /// - Epoch mismatch -> clear selection, table selection, and trace.
    /// - Same epoch with published snapshot -> relocate by stable row key; if row disappeared or
    ///   was filtered out, clear selection, table selection, and revoke trace.
    fn reconcile_realtime_connection_selection(&mut self, cx: &mut Context<Self>) {
        let Some(sel) = self.vm.view.selected_realtime_conn.clone() else {
            self.vm.view.selected_realtime_conn_epoch = None;
            let had_sel = self.conn_active_table.read(cx).selected_row().is_some();
            if had_sel {
                self.conn_active_pending_clears =
                    self.conn_active_pending_clears.saturating_add(1);
                self.conn_active_table.update(cx, |t, cx| t.clear_selection(cx));
            }
            return;
        };

        let active_epoch = self.current_service_epoch();
        if self.vm.view.selected_realtime_conn_epoch.is_some()
            && self.vm.view.selected_realtime_conn_epoch != active_epoch
        {
            self.clear_realtime_connection_selection_and_trace(cx);
            return;
        }

        // A connection handshake can arrive before the first table snapshot.
        if self.vm.data.connections_snapshot_epoch.is_none() {
            return;
        }
        if self.vm.data.connections_snapshot_epoch != active_epoch {
            self.clear_realtime_connection_selection_and_trace(cx);
            return;
        }

        let found = {
            let d = self.conn_active_table.read(cx).delegate();
            d.index_for_stable_selection(&sel)
                .and_then(|ix| d.row_at(ix).cloned().map(|fresh| (ix, fresh)))
        };

        match found {
            Some((ix, fresh)) => {
                self.vm.view.selected_realtime_conn = Some(fresh.clone());
                self.vm.view.selected_realtime_conn_epoch = active_epoch;
                if self
                    .vm
                    .view
                    .conn_route_trace
                    .selected_row
                    .as_ref()
                    .is_some_and(|r| r.matches_stable_selection(&sel))
                {
                    self.vm.view.conn_route_trace.selected_row = Some(fresh);
                }
                if self.conn_active_table.read(cx).selected_row() != Some(ix) {
                    self.conn_active_pending_sync_rows.push_back(ix);
                    self.conn_active_table
                        .update(cx, |t, cx| t.set_selected_row(ix, cx));
                }
            }
            None => {
                self.clear_realtime_connection_selection_and_trace(cx);
            }
        }
    }

    pub fn sync_connections_tables(&mut self, cx: &mut Context<Self>) {
        let pal = self.current_palette();
        let weak = cx.entity().downgrade();
        let w = self.conn_table_width.get();
        let da = Self::build_conn_active_delegate(
            &self.vm,
            pal,
            self.icon_cache.clone(),
            weak.clone(),
            w,
        );
        let dh = Self::build_conn_hosts_delegate(&self.vm, pal, weak, w);
        self.conn_active_table.update(cx, |t, cx| {
            let meta_changed = t.delegate().col_keys() != da.col_keys()
                || t.delegate().col_widths() != da.col_widths()
                || t.delegate().sort_field != da.sort_field
                || t.delegate().sort_desc != da.sort_desc;
            *t.delegate_mut() = da;
            if meta_changed {
                t.refresh(cx);
            }
            cx.notify();
        });
        self.conn_hosts_table.update(cx, |t, cx| {
            let meta_changed = t.delegate().col_keys() != dh.col_keys()
                || t.delegate().col_widths() != dh.col_widths()
                || t.delegate().sort_field != dh.sort_field
                || t.delegate().sort_desc != dh.sort_desc;
            *t.delegate_mut() = dh;
            if meta_changed {
                t.refresh(cx);
            }
            cx.notify();
        });
        self.reconcile_realtime_connection_selection(cx);
    }

    pub fn sync_connections_tables_with_columns(&mut self, cx: &mut Context<Self>) {
        let pal = self.current_palette();
        let weak = cx.entity().downgrade();
        let w = self.conn_table_width.get();
        let da = Self::build_conn_active_delegate(
            &self.vm,
            pal,
            self.icon_cache.clone(),
            weak.clone(),
            w,
        );
        let dh = Self::build_conn_hosts_delegate(&self.vm, pal, weak, w);
        self.conn_active_table.update(cx, |t, cx| {
            *t.delegate_mut() = da;
            t.refresh(cx);
            cx.notify();
        });
        self.conn_hosts_table.update(cx, |t, cx| {
            *t.delegate_mut() = dh;
            t.refresh(cx);
            cx.notify();
        });
        self.reconcile_realtime_connection_selection(cx);
    }

    fn attach_apps_context_menu(&mut self, menu: &Entity<PopupMenu>, cx: &mut Context<Self>) {
        let menu_id = menu.entity_id();
        self.apps_context_menu_id = Some(menu_id);
        self.capture_frozen_order_if_needed(cx);
        self.vm.view.apps_context_menu_open = true;
        self.sync_apps_table_selection_cursor(cx);

        let sub_dismiss = cx.subscribe(menu, move |this, _, _: &DismissEvent, cx| {
            this.on_apps_context_menu_closed(menu_id, cx);
        });
        let sub_release = cx.observe_release(menu, move |this, _, cx| {
            this.on_apps_context_menu_closed(menu_id, cx);
        });
        self.apps_context_menu_subs = vec![sub_dismiss, sub_release];
        cx.notify();
    }

    fn on_apps_context_menu_closed(&mut self, menu_id: EntityId, cx: &mut Context<Self>) {
        if self.apps_context_menu_id != Some(menu_id) {
            return;
        }
        self.apps_context_menu_id = None;
        self.apps_context_menu_subs.clear();
        self.vm.view.apps_context_menu_open = false;
        if !self.vm.view.is_apps_reorder_deferred() {
            self.vm.view.apps_frozen_order.clear();
            self.sync_apps_table(cx);
        }
        cx.notify();
    }

    pub fn is_window_hidden(&self) -> bool {
        self.window_hidden
    }

    pub fn has_live_pipe(&self) -> bool {
        self.pipe.is_some()
    }

    pub fn has_pipe_task(&self) -> bool {
        self.pipe_task.is_some()
    }

    pub fn apply_apps_sort(&mut self, field: SortField, desc: bool, cx: &mut Context<Self>) {
        self.vm.query.apps_sort_field = field;
        self.vm.query.apps_sort_desc = desc;
        self.vm.view.apps_frozen_order.clear();
        self.request_apps_if_live();
        self.sync_apps_table(cx);
        if self.vm.view.is_apps_reorder_deferred() {
            self.capture_frozen_order_if_needed(cx);
        }
        cx.notify();
    }

    fn capture_frozen_order_if_needed(&mut self, cx: &gpui_kit::App) {
        if self.vm.view.apps_frozen_order.is_empty() {
            self.vm.view.apps_frozen_order =
                self.apps_table.read(cx).delegate().ordered_row_keys();
        }
    }

    fn prepare_apps_context_target(&mut self, row_ix: usize, cx: &mut Context<Self>) {
        let row_opt = self.apps_table.read(cx).delegate().row_at(row_ix).cloned();
        if let Some(AppsVisibleRow::Item(item)) = row_opt {
            self.capture_frozen_order_if_needed(cx);
            let key = row_key_for_app_row(&item);
            self.vm.view.apps_context_target = Some(key.clone());
            self.vm.view.apps_selection.ensure_context_target(key);
            // Update delegate rows/selected_keys WITHOUT calling `TableState::set_selected_row`
            // here: `set_selected_row` clears `TableState.right_clicked_row = None`, which would
            // abort GPUI's `ContextMenu` builder right before `delegate.context_menu()` runs.
            // Cursor sync completes inside `attach_apps_context_menu` once the menu is built.
            self.sync_apps_table_delegate_only(cx);
            cx.notify();
        }
    }

    fn effective_context_app_ids(&self) -> Vec<i64> {
        let mut ids: Vec<i64> = self
            .vm
            .view
            .apps_selection
            .iter()
            .filter_map(|k| k.app_id())
            .collect();
        if ids.is_empty() {
            if let Some(id) = self
                .vm
                .view
                .apps_context_target
                .as_ref()
                .and_then(|k| k.app_id())
            {
                ids.push(id);
            }
        }
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    fn effective_single_context_app(&self) -> Option<AppIdentity> {
        let aid = self.effective_context_app_ids().first().copied()?;
        self.vm
            .data
            .apps
            .iter()
            .find(|a| a.app.id == aid)
            .map(|a| a.app.clone())
    }

    /// Central mutation dispatcher enforcing the standard-user UAC boundary:
    /// - DemoMock: executes against the complete 48-method `MockBackend`.
    /// - LiveService + `manage_machine`: sends the typed `PipeCommand`.
    /// - LiveService + read-only (`!manage_machine`) on an admin `Request`: opens explicit one-shot UAC dialog.
    fn send_or_uac(
        &mut self,
        request: Request,
        pipe_cmd: PipeCommand,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if self.vm.data.mode == BackendMode::DemoMock {
            match self.vm.data.handle_mock(request) {
                Outcome::Ok(reply) => {
                    self.apply_mock_reply(reply, cx);
                }
                Outcome::Error(err) => {
                    self.vm.view.status_toast = Some(format!("操作失败：{}", err.message));
                }
            }
            cx.notify();
            return;
        }
        if !self.vm.data.connection.is_connected() {
            self.vm.view.status_toast = Some("未连接到 NetFacetService，无法执行此操作".into());
            cx.notify();
            return;
        }
        if request_requires_admin(&request) && !self.vm.data.connection.can_manage_machine() {
            let action = ElevatedAction::from_request(request);
            if let Some(win) = window {
                let pal = self.current_palette();
                let weak = cx.entity().downgrade();
                open_uac_confirm_dialog(weak, action, pal, win, cx);
            } else {
                self.vm.view.status_toast =
                    Some("当前为标准用户只读连接，需要通过一次性 UAC 管理员确认后执行".into());
            }
            cx.notify();
            return;
        }
        if let Some(pipe) = &self.pipe {
            pipe.send(pipe_cmd);
        }
    }

    fn apply_mock_reply(&mut self, reply: Reply, cx: &mut Context<Self>) {
        match reply {
            Reply::Mutation(m) => {
                self.vm.data.rule_revision = m.revision;
                self.vm.view.status_toast = Some("已提交变更并刷新视图".into());
            }
            Reply::Settings(snap) => {
                self.vm.data.service_settings = Some(snap);
                self.vm.view.status_toast = Some("已更新服务设置".into());
            }
            Reply::Ack => {
                self.vm.view.status_toast = Some("操作已完成".into());
            }
            _ => {}
        }
        self.vm.data.refresh_all(&self.vm.query);
        self.sync_all_tables(cx);
    }

    pub fn run_uac_elevated_action(&mut self, action: ElevatedAction, cx: &mut Context<Self>) {
        if self.vm.view.uac_elevating || self.elevated_session.is_some() {
            self.vm.view.status_toast = Some("已有一个 UAC 管理员操作正在执行中，请等待完成".into());
            cx.notify();
            return;
        }
        let wake = WakeSignal::new();
        let session = if let Some(factory) = &self.elevated_session_factory {
            factory(&action, Arc::clone(&wake))
        } else {
            start_uac_elevated_session(action, Arc::clone(&wake))
        };
        self.elevated_session = Some(session);
        self.vm.view.uac_elevating = true;
        self.vm.view.status_toast = Some("正在等待 Windows UAC 管理员确认…".into());
        cx.notify();

        let task = cx.spawn(async move |this, cx| loop {
            wake.wait().await;
            let mut finished = false;
            let keep_going = this
                .update(cx, |app, cx| {
                    let events = app
                        .elevated_session
                        .as_ref()
                        .map(ElevatedSessionHandle::drain_events)
                        .unwrap_or_default();
                    for ev in events {
                        if app.apply_elevated_ui_event(ev, cx) {
                            finished = true;
                        }
                    }
                    cx.notify();
                })
                .is_ok();
            if !keep_going || finished {
                break;
            }
        });
        self.elevated_task = Some(task);
    }

    /// Applies one streamed event from an active UAC elevated helper session.
    /// Returns `true` when the session reached a terminal `Finished` outcome.
    fn apply_elevated_ui_event(&mut self, ev: ElevatedUiEvent, cx: &mut Context<Self>) -> bool {
        match ev {
            ElevatedUiEvent::JobAccepted(job) => {
                let purpose = match job.kind {
                    JobKind::DeviceScan => JobPurpose::DeviceScan,
                    JobKind::SrumImport => JobPurpose::SrumImport,
                    JobKind::HistoryExport => JobPurpose::HistoryExport,
                    JobKind::DiagnosticsExport => JobPurpose::DiagnosticsExport,
                    JobKind::Backup => JobPurpose::Backup,
                    JobKind::Restore => JobPurpose::Restore,
                };
                if purpose == JobPurpose::DeviceScan {
                    self.vm.view.devices_scanning = true;
                }
                self.vm.view.active_jobs.insert(
                    job.job_id,
                    ActiveJobEntry {
                        job_id: job.job_id,
                        purpose,
                        owner: JobOwner::ElevatedHelper,
                        cancelling: false,
                        status: JobStatus {
                            job_id: job.job_id,
                            kind: job.kind,
                            state: JobState::Queued,
                            completed_units: 0,
                            total_units: None,
                            artifact_id: None,
                            error: None,
                        },
                        dest_path: None,
                    },
                );
                self.vm.view.status_toast =
                    Some(format!("已通过 UAC 管理员通道启动任务 #{}…", job.job_id));
                false
            }
            ElevatedUiEvent::JobProgress(st) => {
                if let Some(entry) = self.vm.view.active_jobs.get_mut(&st.job_id) {
                    entry.status = st;
                }
                false
            }
            ElevatedUiEvent::CancelResult { job_id, result } => {
                match result {
                    Ok(()) => {
                        if let Some(entry) = self.vm.view.active_jobs.get_mut(&job_id) {
                            entry.cancelling = true;
                        }
                        self.vm.view.status_toast = Some(format!(
                            "正在取消提权任务 #{job_id}（等待服务端确认终态）…"
                        ));
                    }
                    Err(err) => {
                        if let Some(entry) = self.vm.view.active_jobs.get_mut(&job_id) {
                            entry.cancelling = false;
                        }
                        self.vm.view.status_toast = Some(format!(
                            "取消提权任务 #{job_id} 失败（任务仍在运行）：{}",
                            err.message
                        ));
                    }
                }
                false
            }
            ElevatedUiEvent::RestoreUploadProgress {
                sent_bytes,
                total_bytes,
            } => {
                self.vm.view.restore_upload_progress = Some((sent_bytes, total_bytes));
                false
            }
            ElevatedUiEvent::Finished(outcome) => {
                self.vm.view.uac_elevating = false;
                self.vm.view.restore_upload_progress = None;
                self.elevated_session = None;
                self.elevated_task = None;
                let helper_job_ids: Vec<(u64, JobPurpose)> = self
                    .vm
                    .view
                    .active_jobs
                    .iter()
                    .filter(|(_, e)| e.owner == JobOwner::ElevatedHelper)
                    .map(|(id, e)| (*id, e.purpose))
                    .collect();
                for (jid, purpose) in helper_job_ids {
                    self.vm.view.active_jobs.remove(&jid);
                    if purpose == JobPurpose::DeviceScan {
                        self.vm.view.devices_scanning = false;
                    }
                }
                match outcome {
                    ElevatedOutcome::Replied(out) => match out {
                        Outcome::Ok(reply) => {
                            if let Reply::Settings(snap) = reply {
                                self.vm.data.service_settings = Some(snap);
                                self.vm.view.status_toast =
                                    Some("已通过一次性 UAC 管理员确认更新服务设置".into());
                            } else {
                                self.vm.view.status_toast =
                                    Some("已通过一次性 UAC 管理员模式完成操作".into());
                            }
                            self.refresh_after_mutation(cx);
                        }
                        Outcome::Error(err) => {
                            if err.code == ErrorCode::RangeTooLarge {
                                self.vm.view.devices_scan_cidr_error = Some(format!(
                                    "{}（请缩小扫描 CIDR 范围，例如 /24）",
                                    err.message
                                ));
                            }
                            if self.vm.data.connection.is_connected() {
                                if let Some(pipe) = &self.pipe {
                                    pipe.send(PipeCommand::FetchSettings);
                                }
                            }
                            self.vm.view.status_toast =
                                Some(format!("管理员操作失败：{}", err.message));
                        }
                    },
                    ElevatedOutcome::JobCompleted { status } => {
                        match status.state {
                            JobState::Succeeded => {
                                self.vm.view.status_toast = Some(match status.kind {
                                    JobKind::DeviceScan => "局域网扫描已完成（UAC 通道）".into(),
                                    JobKind::SrumImport => "SRUM 历史导入已完成（UAC 通道）".into(),
                                    _ => format!("管理员任务 #{} 已完成", status.job_id),
                                });
                            }
                            JobState::Cancelled => {
                                self.vm.view.status_toast =
                                    Some(format!("管理员任务 #{} 已取消", status.job_id));
                            }
                            JobState::Failed | JobState::Queued | JobState::Running => {
                                let msg = status
                                    .error
                                    .as_ref()
                                    .map(|e| e.message.clone())
                                    .unwrap_or_else(|| format!("{:?}", status.state));
                                if status.kind == JobKind::SrumImport {
                                    self.vm.data.srum_error = Some(msg.clone());
                                }
                                if status.kind == JobKind::DeviceScan
                                    && status
                                        .error
                                        .as_ref()
                                        .is_some_and(|e| e.code == ErrorCode::RangeTooLarge)
                                {
                                    self.vm.view.devices_scan_cidr_error = Some(format!(
                                        "{msg}（请缩小扫描 CIDR 范围，例如 /24）"
                                    ));
                                }
                                self.vm.view.status_toast = Some(format!("管理员任务失败：{msg}"));
                            }
                        }
                        self.refresh_after_mutation(cx);
                    }
                    ElevatedOutcome::BackupSaved {
                        dest_path,
                        bytes_written,
                    } => {
                        self.vm.view.last_exported_path = Some(dest_path.clone());
                        self.vm.view.status_toast = Some(format!(
                            "已通过 UAC 管理员流式备份数据库（{bytes_written} 字节）至 {}",
                            dest_path.display()
                        ));
                    }
                    ElevatedOutcome::BackupStreamCompleted { bytes_sent } => {
                        self.vm.view.status_toast =
                            Some(format!("已完成数据库备份流传输（{bytes_sent} 字节）"));
                    }
                    ElevatedOutcome::RestoreCompleted { state, error, .. } => {
                        if state == JobState::Succeeded {
                            self.vm.view.status_toast =
                                Some("已通过 UAC 管理员模式完成数据库恢复".into());
                        } else {
                            let msg = error
                                .map(|e| e.message)
                                .unwrap_or_else(|| format!("{state:?}"));
                            self.vm.view.status_toast =
                                Some(format!("UAC 数据库恢复未成功：{msg}"));
                        }
                        self.refresh_after_mutation(cx);
                    }
                    ElevatedOutcome::CancelledByUser => {
                        self.vm.view.status_toast = Some("已取消 UAC 管理员提权，未执行修改".into());
                    }
                    ElevatedOutcome::FailedBeforeSend(detail) => {
                        self.vm.view.status_toast = Some(format!("UAC 管理员操作未发送：{detail}"));
                    }
                    ElevatedOutcome::UnknownAfterSend(detail) => {
                        self.vm.view.status_toast = Some(format!(
                            "警告：管理员请求结果未知（已按安全策略禁止自动重放）：{detail}"
                        ));
                        self.refresh_after_mutation(cx);
                    }
                }
                true
            }
        }
    }

    /// Revokes all in-flight rule-dependent foreground/background request states, pending
    /// history export bindings, loading flags, and cached rule-dependent snapshots in one step.
    fn cancel_and_invalidate_rule_dependent_state(&mut self) {
        self.today_status = None;
        self.today_request = None;
        self.pending_breakdown_scope = None;
        self.vm.data.invalidate_rule_dependent_snapshots();
        self.active_history_primary_wave = None;
        self.active_history_bg_wave = None;
        self.overview_periodic_ticks = 0;
        self.vm.data.overview_query_seq = self.vm.data.overview_query_seq.wrapping_add(1).max(1);
        self.vm.data.history_query_seq = self.alloc_history_wire_seq();
        self.vm.data.apps_query_seq = self.vm.data.apps_query_seq.wrapping_add(1).max(1);
        self.apps_pending_phase = AppsFetchPhase::Idle;
        self.apps_app_scope_seq = None;
        self.apps_proxy_scope_seq = None;
        self.vm.data.apps.clear();
        self.pending_history_export = None;
        self.vm
            .view
            .pending_export_dests
            .remove(&JobPurpose::HistoryExport);
    }

    fn invalidate_and_refresh_after_rule_change(&mut self, cx: &mut Context<Self>) {
        self.invalidate_and_refresh_after_rule_change_internal(true, cx);
    }

    fn invalidate_and_refresh_after_rule_change_internal(
        &mut self,
        fetch_rules: bool,
        cx: &mut Context<Self>,
    ) {
        self.cancel_and_invalidate_rule_dependent_state();
        if self.vm.data.mode == BackendMode::LiveService && self.vm.data.connection.is_connected() {
            if fetch_rules {
                if let Some(pipe) = &self.pipe {
                    pipe.send(PipeCommand::FetchRules);
                }
            }
            self.request_apps_if_live();
            self.sync_apps_table(cx);
            self.request_overview_history_if_live();
            self.sync_open_detail_hosts();
            if self.vm.view.active_tab == NavTab::History {
                self.request_history_if_live();
            }
        } else {
            self.vm.data.refresh_all(&self.vm.query);
            self.sync_open_detail_hosts();
            self.sync_all_tables(cx);
        }
    }

    fn refresh_after_mutation(&mut self, cx: &mut Context<Self>) {
        self.cancel_and_invalidate_rule_dependent_state();
        if self.vm.data.mode == BackendMode::LiveService && self.vm.data.connection.is_connected() {
            if let Some(pipe) = &self.pipe {
                pipe.send(PipeCommand::FetchRules);
                pipe.send(PipeCommand::FetchSettings);
                pipe.send(PipeCommand::FetchDiagnostics);
                pipe.send(PipeCommand::FetchSrumStatus);
            }
            self.request_apps_if_live();
            self.sync_apps_table(cx);
            self.request_overview_history_if_live();
            if self.vm.view.active_tab == NavTab::History {
                self.request_history_if_live();
            }
            self.request_firewall_if_live();
            self.request_devices_if_live();
            self.request_notifications_if_live();
        } else {
            self.vm.data.refresh_all(&self.vm.query);
            self.sync_all_tables(cx);
        }
    }

    // --- Dialog & Action Submission Entrypoints ---

    pub fn request_rule_preview(&mut self, id: Option<Id>, draft: RuleDraft, cx: &mut Context<Self>) {
        self.vm.data.rule_preview_error = None;
        if self.vm.data.mode == BackendMode::DemoMock {
            match self.vm.data.handle_mock(Request::RulesPreview { id, draft }) {
                Outcome::Ok(Reply::RulePreview(prev)) => {
                    self.vm.data.rule_preview = Some(prev);
                }
                Outcome::Error(err) => {
                    self.vm.data.rule_preview = None;
                    self.vm.data.rule_preview_error = Some(err.message);
                }
                _ => {}
            }
            cx.notify();
            return;
        }
        if let Some(pipe) = &self.pipe {
            if self.vm.data.connection.is_connected() {
                pipe.send(PipeCommand::PreviewRule { id, draft });
            }
        }
    }

    pub fn submit_upsert_rule(
        &mut self,
        id: Option<Id>,
        draft: RuleDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rev = self.vm.data.rule_revision;
        let req = Request::RulesUpsert {
            id,
            draft: draft.clone(),
            expected_revision: rev,
        };
        self.send_or_uac(
            req,
            PipeCommand::UpsertRule {
                id,
                draft,
                expected_revision: rev,
            },
            Some(window),
            cx,
        );
    }

    pub fn submit_delete_rules(
        &mut self,
        ids: Vec<Id>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rev = self.vm.data.rule_revision;
        let req = Request::RulesDelete {
            ids: ids.clone(),
            expected_revision: rev,
        };
        self.send_or_uac(
            req,
            PipeCommand::DeleteRules {
                ids,
                expected_revision: rev,
            },
            Some(window),
            cx,
        );
    }

    pub fn submit_upsert_firewall(
        &mut self,
        id: Option<Id>,
        spec: FirewallSpec,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rev = self.vm.data.firewall_revision;
        let req = Request::FirewallUpsert {
            id,
            spec: spec.clone(),
            expected_revision: rev,
        };
        self.send_or_uac(
            req,
            PipeCommand::UpsertFirewall {
                id,
                spec,
                expected_revision: rev,
            },
            Some(window),
            cx,
        );
    }

    pub fn submit_set_firewall_management(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rev = self.vm.data.firewall_revision;
        let req = Request::FirewallSetManagement {
            enabled,
            expected_revision: rev,
        };
        self.send_or_uac(
            req,
            PipeCommand::SetFirewallManagement {
                enabled,
                expected_revision: rev,
            },
            Some(window),
            cx,
        );
    }

    pub fn submit_set_firewall_enabled(
        &mut self,
        id: Id,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rev = self.vm.data.firewall_revision;
        let req = Request::FirewallSetEnabled {
            ids: vec![id],
            enabled,
            expected_revision: rev,
        };
        self.send_or_uac(
            req,
            PipeCommand::SetFirewallEnabled {
                ids: vec![id],
                enabled,
                expected_revision: rev,
            },
            Some(window),
            cx,
        );
    }

    pub fn submit_delete_firewall(
        &mut self,
        id: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rev = self.vm.data.firewall_revision;
        let req = Request::FirewallDelete {
            ids: vec![id],
            expected_revision: rev,
        };
        self.send_or_uac(
            req,
            PipeCommand::DeleteFirewall {
                ids: vec![id],
                expected_revision: rev,
            },
            Some(window),
            cx,
        );
    }

    pub fn submit_disable_all_firewall(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rev = self.vm.data.firewall_revision;
        self.send_or_uac(
            Request::FirewallDisableAll {
                expected_revision: rev,
            },
            PipeCommand::DisableAllFirewall {
                expected_revision: rev,
            },
            Some(window),
            cx,
        );
    }

    pub fn submit_delete_all_firewall(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rev = self.vm.data.firewall_revision;
        self.send_or_uac(
            Request::FirewallDeleteAll {
                expected_revision: rev,
            },
            PipeCommand::DeleteAllFirewall {
                expected_revision: rev,
            },
            Some(window),
            cx,
        );
    }

    pub fn submit_update_device(
        &mut self,
        id: Id,
        label: String,
        watched: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let req = Request::DevicesUpdate {
            id,
            label: label.clone(),
            watched,
        };
        self.send_or_uac(
            req,
            PipeCommand::UpdateDevice { id, label, watched },
            Some(window),
            cx,
        );
    }

    pub fn submit_remove_device(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        let req = Request::DevicesRemove { ids: vec![id] };
        self.send_or_uac(
            req,
            PipeCommand::RemoveDevices { ids: vec![id] },
            Some(window),
            cx,
        );
    }

    pub fn submit_merge_devices(
        &mut self,
        keep_id: Id,
        remove_ids: Vec<Id>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let req = Request::DevicesMerge {
            keep_id,
            remove_ids: remove_ids.clone(),
        };
        self.send_or_uac(
            req,
            PipeCommand::MergeDevices {
                keep_id,
                remove_ids,
            },
            Some(window),
            cx,
        );
    }

    fn resolve_scan_adapter_id(&self) -> Result<Id, String> {
        match resolve_scan_adapter_candidates(
            &self.vm.data.networks,
            self.vm.query.devices_network_id,
        ) {
            ScanAdapterResolution::Single(cand) => Ok(cand.id),
            ScanAdapterResolution::Multiple(cands) => {
                if let Some(sel_id) = self.vm.query.devices_scan_adapter_id {
                    if cands.iter().any(|c| c.id == sel_id) {
                        return Ok(sel_id);
                    }
                }
                Err("存在多个已连接的物理接口，请先在上方选择要扫描的网卡".into())
            }
            ScanAdapterResolution::DisconnectedSelected(name) => {
                Err(format!("所选网络「{name}」已断开，无法发起局域网扫描"))
            }
            ScanAdapterResolution::NoConnectedAdapterForProfile(profile_name) => Err(format!(
                "网络配置文件「{profile_name}」当前未关联已连接的物理网卡，无法发起局域网扫描"
            )),
            ScanAdapterResolution::NoConnectedAdapter => {
                Err("未检测到已连接的物理网络接口，无法发起局域网扫描".into())
            }
        }
    }

    pub fn submit_device_scan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.vm.query.devices_scan_cidr = self.dev_scan_cidr_input.read(cx).value().to_string();
        let adapter_id = match self.resolve_scan_adapter_id() {
            Ok(id) => id,
            Err(err) => {
                self.vm.view.status_toast = Some(err);
                cx.notify();
                return;
            }
        };
        let ipv4_cidr = match validate_scan_ipv4_cidr(&self.vm.query.devices_scan_cidr) {
            Ok(cidr) => {
                self.vm.view.devices_scan_cidr_error = None;
                cidr
            }
            Err(err) => {
                self.vm.view.devices_scan_cidr_error = Some(err.clone());
                self.vm.view.status_toast = Some(err);
                cx.notify();
                return;
            }
        };
        let scan = DeviceScan {
            adapter_id,
            ipv4_cidr,
        };
        if self.vm.data.mode == BackendMode::DemoMock {
            match self.vm.data.handle_mock(Request::DevicesScan(scan)) {
                Outcome::Ok(Reply::Job(job)) => {
                    self.vm.view.devices_scanning = true;
                    self.vm.view.active_jobs.insert(
                        job.job_id,
                        ActiveJobEntry {
                            job_id: job.job_id,
                            purpose: JobPurpose::DeviceScan,
                            owner: JobOwner::MainPipe,
                            cancelling: false,
                            status: JobStatus {
                                job_id: job.job_id,
                                kind: JobKind::DeviceScan,
                                state: JobState::Running,
                                completed_units: 35,
                                total_units: Some(100),
                                artifact_id: None,
                                error: None,
                            },
                            dest_path: None,
                        },
                    );
                    self.vm.view.status_toast = Some("正在扫描局域网设备…".into());
                }
                Outcome::Error(err) => {
                    if err.code == ErrorCode::RangeTooLarge {
                        self.vm.view.devices_scan_cidr_error = Some(err.message.clone());
                    }
                    self.vm.view.status_toast = Some(format!("启动扫描失败：{}", err.message));
                }
                _ => {}
            }
            cx.notify();
            return;
        }
        if !self.vm.data.connection.is_connected() {
            self.vm.view.status_toast = Some("未连接到 NetFacetService，无法发起局域网扫描".into());
            cx.notify();
            return;
        }
        if !self.vm.data.connection.can_manage_machine() {
            let pal = self.current_palette();
            let weak = cx.entity().downgrade();
            open_uac_confirm_dialog(
                weak,
                ElevatedAction::RunJob {
                    request: Request::DevicesScan(scan),
                },
                pal,
                window,
                cx,
            );
            return;
        }
        if let Some(pipe) = &self.pipe {
            self.vm.view.devices_scanning = true;
            pipe.send(PipeCommand::StartDeviceScan(scan));
        }
        cx.notify();
    }

    pub fn submit_cancel_job(&mut self, job_id: u64, _window: &mut Window, cx: &mut Context<Self>) {
        if self.vm.data.mode == BackendMode::DemoMock {
            let _ = self.vm.data.handle_mock(Request::JobsCancel { job_id });
            self.vm.view.active_jobs.remove(&job_id);
            self.vm.view.devices_scanning = self
                .vm
                .view
                .active_job_for(JobPurpose::DeviceScan)
                .is_some();
            self.vm.view.status_toast = Some(format!("已取消任务 #{job_id}"));
            cx.notify();
            return;
        }
        let owner = self
            .vm
            .view
            .active_jobs
            .get(&job_id)
            .map(|e| e.owner)
            .unwrap_or(JobOwner::MainPipe);
        match owner {
            JobOwner::ElevatedHelper => {
                if let Some(session) = &self.elevated_session {
                    session.cancel_job(job_id);
                    self.vm.view.status_toast = Some(format!(
                        "已通过 UAC 提权通道请求取消任务 #{job_id}，等待服务端确认终态…"
                    ));
                } else {
                    self.vm.view.status_toast =
                        Some(format!("提权助手会话已结束，无法取消任务 #{job_id}"));
                }
            }
            JobOwner::MainPipe => {
                // `Request::JobsCancel` is owner-callable for BOTH standard and elevated clients;
                // NEVER route owner cancellation through UAC!
                if let Some(pipe) = &self.pipe {
                    pipe.send(PipeCommand::CancelJob { job_id });
                    self.vm.view.status_toast =
                        Some(format!("正在请求取消任务 #{job_id}…"));
                }
            }
        }
        cx.notify();
    }

    pub fn submit_srum_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.vm.data.mode == BackendMode::DemoMock {
            match self.vm.data.handle_mock(Request::SrumImport) {
                Outcome::Ok(Reply::Job(job)) => {
                    self.vm.data.refresh_all(&self.vm.query);
                    self.vm.view.status_toast = Some(format!("SRUM 导入已完成（任务 #{}）", job.job_id));
                }
                Outcome::Error(err) => {
                    self.vm.data.srum_error = Some(err.message.clone());
                    self.vm.view.status_toast = Some(format!("SRUM 导入失败：{}", err.message));
                }
                _ => {}
            }
            cx.notify();
            return;
        }
        if !self.vm.data.connection.is_connected() {
            self.vm.view.status_toast = Some("未连接到 NetFacetService，无法导入 SRUM".into());
            cx.notify();
            return;
        }
        if !self.vm.data.connection.can_manage_machine() {
            let pal = self.current_palette();
            let weak = cx.entity().downgrade();
            open_uac_confirm_dialog(
                weak,
                ElevatedAction::RunJob {
                    request: Request::SrumImport,
                },
                pal,
                window,
                cx,
            );
            return;
        }
        if let Some(pipe) = &self.pipe {
            pipe.send(PipeCommand::StartSrumImport);
            self.vm.view.status_toast = Some("已提交 SRUM 历史主动导入任务…".into());
        }
        cx.notify();
    }

    pub fn submit_storage_backup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let initial_dir = default_export_dir();
        let prompt_rx = cx.prompt_for_new_path(&initial_dir, Some("netfacet-backup.db"));
        let needs_uac = self.vm.data.mode == BackendMode::LiveService
            && self.vm.data.connection.is_connected()
            && !self.vm.data.connection.can_manage_machine();
        let pal = self.current_palette();

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(dest))) = prompt_rx.await {
                let _ = this.update_in(cx, |app, window, cx| {
                    if app.vm.data.mode == BackendMode::DemoMock {
                        match app.vm.data.handle_mock(Request::StorageBackup) {
                            Outcome::Ok(Reply::Job(job)) => {
                                if let Outcome::Ok(Reply::JobStatus(st)) =
                                    app.vm.data.handle_mock(Request::JobsGet { job_id: job.job_id })
                                {
                                    if let Some(art_id) = st.artifact_id {
                                        app.download_mock_artifact(art_id, dest, "数据库备份");
                                    }
                                }
                            }
                            Outcome::Error(err) => {
                                app.vm.view.status_toast = Some(format!("备份失败：{}", err.message));
                            }
                            _ => {}
                        }
                        cx.notify();
                        return;
                    }
                    if !app.vm.data.connection.is_connected() {
                        app.vm.view.status_toast = Some("未连接到 NetFacetService，无法备份数据库".into());
                        cx.notify();
                        return;
                    }
                    if needs_uac {
                        let weak = cx.entity().downgrade();
                        open_uac_confirm_dialog(
                            weak,
                            ElevatedAction::BackupToPath { dest_path: dest },
                            pal,
                            window,
                            cx,
                        );
                        return;
                    }
                    app.vm.view.pending_export_dests.insert(JobPurpose::Backup, dest);
                    if let Some(pipe) = &app.pipe {
                        pipe.send(PipeCommand::StartStorageBackup);
                        app.vm.view.status_toast = Some("正在创建数据库一致性快照备份…".into());
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn submit_storage_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt_rx = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择 NetFacet 数据库备份文件（.db）".into()),
        });
        let pal = self.current_palette();

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = prompt_rx.await {
                if let Some(src) = paths.into_iter().next() {
                    let _ = this.update_in(cx, |_app, window, cx| {
                        let weak = cx.entity().downgrade();
                        let src_disp = src.display().to_string();
                        open_confirm_dialog(
                            "确认从备份恢复数据库",
                            format!("即将分块上传并恢复备份文件：{src_disp}。恢复过程会替换当前历史数据库，是否继续？"),
                            "确认恢复",
                            pal,
                            window,
                            cx,
                            move |win, cx| {
                                let src_c = src.clone();
                                let _ = weak.update(cx, |this, cx| {
                                    this.execute_storage_restore(src_c, win, cx);
                                });
                            },
                        );
                    });
                }
            }
        })
        .detach();
    }

    fn execute_storage_restore(
        &mut self,
        source_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.vm.data.mode == BackendMode::DemoMock {
            match std::fs::read(&source_path) {
                Ok(bytes) => {
                    let total = bytes.len() as u64;
                    if let Outcome::Ok(Reply::Upload(up)) =
                        self.vm.data.handle_mock(Request::StorageRestoreBegin { size_bytes: total })
                    {
                        for (i, chunk) in bytes.chunks(65536).enumerate() {
                            let _ = self.vm.data.handle_mock(Request::StorageRestoreWrite {
                                upload_id: up.upload_id.clone(),
                                offset: (i * 65536) as u64,
                                data: chunk.to_vec(),
                            });
                        }
                        match self.vm.data.handle_mock(Request::StorageRestoreCommit {
                            upload_id: up.upload_id,
                        }) {
                            Outcome::Ok(_) => {
                                self.vm.view.status_toast = Some(format!(
                                    "已从 {} 恢复数据库（{} 字节）",
                                    source_path.display(),
                                    total
                                ));
                            }
                            Outcome::Error(err) => {
                                self.vm.view.status_toast = Some(format!("恢复失败：{}", err.message));
                            }
                        }
                    }
                }
                Err(err) => {
                    self.vm.view.status_toast = Some(format!("读取备份文件失败：{err}"));
                }
            }
            cx.notify();
            return;
        }
        if !self.vm.data.connection.is_connected() {
            self.vm.view.status_toast = Some("未连接到 NetFacetService，无法恢复数据库".into());
            cx.notify();
            return;
        }
        if !self.vm.data.connection.can_manage_machine() {
            let pal = self.current_palette();
            let weak = cx.entity().downgrade();
            open_uac_confirm_dialog(
                weak,
                ElevatedAction::RestoreFromPath {
                    src_path: source_path,
                },
                pal,
                window,
                cx,
            );
            return;
        }
        if let Some(pipe) = &self.pipe {
            pipe.send(PipeCommand::UploadRestore {
                src_path: source_path,
            });
            self.vm.view.status_toast = Some("正在通过命名管道分块上传数据库备份…".into());
        }
        cx.notify();
    }

    pub fn submit_export_diagnostics(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let initial_dir = default_export_dir();
        let prompt_rx = cx.prompt_for_new_path(&initial_dir, Some("netfacet-diagnostics.json"));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(dest))) = prompt_rx.await {
                let _ = this.update(cx, |app, cx| {
                    if app.vm.data.mode == BackendMode::DemoMock {
                        if let Outcome::Ok(Reply::Job(job)) =
                            app.vm.data.handle_mock(Request::DiagnosticsExport)
                        {
                            if let Outcome::Ok(Reply::JobStatus(st)) =
                                app.vm.data.handle_mock(Request::JobsGet { job_id: job.job_id })
                            {
                                if let Some(art_id) = st.artifact_id {
                                    app.download_mock_artifact(art_id, dest, "运行诊断包");
                                }
                            }
                        }
                        cx.notify();
                        return;
                    }
                    if !app.vm.data.connection.is_connected() {
                        app.vm.view.status_toast = Some("未连接到 NetFacetService，无法导出诊断包".into());
                        cx.notify();
                        return;
                    }
                    app.vm
                        .view
                        .pending_export_dests
                        .insert(JobPurpose::DiagnosticsExport, dest);
                    if let Some(pipe) = &app.pipe {
                        pipe.send(PipeCommand::StartDiagnosticsExport);
                        app.vm.view.status_toast = Some("正在生成运行诊断包…".into());
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn download_mock_artifact(&mut self, artifact_id: String, dest: PathBuf, label: &str) {
        let mut out = Vec::new();
        let mut offset = 0u64;
        loop {
            match self.vm.data.handle_mock(Request::ArtifactsRead {
                artifact_id: artifact_id.clone(),
                offset,
                max_bytes: 65536,
            }) {
                Outcome::Ok(Reply::Artifact(chunk)) => {
                    offset = offset.saturating_add(chunk.data.len() as u64);
                    out.extend_from_slice(&chunk.data);
                    if chunk.eof || chunk.data.is_empty() {
                        break;
                    }
                }
                _ => break,
            }
        }
        let _ = self
            .vm
            .data
            .handle_mock(Request::ArtifactsRelease { artifact_id });
        match std::fs::write(&dest, &out) {
            Ok(()) => {
                self.vm.view.last_exported_path = Some(dest.clone());
                self.vm.view.status_toast =
                    Some(format!("已导出{label}（{} 字节）至 {}", out.len(), dest.display()));
            }
            Err(err) => {
                self.vm.view.status_toast = Some(format!("保存{label}失败：{err}"));
            }
        }
    }

    pub fn submit_update_service_section(
        &mut self,
        section: SettingsSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rev = self
            .vm
            .data
            .service_settings
            .as_ref()
            .map(|s| s.revision)
            .unwrap_or(0);
        let req = Request::SettingsUpdate {
            section: section.clone(),
            expected_revision: rev,
        };
        self.send_or_uac(
            req,
            PipeCommand::UpdateSettings {
                section,
                expected_revision: rev,
            },
            Some(window),
            cx,
        );
    }

    pub fn submit_toggle_autostart(&mut self, enable: bool, cx: &mut Context<Self>) {
        match self.autostart.set_enabled(enable) {
            Ok(status) => {
                self.vm.prefs.start_with_windows = status.is_enabled_for_current();
                self.vm.view.autostart_status = status;
                self.save_preferences();
                self.vm.view.status_toast = Some(if enable {
                    "已写入当前用户开机自启动项（HKCU\\...\\Run）".into()
                } else {
                    "已移除当前用户开机自启动项".into()
                });
            }
            Err(err) => {
                self.vm.view.autostart_status = self.autostart.query_status();
                self.vm.view.status_toast = Some(err);
            }
        }
        cx.notify();
    }

    fn apply_tri_state_rule_toggle(
        &mut self,
        which: &str,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let app_ids = self.effective_context_app_ids();
        if app_ids.is_empty() {
            return;
        }
        let target_rows: Vec<&netfacet_protocol::AppRow> = self
            .vm
            .data
            .apps
            .iter()
            .filter(|r| app_ids.contains(&r.app.id))
            .collect();
        let mut patch = RulePatch::default();
        match which {
            "hide" => {
                let ts =
                    TriState::from_bools(target_rows.iter().map(|r| r.rule.flags.hide_from_ranking));
                patch.hide_from_ranking = Some(ts.next_batch_value());
            }
            "exclude" => {
                let ts = TriState::from_bools(
                    target_rows
                        .iter()
                        .map(|r| r.rule.flags.exclude_from_app_total),
                );
                patch.exclude_from_app_total = Some(ts.next_batch_value());
            }
            "proxy" => {
                let ts =
                    TriState::from_bools(target_rows.iter().map(|r| r.rule.flags.is_proxy_core));
                patch.is_proxy_core = Some(ts.next_batch_value());
            }
            "disable" => {
                let ts = TriState::from_bools(
                    target_rows
                        .iter()
                        .map(|r| r.rule.flags.disable_app_capture),
                );
                patch.disable_app_capture = Some(ts.next_batch_value());
            }
            _ => return,
        }
        if self.vm.data.mode == BackendMode::DemoMock {
            if let Err(err) = self.vm.data.patch_apps_rule(app_ids, patch, &self.vm.query) {
                self.vm.view.status_toast = Some(err.message);
            } else {
                self.vm.view.status_toast = Some("应用规则已更新".into());
            }
            self.sync_apps_table(cx);
            cx.notify();
            return;
        }
        let rev = self.vm.data.rule_revision;
        let req = Request::RulesPatchApps {
            app_ids: app_ids.clone(),
            patch: patch.clone(),
            expected_revision: rev,
        };
        self.send_or_uac(
            req,
            PipeCommand::PatchAppsRule {
                app_ids,
                patch,
                expected_revision: rev,
            },
            window,
            cx,
        );
    }

    pub fn toggle_apps_column(&mut self, col_key: &str, cx: &mut Context<Self>) {
        let next_vis = !self.vm.prefs.apps_table_layout.is_visible(col_key);
        self.vm
            .prefs
            .apps_table_layout
            .set_visible(col_key, next_vis);
        self.save_preferences();
        self.sync_apps_table_with_columns(cx);
        cx.notify();
    }

    fn select_apps_item_row(
        &mut self,
        item: &AppRow,
        ctrl: bool,
        shift: bool,
        ordered: &[LogicRowKey],
        cx: &mut Context<Self>,
    ) {
        let key = row_key_for_app_row(item);
        self.vm
            .view
            .apps_selection
            .click(key, ctrl, shift, ordered);
        let ctx = make_detail_source_ctx(
            self.vm.query.apps_period,
            self.vm.data.history_timezone.as_ref(),
            self.vm.data.now_ms,
            self.vm.data.mode == BackendMode::LiveService,
            "全部可用网络",
        );
        let target = detail_target_for_app(item);
        let app_id = item.app.id;
        self.vm.view.detail.on_list_select(
            target,
            ctx,
            self.vm.prefs.open_detail_on_single_click,
        );
        if self.vm.view.detail.open && !self.vm.view.detail.locked {
            self.request_detail_hosts(app_id);
        }
        self.sync_apps_table(cx);
        cx.notify();
    }

    /// Synchronizes GPUI `TableState.selected_row` strictly onto a visible real `AppRow` inside
    /// `vm.view.apps_selection` (or clears it if none), guaranteeing group headers are NEVER
    /// selected/highlighted while preserving keyboard Up/Down continuity from the active app row.
    fn sync_apps_table_selection_cursor(&mut self, cx: &mut Context<Self>) {
        let desired_row = {
            let table = self.apps_table.read(cx);
            let del = table.delegate();
            let anchor_vis = self
                .vm
                .view
                .apps_selection
                .anchor()
                .filter(|k| self.vm.view.apps_selection.is_selected(k))
                .and_then(|k| del.visible_index_for_key(k));
            anchor_vis.or_else(|| {
                del.rows.iter().position(|r| match r {
                    AppsVisibleRow::Item(it) => self
                        .vm
                        .view
                        .apps_selection
                        .is_selected(&row_key_for_app_row(it)),
                    _ => false,
                })
            })
        };
        let current_sel = self.apps_table.read(cx).selected_row();
        self.apps_table_last_cursor_row = desired_row;
        match desired_row {
            Some(target_ix) => {
                if current_sel != Some(target_ix) {
                    self.apps_table_pending_sync_rows.push_back(target_ix);
                    self.apps_table.update(cx, |table, cx| {
                        table.set_selected_row(target_ix, cx);
                    });
                }
            }
            None => {
                if current_sel.is_some() {
                    self.apps_table_pending_clears =
                        self.apps_table_pending_clears.saturating_add(1);
                    self.apps_table.update(cx, |table, cx| {
                        table.clear_selection(cx);
                    });
                }
            }
        }
    }

    fn sync_apps_table_delegate_only(&mut self, cx: &mut Context<Self>) {
        let pal = self.current_palette();
        let weak = cx.entity().downgrade();
        let next = Self::build_apps_delegate(
            &self.vm,
            pal,
            self.icon_cache.clone(),
            weak,
            self.last_click_modifiers.clone(),
            self.last_apps_table_click_row.clone(),
            self.awaiting_apps_root_menu.clone(),
            self.apps_table_width.get(),
        );
        self.apps_table.update(cx, |table, cx| {
            *table.delegate_mut() = next;
            cx.notify();
        });
    }

    pub fn sync_apps_table(&mut self, cx: &mut Context<Self>) {
        self.sync_apps_table_delegate_only(cx);
        self.sync_apps_table_selection_cursor(cx);
    }

    pub fn sync_apps_table_with_columns(&mut self, cx: &mut Context<Self>) {
        let pal = self.current_palette();
        let weak = cx.entity().downgrade();
        let next = Self::build_apps_delegate(
            &self.vm,
            pal,
            self.icon_cache.clone(),
            weak,
            self.last_click_modifiers.clone(),
            self.last_apps_table_click_row.clone(),
            self.awaiting_apps_root_menu.clone(),
            self.apps_table_width.get(),
        );
        self.apps_table.update(cx, |table, cx| {
            *table.delegate_mut() = next;
            table.refresh(cx);
            cx.notify();
        });
        self.sync_apps_table_selection_cursor(cx);
    }

    fn build_live_wave_config(&self, is_focus_mode: bool, active_visible: bool) -> LiveWaveConfig {
        let pal = self.current_palette();
        let metrics = self.vm.prefs.metrics();
        let is_live = self.vm.data.mode == BackendMode::LiveService;
        let is_connected = !is_live || self.vm.data.connection.is_connected();
        let sample_interval_ms = match (&self.vm.data.mode, &self.vm.data.connection) {
            (BackendMode::LiveService, ServiceConnectionState::Connected(info)) => {
                info.live_sample_interval_ms
            }
            _ => self.vm.prefs.sample_interval_ms,
        };
        let tz_offset_min = self
            .vm
            .data
            .history_timezone
            .as_ref()
            .and_then(|tz| tz.offset_minutes(self.vm.data.latest_live_ts_ms()).ok())
            .unwrap_or(480);
        let overlay_proxy =
            self.vm.prefs.overlay_proxy && self.vm.query.overview_scope == Scope::App;
        let availability = if is_live {
            self.vm.data.live_latest_availability
        } else {
            Some(Availability::Complete)
        };
        LiveWaveConfig {
            pal,
            metrics,
            rate_unit: self.vm.prefs.rate_unit,
            size_base: self.vm.prefs.size_base,
            curve_style: self.vm.prefs.curve_style,
            area_fill: self.vm.prefs.area_fill,
            y_axis_mode: self.vm.prefs.y_axis_mode,
            show_peak_mean_guides: self.vm.prefs.show_peak_mean_guides,
            show_wave_legend: self.vm.prefs.show_wave_legend,
            overlay_proxy,
            smooth_scroll: self.vm.prefs.smooth_scroll,
            sample_interval_ms,
            tz_offset_min,
            default_window_secs: self.vm.prefs.default_wave_window_secs,
            ring_has_evicted: self.vm.data.ring_has_evicted,
            subscribed_window_secs: self.vm.data.live_subscribed_window_secs.max(300),
            is_connected,
            live_error: self.vm.data.live_error.clone(),
            availability,
            is_focus_mode,
            active_visible,
        }
    }

    pub fn sync_live_waveform_panels(&mut self, cx: &mut Context<Self>) {
        self.sync_live_waveform_panels_except(None, cx);
    }

    fn sync_live_waveform_panels_except(
        &mut self,
        skip: Option<EntityId>,
        cx: &mut Context<Self>,
    ) {
        let ov_visible = !self.window_hidden
            && self.vm.view.active_tab == NavTab::Overview
            && self.vm.view.focus_chart.is_none();
        let focus_visible =
            !self.window_hidden && self.vm.view.focus_chart == Some(FocusChartKind::LiveWaveform);
        let ver = self.vm.data.live_series_version;
        let view_state = self.vm.view.live_chart.clone();
        let cfg_ov = self.build_live_wave_config(false, ov_visible);
        let cfg_focus = LiveWaveConfig {
            active_visible: focus_visible,
            is_focus_mode: true,
            ..cfg_ov.clone()
        };
        let ring = &self.vm.data.live_ring;
        if skip != Some(self.live_waveform_panel.entity_id()) {
            self.live_waveform_panel.update(cx, |panel, cx| {
                panel.sync_from_app(ver, || ring.iter().copied().collect(), &view_state, cfg_ov, cx);
            });
        }
        if skip != Some(self.focus_waveform_panel.entity_id()) {
            self.focus_waveform_panel.update(cx, |panel, cx| {
                panel.sync_from_app(
                    ver,
                    || ring.iter().copied().collect(),
                    &view_state,
                    cfg_focus,
                    cx,
                );
            });
        }
    }

    pub fn tick_live_sample(&mut self, cx: &mut Context<Self>) {
        self.vm
            .data
            .push_simulated_live_tick(self.vm.prefs.sample_interval_ms, &mut self.vm.view.live_chart);
        for row in &mut self.vm.data.apps {
            if let Some(rate) = &mut row.rate {
                if row.app.id == 3 {
                    rate.rx_bytes_per_sec += 250_000.0;
                    row.total.bytes.rx += 250_000;
                } else if row.app.id == 1 {
                    rate.rx_bytes_per_sec = (rate.rx_bytes_per_sec * 0.98).max(100_000.0);
                    row.total.bytes.rx += 50_000;
                }
            }
        }
        self.sync_live_waveform_panels(cx);
        if self.vm.view.active_tab == NavTab::Apps {
            self.sync_apps_table(cx);
        }
        // When Focus live waveform covers the full workspace, only the local Focus entity needs
        // repainting on pure sample arrival (zero unnecessary root re-layout).
        if self.vm.view.focus_chart != Some(FocusChartKind::LiveWaveform) {
            cx.notify();
        }
    }

    pub fn start_live_backend(&mut self, cx: &mut Context<Self>) {
        match self.vm.data.mode {
            BackendMode::DemoMock => self.start_live_timer(cx),
            BackendMode::LiveService => {
                if self.pipe.is_some() {
                    return;
                }
                let wake = WakeSignal::new();
                let pipe = if let Some(factory) = &self.pipe_factory {
                    factory(wake.clone())
                } else {
                    PipeClientHandle::spawn(wake.clone())
                };
                pipe.send(PipeCommand::Connect);
                pipe.send(PipeCommand::SubscribeLive(self.build_live_subscribe()));
                pipe.send(PipeCommand::WatchNotifications { enabled: true });
                self.pipe = Some(pipe);

                let task = cx.spawn(async move |this, cx| loop {
                    wake.wait().await;
                    let keep_going = this
                        .update(cx, |app, cx| {
                            let events = app
                                .pipe
                                .as_ref()
                                .map(PipeClientHandle::drain_events)
                                .unwrap_or_default();
                            let only_live_frames = !events.is_empty()
                                && events
                                    .iter()
                                    .all(|e| matches!(e, PipeEvent::LiveFrame { .. }));
                            for ev in events {
                                app.apply_pipe_event(ev, cx);
                            }
                            if !(only_live_frames
                                && app.vm.view.focus_chart == Some(FocusChartKind::LiveWaveform))
                            {
                                cx.notify();
                            }
                        })
                        .is_ok();
                    if !keep_going {
                        break;
                    }
                });
                self.pipe_task = Some(task);
                self.start_live_refresh_task(cx);
            }
        }
    }

    fn start_live_refresh_task(&mut self, cx: &mut Context<Self>) {
        if self.vm.data.mode != BackendMode::LiveService || self.window_hidden {
            return;
        }
        let task = cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let keep_going = this
                .update(cx, |app, _| {
                    if app.window_hidden || !app.vm.data.connection.is_connected() {
                        return;
                    }
                    let job_ids: Vec<u64> = app
                        .vm
                        .view
                        .active_jobs
                        .iter()
                        .filter(|(_, e)| e.owner == JobOwner::MainPipe)
                        .map(|(id, _)| *id)
                        .collect();
                    if let Some(pipe) = &app.pipe {
                        for jid in job_ids {
                            pipe.send(PipeCommand::PollJob { job_id: jid });
                        }
                    }
                    app.tick_today_status();
                    match app.vm.view.active_tab {
                        NavTab::Overview => {
                            let dispatched_rollover =
                                app.maybe_refresh_overview_on_resolved_range_change();
                            if !dispatched_rollover {
                                app.tick_overview_periodic_refresh();
                            }
                            if !app.vm.data.apps_loading { app.request_apps_if_live(); }
                        }
                        NavTab::Apps => {
                            app.overview_periodic_ticks = 0;
                            if !app.vm.data.apps_loading { app.request_apps_if_live(); }
                        }
                        NavTab::Connections => {
                            app.overview_periodic_ticks = 0;
                            if !app.vm.query.connections_paused {
                                app.request_connections_current_subtab();
                            }
                        }
                        NavTab::Settings => {
                            app.overview_periodic_ticks = 0;
                            if let Some(pipe) = &app.pipe {
                                pipe.send(PipeCommand::FetchDiagnostics);
                            }
                        }
                        _ => {
                            app.overview_periodic_ticks = 0;
                        }
                    }
                })
                .is_ok();
            if !keep_going {
                break;
            }
        });
        self.refresh_task = Some(task);
    }

    pub fn start_live_timer(&mut self, cx: &mut Context<Self>) {
        if self.vm.data.mode != BackendMode::DemoMock {
            self.start_live_backend(cx);
            return;
        }
        let interval =
            Duration::from_millis(self.vm.prefs.sample_interval_ms.clamp(250, 5000) as u64);
        let task = cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(interval).await;
            let keep_going = this
                .update(cx, |app, cx| {
                    if !app.window_hidden {
                        app.tick_live_sample(cx);
                    }
                })
                .is_ok();
            if !keep_going {
                break;
            }
        });
        self.refresh_task = Some(task);
    }

    pub fn on_window_hidden_to_tray(&mut self, cx: &mut Context<Self>) {
        if self.window_hidden {
            return;
        }
        self.window_hidden = true;
        self.refresh_task = None;
        if let Some(pipe) = &self.pipe {
            pipe.send(PipeCommand::SetWindowActive(false));
            pipe.send(PipeCommand::UnsubscribeLive);
        }
        if self.vm.data.mode == BackendMode::LiveService {
            self.vm.data.release_live_snapshot();
            if let ServiceConnectionState::Connected(info) = &mut self.vm.data.connection {
                info.live_subscription_id = None;
                info.live_bootstrapping = false;
            }
        }
        // Immediately suspend all high-frequency canvas animation frames while hidden.
        self.sync_live_waveform_panels(cx);
        cx.notify();
    }

    pub fn on_window_restored_from_tray(&mut self, cx: &mut Context<Self>) {
        let was_hidden = self.window_hidden;
        self.window_hidden = false;
        match self.vm.data.mode {
            BackendMode::LiveService => {
                if self.pipe.is_none() {
                    self.start_live_backend(cx);
                } else {
                    if let Some(pipe) = &self.pipe {
                        pipe.send(PipeCommand::SetWindowActive(true));
                        pipe.send(PipeCommand::SubscribeLive(self.build_live_subscribe()));
                        if self.vm.data.connection.is_connected() {
                            pipe.send(PipeCommand::FetchNetworks);
                            pipe.send(PipeCommand::FetchRules);
                            pipe.send(PipeCommand::FetchDiagnostics);
                            pipe.send(PipeCommand::FetchSrumStatus);
                        }
                    }
                    if self.vm.data.connection.is_connected() {
                        self.request_apps_if_live();
                        self.request_overview_history_if_live();
                        self.request_notifications_if_live();
                        match self.vm.view.active_tab {
                            NavTab::History => self.request_history_if_live(),
                            NavTab::Connections => self.request_connections_current_subtab(),
                            NavTab::Firewall => self.request_firewall_if_live(),
                            NavTab::Devices => self.request_devices_if_live(),
                            _ => {}
                        }
                    }
                    self.start_live_refresh_task(cx);
                }
            }
            BackendMode::DemoMock => {
                if was_hidden && self.show_demo_badge {
                    self.start_live_timer(cx);
                }
            }
        }
        self.sync_live_waveform_panels(cx);
        cx.notify();
    }

    pub fn reconnect_service(&mut self, cx: &mut Context<Self>) {
        if self.vm.data.mode != BackendMode::LiveService {
            return;
        }
        if self.pipe.is_none() {
            self.start_live_backend(cx);
        } else if let Some(pipe) = &self.pipe {
            self.vm.data.connection = ServiceConnectionState::Connecting;
            pipe.send(PipeCommand::Connect);
            pipe.send(PipeCommand::SubscribeLive(self.build_live_subscribe()));
            pipe.send(PipeCommand::WatchNotifications { enabled: true });
        }
        cx.notify();
    }

    // --- Typed Protocol Query Builders & Dispatchers ---

    pub fn build_live_subscribe(&self) -> LiveSubscribe {
        let scope = self.vm.query.overview_scope;
        let networks = self
            .vm
            .query
            .overview_nets_by_scope
            .get(&scope)
            .cloned()
            .unwrap_or(NetworkSelection::AllEligible {});
        let overlay_proxy = self.vm.prefs.overlay_proxy && scope == Scope::App;
        // Root-cause fix for 5m right-side-only bug:
        // Always subscribe at least 300s (5m) covering all common Overview windows so shorter
        // windows (30s/1m/2m) crop locally and switching to 5m immediately shows full retained history;
        // longer Focus windows (15m/30m/1h) explicitly expand the subscription window.
        let window_seconds = self
            .vm
            .view
            .live_chart
            .temp_window_secs
            .max(300)
            .clamp(300, 3600) as u16;
        LiveSubscribe {
            traffic: TrafficFilter {
                scope,
                networks,
                app_ids: vec![],
                direction: Direction::Total,
            },
            window_seconds,
            include_per_app: false,
            include_per_network: false,
            overlay_proxy,
        }
    }

    fn build_apps_query_for_scope(
        &self,
        scope: Scope,
        segment: AppSegment,
    ) -> Result<(AppsQuery, AppsQueryBindKey), String> {
        let sort_field = match self.vm.query.apps_sort_field {
            SortField::Name
            | SortField::TotalBytes
            | SortField::RxBytes
            | SortField::TxBytes
            | SortField::RxRate
            | SortField::TxRate => self.vm.query.apps_sort_field,
            _ => SortField::TotalBytes,
        };
        let totals_range = self.vm.query.apps_period.resolve_utc(
            self.vm.data.history_timezone.as_ref(),
            self.vm.data.now_ms,
            self.vm.data.mode == BackendMode::LiveService,
        )?;
        let states = self.vm.query.build_app_state_filter();
        let search = self.vm.query.normalized_apps_search();
        let bind_key = AppsQueryBindKey::from_query_and_range(&self.vm.query, totals_range);
        let query = AppsQuery {
            traffic: TrafficFilter {
                scope,
                networks: NetworkSelection::AllEligible {},
                app_ids: vec![],
                direction: Direction::Total,
            },
            segment,
            grouping: self.vm.query.apps_grouping,
            states,
            search,
            totals_range,
            sort: vec![Sort {
                field: sort_field,
                descending: self.vm.query.apps_sort_desc,
            }],
            page: PageRequest {
                limit: 200,
                cursor: None,
            },
        };
        Ok((query, bind_key))
    }

    pub fn history_day_range_utc(&self, from_day: i32, to_day: i32) -> Result<TimeRange, String> {
        let tz = self.vm.data.history_timezone.as_ref().ok_or_else(|| {
            "尚未获取服务历史时区（Hello.history_time_zone），无法转换本地日期范围".to_string()
        })?;
        tz.date_range_to_utc(
            from_day,
            to_day,
            self.vm.query.history_exact_hours,
            self.vm.query.history_exact_interval,
        )
    }

    fn proto_week_start(&self) -> ProtoWeekStart {
        match self.vm.prefs.week_start {
            WeekStart::Monday => ProtoWeekStart::Monday,
            WeekStart::Sunday => ProtoWeekStart::Sunday,
            WeekStart::Saturday => ProtoWeekStart::Saturday,
        }
    }

    fn request_live_subscribe_if_live(&mut self) {
        if self.vm.data.mode != BackendMode::LiveService || self.window_hidden {
            return;
        }
        let target = self.build_live_subscribe();
        let incompatible_ring = self
            .vm
            .data
            .live_ring_stream_key
            .as_ref()
            .is_some_and(|k| !k.matches_target(&target));
        let incompatible_sub = self
            .vm
            .data
            .live_active_subscription
            .as_ref()
            .is_some_and(|a| !a.key.matches_target(&target));
        if incompatible_ring || incompatible_sub {
            self.vm.data.release_live_snapshot();
            if let ServiceConnectionState::Connected(info) = &mut self.vm.data.connection {
                info.live_subscription_id = None;
                info.live_bootstrapping = false;
            }
        }
        if let Some(pipe) = &self.pipe {
            pipe.send(PipeCommand::SubscribeLive(target));
        }
    }

    fn request_apps_if_live(&mut self) {
        if self.vm.data.mode != BackendMode::LiveService || !self.vm.data.connection.is_connected()
        {
            return;
        }
        let proxy_only = self.vm.query.apps_segment == AppSegment::ProxyCore;
        let (scope, segment) = if proxy_only {
            (Scope::Proxy, AppSegment::ProxyCore)
        } else {
            (Scope::App, self.vm.query.apps_segment)
        };
        let (query, bind_key) = match self.build_apps_query_for_scope(scope, segment) {
            Ok(pair) => pair,
            Err(err) => {
                self.apps_pending_phase = AppsFetchPhase::Idle;
                self.apps_app_scope_seq = None;
                self.apps_proxy_scope_seq = None;
                self.vm.data.apps_app_truncated_rows = None;
                self.vm.data.apps_proxy_truncated_rows = None;
                self.vm.data.apps_loading = false;
                self.vm.data.apps_proxy_loading = false;
                self.vm.data.apps_error = Some(err);
                return;
            }
        };
        // Clear previous truncation notices whenever starting a new Apps query generation.
        self.vm.data.apps_app_truncated_rows = None;
        self.vm.data.apps_proxy_truncated_rows = None;
        self.apps_app_scope_seq = None;
        self.apps_proxy_scope_seq = None;

        // Retain currently displayed rows ONLY when refreshing the exact same bind key;
        // changing period, grouping, segment, search, or filters clears stale rows/summary immediately.
        let retain = self.vm.data.published_apps_query.as_deref().is_some_and(|old| {
            old.apps_period == self.vm.query.apps_period && self.vm.data.apps_matches_current_query(old)
        });
        if !retain && self.vm.data.apps_bind_key.as_ref() != Some(&bind_key) {
            self.vm.data.apps.clear();
            self.vm.data.apps_bind_key = None;
        }
        if !retain && self.vm.data.apps_proxy_bind_key.as_ref() != Some(&bind_key) {
            self.vm.data.apps_proxy_rows = None;
            self.vm.data.apps_proxy_bind_key = None;
            self.vm.data.apps_proxy_error = None;
        }
        self.vm.data.apps_query_seq = self.vm.data.apps_query_seq.wrapping_add(1).max(1);
        let query_seq = self.vm.data.apps_query_seq;
        self.vm.data.apps_loading = true;
        self.vm.data.apps_proxy_loading = proxy_only;
        self.vm.data.apps_error = None;
        self.apps_pending_phase = if proxy_only {
            self.apps_proxy_scope_seq = Some(query_seq);
            AppsFetchPhase::ProxyOnly { bind_key }
        } else {
            self.apps_app_scope_seq = Some(query_seq);
            AppsFetchPhase::AppScope {
                bind_key,
                frozen_query: query.clone(),
            }
        };
        if let Some(pipe) = &self.pipe {
            pipe.send(PipeCommand::FetchApps { query_seq, query });
        }
    }

    /// Cancels any in-flight async controller detect / config file read operation.
    pub fn cancel_pending_proxy_controller_config_op(&mut self) {
        self.vm.view.conn_route_trace.core_config_op_gen = self
            .vm
            .view
            .conn_route_trace
            .core_config_op_gen
            .wrapping_add(1)
            .max(1);
        self.vm.view.conn_route_trace.core_detecting = false;
        self.proxy_detect_task = None;
    }

    /// Starts a new generation-tagged async controller detect / fileRead operation.
    pub fn begin_proxy_controller_config_op(&mut self) -> ProxyConfigOpContext {
        self.cancel_pending_proxy_controller_config_op();
        let op_gen = self.vm.view.conn_route_trace.core_config_op_gen;
        self.vm.view.conn_route_trace.core_detecting = true;
        self.vm.view.conn_route_trace.core_config_error = None;
        ProxyConfigOpContext {
            op_gen,
            connection_id: self
                .vm
                .view
                .selected_realtime_conn
                .as_ref()
                .and_then(|r| r.connection_id),
            row_id: self
                .vm
                .view
                .selected_realtime_conn
                .as_ref()
                .map(|r| r.row_id.clone()),
            service_epoch: self.current_service_epoch(),
        }
    }

    /// Verifies that an async controller detect / fileRead callback still matches the active
    /// generation, page, trace panel, config popover, selected connection, and service epoch.
    pub fn is_proxy_config_op_valid(&self, ctx: &ProxyConfigOpContext) -> bool {
        self.vm.view.active_tab == NavTab::Connections
            && self.vm.query.connections_subtab == ConnectionsSubTab::Active
            && self.vm.view.conn_route_trace.open
            && self.vm.view.conn_route_trace.core_config_open
            && self.vm.view.conn_route_trace.core_config_op_gen == ctx.op_gen
            && self
                .vm
                .view
                .selected_realtime_conn
                .as_ref()
                .and_then(|r| r.connection_id)
                == ctx.connection_id
            && self
                .vm
                .view
                .selected_realtime_conn
                .as_ref()
                .map(|r| r.row_id.as_str())
                == ctx.row_id.as_deref()
            && self.current_service_epoch() == ctx.service_epoch
    }

    /// Commits a completed async controller detect / fileRead result ONLY if `ctx` is still current.
    /// Returns `true` when committed, `false` when dropped as stale.
    pub fn commit_proxy_controller_config_op(
        &mut self,
        ctx: &ProxyConfigOpContext,
        found: Option<proxy_trace::ControllerEndpoint>,
        display_label: String,
        not_found_err: &'static str,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_proxy_config_op_valid(ctx) {
            return false;
        }
        self.vm.view.conn_route_trace.core_detecting = false;
        if let Some(ep) = found {
            self.proxy_trace_endpoint = Some(ep);
            self.vm.view.conn_route_trace.core_configured_addr = Some(display_label);
            self.vm.view.conn_route_trace.core_config_error = None;
            self.vm.view.conn_route_trace.core_config_open = false;
            self.trigger_selected_connection_route_trace(cx);
        } else {
            self.vm.view.conn_route_trace.core_config_error = Some(not_found_err.into());
            cx.notify();
        }
        true
    }

    /// Cancels any in-flight core proxy trace, pending controller config detect/read, and clears stale route results.
    fn clear_connection_route_trace(&mut self, close_panel: bool) {
        self.cancel_pending_proxy_controller_config_op();
        if self.vm.view.conn_route_trace.loading {
            if let Some(pipe) = &self.pipe {
                pipe.send(PipeCommand::CancelConnectionRoute);
            }
        }
        self.vm.view.conn_route_trace.request_seq =
            self.vm.view.conn_route_trace.request_seq.wrapping_add(1).max(1);
        if let Some(cancel) = self.proxy_trace_cancel.take() {
            cancel.cancel();
        }
        self.proxy_trace_task = None;
        self.vm.view.conn_route_trace.loading = false;
        self.vm.view.conn_route_trace.route = None;
        self.vm.view.conn_route_trace.error = None;
        self.vm.view.conn_route_trace.core_loading = false;
        self.vm.view.conn_route_trace.core_result = None;
        if close_panel {
            self.vm.view.conn_route_trace.open = false;
            self.vm.view.conn_route_trace.core_config_open = false;
            self.vm.view.conn_route_trace.connection_id = None;
            self.vm.view.conn_route_trace.selected_row = None;
        }
    }

    /// Spawns a non-blocking background task querying the user-configured local Clash-compatible
    /// controller (`proxy_trace.rs`), validating `(request_id, connection_id, service_epoch)` on return.
    fn spawn_core_proxy_trace(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self.proxy_trace_cancel.take() {
            cancel.cancel();
        }
        self.proxy_trace_task = None;

        let Some(endpoint) = self.proxy_trace_endpoint.clone() else {
            self.vm.view.conn_route_trace.core_loading = false;
            self.vm.view.conn_route_trace.core_result = None;
            return;
        };
        let Some(row) = self.vm.view.conn_route_trace.selected_row.clone() else {
            return;
        };
        let Some(conn_id) = self.vm.view.conn_route_trace.connection_id else {
            return;
        };
        let req_id = self.vm.view.conn_route_trace.request_seq;
        let expected_epoch = self.vm.view.conn_route_trace.service_epoch.clone();
        let observed_from_ms = row.observed_from_ms.unwrap_or(self.vm.data.now_ms);

        let parse_sa = |addr: &str, port: u16| -> Option<std::net::SocketAddr> {
            addr.parse::<std::net::IpAddr>()
                .ok()
                .map(|ip| std::net::SocketAddr::new(ip, port))
        };

        let trace_plan = if let Some(route) = self.vm.view.conn_route_trace.route.as_ref() {
            if let Some(hop) = route.local_proxy.as_ref() {
                match (
                    parse_sa(&hop.client.address, hop.client.port),
                    parse_sa(&hop.proxy.address, hop.proxy.port),
                ) {
                    (Some(src), Some(proxy_sa)) => Some((
                        endpoint.clone().with_expected_process(hop.proxy_process),
                        proxy_trace::TraceRequest {
                            request_id: req_id,
                            source: src,
                            transport: Transport::Tcp,
                            observed_from_ms,
                            snapshot_at_ms: route.as_of_ms,
                            peer: proxy_trace::TracePeer::LocalProxy(proxy_sa),
                        },
                    )),
                    _ => None,
                }
            } else {
                match (
                    parse_sa(&row.local_addr, row.local_port),
                    row.remote_addr
                        .as_deref()
                        .zip(row.remote_port)
                        .and_then(|(a, p)| parse_sa(a, p)),
                ) {
                    (Some(src), Some(dst)) => Some((
                        endpoint,
                        proxy_trace::TraceRequest {
                            request_id: req_id,
                            source: src,
                            transport: row.transport,
                            observed_from_ms,
                            snapshot_at_ms: route.as_of_ms,
                            peer: proxy_trace::TracePeer::Destination(dst),
                        },
                    )),
                    _ => None,
                }
            }
        } else {
            None
        };

        let Some((target_endpoint, request)) = trace_plan else {
            self.vm.view.conn_route_trace.core_loading = false;
            return;
        };

        let cancel = proxy_trace::TraceCancellation::default();
        let cancel_bg = cancel.clone();
        self.proxy_trace_cancel = Some(cancel);
        self.vm.view.conn_route_trace.core_loading = true;
        self.vm.view.conn_route_trace.core_result = None;

        let bg = cx.background_executor().clone();
        let task = cx.spawn(async move |this, cx| {
            let result = bg
                .spawn(async move {
                    proxy_trace::trace_connection(&target_endpoint, request, &cancel_bg)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.vm.view.conn_route_trace.request_seq != result.request_id
                    || this.vm.view.conn_route_trace.connection_id != Some(conn_id)
                    || this.vm.view.conn_route_trace.service_epoch != expected_epoch
                {
                    return;
                }
                this.vm.view.conn_route_trace.core_loading = false;
                this.vm.view.conn_route_trace.core_result = Some(result);
                cx.notify();
            });
        });
        self.proxy_trace_task = Some(task);
    }

    /// Triggers an explicit on-demand route trace for the currently selected live connection.
    /// Never polled automatically in the background, and never queries services `< 0.1.2`.
    fn trigger_selected_connection_route_trace(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self.proxy_trace_cancel.take() {
            cancel.cancel();
        }
        self.proxy_trace_task = None;

        // Never trace a selection that belongs to a previous service epoch.
        let active_epoch = self.current_service_epoch();
        if self.vm.view.selected_realtime_conn_epoch.is_some()
            && self.vm.view.selected_realtime_conn_epoch != active_epoch
        {
            self.clear_realtime_connection_selection_and_trace(cx);
            cx.notify();
            return;
        }

        let Some(row) = self.vm.view.selected_realtime_conn.clone() else {
            self.clear_connection_route_trace(false);
            self.vm.view.conn_route_trace.error = Some("请先选中一条实时连接。".into());
            cx.notify();
            return;
        };
        if self.vm.view.selected_realtime_conn_epoch.is_none() {
            self.vm.view.selected_realtime_conn_epoch = active_epoch;
        }
        let Some(conn_id) = row.connection_id else {
            self.vm.view.conn_route_trace.open = true;
            self.vm.view.conn_route_trace.selected_row = Some(row);
            self.vm.view.conn_route_trace.connection_id = None;
            self.vm.view.conn_route_trace.loading = false;
            self.vm.view.conn_route_trace.route = None;
            self.vm.view.conn_route_trace.core_loading = false;
            self.vm.view.conn_route_trace.core_result = None;
            self.vm.view.conn_route_trace.error =
                Some("本地监听端口无远端对端，仅支持追溯活跃连接。".into());
            cx.notify();
            return;
        };

        self.vm.view.conn_route_trace.open = true;
        self.vm.view.conn_route_trace.selected_row = Some(row);
        self.vm.view.conn_route_trace.connection_id = Some(conn_id);
        self.vm.view.conn_route_trace.request_seq = self
            .vm
            .view
            .conn_route_trace
            .request_seq
            .wrapping_add(1)
            .max(1);
        self.vm.view.conn_route_trace.route = None;
        self.vm.view.conn_route_trace.error = None;
        self.vm.view.conn_route_trace.core_loading = false;
        self.vm.view.conn_route_trace.core_result = None;

        if self.vm.data.mode == BackendMode::DemoMock {
            self.vm.view.conn_route_trace.service_epoch = "mock-epoch-1".into();
            self.vm.view.conn_route_trace.loading = false;
            match self.vm.data.fetch_demo_connection_route(conn_id) {
                Ok(route) => {
                    self.vm.view.conn_route_trace.route = Some(route);
                    self.spawn_core_proxy_trace(cx);
                }
                Err(err) => {
                    self.vm.view.conn_route_trace.error = Some(err);
                }
            }
            cx.notify();
            return;
        }

        match &self.vm.data.connection {
            ServiceConnectionState::Connected(info) => {
                if !service_supports_connection_route(&info.service_version) {
                    self.vm.view.conn_route_trace.loading = false;
                    self.vm.view.conn_route_trace.error = Some(format!(
                        "当前后台服务版本（v{}）低于 0.1.2，暂不支持连接追溯。",
                        info.service_version
                    ));
                    cx.notify();
                    return;
                }
                self.vm.view.conn_route_trace.service_epoch = info.service_epoch.clone();
                if let Some(pipe) = &self.pipe {
                    self.vm.view.conn_route_trace.loading = true;
                    pipe.send(PipeCommand::FetchConnectionRoute {
                        request_seq: self.vm.view.conn_route_trace.request_seq,
                        connection_id: conn_id,
                        service_epoch: info.service_epoch.clone(),
                    });
                } else {
                    self.vm.view.conn_route_trace.loading = false;
                    self.vm.view.conn_route_trace.error = Some("服务连接已中断，请重新连接后重试。".into());
                }
            }
            _ => {
                self.vm.view.conn_route_trace.loading = false;
                self.vm.view.conn_route_trace.error = Some("未连接到后台服务，无法执行连接追溯。".into());
            }
        }
        cx.notify();
    }

    fn request_connections_current_subtab(&mut self) {
        if self.vm.data.mode == BackendMode::DemoMock {
            self.vm.data.refresh_all(&self.vm.query);
            return;
        }
        if !self.vm.data.connection.is_connected() {
            return;
        }
        let app_ids: Vec<Id> = self.vm.query.connections_app_filter.into_iter().collect();
        match self.vm.query.connections_subtab {
            ConnectionsSubTab::Active => {
                // Fetch BOTH active connections (`connections.live`) and local listening/bound
                // ports (`ports.local`) under a single shared generation sequence (`gen_seq`) and
                // identical wire filter (`app_ids`, `transport`; `states` kept empty so both sources
                // apply the exact same client-side state/search/sort filter without mixed generations).
                let Some(service_epoch) = self.current_service_epoch() else {
                    return;
                };
                let gen_seq = self
                    .vm
                    .data
                    .connections_query_seq
                    .max(self.vm.data.ports_query_seq)
                    .wrapping_add(1)
                    .max(1);
                self.vm.data.connections_query_seq = gen_seq;
                self.vm.data.ports_query_seq = gen_seq;
                self.vm.data.connections_loading = true;
                self.vm.data.ports_loading = true;
                self.vm.data.connections_truncated_rows = None;
                self.vm.data.ports_truncated_rows = None;
                self.pending_realtime_refresh = Some(PendingRealtimeRefresh {
                    gen_seq,
                    service_epoch,
                    connections_result: None,
                    ports_result: None,
                    connections_truncated_rows: None,
                    ports_truncated_rows: None,
                });

                let conn_sort = match self.vm.query.connections_sort_field {
                    RealtimeConnSortField::Name => SortField::Name,
                    RealtimeConnSortField::Pid => SortField::Pid,
                    RealtimeConnSortField::Protocol | RealtimeConnSortField::State => {
                        SortField::State
                    }
                    RealtimeConnSortField::LocalAddress => SortField::LocalAddress,
                    RealtimeConnSortField::LocalPort => SortField::LocalPort,
                    RealtimeConnSortField::RemoteAddress => SortField::RemoteAddress,
                    RealtimeConnSortField::RemotePort => SortField::RemotePort,
                    RealtimeConnSortField::RxBytes => SortField::RxBytes,
                    RealtimeConnSortField::TxBytes => SortField::TxBytes,
                    RealtimeConnSortField::TotalBytes => SortField::TotalBytes,
                    RealtimeConnSortField::Time => SortField::Time,
                };
                let conn_q = ConnectionsQuery {
                    app_ids: app_ids.clone(),
                    networks: NetworkSelection::AllEligible {},
                    transport: self.vm.query.connections_transport,
                    states: Vec::new(),
                    search: String::new(),
                    sort: vec![Sort {
                        field: conn_sort,
                        descending: self.vm.query.connections_sort_desc,
                    }],
                    page: PageRequest {
                        limit: 200,
                        cursor: None,
                    },
                };

                let port_kind = match self.vm.query.connections_transport {
                    Some(Transport::Tcp) => Some(PortKind::TcpListen),
                    Some(Transport::Udp) => Some(PortKind::UdpBound),
                    None => None,
                };
                let port_sort = match self.vm.query.connections_sort_field {
                    RealtimeConnSortField::LocalAddress => SortField::LocalAddress,
                    RealtimeConnSortField::LocalPort => SortField::LocalPort,
                    RealtimeConnSortField::Pid => SortField::Pid,
                    RealtimeConnSortField::Name => SortField::Name,
                    _ => SortField::LocalPort,
                };
                let ports_q = PortsQuery {
                    app_ids,
                    kind: port_kind,
                    search: String::new(),
                    sort: vec![Sort {
                        field: port_sort,
                        descending: self.vm.query.connections_sort_desc,
                    }],
                    page: PageRequest {
                        limit: 200,
                        cursor: None,
                    },
                };
                if let Some(pipe) = &self.pipe {
                    pipe.send(PipeCommand::FetchConnections {
                        query_seq: gen_seq,
                        query: conn_q,
                    });
                    pipe.send(PipeCommand::FetchPorts {
                        query_seq: gen_seq,
                        query: ports_q,
                    });
                }
            }
            ConnectionsSubTab::Hosts => {
                let range = match self.vm.query.hosts_period.resolve_utc(
                    self.vm.data.history_timezone.as_ref(),
                    self.vm.data.now_ms,
                    true,
                ) {
                    Ok(r) => r,
                    Err(e) => {
                        self.vm.data.hosts_loading = false;
                        self.vm.data.hosts_error = Some(e);
                        self.vm.data.hosts_truncated_rows = None;
                        return;
                    }
                };
                self.vm.data.hosts_query_seq =
                    self.vm.data.hosts_query_seq.wrapping_add(1).max(1);
                let seq = self.vm.data.hosts_query_seq;
                self.vm.data.hosts_loading = true;
                self.vm.data.hosts_error = None;
                self.vm.data.hosts_truncated_rows = None;
                let q = HostsQuery {
                    traffic: TrafficFilter {
                        scope: Scope::App,
                        networks: NetworkSelection::AllEligible {},
                        app_ids,
                        direction: Direction::Total,
                    },
                    range,
                    daily_hours: None,
                    grouping: self.vm.query.hosts_grouping,
                    search: self.vm.query.connections_search.clone(),
                    sort: vec![Sort {
                        field: self.vm.query.hosts_sort_field,
                        descending: self.vm.query.hosts_sort_desc,
                    }],
                    page: PageRequest {
                        limit: 200,
                        cursor: None,
                    },
                };
                if let Some(pipe) = &self.pipe {
                    pipe.send(PipeCommand::FetchHosts {
                        query_seq: seq,
                        for_detail: false,
                        query: q,
                    });
                }
            }
        }
    }

    fn active_detail_app_id(&self) -> Option<Id> {
        if !self.vm.view.detail.open {
            return None;
        }
        match self.vm.view.detail.target {
            Some(DetailTarget::App { app_id } | DetailTarget::Process { app_id, .. }) => {
                Some(app_id)
            }
            _ => None,
        }
    }

    fn sync_open_detail_hosts(&mut self) {
        if let Some(app_id) = self.active_detail_app_id() {
            self.request_detail_hosts(app_id);
        } else {
            self.vm.data.clear_detail_hosts();
        }
    }

    fn request_detail_hosts(&mut self, app_id: Id) {
        let bind_key = match self.vm.data.resolve_detail_hosts_bind_key(
            app_id,
            &self.vm.query,
            self.vm.view.active_tab,
        ) {
            Ok(key) => key,
            Err(err) => {
                self.vm.data.clear_detail_hosts();
                self.vm.data.detail_hosts_error = Some(err);
                return;
            }
        };
        let query = HostsQuery {
            traffic: TrafficFilter {
                scope: bind_key.scope,
                networks: NetworkSelection::AllEligible {},
                app_ids: vec![bind_key.app_id],
                direction: Direction::Total,
            },
            range: bind_key.range,
            daily_hours: None,
            grouping: netfacet_protocol::HostGrouping::Host,
            search: String::new(),
            sort: vec![Sort {
                field: SortField::TotalBytes,
                descending: true,
            }],
            page: PageRequest {
                limit: 20,
                cursor: None,
            },
        };

        // Immediately clear cached hosts if target/scope/range changed so another app's hosts
        // can NEVER display while the new query is loading or disconnected.
        if self.vm.data.detail_hosts_bind_key.as_ref() != Some(&bind_key) {
            self.vm.data.detail_hosts.clear();
            self.vm.data.detail_hosts_app_id = None;
            self.vm.data.detail_hosts_bind_key = None;
            self.vm.data.detail_hosts_truncated_rows = None;
        }
        // Always advance query seq so any earlier in-flight async reply for a previous app/range is rejected.
        self.vm.data.detail_hosts_query_seq =
            self.vm.data.detail_hosts_query_seq.wrapping_add(1).max(1);
        let seq = self.vm.data.detail_hosts_query_seq;
        self.vm.data.detail_hosts_error = None;

        if self.vm.data.mode == BackendMode::DemoMock {
            self.vm.data.detail_hosts_loading = false;
            self.vm.data.detail_hosts_pending_key = None;
            if let Outcome::Ok(Reply::Hosts(page)) =
                self.vm.data.handle_mock(Request::HostsHistory(query))
            {
                self.vm.data.detail_hosts = page.rows;
                self.vm.data.detail_hosts_app_id = Some(bind_key.app_id);
                self.vm.data.detail_hosts_bind_key = Some(bind_key);
            }
            return;
        }
        if !self.vm.data.connection.is_connected() {
            self.vm.data.detail_hosts_loading = false;
            self.vm.data.detail_hosts_pending_key = None;
            return;
        }
        self.vm.data.detail_hosts_pending_key = Some(bind_key);
        self.vm.data.detail_hosts_loading = true;
        self.vm.data.detail_hosts_truncated_rows = None;
        if let Some(pipe) = &self.pipe {
            pipe.send(PipeCommand::FetchHosts {
                query_seq: seq,
                for_detail: true,
                query,
            });
        }
    }

    fn request_firewall_if_live(&mut self) {
        if self.vm.data.mode != BackendMode::LiveService || !self.vm.data.connection.is_connected()
        {
            return;
        }
        self.vm.data.firewall_query_seq =
            self.vm.data.firewall_query_seq.wrapping_add(1).max(1);
        let seq = self.vm.data.firewall_query_seq;
        self.vm.data.firewall_loading = true;
        self.vm.data.firewall_error = None;
        self.vm.data.firewall_truncated_rows = None;
        if let Some(pipe) = &self.pipe {
            pipe.send(PipeCommand::FetchFirewall { query_seq: seq });
        }
    }

    fn request_devices_if_live(&mut self) {
        if self.vm.data.mode != BackendMode::LiveService || !self.vm.data.connection.is_connected()
        {
            return;
        }
        self.vm.data.devices_query_seq = self.vm.data.devices_query_seq.wrapping_add(1).max(1);
        let seq = self.vm.data.devices_query_seq;
        self.vm.data.devices_loading = true;
        self.vm.data.devices_error = None;
        self.vm.data.devices_truncated_rows = None;
        let networks = match self.vm.query.devices_network_id {
            Some(id) => NetworkSelection::Selected {
                ids: vec![id],
                include_unknown: false,
            },
            None => NetworkSelection::AllEligible {},
        };
        if let Some(pipe) = &self.pipe {
            pipe.send(PipeCommand::FetchDevices {
                query_seq: seq,
                query: DevicesQuery {
                    networks,
                    presence: self.vm.query.devices_presence,
                    search: self.vm.query.devices_search.clone(),
                    sort: vec![Sort {
                        field: self.vm.query.devices_sort_field,
                        descending: self.vm.query.devices_sort_desc,
                    }],
                    page: PageRequest {
                        limit: 200,
                        cursor: None,
                    },
                },
            });
        }
    }

    fn request_notifications_if_live(&mut self) {
        if self.vm.data.mode != BackendMode::LiveService || !self.vm.data.connection.is_connected()
        {
            return;
        }
        self.vm.data.notifications_query_seq =
            self.vm.data.notifications_query_seq.wrapping_add(1).max(1);
        let seq = self.vm.data.notifications_query_seq;
        self.vm.data.notifications_loading = true;
        self.vm.data.notifications_error = None;
        self.vm.data.notifications_truncated_rows = None;
        if let Some(pipe) = &self.pipe {
            pipe.send(PipeCommand::FetchNotifications {
                query_seq: seq,
                query: NotificationsQuery {
                    unread_only: self.vm.query.notifications_unread_only,
                    kinds: self.vm.query.notifications_kind.into_iter().collect(),
                    page: PageRequest {
                        limit: 200,
                        cursor: None,
                    },
                },
            });
        }
    }

    /// Returns `true` if a midnight rollover dispatched a fresh Overview history bundle.
    fn maybe_refresh_overview_on_resolved_range_change(&mut self) -> bool {
        if self.vm.data.mode != BackendMode::LiveService
            || self.window_hidden
            || !self.vm.data.connection.is_connected()
        {
            return false;
        }
        let mut overview_dispatched = false;
        if matches!(self.vm.query.overview_period, DateSelection::Preset(_)) {
            if let Some(current_key) = self.vm.data.current_overview_query_key(&self.vm.query) {
                if self.vm.data.overview_pending_key.as_ref() != Some(&current_key) {
                    self.needs_service_today_widget_sync = true;
                    if self.vm.view.active_tab == NavTab::Overview {
                        self.request_overview_history_if_live();
                        overview_dispatched = true;
                    }
                }
            }
        }
        // Midnight rollover on preset Apps range triggers a clean bound refresh when idle.
        if matches!(self.vm.query.apps_period, DateSelection::Preset(_))
            && matches!(self.apps_pending_phase, AppsFetchPhase::Idle)
            && !self.vm.data.apps_matches_current_query(&self.vm.query)
        {
            self.needs_service_today_widget_sync = true;
            if self.vm.view.active_tab == NavTab::Apps {
                self.request_apps_if_live();
            }
        }
        overview_dispatched
    }

    /// Periodically refreshes Overview trend & composition every ~8s (4 × 2s timer ticks) ONLY when
    /// the selected Overview range overlaps the service's current civil day AND no Overview history
    /// bundle is already in flight. Purely historical dates (e.g., Yesterday or past custom ranges)
    /// NEVER refresh periodically; never fires per-frame or on `LiveFrame`.
    fn tick_overview_periodic_refresh(&mut self) {
        if self.vm.data.mode != BackendMode::LiveService
            || self.window_hidden
            || !self.vm.data.connection.is_connected()
            || self.vm.view.active_tab != NavTab::Overview
        {
            self.overview_periodic_ticks = 0;
            return;
        }
        if !self
            .vm
            .data
            .overview_range_includes_today(self.vm.query.overview_period)
        {
            self.overview_periodic_ticks = 0;
            return;
        }
        if self.vm.data.overview_pending_parts != 0 {
            return;
        }
        self.overview_periodic_ticks = self.overview_periodic_ticks.saturating_add(1);
        if self.overview_periodic_ticks >= Self::OVERVIEW_PERIODIC_REFRESH_TICKS {
            self.overview_periodic_ticks = 0;
            self.request_overview_history_if_live();
        }
    }

    fn tick_today_status(&mut self) {
        if self.vm.data.overview_pending_parts != 0 || self.today_request.is_some() {
            return;
        }
        let Ok(range) = self.vm.data.resolve_overview_range(DateSelection::Preset(PeriodPreset::Today)) else { return };
        let scope = Scope::App;
        let fresh = self.today_status.is_some_and(|(r,s,_)| r == range && s == scope);
        self.today_ticks = self.today_ticks.saturating_add(1);
        if fresh && self.today_ticks < 4 { return; }
        if self.vm.view.active_tab == NavTab::Overview
            && self.vm.query.overview_scope == Scope::App
            && self.vm.data.current_overview_query_key(&self.vm.query).is_some_and(|k| k.resolved_range == range)
            && matches!(self.vm.query.overview_network_selection(), NetworkSelection::AllEligible {})
            && self.vm.data.matching_overview_trend(&self.vm.query).is_some()
        {
            return;
        }
        let Some(pipe) = &self.pipe else { return };
        let mut trend = build_overview_trend_query(&self.vm.query, self.vm.prefs.week_start, range);
        trend.traffic.scope = Scope::App;
        trend.group_by = GroupBy::App;
        trend.traffic.networks = NetworkSelection::AllEligible {};
        trend.grain = Grain::Day;
        let seq = self.vm.data.overview_query_seq.wrapping_add(1).max(1);
        self.vm.data.overview_query_seq = seq;
        self.today_request = Some((seq, range, scope));
        self.today_ticks = 0;
        pipe.send(PipeCommand::FetchHistoryBundle {
            query_seq: seq, for_overview: true, trend, composition: None, calendar: None,
        });
    }

    fn request_overview_history_if_live(&mut self) {
        self.pending_breakdown_scope = None;
        self.request_overview_parts(false);
    }

    fn request_overview_parts(&mut self, local_only: bool) {
        self.today_request = None;
        if self.vm.data.mode != BackendMode::LiveService || !self.vm.data.connection.is_connected()
        {
            return;
        }
        let range = match self
            .vm
            .data
            .resolve_overview_range(self.vm.query.overview_period)
        {
            Ok(r) => r,
            Err(err) => {
                self.vm.data.overview_pending_parts = 0;
                self.overview_periodic_ticks = 0;
                self.vm.data.overview_error = Some(err);
                return;
            }
        };
        let trend = build_overview_trend_query(&self.vm.query, self.vm.prefs.week_start, range);
        let scope = self.pending_breakdown_scope.unwrap_or_else(|| self.vm.query.overview_breakdown_scope());
        let mut traffic = trend.traffic.clone();
        traffic.scope = scope;
        // Request complete unpaginated Composition for both App-attributed scopes (App/Proxy/Lan ->
        // powers synchronized Ranking + Pie Chart) and Interface scopes (Physical/Virtual -> interface ranking).
        // Unattributed has no per-app breakdown, so never requests a fake app composition.
        let composition = if scope_supports_app_breakdown(scope) {
            Some(HistoryQuery {
                traffic,
                range,
                daily_hours: None,
                source: DataSource::Captured,
                view: ProtoHistoryView::Composition,
                grain: Grain::Auto,
                group_by: GroupBy::App,
                week_start: self.proto_week_start(),
                top_n: None,
                sort: vec![Sort {
                    field: SortField::TotalBytes,
                    descending: true,
                }],
                page: PageRequest {
                    limit: 500,
                    cursor: None,
                },
            })
        } else if matches!(scope, Scope::Physical | Scope::Virtual) {
            Some(HistoryQuery {
                traffic,
                range,
                daily_hours: None,
                source: DataSource::Captured,
                view: ProtoHistoryView::Composition,
                grain: Grain::Auto,
                group_by: GroupBy::Interface,
                week_start: self.proto_week_start(),
                top_n: None,
                sort: vec![Sort {
                    field: SortField::TotalBytes,
                    descending: true,
                }],
                page: PageRequest {
                    limit: 500,
                    cursor: None,
                },
            })
        } else {
            None
        };
        let mut pending_mask = if local_only { 0 } else { Self::PART_TREND };
        if composition.is_some() {
            pending_mask |= Self::PART_COMPOSITION;
        }
        self.vm.data.overview_error = None;
        self.vm.data.overview_pending_parts = pending_mask;
        if !local_only { self.overview_periodic_ticks = 0; }
        self.vm.data.overview_pending_key =
            Some(OverviewQueryKey::from_query_and_range(&self.vm.query, range));
        self.vm.data.overview_query_seq = self.vm.data.overview_query_seq.wrapping_add(1).max(1);
        let seq = self.vm.data.overview_query_seq;
        if let Some(pipe) = &self.pipe {
            pipe.send(PipeCommand::FetchHistoryBundle {
                query_seq: seq,
                for_overview: true,
                trend: if local_only { composition.clone().expect("local app composition") } else { trend },
                composition: if local_only { None } else { composition },
                calendar: None,
            });
        }
    }

    fn alloc_history_wire_seq(&mut self) -> u64 {
        let floor = self.next_history_wire_seq.max(self.vm.data.history_query_seq);
        self.next_history_wire_seq = floor.wrapping_add(1).max(1);
        self.next_history_wire_seq
    }

    fn current_history_section_fingerprint(&self, section: HistoryView) -> Result<HistoryQuery, String> {
        let range = self.history_day_range_utc(
            self.vm.query.history_from_day,
            self.vm.query.history_to_day,
        )?;
        Ok(build_history_section_query(
            &self.vm.query,
            self.vm.prefs.week_start,
            range,
            section,
        ))
    }

    fn section_has_matching_snapshot(&self, section: HistoryView) -> bool {
        self.current_history_section_fingerprint(section)
            .ok()
            .is_some_and(|fp| self.vm.data.history_sections.matching(section, &fp).is_some())
    }

    fn prune_stale_history_section_snapshots(&mut self, range: TimeRange) {
        for sec in crate::views::history_page::HISTORY_SECTION_ORDER {
            let expected = build_history_section_query(
                &self.vm.query,
                self.vm.prefs.week_start,
                range,
                sec,
            );
            if self.vm.data.history_sections.matching(sec, &expected).is_none() {
                let preview = self.vm.data.history_sections.get(sec).is_some_and(|snapshot| {
                    snapshot.result.rule_revision >= self.vm.data.rule_revision
                        && crate::views::history_page::compatible_preview(sec, &expected, &snapshot.fingerprint)
                });
                if !preview { self.vm.data.history_sections.clear_view(sec); }
                self.vm.data.history_section_errors.remove(&sec);
            }
        }
    }

    fn refresh_history_section(&mut self, section: HistoryView) {
        if self.vm.data.mode != BackendMode::LiveService || !self.vm.data.connection.is_connected() {
            return;
        }
        let Ok(fp) = self.current_history_section_fingerprint(section) else {
            return self.request_history_for_section(section, true);
        };
        if self.pending_history_export.as_ref().is_some_and(|p| p.submitted_query_id.is_none()) {
            self.pending_history_export = None;
        }
        if self.active_history_primary_wave.is_some() {
            return self.request_history_for_section(section, true);
        }
        if let Some(previous) = self.active_history_bg_wave.take() {
            for view in previous.all_views() {
                self.vm.data.history_section_loading.remove(&view);
            }
        }
        self.vm.data.history_section_errors.remove(&section);
        if self.section_has_matching_snapshot(section) {
            self.dispatch_history_background_fill_wave();
            return;
        }
        let seq = self.alloc_history_wire_seq();
        self.vm.data.history_section_loading.insert(section);
        self.active_history_bg_wave = Some(ActiveHistoryWave {
            query_seq: seq,
            pending_mask: Self::PART_TREND,
            trend: Some(HistoryWaveSlot {
                primary: section, mirrors: Vec::new(), fingerprint: fp.clone(), staged: None,
            }),
            composition: None, calendar: None,
        });
        if let Some(pipe) = &self.pipe {
            pipe.send(PipeCommand::FetchHistoryBundle {
                query_seq: seq, for_overview: false, trend: fp, composition: None, calendar: None,
            });
        }
    }

    fn request_history_if_live(&mut self) {
        self.request_history_for_section(self.vm.query.history_view, true);
    }

    fn request_history_for_section(&mut self, primary_section: HistoryView, clear_pending_export: bool) {
        if clear_pending_export
            && self
                .pending_history_export
                .as_ref()
                .is_some_and(|p| p.submitted_query_id.is_none())
        {
            self.pending_history_export = None;
        }
        if self.vm.data.mode != BackendMode::LiveService || !self.vm.data.connection.is_connected()
        {
            return;
        }
        let range = match self.history_day_range_utc(
            self.vm.query.history_from_day,
            self.vm.query.history_to_day,
        ) {
            Ok(r) => r,
            Err(err) => {
                self.active_history_primary_wave = None;
                self.active_history_bg_wave = None;
                self.vm.data.history_loading = false;
                self.vm.data.history_pending_parts = 0;
                self.vm.data.history_section_loading.clear();
                self.vm.data.history_staging_trend = None;
                self.vm.data.history_staging_composition = None;
                self.vm.data.history_staging_calendar = None;
                self.vm.data.history_error = Some(err);
                return;
            }
        };

        // Any new primary History bundle supersedes in-flight background fill in QueryScheduler.
        self.active_history_bg_wave = None;
        self.vm.data.history_section_loading.clear();
        self.prune_stale_history_section_snapshots(range);

        let trend_q = build_history_section_query(
            &self.vm.query,
            self.vm.prefs.week_start,
            range,
            HistoryView::Trend,
        );
        let breakdown_q = build_history_section_query(
            &self.vm.query,
            self.vm.prefs.week_start,
            range,
            HistoryView::Breakdown,
        );
        let treemap_q = build_history_section_query(
            &self.vm.query,
            self.vm.prefs.week_start,
            range,
            HistoryView::Treemap,
        );
        let table_q = build_history_section_query(
            &self.vm.query,
            self.vm.prefs.week_start,
            range,
            HistoryView::Table,
        );

        let (comp_primary, comp_mirrors, comp_q) = match primary_section {
            HistoryView::Table => (HistoryView::Table, Vec::new(), table_q),
            HistoryView::Treemap => {
                let mirrors = if breakdown_q == treemap_q {
                    vec![HistoryView::Breakdown]
                } else {
                    Vec::new()
                };
                (HistoryView::Treemap, mirrors, treemap_q)
            }
            HistoryView::Breakdown | HistoryView::Trend | HistoryView::Calendar => {
                let mirrors = if treemap_q == breakdown_q {
                    vec![HistoryView::Treemap]
                } else {
                    Vec::new()
                };
                (HistoryView::Breakdown, mirrors, breakdown_q)
            }
        };

        let calendar_q = (primary_section == HistoryView::Calendar).then(|| {
            build_history_section_query(
                &self.vm.query,
                self.vm.prefs.week_start,
                range,
                HistoryView::Calendar,
            )
        });

        let seq = self.alloc_history_wire_seq();
        self.vm.data.history_query_seq = seq;
        let pending_mask = Self::PART_TREND
            | Self::PART_COMPOSITION
            | if calendar_q.is_some() { Self::PART_CALENDAR } else { 0 };
        let wave = ActiveHistoryWave {
            query_seq: seq,
            pending_mask,
            trend: Some(HistoryWaveSlot {
                primary: HistoryView::Trend,
                mirrors: Vec::new(),
                fingerprint: trend_q.clone(),
                staged: None,
            }),
            composition: Some(HistoryWaveSlot {
                primary: comp_primary,
                mirrors: comp_mirrors,
                fingerprint: comp_q.clone(),
                staged: None,
            }),
            calendar: calendar_q.as_ref().map(|q| HistoryWaveSlot {
                primary: HistoryView::Calendar,
                mirrors: Vec::new(),
                fingerprint: q.clone(),
                staged: None,
            }),
        };
        for view in wave.all_views() {
            self.vm.data.history_section_loading.insert(view);
            self.vm.data.history_section_errors.remove(&view);
        }
        self.active_history_primary_wave = Some(wave);
        self.vm.data.history_staging_trend = None;
        self.vm.data.history_staging_composition = None;
        self.vm.data.history_staging_calendar = None;
        self.vm.data.history_pending_parts = pending_mask;
        self.vm.data.history_loading = true;
        self.vm.data.history_error = None;
        if let Some(pipe) = &self.pipe {
            pipe.send(PipeCommand::FetchHistoryBundle {
                query_seq: seq,
                for_overview: false,
                trend: trend_q,
                composition: Some(comp_q),
                calendar: calendar_q,
            });
        }
    }

    /// Packs any remaining visible History sections that lack a matching snapshot into a single
    /// bounded background `FetchHistoryBundle` executed serially by `QueryScheduler` (peak 1 active
    /// backend reader/snapshot slot; zero backend protocol changes).
    fn dispatch_history_background_fill_wave(&mut self) {
        if self.vm.data.mode != BackendMode::LiveService
            || !self.vm.data.connection.is_connected()
            || self.vm.data.history_loading
            || self.active_history_primary_wave.is_some()
            || self.active_history_bg_wave.is_some()
            || self.pending_history_export.is_some()
        {
            return;
        }
        if self.pipe.is_none() {
            return;
        }
        let Ok(range) = self.history_day_range_utc(
            self.vm.query.history_from_day,
            self.vm.query.history_to_day,
        ) else {
            return;
        };

        // Deduplicate identical missing section queries (e.g. Breakdown == Treemap) and pack up to 3.
        let mut slots: Vec<HistoryWaveSlot> = Vec::new();
        for sec in [
            HistoryView::Calendar,
            HistoryView::Breakdown,
            HistoryView::Table,
            HistoryView::Treemap,
            HistoryView::Trend,
        ] {
            if self.vm.data.history_section_errors.contains_key(&sec) {
                continue;
            }
            let fp = build_history_section_query(
                &self.vm.query,
                self.vm.prefs.week_start,
                range,
                sec,
            );
            if self.vm.data.history_sections.matching(sec, &fp).is_some() {
                continue;
            }
            if let Some(existing) = slots.iter_mut().find(|s| s.fingerprint == fp) {
                existing.mirrors.push(sec);
            } else if slots.len() < 3 {
                slots.push(HistoryWaveSlot {
                    primary: sec,
                    mirrors: Vec::new(),
                    fingerprint: fp,
                    staged: None,
                });
            }
        }
        if slots.is_empty() {
            return;
        }

        let mut iter = slots.into_iter();
        let slot0 = iter.next().unwrap();
        let slot1 = iter.next();
        let slot2 = iter.next();

        let pending_mask = Self::PART_TREND
            | if slot1.is_some() { Self::PART_COMPOSITION } else { 0 }
            | if slot2.is_some() { Self::PART_CALENDAR } else { 0 };
        let bg_seq = self.alloc_history_wire_seq();
        let cmd = PipeCommand::FetchHistoryBundle {
            query_seq: bg_seq,
            for_overview: false,
            trend: slot0.fingerprint.clone(),
            composition: slot1.as_ref().map(|s| s.fingerprint.clone()),
            calendar: slot2.as_ref().map(|s| s.fingerprint.clone()),
        };
        let wave = ActiveHistoryWave {
            query_seq: bg_seq,
            pending_mask,
            trend: Some(slot0),
            composition: slot1,
            calendar: slot2,
        };
        for view in wave.all_views() {
            self.vm.data.history_section_loading.insert(view);
        }
        self.active_history_bg_wave = Some(wave);
        if let Some(pipe) = &self.pipe {
            pipe.send(cmd);
        }
    }

    fn validate_history_section_result(
        &self,
        view: HistoryView,
        res: &HistoryResult,
    ) -> Result<(), String> {
        let resolver = |utc_ms: i64| -> Option<i32> {
            self.vm
                .data
                .history_timezone
                .as_ref()
                .and_then(|tz| tz.utc_ms_to_local_day(utc_ms).ok())
        };
        let resolver_ref: Option<&dyn Fn(i64) -> Option<i32>> =
            self.vm.data.history_timezone.is_some().then_some(&resolver);
        let (trend, comp, cal) = match view {
            HistoryView::Trend => (Some(res), None, None),
            HistoryView::Calendar => (None, None, Some(res)),
            HistoryView::Breakdown | HistoryView::Treemap | HistoryView::Table => {
                (None, Some(res), None)
            }
        };
        HistoryDataset::from_protocol(
            self.vm.query.history_from_day,
            self.vm.query.history_to_day,
            self.vm.query.history_scope,
            self.vm.query.history_direction,
            trend,
            comp,
            cal,
            resolver_ref,
        )
        .map(|_| ())
    }

    fn dispatch_pending_history_export_after_refresh(&mut self) {
        let Some(mut pending) = self.pending_history_export.take() else {
            return;
        };
        let Some(snap) = self
            .vm
            .data
            .history_sections
            .matching(pending.view, &pending.fingerprint)
            .cloned()
        else {
            self.vm.view.status_toast = Some("历史数据刷新后仍无对应分区快照，无法导出 CSV".into());
            return;
        };
        let res = &snap.result;
        let grain = match res.resolved_grain {
            Grain::Auto => Granularity::Auto,
            Grain::Hour => Granularity::Hour,
            Grain::Day => Granularity::Day,
            Grain::Week => Granularity::Week,
            Grain::Month => Granularity::Month,
        };
        let qid = res.query_id.clone();
        let columns = history_export_columns(pending.view, grain);
        pending.waiting_query_seq = None;
        pending.submitted_query_id = Some(qid.clone());
        self.vm
            .view
            .pending_export_dests
            .insert(JobPurpose::HistoryExport, pending.dest_path.clone());
        self.pending_history_export = Some(pending);
        if let Some(pipe) = &self.pipe {
            pipe.send(PipeCommand::StartHistoryExport {
                query_id: qid,
                columns,
            });
            self.vm.view.status_toast = Some("已刷新历史视图，正在从服务导出 CSV…".into());
        } else {
            self.pending_history_export = None;
            self.vm
                .view
                .pending_export_dests
                .remove(&JobPurpose::HistoryExport);
            self.vm.view.status_toast = Some("服务管道未连接，无法导出历史 CSV".into());
        }
    }

    const PART_TREND: u8 = 1 << 0;
    const PART_COMPOSITION: u8 = 1 << 1;
    const PART_CALENDAR: u8 = 1 << 2;
    /// 4 × 2s periodic ticks = 8s bounded Overview refresh when range includes current today.
    const OVERVIEW_PERIODIC_REFRESH_TICKS: u8 = 4;

    fn track_job(&mut self, job_id: u64, purpose: JobPurpose, cx: &mut Context<Self>) {
        let dest_path = self.vm.view.pending_export_dests.remove(&purpose);
        self.vm.view.active_jobs.insert(
            job_id,
            ActiveJobEntry {
                job_id,
                purpose,
                owner: JobOwner::MainPipe,
                cancelling: false,
                status: JobStatus {
                    job_id,
                    kind: purpose_to_job_kind(purpose),
                    state: JobState::Queued,
                    completed_units: 0,
                    total_units: None,
                    artifact_id: None,
                    error: None,
                },
                dest_path,
            },
        );
        if let Some(pipe) = &self.pipe {
            pipe.send(PipeCommand::PollJob { job_id });
        }
        cx.notify();
    }

    fn publish_pending_realtime_refresh_if_ready(&mut self, cx: &mut Context<Self>) {
        let ready = self
            .pending_realtime_refresh
            .as_ref()
            .is_some_and(|p| p.connections_result.is_some() && p.ports_result.is_some());
        if !ready {
            return;
        }
        let Some(pending) = self.pending_realtime_refresh.take() else {
            return;
        };
        if self.current_service_epoch().as_deref() != Some(pending.service_epoch.as_str()) {
            self.vm.data.connections_loading = false;
            self.vm.data.ports_loading = false;
            return;
        }
        self.vm.data.connections_loading = false;
        self.vm.data.ports_loading = false;
        match pending.connections_result.unwrap() {
            Ok(rows) => {
                self.vm.data.connections = rows;
                self.vm.data.connections_error = None;
            }
            Err(msg) => {
                self.vm.data.connections.clear();
                self.vm.data.connections_error = Some(msg);
            }
        }
        match pending.ports_result.unwrap() {
            Ok(rows) => {
                self.vm.data.ports = rows;
                self.vm.data.ports_error = None;
            }
            Err(msg) => {
                self.vm.data.ports.clear();
                self.vm.data.ports_error = Some(msg);
            }
        }
        self.vm.data.connections_truncated_rows = pending.connections_truncated_rows;
        self.vm.data.ports_truncated_rows = pending.ports_truncated_rows;
        self.vm.data.connections_snapshot_epoch = Some(pending.service_epoch);
        self.last_published_realtime_gen = Some(pending.gen_seq);
        self.sync_connections_tables(cx);
    }

    /// Verifies that an incoming `LiveBootstrap` or `LiveFrame` event belongs to the currently
    /// accepted live subscription (`subscription_id`, `stream_epoch`), matches the active ring
    /// stream key and current desired UI target (`traffic`, `include_per_*`, `overlay_proxy`),
    /// respects window visibility & connection state, and is not from an older rule revision.
    fn live_event_matches_active(
        &self,
        subscription_id: u64,
        stream_epoch: &str,
        scope: Scope,
        overlay_proxy: bool,
    ) -> Option<(Scope, bool)> {
        if self.window_hidden || !self.vm.data.connection.is_connected() {
            return None;
        }
        let active = self.vm.data.live_active_subscription.as_ref()?;
        if active.subscription_id != subscription_id || active.stream_epoch != stream_epoch {
            return None;
        }
        if active.key.traffic.scope != scope || active.key.overlay_proxy != overlay_proxy {
            return None;
        }
        if self.vm.data.live_ring_stream_key.as_ref() != Some(&active.key) {
            return None;
        }
        if self.vm.data.rule_revision > 0 && active.key.rule_revision < self.vm.data.rule_revision {
            return None;
        }
        let target = self.build_live_subscribe();
        if !active.key.matches_target(&target) {
            return None;
        }
        Some((active.key.traffic.scope, active.key.overlay_proxy))
    }

    pub fn apply_pipe_event(&mut self, ev: PipeEvent, cx: &mut Context<Self>) {
        match ev {
            PipeEvent::Connecting => {
                self.vm.data.connection = ServiceConnectionState::Connecting;
            }
            PipeEvent::Connected(hello) => {
                self.today_status = None;
                self.today_request = None;
                self.pending_breakdown_scope = None;
                self.clear_realtime_connection_selection_and_trace(cx);
                self.pending_realtime_refresh = None;
                self.last_published_realtime_gen = None;
                self.vm.data.connections.clear();
                self.vm.data.ports.clear();
                self.vm.data.connections_error = None;
                self.vm.data.ports_error = None;
                self.vm.data.connections_snapshot_epoch = None;
                self.vm.data.rule_revision = 0;
                self.vm.data.release_live_snapshot();
                self.cancel_and_invalidate_rule_dependent_state();
                self.vm.data.clear_all_truncation_notices();
                self.vm.data.now_ms = hello.now_ms;
                self.vm.data.live_error = None;
                self.vm.data.apps_error = None;
                self.vm.data.history_error = None;
                self.vm.data.overview_error = None;
                match HistoryTimeZone::named(&hello.history_time_zone) {
                    Ok(tz) => {
                        self.vm.data.history_timezone = Some(tz);
                        if let Some(today) = current_service_today_day(&self.vm) {
                            if !self.vm.query.history_range_user_edited {
                                let (from_day, to_day) =
                                    PeriodPreset::Last7Days.to_quick_preset().resolve_days(today);
                                self.vm.query.history_from_day = from_day;
                                self.vm.query.history_to_day = to_day;
                            }
                            self.needs_service_today_widget_sync = true;
                        }
                    }
                    Err(err) => {
                        self.vm.data.history_timezone = None;
                        self.vm.data.history_error = Some(err.clone());
                        self.vm.data.overview_error = Some(err.clone());
                        self.vm.data.apps_error = Some(err.clone());
                        self.vm.data.hosts_error = Some(err);
                    }
                }
                self.vm.data.connection = ServiceConnectionState::Connected(ServiceSessionInfo {
                    service_version: hello.service_version,
                    service_epoch: hello.service_epoch,
                    history_time_zone: hello.history_time_zone,
                    permissions: hello.permissions,
                    components: hello.components,
                    live_subscription_id: None,
                    live_bootstrapping: false,
                    live_sample_interval_ms: self.vm.prefs.sample_interval_ms,
                    live_retained_from_ms: None,
                    live_gap_notice: None,
                });
                if let Some(pipe) = &self.pipe {
                    pipe.send(PipeCommand::FetchNetworks);
                    pipe.send(PipeCommand::FetchRules);
                    pipe.send(PipeCommand::FetchSettings);
                    pipe.send(PipeCommand::FetchDiagnostics);
                    pipe.send(PipeCommand::FetchSrumStatus);
                    pipe.send(PipeCommand::WatchNotifications { enabled: true });
                }
                self.request_apps_if_live();
                self.request_overview_history_if_live();
                self.request_notifications_if_live();
                match self.vm.view.active_tab {
                    NavTab::History => self.request_history_if_live(),
                    NavTab::Connections => self.request_connections_current_subtab(),
                    NavTab::Firewall => self.request_firewall_if_live(),
                    NavTab::Devices => self.request_devices_if_live(),
                    _ => {}
                }
                self.sync_all_tables(cx);
                self.sync_live_waveform_panels(cx);
            }
            PipeEvent::Disconnected { reason, detail } => {
                self.today_status = None;
                self.today_request = None;
                self.pending_breakdown_scope = None;
                self.clear_realtime_connection_selection_and_trace(cx);
                self.pending_realtime_refresh = None;
                self.last_published_realtime_gen = None;
                self.vm.data.connections_snapshot_epoch = None;
                self.vm.data.live_active_subscription = None;
                self.vm.data.clear_detail_hosts();
                self.vm.data.clear_all_truncation_notices();
                self.apps_pending_phase = AppsFetchPhase::Idle;
                self.apps_app_scope_seq = None;
                self.apps_proxy_scope_seq = None;
                self.vm.data.apps_bind_key = None;
                self.vm.data.apps_proxy_loading = false;
                self.vm.data.connection = ServiceConnectionState::Disconnected { reason, detail };
                self.vm.data.apps_loading = false;
                self.vm.data.history_loading = false;
                self.vm.data.connections_loading = false;
                self.vm.data.hosts_loading = false;
                self.vm.data.ports_loading = false;
                self.vm.data.firewall_loading = false;
                self.vm.data.devices_loading = false;
                self.vm.data.notifications_loading = false;
                self.vm.data.history_pending_parts = 0;
                self.vm.data.history_staging_trend = None;
                self.vm.data.history_staging_composition = None;
                self.vm.data.history_staging_calendar = None;
                self.vm.data.history_sections.clear_all();
                self.vm.data.history_section_loading.clear();
                self.vm.data.history_section_errors.clear();
                self.active_history_primary_wave = None;
                self.active_history_bg_wave = None;
                self.vm.data.overview_pending_key = None;
                self.vm.data.overview_pending_parts = 0;
                self.overview_periodic_ticks = 0;
                self.vm.data.overview_trend = None;
                self.vm.data.overview_trend_key = None;
                self.vm.data.overview_composition = None;
                self.vm.data.overview_composition_key = None;
                self.vm.data.history_timezone = None;
                self.vm.data.history_fetched_at = None;
                self.vm.data.consumed_history_query_ids.clear();
                self.vm.data.live_latest_availability = None;
                self.pending_history_export = None;
                self.vm
                    .view
                    .pending_export_dests
                    .remove(&JobPurpose::HistoryExport);
                self.vm
                    .view
                    .active_jobs
                    .retain(|_, e| e.owner == JobOwner::ElevatedHelper);
                self.vm.view.devices_scanning = self
                    .vm
                    .view
                    .active_job_for(JobPurpose::DeviceScan)
                    .is_some();
            }
            PipeEvent::LiveAccepted {
                accepted,
                query,
                scope,
                overlay_proxy,
            } => {
                if self.window_hidden || !self.vm.data.connection.is_connected() {
                    return;
                }
                if query.traffic.scope != scope || query.overlay_proxy != overlay_proxy {
                    return;
                }
                let target = self.build_live_subscribe();
                let stream_key = LiveStreamKey::from_accepted(&query, &accepted);
                if !stream_key.matches_target(&target) {
                    // Late/queued LiveAccepted from a superseded filter/scope/network/overlay:
                    // drop cleanly without polluting ring key, subscribed window, or active sub.
                    return;
                }
                if self.vm.data.rule_revision > 0
                    && accepted.rule_revision < self.vm.data.rule_revision
                {
                    return;
                }
                self.vm.data.live_error = None;
                let subscribed_window_secs = u32::from(query.window_seconds);
                // Preserve existing ring ONLY when expanding window on the exact same frozen
                // traffic/overlay query + stream_epoch + rule_revision + sample_interval;
                // clear on any scope/networks/app_ids/direction/overlay/epoch/rule_revision change.
                self.vm
                    .data
                    .begin_live_stream(stream_key.clone(), subscribed_window_secs);
                self.vm.data.live_active_subscription = Some(AcceptedLiveStream {
                    subscription_id: accepted.subscription_id,
                    stream_epoch: accepted.stream_epoch.clone(),
                    query,
                    key: stream_key,
                });
                if let ServiceConnectionState::Connected(info) = &mut self.vm.data.connection {
                    info.live_subscription_id = Some(accepted.subscription_id);
                    info.live_bootstrapping = true;
                    info.live_sample_interval_ms = accepted.sample_interval_ms;
                    info.live_retained_from_ms = Some(accepted.retained_from_ms);
                    info.live_gap_notice = None;
                }
                let prev = self.vm.data.rule_revision;
                if prev > 0 && accepted.rule_revision > prev {
                    self.vm.data.rule_revision = accepted.rule_revision;
                    self.invalidate_and_refresh_after_rule_change_internal(true, cx);
                } else {
                    self.vm.data.rule_revision = prev.max(accepted.rule_revision);
                }
                self.sync_live_waveform_panels(cx);
            }
            PipeEvent::LiveBootstrap {
                subscription_id,
                stream_epoch,
                samples,
                complete,
                scope,
                overlay_proxy,
            } => {
                let Some((active_scope, active_overlay)) =
                    self.live_event_matches_active(subscription_id, &stream_epoch, scope, overlay_proxy)
                else {
                    return;
                };
                for s in &samples {
                    self.vm.data.apply_protocol_live_sample(
                        s,
                        active_scope,
                        active_overlay,
                        &mut self.vm.view.live_chart,
                    );
                }
                if complete {
                    if let ServiceConnectionState::Connected(info) = &mut self.vm.data.connection {
                        info.live_bootstrapping = false;
                    }
                    self.maybe_refresh_overview_on_resolved_range_change();
                }
                self.sync_live_waveform_panels(cx);
            }
            PipeEvent::LiveFrame {
                subscription_id,
                stream_epoch,
                sample,
                scope,
                overlay_proxy,
            } => {
                let Some((active_scope, active_overlay)) =
                    self.live_event_matches_active(subscription_id, &stream_epoch, scope, overlay_proxy)
                else {
                    return;
                };
                self.vm.data.apply_protocol_live_sample(
                    &sample,
                    active_scope,
                    active_overlay,
                    &mut self.vm.view.live_chart,
                );
                self.maybe_refresh_overview_on_resolved_range_change();
                self.sync_live_waveform_panels(cx);
            }
            PipeEvent::LiveGap { reason_text, .. } => {
                if let ServiceConnectionState::Connected(info) = &mut self.vm.data.connection {
                    info.live_gap_notice = Some(reason_text.clone());
                }
                self.vm.view.status_toast = Some(reason_text);
            }
            PipeEvent::LiveInvalidated { rule_revision } => {
                self.vm.data.rule_revision = self.vm.data.rule_revision.max(rule_revision);
                self.invalidate_and_refresh_after_rule_change(cx);
                self.sync_live_waveform_panels(cx);
            }
            PipeEvent::LiveError(err) => {
                self.vm.data.live_error = Some(format!("实时订阅失败：{}", err.message));
                self.sync_live_waveform_panels(cx);
            }
            PipeEvent::NotificationsChanged { unread_count, .. } => {
                self.vm.data.unread_notifications = unread_count;
                self.request_notifications_if_live();
            }
            PipeEvent::NetworksLoaded(res) => match res {
                Ok(page) => {
                    self.vm.data.networks = page.rows;
                }
                Err(err) => {
                    self.vm.view.status_toast = Some(format!("获取网络列表失败：{}", err.message));
                }
            },
            PipeEvent::AppsLoaded { query_seq, result } => {
                if query_seq != self.vm.data.apps_query_seq {
                    return;
                }
                let phase = std::mem::replace(&mut self.apps_pending_phase, AppsFetchPhase::Idle);
                match phase {
                    AppsFetchPhase::ProxyOnly { bind_key } => {
                        self.vm.data.apps_loading = false;
                        self.vm.data.apps_proxy_loading = false;
                        match result {
                            Ok(page) => {
                                self.vm.data.published_apps_query = Some(Box::new(self.vm.query.clone()));
                                self.vm.data.record_app_identities(&page.rows);
                                self.vm.data.apps_proxy_rows = Some(page.rows.clone());
                                self.vm.data.apps_proxy_bind_key = Some(bind_key.clone());
                                self.vm.data.apps_bind_key = Some(bind_key);
                                self.vm.data.apps_proxy_error = None;
                                self.vm.data.apps = page.rows;
                                self.vm.data.apps_error = None;
                            }
                            Err(err) => {
                                self.vm.data.apps.clear();
                                self.vm.data.apps_bind_key = None;
                                self.vm.data.apps_proxy_rows = None;
                                self.vm.data.apps_proxy_bind_key = None;
                                self.vm.data.apps_error = Some(err.message);
                            }
                        }
                        self.sync_apps_table(cx);
                    }
                    AppsFetchPhase::AppScope {
                        bind_key,
                        frozen_query,
                    } => {
                        match result {
                            Ok(page) => {
                                self.vm.data.record_app_identities(&page.rows);
                                let mut regular_rows = Vec::with_capacity(page.rows.len());
                                let mut has_proxy = false;
                                for row in page.rows {
                                    if row.rule.flags.is_proxy_core {
                                        has_proxy = true;
                                    } else {
                                        regular_rows.push(row);
                                    }
                                }
                                self.vm.data.apps_error = None;
                                if !has_proxy {
                                    self.vm.data.apps_bind_key = Some(bind_key.clone());
                                    self.vm.data.published_apps_query = Some(Box::new(self.vm.query.clone()));
                                    self.vm.data.apps_loading = false;
                                    self.vm.data.apps_proxy_loading = false;
                                    self.vm.data.apps_proxy_rows = None;
                                    self.vm.data.apps_proxy_bind_key = None;
                                    self.vm.data.apps_proxy_error = None;
                                    self.vm.data.apps = regular_rows;
                                } else {
                                    // Keep the published table intact until both groups are ready.
                                    // Build Wave 2 directly from Wave 1's frozen query
                                    // so both waves share the exact same totals_range, grouping,
                                    // states, and search (never re-resolving across midnight).
                                    let mut proxy_query = frozen_query;
                                    proxy_query.traffic.scope = Scope::Proxy;
                                    proxy_query.segment = AppSegment::ProxyCore;
                                    proxy_query.page.cursor = None;

                                    self.vm.data.apps_query_seq =
                                        self.vm.data.apps_query_seq.wrapping_add(1).max(1);
                                    let seq2 = self.vm.data.apps_query_seq;
                                    // Keep `apps_app_scope_seq` and `apps_app_truncated_rows` intact
                                    // so Wave 1's trailing `PageLimitReached` is never swallowed by Wave 2!
                                    self.apps_proxy_scope_seq = Some(seq2);
                                    self.vm.data.apps_proxy_loading = true;
                                    self.vm.data.apps_proxy_error = None;
                                    self.apps_pending_phase = AppsFetchPhase::ProxyFollowUp {
                                        bind_key,
                                        regular_rows,
                                    };
                                    if let Some(pipe) = &self.pipe {
                                        pipe.send(PipeCommand::FetchApps {
                                            query_seq: seq2,
                                            query: proxy_query,
                                        });
                                    }
                                }
                            }
                            Err(err) => {
                                self.vm.data.apps_loading = false;
                                self.vm.data.apps_proxy_loading = false;
                                self.vm.data.apps.clear();
                                self.vm.data.apps_bind_key = None;
                                self.vm.data.apps_proxy_rows = None;
                                self.vm.data.apps_proxy_bind_key = None;
                                self.vm.data.apps_error = Some(err.message);
                            }
                        }
                        if !self.vm.data.apps_proxy_loading {
                            self.sync_apps_table(cx);
                        }
                    }
                    AppsFetchPhase::ProxyFollowUp {
                        bind_key,
                        mut regular_rows,
                    } => {
                        self.vm.data.apps_loading = false;
                        self.vm.data.apps_proxy_loading = false;
                        self.vm.data.apps_bind_key = Some(bind_key.clone());
                        self.vm.data.published_apps_query = Some(Box::new(self.vm.query.clone()));
                        match result {
                            Ok(proxy_page) => {
                                self.vm.data.record_app_identities(&proxy_page.rows);
                                regular_rows.extend(proxy_page.rows.iter().cloned());
                                self.vm.data.apps = regular_rows;
                                self.vm.data.apps_proxy_rows = Some(proxy_page.rows);
                                self.vm.data.apps_proxy_bind_key = Some(bind_key);
                                self.vm.data.apps_proxy_error = None;
                            }
                            Err(err) => {
                                // Never fall back to Scope::App bytes for Proxy Core!
                                self.vm.data.apps = regular_rows;
                                self.vm.data.apps_proxy_rows = None;
                                self.vm.data.apps_proxy_bind_key = None;
                                self.vm.data.apps_proxy_error = Some(err.message);
                            }
                        }
                        self.sync_apps_table(cx);
                    }
                    AppsFetchPhase::Idle => return,
                }
            }
            PipeEvent::ConnectionRouteLoaded { request_seq, connection_id, service_epoch, result } => {
                let state = &self.vm.view.conn_route_trace;
                if !state.open || !state.loading || state.request_seq != request_seq
                    || state.connection_id != Some(connection_id) || state.service_epoch != service_epoch
                {
                    return;
                }
                self.vm.view.conn_route_trace.loading = false;
                match result {
                    Ok(route) => {
                        self.vm.view.conn_route_trace.route = Some(route);
                        self.vm.view.conn_route_trace.error = None;
                        self.spawn_core_proxy_trace(cx);
                    }
                    Err(error) => {
                        self.vm.view.conn_route_trace.route = None;
                        self.vm.view.conn_route_trace.error = Some(match error.code {
                            ErrorCode::QueryExpired => "连接已结束或后台已重连，请刷新连接列表后重试。".into(),
                            ErrorCode::SourceUnavailable => "连接信息尚未就绪，请稍后重试。".into(),
                            _ => error.message,
                        });
                    }
                }
            }
            PipeEvent::ConnectionsLoaded { query_seq, result } => {
                if let Some(pending) = self.pending_realtime_refresh.as_mut() {
                    if pending.gen_seq != query_seq {
                        return;
                    }
                    pending.connections_result = Some(match result {
                        Ok(page) => Ok(page.rows),
                        Err(err) => Err(err.message),
                    });
                    self.publish_pending_realtime_refresh_if_ready(cx);
                    return;
                }
                if query_seq != self.vm.data.connections_query_seq {
                    return;
                }
                self.vm.data.connections_loading = false;
                match result {
                    Ok(page) => {
                        self.vm.data.connections = page.rows;
                        self.vm.data.connections_error = None;
                    }
                    Err(err) => {
                        self.vm.data.connections.clear();
                        self.vm.data.connections_error = Some(err.message);
                    }
                }
                self.vm.data.connections_snapshot_epoch = self.current_service_epoch();
                self.last_published_realtime_gen = Some(query_seq);
                self.sync_connections_tables(cx);
            }
            PipeEvent::HostsLoaded {
                query_seq,
                for_detail,
                result,
            } => {
                if for_detail {
                    if query_seq != self.vm.data.detail_hosts_query_seq {
                        return;
                    }
                    let Some(pending_key) = self.vm.data.detail_hosts_pending_key.take() else {
                        self.vm.data.detail_hosts_loading = false;
                        return;
                    };
                    self.vm.data.detail_hosts_loading = false;
                    // Strictly reject late/mismatched async replies if Detail drawer closed,
                    // switched to another app/device, or period/scope changed since dispatch.
                    let expected_key = self
                        .active_detail_app_id()
                        .filter(|&aid| aid == pending_key.app_id)
                        .and_then(|aid| {
                            self.vm
                                .data
                                .resolve_detail_hosts_bind_key(
                                    aid,
                                    &self.vm.query,
                                    self.vm.view.active_tab,
                                )
                                .ok()
                        });
                    if expected_key.as_ref() != Some(&pending_key) {
                        return;
                    }
                    match result {
                        Ok(page) => {
                            self.vm.data.detail_hosts = page.rows;
                            self.vm.data.detail_hosts_app_id = Some(pending_key.app_id);
                            self.vm.data.detail_hosts_bind_key = Some(pending_key);
                            self.vm.data.detail_hosts_error = None;
                        }
                        Err(err) => {
                            self.vm.data.detail_hosts.clear();
                            self.vm.data.detail_hosts_app_id = None;
                            self.vm.data.detail_hosts_bind_key = None;
                            self.vm.data.detail_hosts_error = Some(err.message);
                        }
                    }
                } else {
                    if query_seq != self.vm.data.hosts_query_seq {
                        return;
                    }
                    self.vm.data.hosts_loading = false;
                    match result {
                        Ok(page) => {
                            self.vm.data.hosts = page.rows;
                            self.vm.data.hosts_error = None;
                        }
                        Err(err) => {
                            self.vm.data.hosts.clear();
                            self.vm.data.hosts_error = Some(err.message);
                        }
                    }
                    self.sync_connections_tables(cx);
                }
            }
            PipeEvent::PortsLoaded { query_seq, result } => {
                if let Some(pending) = self.pending_realtime_refresh.as_mut() {
                    if pending.gen_seq != query_seq {
                        return;
                    }
                    pending.ports_result = Some(match result {
                        Ok(page) => Ok(page.rows),
                        Err(err) => Err(err.message),
                    });
                    self.publish_pending_realtime_refresh_if_ready(cx);
                    return;
                }
                if query_seq != self.vm.data.ports_query_seq {
                    return;
                }
                self.vm.data.ports_loading = false;
                match result {
                    Ok(page) => {
                        self.vm.data.ports = page.rows;
                        self.vm.data.ports_error = None;
                    }
                    Err(err) => {
                        self.vm.data.ports.clear();
                        self.vm.data.ports_error = Some(err.message);
                    }
                }
                self.vm.data.connections_snapshot_epoch = self.current_service_epoch();
                self.last_published_realtime_gen = Some(query_seq);
                self.sync_connections_tables(cx);
            }
            PipeEvent::FirewallLoaded { query_seq, result } => {
                if query_seq != self.vm.data.firewall_query_seq {
                    return;
                }
                self.vm.data.firewall_loading = false;
                match result {
                    Ok(snap) => {
                        self.vm.data.firewall_revision = snap.revision;
                        self.vm.data.firewall_management_enabled = snap.management_enabled;
                        self.vm.data.firewall_rules = snap.page.rows;
                        self.vm.data.firewall_error = None;
                    }
                    Err(err) => {
                        self.vm.data.firewall_rules.clear();
                        self.vm.data.firewall_error = Some(err.message);
                    }
                }
            }
            PipeEvent::DevicesLoaded { query_seq, result } => {
                if query_seq != self.vm.data.devices_query_seq {
                    return;
                }
                self.vm.data.devices_loading = false;
                match result {
                    Ok(page) => {
                        self.vm.data.devices = page.rows;
                        self.vm.data.devices_error = None;
                    }
                    Err(err) => {
                        self.vm.data.devices.clear();
                        self.vm.data.devices_error = Some(err.message);
                    }
                }
            }
            PipeEvent::NotificationsLoaded { query_seq, result } => {
                if query_seq != self.vm.data.notifications_query_seq {
                    return;
                }
                self.vm.data.notifications_loading = false;
                match result {
                    Ok(snap) => {
                        self.vm.data.unread_notifications = snap.unread_count;
                        self.vm.data.notifications = snap.page.rows;
                        self.vm.data.notifications_error = None;
                        {
                            let mut guard = self.notif_dedup.lock().unwrap();
                            guard.set_enabled(self.vm.prefs.win_notifications);
                            guard.update_context(
                                self.vm.prefs.size_base,
                                self.vm.data.app_names_map(),
                                self.vm.data.device_names_map(),
                            );
                        }
                        if let Some(delivery) = dispatch_system_notifications(
                            &self.notif_dedup,
                            &self.system_notifier,
                            &self.vm.data.notifications,
                        ) {
                            if matches!(
                                delivery,
                                SystemNotificationDelivery::UnavailableNoShellHost(_)
                                    | SystemNotificationDelivery::RejectedByOs { .. }
                            ) {
                                self.vm.view.status_toast = Some(delivery.summary());
                            }
                            self.vm.view.last_system_notification_status = Some(delivery);
                        }
                    }
                    Err(err) => {
                        self.vm.data.notifications_error = Some(err.message);
                    }
                }
            }
            PipeEvent::PageLimitReached {
                query_seq,
                kind,
                retained_rows,
            } => match kind {
                PageKind::Apps => {
                    if self.apps_app_scope_seq == Some(query_seq) {
                        self.vm.data.apps_app_truncated_rows = Some(retained_rows);
                    } else if self.apps_proxy_scope_seq == Some(query_seq) {
                        self.vm.data.apps_proxy_truncated_rows = Some(retained_rows);
                    }
                }
                PageKind::Connections => {
                    if let Some(pending) = self.pending_realtime_refresh.as_mut() {
                        if pending.gen_seq == query_seq {
                            pending.connections_truncated_rows = Some(retained_rows);
                        }
                    } else if self.last_published_realtime_gen == Some(query_seq) {
                        self.vm.data.connections_truncated_rows = Some(retained_rows);
                    }
                }
                PageKind::Ports => {
                    if let Some(pending) = self.pending_realtime_refresh.as_mut() {
                        if pending.gen_seq == query_seq {
                            pending.ports_truncated_rows = Some(retained_rows);
                        }
                    } else if self.last_published_realtime_gen == Some(query_seq) {
                        self.vm.data.ports_truncated_rows = Some(retained_rows);
                    }
                }
                PageKind::Hosts => {
                    if query_seq == self.vm.data.hosts_query_seq {
                        self.vm.data.hosts_truncated_rows = Some(retained_rows);
                    }
                }
                PageKind::DetailHosts => {
                    if query_seq == self.vm.data.detail_hosts_query_seq
                        && self.active_detail_app_id().is_some_and(|aid| {
                            self.vm
                                .data
                                .detail_hosts_pending_key
                                .as_ref()
                                .or(self.vm.data.detail_hosts_bind_key.as_ref())
                                .is_some_and(|k| k.app_id == aid)
                        })
                    {
                        self.vm.data.detail_hosts_truncated_rows = Some(retained_rows);
                    }
                }
                PageKind::Firewall => {
                    if query_seq == self.vm.data.firewall_query_seq {
                        self.vm.data.firewall_truncated_rows = Some(retained_rows);
                    }
                }
                PageKind::Devices => {
                    if query_seq == self.vm.data.devices_query_seq {
                        self.vm.data.devices_truncated_rows = Some(retained_rows);
                    }
                }
                PageKind::Notifications => {
                    if query_seq == self.vm.data.notifications_query_seq {
                        self.vm.data.notifications_truncated_rows = Some(retained_rows);
                    }
                }
            },
            PipeEvent::RulesLoaded(res) => match res {
                Ok(snap) => {
                    let prev = self.vm.data.rule_revision;
                    self.vm.data.rules = snap.rows;
                    if prev > 0 && snap.revision > prev {
                        self.vm.data.rule_revision = snap.revision;
                        self.invalidate_and_refresh_after_rule_change_internal(false, cx);
                    } else {
                        self.vm.data.rule_revision = prev.max(snap.revision);
                    }
                }
                Err(err) => {
                    self.vm.view.status_toast = Some(if err.code == netfacet_protocol::ErrorCode::Busy {
                        "服务繁忙，暂时无法刷新应用规则".into()
                    } else {
                        format!("获取规则列表失败：{}", err.message)
                    });
                }
            },
            PipeEvent::RulePreviewLoaded(res) => match res {
                Ok(prev) => {
                    self.vm.data.rule_preview = Some(prev);
                    self.vm.data.rule_preview_error = None;
                }
                Err(err) => {
                    self.vm.data.rule_preview = None;
                    self.vm.data.rule_preview_error = Some(err.message);
                }
            },
            PipeEvent::DiagnosticsLoaded(res) => {
                if let Ok(diag) = res {
                    self.vm.data.diagnostics = Some(diag);
                }
            }
            PipeEvent::SettingsLoaded(res) => {
                if let Ok(snap) = res {
                    if matches!(snap.collection.sample_interval_ms, 250 | 500 | 1000 | 2000) {
                        self.vm.prefs.sample_interval_ms = snap.collection.sample_interval_ms;
                    }
                    self.vm.data.service_settings = Some(snap);
                    self.sync_live_waveform_panels(cx);
                }
            }
            PipeEvent::SettingsUpdated(res) => match res {
                Ok(snap) => {
                    let prev_interval = self.vm.prefs.sample_interval_ms;
                    if matches!(snap.collection.sample_interval_ms, 250 | 500 | 1000 | 2000) {
                        self.vm.prefs.sample_interval_ms = snap.collection.sample_interval_ms;
                        if let ServiceConnectionState::Connected(info) = &mut self.vm.data.connection
                        {
                            info.live_sample_interval_ms = snap.collection.sample_interval_ms;
                        }
                    }
                    let interval_changed = snap.collection.sample_interval_ms != prev_interval;
                    self.vm.data.service_settings = Some(snap);
                    self.vm.view.status_toast = Some("已同步服务设置".into());
                    if interval_changed {
                        self.request_live_subscribe_if_live();
                    }
                    self.sync_live_waveform_panels(cx);
                }
                Err(err) => {
                    self.vm.view.status_toast = Some(format!("更新服务设置失败：{}", err.message));
                    if self.vm.data.connection.is_connected() {
                        if let Some(pipe) = &self.pipe {
                            pipe.send(PipeCommand::FetchSettings);
                        }
                    }
                }
            },
            PipeEvent::SrumStatusLoaded(res) => match res {
                Ok(st) => {
                    self.vm.data.srum_error = st.error.as_ref().map(|e| e.message.clone());
                    self.vm.data.srum_status = Some(st);
                }
                Err(err) => {
                    self.vm.data.srum_error = Some(err.message);
                }
            },
            PipeEvent::HistoryPartLoaded {
                query_seq,
                for_overview,
                part,
                result,
            } => {
                if for_overview {
                    if query_seq != self.vm.data.overview_query_seq {
                        return;
                    }
                    if let Some((seq,range,scope)) = self.today_request
                        && seq == query_seq
                    {
                        self.today_request = None;
                        if let Ok(h) = result && h.rule_revision >= self.vm.data.rule_revision {
                            self.today_status = matches!(h.summary.net.availability, Availability::Complete | Availability::Partial)
                                .then_some((range, scope, h.summary.net.bytes.total()));
                        }
                        return;
                    }
                    // Require active `overview_pending_key` (never fabricate a fallback key
                    // after invalidation) and verify `HistoryResult.rule_revision`.
                    let Some(key) = self.vm.data.overview_pending_key.clone() else {
                        self.vm.data.overview_pending_parts = 0;
                        return;
                    };
                    let part = if self.pending_breakdown_scope.is_some()
                        && self.vm.data.overview_pending_parts == Self::PART_COMPOSITION
                        && part == HistoryPartKind::Trend {
                        HistoryPartKind::Composition
                    } else { part };
                    let bit = match part {
                        HistoryPartKind::Trend => Self::PART_TREND,
                        HistoryPartKind::Composition => Self::PART_COMPOSITION,
                        HistoryPartKind::Calendar => Self::PART_CALENDAR,
                    };
                    match (part, result) {
                        (HistoryPartKind::Trend, Ok(h)) => {
                            self.vm.data.overview_pending_parts &= !bit;
                            if h.rule_revision < self.vm.data.rule_revision {
                                return;
                            }
                            if self.vm.data.overview_composition_key.as_ref() == Some(&key)
                                && self
                                    .vm
                                    .data
                                    .overview_composition
                                    .as_ref()
                                    .is_some_and(|c| c.rule_revision < h.rule_revision)
                            {
                                self.vm.data.overview_composition = None;
                                self.vm.data.overview_composition_key = None;
                            }
                            if key.scope == Scope::App && matches!(key.networks, NetworkSelection::AllEligible {})
                                && self.vm.data.resolve_overview_range(DateSelection::Preset(PeriodPreset::Today)).ok() == Some(key.resolved_range)
                            {
                                self.today_status = matches!(h.summary.net.availability, Availability::Complete | Availability::Partial)
                                    .then_some((key.resolved_range, key.scope, h.summary.net.bytes.total()));
                                self.today_ticks = 0;
                            }
                            self.vm.data.overview_trend = Some(h);
                            self.vm.data.overview_trend_key = Some(key);
                            self.vm.data.overview_error = None;
                        }
                        (HistoryPartKind::Composition, Ok(h)) => {
                            self.vm.data.overview_pending_parts &= !bit;
                            if h.rule_revision < self.vm.data.rule_revision {
                                return;
                            }
                            if self.vm.data.overview_trend_key.as_ref() == Some(&key)
                                && self
                                    .vm
                                    .data
                                    .overview_trend
                                    .as_ref()
                                    .is_some_and(|t| t.rule_revision < h.rule_revision)
                            {
                                self.vm.data.overview_trend = None;
                                self.vm.data.overview_trend_key = None;
                            }
                            let mut key = key;
                            if let Some(target) = self.pending_breakdown_scope.take() {
                                self.vm.query.breakdown_scope = Some(target);
                                self.vm.view.overview_pie_hovered = None;
                                self.vm.view.overview_pie_selected = None;
                                self.vm.view.overview_pie_hover_pos = None;
                            }
                            key.scope = self.vm.query.overview_breakdown_scope();
                            self.vm.data.overview_composition = Some(h);
                            self.vm.data.overview_composition_key = Some(key);
                        }
                        (_, Err(e)) => {
                            // `PipeClient` aborts remaining bundle parts on error, so clear all pending bits.
                            self.vm.data.overview_pending_parts = 0;
                            if self.pending_breakdown_scope.take().is_some() {
                                self.vm.view.status_toast = Some("排行更新失败，请重试".into());
                                return;
                            }
                            self.vm.data.overview_trend = None;
                            self.vm.data.overview_trend_key = None;
                            self.vm.data.overview_composition = None;
                            self.vm.data.overview_composition_key = None;
                            self.vm.data.overview_error = Some(e.message);
                        }
                        _ => {
                            self.vm.data.overview_pending_parts &= !bit;
                        }
                    }
                } else if self
                    .active_history_primary_wave
                    .as_ref()
                    .is_some_and(|w| w.query_seq == query_seq)
                {
                    let bit = match part {
                        HistoryPartKind::Trend => Self::PART_TREND,
                        HistoryPartKind::Composition => Self::PART_COMPOSITION,
                        HistoryPartKind::Calendar => Self::PART_CALENDAR,
                    };
                    if (self.vm.data.history_pending_parts & bit) == 0 {
                        return;
                    }
                    match result {
                        Ok(h) => {
                            // Reject late pre-mutation HistoryResult even if sequence matched.
                            if h.rule_revision < self.vm.data.rule_revision {
                                if let Some(w) = self.active_history_primary_wave.take() {
                                    for v in w.all_views() {
                                        self.vm.data.history_section_loading.remove(&v);
                                    }
                                }
                                self.vm.data.history_pending_parts = 0;
                                self.vm.data.history_staging_trend = None;
                                self.vm.data.history_staging_composition = None;
                                self.vm.data.history_staging_calendar = None;
                                self.vm.data.history_loading = false;
                                if self
                                    .pending_history_export
                                    .as_ref()
                                    .is_some_and(|p| p.waiting_query_seq == Some(query_seq))
                                {
                                    self.pending_history_export = None;
                                    self.vm
                                        .view
                                        .pending_export_dests
                                        .remove(&JobPurpose::HistoryExport);
                                }
                                return;
                            }
                            match part {
                                HistoryPartKind::Trend => {
                                    self.vm.data.history_staging_trend = Some(h.clone());
                                }
                                HistoryPartKind::Composition => {
                                    self.vm.data.history_staging_composition = Some(h.clone());
                                }
                                HistoryPartKind::Calendar => {
                                    self.vm.data.history_staging_calendar = Some(h.clone());
                                }
                            }
                            if let Some(wave) = self.active_history_primary_wave.as_mut() {
                                if let Some(slot) = wave.slot_mut(part) {
                                    slot.staged = Some(h);
                                }
                                wave.pending_mask &= !bit;
                            }
                            self.vm.data.history_pending_parts &= !bit;
                            if self.vm.data.history_pending_parts == 0 {
                                let wave = self.active_history_primary_wave.take();
                                // Ensure all staged parts in this wave come from a consistent, valid rule revision.
                                let staged_revs: Vec<u64> = [
                                    self.vm.data.history_staging_trend.as_ref(),
                                    self.vm.data.history_staging_composition.as_ref(),
                                    self.vm.data.history_staging_calendar.as_ref(),
                                ]
                                .into_iter()
                                .flatten()
                                .map(|r| r.rule_revision)
                                .collect();
                                let rev_consistent = staged_revs
                                    .first()
                                    .is_none_or(|&first| {
                                        first >= self.vm.data.rule_revision
                                            && staged_revs.iter().all(|&r| r == first)
                                    });
                                if !rev_consistent {
                                    if let Some(w) = wave {
                                        for v in w.all_views() {
                                            self.vm.data.history_section_loading.remove(&v);
                                        }
                                    }
                                    self.vm.data.history_staging_trend = None;
                                    self.vm.data.history_staging_composition = None;
                                    self.vm.data.history_staging_calendar = None;
                                    self.vm.data.history_loading = false;
                                    if self
                                        .pending_history_export
                                        .as_ref()
                                        .is_some_and(|p| p.waiting_query_seq == Some(query_seq))
                                    {
                                        self.pending_history_export = None;
                                        self.vm
                                            .view
                                            .pending_export_dests
                                            .remove(&JobPurpose::HistoryExport);
                                    }
                                    return;
                                }
                                let resolver = |utc_ms: i64| -> Option<i32> {
                                    self.vm
                                        .data
                                        .history_timezone
                                        .as_ref()
                                        .and_then(|tz| tz.utc_ms_to_local_day(utc_ms).ok())
                                };
                                let resolver_ref: Option<&dyn Fn(i64) -> Option<i32>> =
                                    self.vm.data.history_timezone.is_some().then_some(&resolver);
                                match HistoryDataset::from_protocol(
                                    self.vm.query.history_from_day,
                                    self.vm.query.history_to_day,
                                    self.vm.query.history_scope,
                                    self.vm.query.history_direction,
                                    self.vm.data.history_staging_trend.as_ref(),
                                    self.vm.data.history_staging_composition.as_ref(),
                                    self.vm.data.history_staging_calendar.as_ref(),
                                    resolver_ref,
                                ) {
                                    Ok(_) => {
                                        let now = Instant::now();
                                        if let Some(w) = wave {
                                            for slot in [w.trend, w.composition, w.calendar]
                                                .into_iter()
                                                .flatten()
                                            {
                                                self.vm.data.history_section_loading.remove(&slot.primary);
                                                self.vm.data.history_section_errors.remove(&slot.primary);
                                                for m in &slot.mirrors {
                                                    self.vm.data.history_section_loading.remove(m);
                                                    self.vm.data.history_section_errors.remove(m);
                                                }
                                                if let Some(res) = slot.staged {
                                                    for m in slot.mirrors {
                                                        self.vm.data.history_sections.set(
                                                            m,
                                                            HistorySectionSnapshot {
                                                                fingerprint: slot.fingerprint.clone(),
                                                                result: res.clone(),
                                                                fetched_at: now,
                                                            },
                                                        );
                                                    }
                                                    self.vm.data.history_sections.set(
                                                        slot.primary,
                                                        HistorySectionSnapshot {
                                                            fingerprint: slot.fingerprint,
                                                            result: res,
                                                            fetched_at: now,
                                                        },
                                                    );
                                                }
                                            }
                                        }
                                        self.vm.data.history_trend =
                                            self.vm.data.history_staging_trend.take();
                                        self.vm.data.history_composition =
                                            self.vm.data.history_staging_composition.take();
                                        if let Some(cal) = self.vm.data.history_staging_calendar.take() {
                                            self.vm.data.history_calendar = Some(cal);
                                        }
                                        self.vm.data.history_fetched_at = Some(now);
                                        self.vm.data.history_error = None;
                                        self.vm.data.history_loading = false;
                                        if self
                                            .pending_history_export
                                            .as_ref()
                                            .is_some_and(|p| p.waiting_query_seq == Some(query_seq))
                                        {
                                            self.dispatch_pending_history_export_after_refresh();
                                        }
                                        self.dispatch_history_background_fill_wave();
                                    }
                                    Err(parse_err) => {
                                        if let Some(w) = wave {
                                            for v in w.all_views() {
                                                self.vm.data.history_section_loading.remove(&v);
                                                self.vm.data.history_sections.clear_view(v);
                                            }
                                        }
                                        self.vm.data.history_staging_trend = None;
                                        self.vm.data.history_staging_composition = None;
                                        self.vm.data.history_staging_calendar = None;
                                        self.vm.data.history_trend = None;
                                        self.vm.data.history_composition = None;
                                        self.vm.data.history_calendar = None;
                                        self.vm.data.history_fetched_at = None;
                                        self.vm.data.history_error = Some(parse_err.clone());
                                        self.vm.data.history_loading = false;
                                        if self
                                            .pending_history_export
                                            .as_ref()
                                            .is_some_and(|p| p.waiting_query_seq == Some(query_seq))
                                        {
                                            self.pending_history_export = None;
                                            self.vm.view.status_toast = Some(format!(
                                                "刷新历史数据解析失败，已取消 CSV 导出：{parse_err}"
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            if let Some(w) = self.active_history_primary_wave.take() {
                                for v in w.all_views() {
                                    self.vm.data.history_section_loading.remove(&v);
                                    self.vm.data.history_sections.clear_view(v);
                                }
                            }
                            self.vm.data.history_pending_parts = 0;
                            self.vm.data.history_staging_trend = None;
                            self.vm.data.history_staging_composition = None;
                            self.vm.data.history_staging_calendar = None;
                            self.vm.data.history_trend = None;
                            self.vm.data.history_composition = None;
                            self.vm.data.history_calendar = None;
                            self.vm.data.history_fetched_at = None;
                            self.vm.data.history_loading = false;
                            if self
                                .pending_history_export
                                .as_ref()
                                .is_some_and(|p| p.waiting_query_seq == Some(query_seq))
                            {
                                self.pending_history_export = None;
                                self.vm.view.status_toast = Some(format!(
                                    "刷新历史数据失败，已取消 CSV 导出：{}",
                                    e.message
                                ));
                            }
                            self.vm.data.history_error = Some(e.message);
                        }
                    }
                } else if self
                    .active_history_bg_wave
                    .as_ref()
                    .is_some_and(|w| w.query_seq == query_seq)
                {
                    let bit = match part {
                        HistoryPartKind::Trend => Self::PART_TREND,
                        HistoryPartKind::Composition => Self::PART_COMPOSITION,
                        HistoryPartKind::Calendar => Self::PART_CALENDAR,
                    };
                    let slot_info = self.active_history_bg_wave.as_mut().and_then(|w| {
                        if (w.pending_mask & bit) == 0 {
                            return None;
                        }
                        w.pending_mask &= !bit;
                        let done = w.pending_mask == 0;
                        w.slot(part)
                            .map(|s| (s.primary, s.mirrors.clone(), s.fingerprint.clone(), done))
                    });
                    if let Some((primary, mirrors, fp, wave_done)) = slot_info {
                        self.vm.data.history_section_loading.remove(&primary);
                        for m in &mirrors {
                            self.vm.data.history_section_loading.remove(m);
                        }
                        match result {
                            Ok(h) => {
                                // Never backfill caches with pre-mutation rule revisions.
                                let rev_ok = h.rule_revision >= self.vm.data.rule_revision;
                                let still_matches = rev_ok
                                    && self
                                        .current_history_section_fingerprint(primary)
                                        .is_ok_and(|cur| cur == fp);
                                if still_matches {
                                    match self.validate_history_section_result(primary, &h) {
                                        Ok(()) => {
                                            let now = Instant::now();
                                            self.vm.data.history_section_errors.remove(&primary);
                                            for m in &mirrors {
                                                self.vm.data.history_section_errors.remove(m);
                                                self.vm.data.history_sections.set(
                                                    *m,
                                                    HistorySectionSnapshot {
                                                        fingerprint: fp.clone(),
                                                        result: h.clone(),
                                                        fetched_at: now,
                                                    },
                                                );
                                            }
                                            if primary == HistoryView::Calendar {
                                                self.vm.data.history_calendar = Some(h.clone());
                                            } else if primary == HistoryView::Trend {
                                                self.vm.data.history_trend = Some(h.clone());
                                            }
                                            self.vm.data.history_sections.set(
                                                primary,
                                                HistorySectionSnapshot {
                                                    fingerprint: fp,
                                                    result: h,
                                                    fetched_at: now,
                                                },
                                            );
                                        }
                                        Err(parse_err) => {
                                            self.vm
                                                .data
                                                .history_section_errors
                                                .insert(primary, parse_err.clone());
                                            for m in &mirrors {
                                                self.vm
                                                    .data
                                                    .history_section_errors
                                                    .insert(*m, parse_err.clone());
                                            }
                                        }
                                    }
                                }
                            }
                            Err(e) => {
                                self.vm
                                    .data
                                    .history_section_errors
                                    .insert(primary, e.message.clone());
                                for m in &mirrors {
                                    self.vm
                                        .data
                                        .history_section_errors
                                        .insert(*m, e.message.clone());
                                }
                            }
                        }
                        if wave_done {
                            self.active_history_bg_wave = None;
                            self.dispatch_history_background_fill_wave();
                        }
                    }
                }
            }
            PipeEvent::RulesPatched(res) => match res {
                Ok(m) => {
                    self.vm.data.rule_revision = self.vm.data.rule_revision.max(m.revision);
                    self.vm.view.status_toast = Some("应用规则已更新".into());
                    self.invalidate_and_refresh_after_rule_change(cx);
                }
                Err(err) => {
                    self.vm.view.status_toast = Some(format!("更新规则失败：{}", err.message));
                    if let Some(pipe) = &self.pipe {
                        pipe.send(PipeCommand::FetchRules);
                    }
                }
            },
            PipeEvent::MutationFinished { kind, result } => match result {
                Ok(m) => {
                    match kind {
                        MutationKind::RuleUpsert | MutationKind::RuleDelete | MutationKind::RulePatchApps => {
                            self.vm.data.rule_revision = self.vm.data.rule_revision.max(m.revision);
                            self.vm.view.status_toast = Some("应用规则已更新".into());
                        }
                        _ => {
                            self.vm.data.firewall_revision = m.revision;
                            self.vm.view.status_toast = Some("已更新 NetFacet 防火墙规则".into());
                        }
                    }
                    self.refresh_after_mutation(cx);
                }
                Err(err) => {
                    self.vm.view.status_toast = Some(format!("操作失败：{}", err.message));
                    if !matches!(
                        kind,
                        MutationKind::RuleUpsert | MutationKind::RuleDelete | MutationKind::RulePatchApps
                    ) {
                        self.vm.data.firewall_error = Some(err.message);
                    }
                }
            },
            PipeEvent::DeviceActionFinished { action, result } => match result {
                Ok(()) => {
                    self.vm.view.status_toast = Some(format!("局域网设备操作完成（{action}）"));
                    self.request_devices_if_live();
                }
                Err(err) => {
                    self.vm.view.status_toast = Some(format!("设备操作失败：{}", err.message));
                }
            },
            PipeEvent::NotificationActionFinished { action, result } => match result {
                Ok(()) => {
                    self.vm.view.status_toast = Some(format!("通知操作完成（{action}）"));
                    self.request_notifications_if_live();
                }
                Err(err) => {
                    self.vm.view.status_toast = Some(format!("通知操作失败：{}", err.message));
                }
            },
            PipeEvent::StorageRetried(res) => match res {
                Ok(()) => {
                    self.vm.view.status_toast = Some("已触发存储重试".into());
                    if let Some(pipe) = &self.pipe {
                        pipe.send(PipeCommand::FetchDiagnostics);
                    }
                }
                Err(err) => {
                    self.vm.view.status_toast = Some(format!("存储重试失败：{}", err.message));
                }
            },
            PipeEvent::JobAccepted { purpose, result } => match result {
                Ok(job) => {
                    if purpose == JobPurpose::HistoryExport {
                        if let Some(p) = self.pending_history_export.take() {
                            if let Some(qid) = p.submitted_query_id {
                                self.vm.data.consumed_history_query_ids.insert(qid);
                            }
                        }
                        if self.vm.view.active_tab == NavTab::History {
                            self.dispatch_history_background_fill_wave();
                        }
                    }
                    self.track_job(job.job_id, purpose, cx);
                }
                Err(err) => {
                    if purpose == JobPurpose::DeviceScan {
                        self.vm.view.devices_scanning = self
                            .vm
                            .view
                            .active_job_for(JobPurpose::DeviceScan)
                            .is_some();
                        if err.code == ErrorCode::RangeTooLarge {
                            self.vm.view.devices_scan_cidr_error = Some(format!(
                                "{}（请缩小扫描 CIDR 范围，例如 /24）",
                                err.message
                            ));
                        }
                    }
                    if purpose == JobPurpose::SrumImport {
                        self.vm.data.srum_error = Some(err.message.clone());
                    }
                    if purpose == JobPurpose::HistoryExport {
                        self.vm
                            .view
                            .pending_export_dests
                            .remove(&JobPurpose::HistoryExport);
                        if err.code == ErrorCode::QueryExpired {
                            if let Some(mut pending) = self.pending_history_export.take() {
                                if let Some(qid) = pending.submitted_query_id.take() {
                                    self.vm.data.consumed_history_query_ids.insert(qid);
                                }
                                let current_fp = self
                                    .current_history_section_fingerprint(pending.view)
                                    .ok();
                                if self.vm.query.history_view != pending.view
                                    || current_fp.as_ref() != Some(&pending.fingerprint)
                                {
                                    self.vm.view.status_toast = Some("导出快照已过期且查询已改变，请从当前视图重新导出".into());
                                    return;
                                }
                                if !pending.refreshed_once {
                                    self.request_history_for_section(pending.view, false);
                                    if self.vm.data.history_loading {
                                        pending.refreshed_once = true;
                                        pending.waiting_query_seq =
                                            Some(self.vm.data.history_query_seq);
                                        self.pending_history_export = Some(pending);
                                        self.vm.view.status_toast = Some(
                                            "导出快照已过期，正在刷新最新历史数据并重试导出（最多 1 次）…"
                                                .into(),
                                        );
                                        return;
                                    }
                                    self.vm.view.status_toast = Some(
                                        "导出快照已过期且当前无法刷新历史查询，请重新加载后导出"
                                            .into(),
                                    );
                                    return;
                                }
                                self.vm.view.status_toast = Some(
                                    "导出快照在刷新后再次过期，已停止重试（请重新点击导出）"
                                        .into(),
                                );
                                return;
                            }
                        } else {
                            self.pending_history_export = None;
                        }
                    }
                    self.vm.view.status_toast = Some(format!("启动后台任务失败：{}", err.message));
                }
            },
            PipeEvent::JobStatusLoaded { job_id, result } => match result {
                Ok(st) => {
                    let purpose = self
                        .vm
                        .view
                        .active_jobs
                        .get(&job_id)
                        .map(|j| j.purpose)
                        .unwrap_or(JobPurpose::DeviceScan);
                    match st.state {
                        JobState::Queued | JobState::Running => {
                            if let Some(entry) = self.vm.view.active_jobs.get_mut(&job_id) {
                                entry.status = st;
                            }
                        }
                        JobState::Succeeded => {
                            let dest = self
                                .vm
                                .view
                                .active_jobs
                                .remove(&job_id)
                                .and_then(|e| e.dest_path);
                            self.vm.view.devices_scanning = self
                                .vm
                                .view
                                .active_job_for(JobPurpose::DeviceScan)
                                .is_some();
                            match purpose {
                                JobPurpose::DeviceScan => {
                                    self.vm.view.status_toast = Some("局域网扫描已完成".into());
                                    self.request_devices_if_live();
                                }
                                JobPurpose::SrumImport => {
                                    self.vm.view.status_toast = Some("SRUM 历史导入任务已完成".into());
                                    if let Some(pipe) = &self.pipe {
                                        pipe.send(PipeCommand::FetchSrumStatus);
                                    }
                                }
                                JobPurpose::Backup
                                | JobPurpose::DiagnosticsExport
                                | JobPurpose::HistoryExport => {
                                    if let (Some(artifact_id), Some(dest_path)) = (st.artifact_id, dest) {
                                        if let Some(pipe) = &self.pipe {
                                            pipe.send(PipeCommand::DownloadArtifact {
                                                artifact_id,
                                                dest_path,
                                            });
                                        }
                                    }
                                }
                                JobPurpose::Restore => {
                                    self.vm.view.status_toast = Some("数据库恢复已完成".into());
                                    self.refresh_after_mutation(cx);
                                }
                            }
                        }
                        JobState::Failed => {
                            self.vm.view.active_jobs.remove(&job_id);
                            self.vm.view.devices_scanning = self
                                .vm
                                .view
                                .active_job_for(JobPurpose::DeviceScan)
                                .is_some();
                            let err_code = st.error.as_ref().map(|e| e.code);
                            let msg = st
                                .error
                                .map(|e| e.message)
                                .unwrap_or_else(|| "未知错误".into());
                            if purpose == JobPurpose::DeviceScan
                                && err_code == Some(ErrorCode::RangeTooLarge)
                            {
                                self.vm.view.devices_scan_cidr_error = Some(format!(
                                    "{msg}（请缩小扫描 CIDR 范围，例如 /24）"
                                ));
                            }
                            if purpose == JobPurpose::SrumImport {
                                self.vm.data.srum_error = Some(msg.clone());
                                if let Some(pipe) = &self.pipe {
                                    pipe.send(PipeCommand::FetchSrumStatus);
                                }
                            }
                            self.vm.view.status_toast = Some(format!("后台任务失败：{msg}"));
                        }
                        JobState::Cancelled => {
                            self.vm.view.active_jobs.remove(&job_id);
                            self.vm.view.devices_scanning = self
                                .vm
                                .view
                                .active_job_for(JobPurpose::DeviceScan)
                                .is_some();
                            self.vm.view.status_toast =
                                Some(format!("后台任务 #{job_id} 已确认取消"));
                        }
                    }
                }
                Err(err) => {
                    if err.code == ErrorCode::NotFound {
                        self.vm.view.active_jobs.remove(&job_id);
                        self.vm.view.devices_scanning = self
                            .vm
                            .view
                            .active_job_for(JobPurpose::DeviceScan)
                            .is_some();
                    }
                    self.vm.view.status_toast =
                        Some(format!("查询任务 #{job_id} 状态失败：{}", err.message));
                }
            },
            PipeEvent::JobCancelled { job_id, result } => {
                match result {
                    Ok(()) => {
                        if let Some(entry) = self.vm.view.active_jobs.get_mut(&job_id) {
                            entry.cancelling = true;
                        }
                        self.vm.view.status_toast = Some(format!(
                            "已提交取消任务 #{job_id}，等待服务端确认终态…"
                        ));
                    }
                    Err(err) => {
                        if let Some(entry) = self.vm.view.active_jobs.get_mut(&job_id) {
                            entry.cancelling = false;
                        }
                        self.vm.view.status_toast = Some(format!(
                            "取消任务 #{job_id} 返回错误（继续追踪直至终态）：{}",
                            err.message
                        ));
                    }
                }
                if self.vm.view.active_jobs.contains_key(&job_id) {
                    if let Some(pipe) = &self.pipe {
                        pipe.send(PipeCommand::PollJob { job_id });
                    }
                }
            }
            PipeEvent::ArtifactDownloadFinished {
                dest_path,
                result,
                ..
            } => match result {
                Ok(bytes) => {
                    self.vm.view.last_exported_path = Some(dest_path.clone());
                    self.vm.view.status_toast = Some(format!(
                        "已保存导出文件（{bytes} 字节）至 {}",
                        dest_path.display()
                    ));
                }
                Err(err) => {
                    self.vm.view.status_toast = Some(format!("下载导出文件失败：{err}"));
                }
            },
            PipeEvent::RestoreUploadProgress {
                sent_bytes,
                total_bytes,
            } => {
                self.vm.view.restore_upload_progress = Some((sent_bytes, total_bytes));
            }
            PipeEvent::RestoreCommitted(res) => {
                self.vm.view.restore_upload_progress = None;
                match res {
                    Ok(job) => {
                        self.track_job(job.job_id, JobPurpose::Restore, cx);
                        self.vm.view.status_toast = Some("备份文件上传完成，正在提交恢复任务…".into());
                    }
                    Err(err) => {
                        self.vm.view.status_toast = Some(format!("恢复数据库失败：{err}"));
                    }
                }
            }
        }
    }

    fn current_tab_scroll_y(&self) -> f32 {
        match self.vm.view.active_tab {
            NavTab::Overview => f32::from(self.overview_scroll.offset().y),
            NavTab::History => f32::from(self.history_scroll.offset().y),
            NavTab::Settings => f32::from(self.settings_scroll.offset().y),
            _ => 0.0,
        }
    }

    fn set_tab_scroll_y(&self, tab: NavTab, y: f32) {
        match tab {
            NavTab::Overview => self.overview_scroll.set_offset(point(px(0.), px(y))),
            NavTab::History => self.history_scroll.set_offset(point(px(0.), px(y))),
            NavTab::Settings => self.settings_scroll.set_offset(point(px(0.), px(y))),
            _ => {}
        }
    }

    pub fn push_quick_return(&mut self, source_label: impl Into<String>) {
        self.vm.view.quick_return = Some(QuickReturnContext {
            source_tab: self.vm.view.active_tab,
            source_label: source_label.into(),
            query_snapshot: self.vm.query.clone(),
            detail_snapshot: self.vm.view.detail.clone(),
            live_chart_snapshot: self.vm.view.live_chart.clone(),
            overview_pie_selected: self.vm.view.overview_pie_selected,
            overview_trend_selected: self.vm.view.overview_trend_view.selected_idx,
            history_drill_stack: self.vm.view.history_drill_stack.clone(),
            settings_section: self.vm.view.settings_active_section,
            scroll_y: self.current_tab_scroll_y(),
        });
    }

    pub fn return_from_quick_jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ret) = self.vm.view.quick_return.take() else {
            return;
        };
        self.vm.query = ret.query_snapshot;
        self.vm.view.detail = ret.detail_snapshot;
        self.vm.view.live_chart = ret.live_chart_snapshot;
        self.vm
            .view
            .live_chart
            .on_background_tick_at(self.vm.data.latest_live_ts_ms());
        self.vm.view.overview_pie_selected = ret.overview_pie_selected;
        self.vm.view.overview_trend_view.selected_idx = ret.overview_trend_selected;
        self.vm.view.overview_trend_view.hovered_idx = None;
        self.vm.view.history_drill_stack = ret.history_drill_stack;
        self.vm.view.settings_active_section = ret.settings_section;
        self.vm.view.focus_chart = None;
        self.vm.view.proxy_catalog_modal_open = false;

        self.apps_search_input
            .update(cx, |inp, cx| inp.set_value(self.vm.query.apps_search.clone(), window, cx));
        self.conn_search_input.update(cx, |inp, cx| {
            inp.set_value(self.vm.query.connections_search.clone(), window, cx)
        });
        let (ef_s, et_s) = match self.vm.query.history_exact_hours {
            Some((ef, et)) => (format!("{ef:02}"), format!("{et:02}")),
            None => (String::new(), String::new()),
        };
        self.hist_exact_from_input
            .update(cx, |inp, cx| inp.set_value(ef_s, window, cx));
        self.hist_exact_to_input
            .update(cx, |inp, cx| inp.set_value(et_s, window, cx));
        let (df_s, dt_s) = match self.vm.query.history_daily_hours {
            Some((df, dt)) => (format!("{df:02}"), format!("{dt:02}")),
            None => (String::new(), String::new()),
        };
        self.hist_daily_from_input
            .update(cx, |inp, cx| inp.set_value(df_s, window, cx));
        self.hist_daily_to_input
            .update(cx, |inp, cx| inp.set_value(dt_s, window, cx));

        let today = current_service_today_day(&self.vm).unwrap_or(self.vm.query.history_to_day);
        let (ov_lo, ov_hi) = self.vm.query.overview_period.resolve_days(today);
        Self::sync_calendar_entity(&self.overview_calendar, ov_lo, ov_hi, window, cx);
        let (ap_lo, ap_hi) = self.vm.query.apps_period.resolve_days(today);
        Self::sync_calendar_entity(&self.apps_calendar, ap_lo, ap_hi, window, cx);
        let (h_lo, h_hi) = self.vm.query.hosts_period.resolve_days(today);
        Self::sync_calendar_entity(&self.hosts_calendar, h_lo, h_hi, window, cx);
        Self::sync_calendar_entity(
            &self.history_calendar,
            self.vm.query.history_from_day,
            self.vm.query.history_to_day,
            window,
            cx,
        );

        // Preserve restored waveform pause anchor, brush selection, viewport, and view mode
        // instead of calling `restore_follow()`.
        self.switch_tab_with_options(ret.source_tab, true, false, cx);
        if ret.source_tab == NavTab::Overview
            && self.vm.data.mode == BackendMode::LiveService
            && self.vm.data.connection.is_connected()
        {
            let target = self.build_live_subscribe();
            let needs_resub = self
                .vm
                .data
                .live_active_subscription
                .as_ref()
                .is_none_or(|a| !a.key.matches_target(&target))
                || u32::from(target.window_seconds) > self.vm.data.live_subscribed_window_secs;
            if needs_resub {
                self.request_live_subscribe_if_live();
            }
        }
        // Re-bind Detail hosts strictly to the restored target & period (and invalidate any
        // cached or in-flight hosts from another app viewed while away).
        self.sync_open_detail_hosts();
        self.set_tab_scroll_y(ret.source_tab, ret.scroll_y);
        self.sync_all_tables(cx);
        cx.notify();
    }

    fn build_overview_trend_model_for_app(&self) -> OverviewTrendModel {
        let is_live = self.vm.data.mode == BackendMode::LiveService;
        let is_connected = self.vm.data.connection.is_connected();
        let today_opt = current_service_today_day(&self.vm);
        let presets_today = today_opt.unwrap_or(20261210);
        let range_label = self.vm.query.overview_period.label(today_opt);
        let demo_dataset = (!is_live).then(|| {
            let (from_day, to_day) = self.vm.query.overview_period.resolve_days(presets_today);
            let q = HistoryDatasetQuery {
                from_day,
                to_day,
                exact_hours: None,
                daily_window: None,
                scope: self.vm.query.overview_scope,
                direction: Direction::Total,
                networks: self.vm.query.overview_network_selection(),
                granularity: Granularity::Auto,
                week_start: self.vm.prefs.week_start,
                drill_app_id: None,
            };
            HistoryDataset::build(&q, &self.vm.data.apps, &self.vm.data.networks)
        });
        build_overview_trend_model(
            demo_dataset.as_ref(),
            self.vm.data.matching_overview_trend(&self.vm.query),
            is_connected,
            self.vm.data.overview_error.as_deref(),
            &range_label,
            self.vm.data.now_ms,
        )
    }

    /// Constructs the exact source `HistoryQuery` representing the Overview Period Trend chart,
    /// shared identically between data fetching and drill-down / jump into History.
    fn current_overview_trend_source_query(&self) -> HistoryQuery {
        let range = self
            .vm
            .data
            .resolve_overview_range(self.vm.query.overview_period)
            .unwrap_or_else(|_| self.vm.query.overview_period.demo_range_ms(self.vm.data.now_ms));
        build_overview_trend_query(&self.vm.query, self.vm.prefs.week_start, range)
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_overview_trend_source_to_history(
        &mut self,
        src: &HistoryQuery,
        from_day: i32,
        to_day: i32,
        granularity: Granularity,
        exact_hours: Option<(u8, u8)>,
        exact_interval: Option<TimeRange>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.vm.query.history_scope = src.traffic.scope;
        self.vm
            .query
            .history_nets_by_scope
            .insert(src.traffic.scope, src.traffic.networks.clone());
        self.vm.query.history_direction = src.traffic.direction;
        self.vm.query.history_source = src.source;
        self.vm.query.history_drill_app_id = src.traffic.app_ids.first().copied();
        self.vm.query.history_daily_hours = src.daily_hours.map(|d| (d.from_hour, d.to_hour));
        self.vm.query.history_exact_hours = exact_hours;
        self.vm.query.history_exact_interval = exact_interval;
        self.vm.query.history_range_user_edited = true;
        self.vm.query.history_from_day = from_day;
        self.vm.query.history_to_day = to_day;
        self.vm.query.history_granularity = granularity;
        self.vm.query.history_view = HistoryView::Trend;
        self.vm.view.history_drill_stack.clear();
        self.vm.view.history_exact_hours_error = None;
        self.vm.view.history_daily_hours_error = None;

        let (ef_s, et_s) = match exact_hours {
            Some((ef, et)) => (format!("{ef:02}"), format!("{et:02}")),
            None => (String::new(), String::new()),
        };
        self.hist_exact_from_input
            .update(cx, |inp, cx| inp.set_value(ef_s, window, cx));
        self.hist_exact_to_input
            .update(cx, |inp, cx| inp.set_value(et_s, window, cx));
        let (df_s, dt_s) = match self.vm.query.history_daily_hours {
            Some((df, dt)) => (format!("{df:02}"), format!("{dt:02}")),
            None => (String::new(), String::new()),
        };
        self.hist_daily_from_input
            .update(cx, |inp, cx| inp.set_value(df_s, window, cx));
        self.hist_daily_to_input
            .update(cx, |inp, cx| inp.set_value(dt_s, window, cx));
        Self::sync_calendar_entity(&self.history_calendar, from_day, to_day, window, cx);
    }

    fn jump_overview_trend_to_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.push_quick_return("概览");
        self.vm.view.focus_chart = None;
        let src = self.current_overview_trend_source_query();
        let today = current_service_today_day(&self.vm).unwrap_or(self.vm.query.history_to_day);
        let (lo, hi) = self.vm.query.overview_period.resolve_days(today);
        self.apply_overview_trend_source_to_history(
            &src,
            lo,
            hi,
            Granularity::Auto,
            None,
            None,
            window,
            cx,
        );
        self.switch_tab_internal(NavTab::History, true, cx);
    }

    fn drill_overview_trend_bucket(
        &mut self,
        bucket: OverviewTrendBucket,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.push_quick_return("概览");
        self.vm.view.focus_chart = None;
        let src = self.current_overview_trend_source_query();

        let today = current_service_today_day(&self.vm).unwrap_or(self.vm.query.history_to_day);
        let (ov_lo, ov_hi) = self.vm.query.overview_period.resolve_days(today);
        let (mut lo, mut hi) = (ov_lo, ov_hi);
        let mut gran = if ov_lo == ov_hi {
            Granularity::Hour
        } else {
            Granularity::Day
        };
        let mut exact_hours = None;
        let mut exact_interval = None;

        if let (Some(tr), Some(tz)) = (bucket.interval, self.vm.data.history_timezone.as_ref()) {
            if let (Ok(d0), Ok(d1)) = (
                tz.utc_ms_to_local_day(tr.start_ms),
                tz.utc_ms_to_local_day((tr.end_ms - 1).max(tr.start_ms)),
            ) {
                lo = d0;
                hi = d1;
                let span_ms = tr.end_ms.saturating_sub(tr.start_ms);
                let full_day_span = tz.date_range_to_utc(d0, d1, None, None).ok();
                if span_ms <= 3_600_000 {
                    gran = Granularity::Hour;
                    exact_interval = Some(tr);
                } else if full_day_span != Some(tr) {
                    gran = if d0 == d1 {
                        Granularity::Hour
                    } else {
                        Granularity::Day
                    };
                    exact_interval = Some(tr);
                } else if d0 == d1 {
                    gran = Granularity::Hour;
                } else {
                    gran = Granularity::Day;
                }
            }
        } else {
            let trimmed = bucket.label.trim();
            // Parse "YYYY-MM-DD" or "HH:00"
            if trimmed.len() == 10
                && trimmed.as_bytes().get(4) == Some(&b'-')
                && trimmed.as_bytes().get(7) == Some(&b'-')
            {
                if let (Ok(y), Ok(m), Ok(d)) = (
                    trimmed[0..4].parse::<i32>(),
                    trimmed[5..7].parse::<i32>(),
                    trimmed[8..10].parse::<i32>(),
                ) {
                    let day = y * 10000 + m * 100 + d;
                    lo = day;
                    hi = day;
                    gran = Granularity::Hour;
                }
            } else if ov_lo == ov_hi {
                let hour_str = trimmed.rsplit_once(' ').map(|(_, rhs)| rhs).unwrap_or(trimmed);
                if let Some(h_part) = hour_str.strip_suffix(":00") {
                    if let Ok(h) = h_part.parse::<u8>() {
                        if h < 24 {
                            exact_hours = Some((h, (h + 1).min(24)));
                            gran = Granularity::Hour;
                        }
                    }
                }
            }
        }

        self.apply_overview_trend_source_to_history(
            &src,
            lo,
            hi,
            gran,
            exact_hours,
            exact_interval,
            window,
            cx,
        );
        self.switch_tab_internal(NavTab::History, true, cx);
    }

    pub fn switch_tab(&mut self, tab: NavTab, cx: &mut Context<Self>) {
        self.switch_tab_internal(tab, false, cx);
    }

    fn switch_tab_internal(
        &mut self,
        tab: NavTab,
        preserve_quick_return: bool,
        cx: &mut Context<Self>,
    ) {
        self.switch_tab_with_options(tab, preserve_quick_return, true, cx);
    }

    fn switch_tab_with_options(
        &mut self,
        tab: NavTab,
        preserve_quick_return: bool,
        reset_overview_live: bool,
        cx: &mut Context<Self>,
    ) {
        self.vm.view.active_tab = tab;
        self.history_tracker.borrow_mut().restoring_section = None;
        self.vm.view.settings_search_open = false;
        self.vm.view.focus_chart = None;
        self.vm.view.proxy_catalog_modal_open = false;
        if !preserve_quick_return {
            self.vm.view.quick_return = None;
        }
        if tab != NavTab::Apps {
            self.apps_context_menu_id = None;
            self.apps_context_menu_subs.clear();
            self.vm.view.apps_context_menu_open = false;
        }
        if tab != NavTab::Connections {
            self.clear_connection_route_trace(true);
        }
        match tab {
            NavTab::Overview => {
                if reset_overview_live {
                    self.vm.view.live_chart.restore_follow();
                }
                self.vm.view.live_hover_ratio = None;
                self.vm.view.live_hover_ts_ms = None;
                self.request_overview_history_if_live();
                self.request_apps_if_live();
            }
            NavTab::Apps => {
                self.request_apps_if_live();
            }
            NavTab::History => {
                self.request_history_if_live();
            }
            NavTab::Connections => {
                self.request_connections_current_subtab();
                self.sync_connections_tables(cx);
            }
            NavTab::Firewall => {
                self.request_firewall_if_live();
            }
            NavTab::Devices => {
                self.request_devices_if_live();
            }
            NavTab::Notifications => {
                self.request_notifications_if_live();
            }
            NavTab::Settings => {
                if let Some(pipe) = &self.pipe {
                    if self.vm.data.connection.is_connected() {
                        pipe.send(PipeCommand::FetchRules);
                        pipe.send(PipeCommand::FetchSettings);
                        pipe.send(PipeCommand::FetchDiagnostics);
                        pipe.send(PipeCommand::FetchSrumStatus);
                    }
                }
            }
            NavTab::About => {}
        }
        self.sync_live_waveform_panels(cx);
        cx.notify();
    }

    pub fn capture_history_snapshot(&self) -> HistoryQuerySnapshot {
        HistoryQuerySnapshot {
            from_day: self.vm.query.history_from_day,
            to_day: self.vm.query.history_to_day,
            exact_hours: self.vm.query.history_exact_hours,
            exact_interval: self.vm.query.history_exact_interval,
            daily_window: self.vm.query.history_daily_hours,
            direction: self.vm.query.history_direction,
            scope: self.vm.query.history_scope,
            source: self.vm.query.history_source,
            networks: self.vm.query.history_network_selection().clone(),
            granularity: self.vm.query.history_granularity,
            view: self.vm.query.history_view,
            trend_line: self.vm.query.history_trend_line,
            breakdown_limit: self.vm.query.history_breakdown_limit,
            breakdown_sort: self.vm.query.history_breakdown_sort,
            table_group_by: self.vm.query.history_table_group_by,
            table_sort_field: self.vm.query.history_table_sort_field,
            table_sort_desc: self.vm.query.history_table_sort_desc,
            drill_app_id: self.vm.query.history_drill_app_id,
            treemap_levels: self.history_tracker.borrow().treemap_levels.clone(),
        }
    }

    pub fn restore_history_snapshot(
        &mut self,
        prev: HistoryQuerySnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.vm.query.history_from_day = prev.from_day;
        self.vm.query.history_to_day = prev.to_day;
        self.vm.query.history_exact_hours = prev.exact_hours;
        self.vm.query.history_exact_interval = prev.exact_interval;
        self.vm.query.history_daily_hours = prev.daily_window;
        self.vm.query.history_direction = prev.direction;
        self.vm.query.history_scope = prev.scope;
        self.vm.query.history_source = prev.source;
        self.vm
            .query
            .history_nets_by_scope
            .insert(prev.scope, prev.networks);
        self.vm.query.history_granularity = prev.granularity;
        self.vm.query.history_view = prev.view;
        self.vm.query.history_trend_line = prev.trend_line;
        self.vm.query.history_breakdown_limit = prev.breakdown_limit;
        self.vm.query.history_breakdown_sort = prev.breakdown_sort;
        self.vm.query.history_table_group_by = prev.table_group_by;
        self.vm.query.history_table_sort_field = prev.table_sort_field;
        self.vm.query.history_table_sort_desc = prev.table_sort_desc;
        self.vm.query.history_drill_app_id = prev.drill_app_id;
        self.vm.view.history_exact_hours_error = None;
        self.vm.view.history_daily_hours_error = None;

        Self::sync_calendar_entity(
            &self.history_calendar,
            prev.from_day,
            prev.to_day,
            window,
            cx,
        );
        self.scroll_history_to_section(prev.view, cx);
        {
            let mut tracker = self.history_tracker.borrow_mut();
            tracker.restore_levels = Some(prev.treemap_levels);
            tracker.restoring_section = (prev.view != HistoryView::Trend
                && self.vm.data.mode == BackendMode::LiveService).then_some(prev.view);
        }
        let (ef_s, et_s) = match prev.exact_hours {
            Some((ef, et)) => (format!("{ef:02}"), format!("{et:02}")),
            None => (String::new(), String::new()),
        };
        self.hist_exact_from_input
            .update(cx, |inp, cx| inp.set_value(ef_s, window, cx));
        self.hist_exact_to_input
            .update(cx, |inp, cx| inp.set_value(et_s, window, cx));
        let (df_s, dt_s) = match prev.daily_window {
            Some((df, dt)) => (format!("{df:02}"), format!("{dt:02}")),
            None => (String::new(), String::new()),
        };
        self.hist_daily_from_input
            .update(cx, |inp, cx| inp.set_value(df_s, window, cx));
        self.hist_daily_to_input
            .update(cx, |inp, cx| inp.set_value(dt_s, window, cx));
    }

    pub fn toggle_history_network(&mut self, net_id: Id) {
        let scope = self.vm.query.history_scope;
        let eligible_ids: Vec<Id> = self
            .vm
            .data
            .networks
            .iter()
            .filter(|n| is_network_eligible_for_scope(scope, n))
            .map(|n| n.id)
            .collect();
        if !eligible_ids.contains(&net_id) {
            return;
        }
        let next = match self.vm.query.history_network_selection().clone() {
            NetworkSelection::AllEligible {} => NetworkSelection::Selected {
                ids: vec![net_id],
                include_unknown: false,
            },
            NetworkSelection::Selected {
                mut ids,
                include_unknown,
            } => {
                if let Some(pos) = ids.iter().position(|&id| id == net_id) {
                    ids.remove(pos);
                } else {
                    ids.push(net_id);
                }
                NetworkSelection::Selected {
                    ids,
                    include_unknown,
                }
            }
        };
        self.vm.query.history_nets_by_scope.insert(scope, next);
        self.request_history_if_live();
    }

    pub fn clear_history_networks(&mut self) {
        let scope = self.vm.query.history_scope;
        self.vm.query.history_nets_by_scope.insert(
            scope,
            NetworkSelection::Selected {
                ids: Vec::new(),
                include_unknown: false,
            },
        );
        self.request_history_if_live();
    }

    pub fn select_all_history_networks(&mut self) {
        let scope = self.vm.query.history_scope;
        self.vm
            .query
            .history_nets_by_scope
            .insert(scope, NetworkSelection::AllEligible {});
        self.request_history_if_live();
    }

    fn toggle_overview_network(&mut self, net_id: Id) {
        let scope = self.vm.query.overview_scope;
        let current = self
            .vm
            .query
            .overview_nets_by_scope
            .get(&scope)
            .cloned()
            .unwrap_or(NetworkSelection::AllEligible {});
        let next = match current {
            NetworkSelection::AllEligible {} => NetworkSelection::Selected {
                ids: vec![net_id],
                include_unknown: false,
            },
            NetworkSelection::Selected {
                mut ids,
                include_unknown,
            } => {
                if let Some(pos) = ids.iter().position(|&id| id == net_id) {
                    ids.remove(pos);
                } else {
                    ids.push(net_id);
                }
                NetworkSelection::Selected {
                    ids,
                    include_unknown,
                }
            }
        };
        self.vm.query.overview_nets_by_scope.insert(scope, next);
        self.request_live_subscribe_if_live();
        self.request_overview_history_if_live();
    }

    pub fn trigger_live_history_export_to_path(
        &mut self,
        dest_path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if self.pending_history_export.is_some() {
            self.vm.view.status_toast = Some("正在确认上一笔历史导出请求，请稍后再导出".into());
            cx.notify();
            return;
        }
        if self.vm.data.mode != BackendMode::LiveService {
            return;
        }
        if !self.vm.data.connection.is_connected() {
            self.vm.view.status_toast = Some("未连接到 NetFacetService，无法导出历史 CSV".into());
            cx.notify();
            return;
        }
        if self.vm.data.history_loading {
            self.vm.view.status_toast =
                Some("历史数据仍在分页加载中，请等待完整加载后再导出 CSV".into());
            cx.notify();
            return;
        }
        if let Some(err) = self.vm.data.history_error.clone() {
            self.vm.view.status_toast = Some(format!("历史数据存在错误，无法导出 CSV：{err}"));
            cx.notify();
            return;
        }

        let view = self.vm.query.history_view;
        let expected_fp = match self.current_history_section_fingerprint(view) {
            Ok(fp) => fp,
            Err(err) => {
                self.vm.view.status_toast = Some(format!("历史查询范围无效，无法导出 CSV：{err}"));
                cx.notify();
                return;
            }
        };
        let fresh_snap = self
            .vm
            .data
            .history_sections
            .matching(view, &expected_fp)
            .filter(|snap| {
                !self
                    .vm
                    .data
                    .consumed_history_query_ids
                    .contains(&snap.result.query_id)
                    && snap.fetched_at.elapsed() < self.history_export_freshness_ttl
            })
            .cloned();

        if let Some(snap) = fresh_snap {
            let res = &snap.result;
            let grain = match res.resolved_grain {
                Grain::Auto => Granularity::Auto,
                Grain::Hour => Granularity::Hour,
                Grain::Day => Granularity::Day,
                Grain::Week => Granularity::Week,
                Grain::Month => Granularity::Month,
            };
            let qid = res.query_id.clone();
            let columns = history_export_columns(view, grain);
            self.vm
                .view
                .pending_export_dests
                .insert(JobPurpose::HistoryExport, dest_path.clone());
            self.pending_history_export = Some(PendingHistoryExport {
                dest_path,
                view,
                fingerprint: expected_fp,
                waiting_query_seq: None,
                submitted_query_id: Some(qid.clone()),
                refreshed_once: false,
            });
            if let Some(pipe) = &self.pipe {
                pipe.send(PipeCommand::StartHistoryExport {
                    query_id: qid,
                    columns,
                });
                self.vm.view.status_toast = Some("正在从服务导出历史 CSV…".into());
            } else {
                self.pending_history_export = None;
                self.vm
                    .view
                    .pending_export_dests
                    .remove(&JobPurpose::HistoryExport);
                self.vm.view.status_toast = Some("服务管道未连接，无法导出历史 CSV".into());
            }
        } else {
            self.request_history_for_section(view, false);
            if self.vm.data.history_loading {
                self.pending_history_export = Some(PendingHistoryExport {
                    dest_path,
                    view,
                    fingerprint: expected_fp,
                    waiting_query_seq: Some(self.vm.data.history_query_seq),
                    submitted_query_id: None,
                    refreshed_once: true,
                });
                self.vm.view.status_toast =
                    Some("导出快照已使用或可能过期，正在刷新当前历史分区后导出…".into());
            } else {
                self.pending_history_export = None;
                self.vm.view.status_toast = Some("无法刷新历史数据，请检查查询范围或连接状态".into());
            }
        }
        cx.notify();
    }

    fn start_history_csv_export(&mut self, cx: &mut Context<Self>) {
        if self.pending_history_export.is_some() {
            self.vm.view.status_toast = Some("正在确认上一笔历史导出请求，请稍后再导出".into());
            cx.notify();
            return;
        }
        let view = self.vm.query.history_view;
        let view_tag = match view {
            HistoryView::Trend => "trend",
            HistoryView::Breakdown => "breakdown",
            HistoryView::Calendar => "calendar",
            HistoryView::Treemap => "treemap",
            HistoryView::Table => "table",
        };
        let (suggested_name, demo_csv) = if self.vm.data.mode == BackendMode::LiveService {
            if !self.vm.data.connection.is_connected() {
                self.vm.view.status_toast = Some("未连接到 NetFacetService，无法导出历史 CSV".into());
                cx.notify();
                return;
            }
            if self.vm.data.history_loading {
                self.vm.view.status_toast =
                    Some("历史数据仍在分页加载中，请等待完整加载后再导出 CSV".into());
                cx.notify();
                return;
            }
            if let Some(err) = self.vm.data.history_error.clone() {
                self.vm.view.status_toast = Some(format!("历史数据存在错误，无法导出 CSV：{err}"));
                cx.notify();
                return;
            }
            let (lo, hi) = if self.vm.query.history_from_day <= self.vm.query.history_to_day {
                (self.vm.query.history_from_day, self.vm.query.history_to_day)
            } else {
                (self.vm.query.history_to_day, self.vm.query.history_from_day)
            };
            (format!("netfacet-history-{lo}-{hi}-{view_tag}.csv"), None)
        } else {
            let ds = match build_history_dataset_result(&self.vm) {
                Ok(ds) => ds,
                Err(err) => {
                    self.vm.view.status_toast = Some(format!("历史数据解析失败，无法导出 CSV：{err}"));
                    cx.notify();
                    return;
                }
            };
            let csv_opts = HistoryCsvOptions {
                breakdown_limit: self.vm.query.history_breakdown_limit,
                breakdown_sort: self.vm.query.history_breakdown_sort,
                table_group_by: self.vm.query.history_table_group_by,
                table_sort_field: self.vm.query.history_table_sort_field,
                table_sort_desc: self.vm.query.history_table_sort_desc,
                already_server_projected: false,
            };
            let csv = ds.export_csv_with_options(view, &csv_opts);
            let rows = csv.lines().count().saturating_sub(1);
            (
                format!("netfacet-history-{}-{}-{view_tag}.csv", ds.from_day, ds.to_day),
                Some((csv, rows)),
            )
        };
        let initial_dir = default_export_dir();
        let prompt_rx = cx.prompt_for_new_path(&initial_dir, Some(&suggested_name));

        cx.spawn(async move |this, cx| {
            let picked = prompt_rx.await;
            let _ = this.update(cx, |app, cx| {
                match picked {
                    Ok(Ok(Some(path))) => {
                        if app.vm.data.mode == BackendMode::LiveService {
                            app.trigger_live_history_export_to_path(path, cx);
                        } else if let Some((csv, rows)) = demo_csv {
                            match std::fs::write(&path, csv.as_bytes()) {
                                Ok(()) => {
                                    app.vm.view.last_exported_csv = Some(csv);
                                    app.vm.view.last_exported_path = Some(path.clone());
                                    app.vm.view.status_toast = Some(format!(
                                        "已导出当前视图 CSV（{rows} 行）至 {}",
                                        path.display()
                                    ));
                                }
                                Err(io_err) => {
                                    app.vm.view.status_toast = Some(format!("导出 CSV 失败：{io_err}"));
                                }
                            }
                        }
                    }
                    Ok(Ok(None)) => {
                        app.vm.view.status_toast = Some("已取消导出 CSV".into());
                    }
                    Ok(Err(err)) => {
                        app.vm.view.status_toast = Some(format!("无法打开保存对话框：{err}"));
                    }
                    Err(_) => {
                        app.vm.view.status_toast = Some("已取消导出 CSV".into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn handle_settings_search(
        &mut self,
        action: SettingsSearchAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            SettingsSearchAction::Move(delta) => {
                let tracker = self.settings_tracker.borrow();
                let count = tracker.search_count();
                if count == 0 { return; }
                let index = (self.vm.view.settings_search_index as i32 + delta)
                    .rem_euclid(count as i32) as usize;
                self.vm.view.settings_search_index = index;
                tracker.scroll_to_result(index);
            }
            SettingsSearchAction::Open => {
                self.vm.view.settings_search_open = !self.vm.view.settings_search.trim().is_empty();
            }
            SettingsSearchAction::Dismiss => {
                self.vm.view.settings_search_open = false;
            }
            SettingsSearchAction::Clear => {
                self.vm.view.settings_search_open = false;
                self.vm.view.settings_search_index = 0;
                self.vm.view.settings_search.clear();
                self.settings_search_input.update(cx, |input, cx| input.set_value("", window, cx));
            }
            SettingsSearchAction::Select(index) => {
                let destination = self.settings_tracker.borrow_mut()
                    .reveal_result(index, &self.settings_scroll);
                let Some((section, row)) = destination else { return };
                self.pending_settings_section_scroll = None;
                self.vm.view.settings_active_section = section;
                self.vm.view.settings_highlight = Some(row);
                self.vm.view.settings_search_open = false;
                self.vm.view.settings_search.clear();
                self.settings_search_input.update(cx, |input, cx| input.set_value("", window, cx));
                self.focus.focus(window, cx);
                self.settings_highlight_task = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_millis(1600)).await;
                    let _ = this.update(cx, |this, cx| {
                        this.vm.view.settings_highlight = None;
                        cx.notify();
                    });
                }));
            }
        }
        cx.notify();
    }

    pub fn sync_settings_scroll_anchor(&mut self, cx: &mut Context<Self>) {
        if let Some(target_sec) = self.pending_settings_section_scroll {
            if self
                .settings_tracker
                .borrow()
                .section_offsets
                .contains_key(target_sec)
            {
                self.scroll_settings_to_section(target_sec, cx);
            }
            return;
        }
        let offset_y = f32::from(self.settings_scroll.offset().y);
        let max_y = f32::from(self.settings_scroll.max_offset().y);
        let active = {
            let mut tracker = self.settings_tracker.borrow_mut();
            tracker.record_synced(offset_y, max_y);
            tracker.compute_active_section(offset_y, max_y)
        };
        if self.vm.view.settings_active_section != active {
            self.vm.view.settings_active_section = active;
            cx.notify();
        }
    }

    pub fn scroll_settings_to_section(&mut self, sec: &'static str, cx: &mut Context<Self>) {
        self.vm.view.settings_active_section = sec;
        let target_y = self.settings_tracker.borrow().section_offsets.get(sec).copied();
        if let Some(target_y) = target_y {
            let max_y = f32::from(self.settings_scroll.max_offset().y);
            let clamped = target_y.clamp(0.0, max_y.max(0.0));
            self.settings_scroll
                .set_offset(point(px(0.), px(-clamped)));
            self.settings_tracker
                .borrow_mut()
                .record_synced(-clamped, max_y);
            self.pending_settings_section_scroll = None;
        } else {
            self.pending_settings_section_scroll = Some(sec);
        }
        cx.notify();
    }

    pub fn open_settings_section(
        &mut self,
        sec: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings_section_internal(sec, false, window, cx);
    }

    fn open_settings_section_quick(
        &mut self,
        sec: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings_section_internal(sec, true, window, cx);
    }

    fn open_settings_section_internal(
        &mut self,
        sec: &'static str,
        preserve_quick_return: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.vm.view.settings_search.is_empty() {
            self.vm.view.settings_search.clear();
            self.vm.view.settings_search_open = false;
            self.settings_search_input
                .update(cx, |inp, cx| inp.set_value("", window, cx));
        }
        self.switch_tab_internal(NavTab::Settings, preserve_quick_return, cx);
        self.scroll_settings_to_section(sec, cx);
    }

    pub fn scroll_history_to_section(&mut self, view: HistoryView, cx: &mut Context<Self>) {
        self.history_tracker.borrow_mut().restoring_section = None;
        self.vm.query.history_view = view;
        let target_y = self.history_tracker.borrow().section_offsets.get(&view).copied();
        if let Some(target_y) = target_y {
            let max_y = f32::from(self.history_scroll.max_offset().y);
            let clamped = target_y.clamp(0.0, max_y.max(0.0));
            self.history_scroll.set_offset(point(px(0.), px(-clamped)));
            let mut tr = self.history_tracker.borrow_mut();
            tr.last_synced_offset_y = Some(-clamped);
            tr.last_synced_max_y = Some(max_y);
            tr.suppress_spy_once = true;
        }
        cx.notify();
    }

    fn sync_history_scroll_anchor(&mut self, cx: &mut Context<Self>) {
        let offset_y = f32::from(self.history_scroll.offset().y);
        let max_y = f32::from(self.history_scroll.max_offset().y);
        // Genuine user wheel/trackpad scroll must never be swallowed by a pending anchor-jump suppression flag.
        let active = {
            let mut tr = self.history_tracker.borrow_mut();
            tr.restoring_section = None;
            tr.suppress_spy_once = false;
            tr.sync_if_changed(offset_y, max_y)
        };
        if let Some(active) = active {
            if self.vm.query.history_view != active {
                self.vm.query.history_view = active;
                if self.vm.data.mode == BackendMode::LiveService
                    && !self.section_has_matching_snapshot(active)
                {
                    self.dispatch_history_background_fill_wave();
                }
                cx.notify();
            }
        }
    }

    fn sync_calendar_entity(
        calendar: &Entity<CalendarState>,
        from_day: i32,
        to_day: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let f = yyyymmdd_to_civil(from_day);
        let t = yyyymmdd_to_civil(to_day);
        calendar.update(cx, |cal, cx| {
            cal.set_date(KitDate::Range(Some(f), Some(t)), window, cx);
        });
    }

    fn sync_preset_date_widgets_for_service_today(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(today) = current_service_today_day(&self.vm) else {
            return;
        };
        if matches!(self.vm.query.overview_period, DateSelection::Preset(_))
            && !self.vm.view.overview_calendar_open
        {
            let (lo, hi) = self.vm.query.overview_period.resolve_days(today);
            Self::sync_calendar_entity(&self.overview_calendar, lo, hi, window, cx);
        }
        if matches!(self.vm.query.apps_period, DateSelection::Preset(_))
            && !self.vm.view.apps_calendar_open
        {
            let (lo, hi) = self.vm.query.apps_period.resolve_days(today);
            Self::sync_calendar_entity(&self.apps_calendar, lo, hi, window, cx);
        }
        if matches!(self.vm.query.hosts_period, DateSelection::Preset(_))
            && !self.vm.view.hosts_calendar_open
        {
            let (lo, hi) = self.vm.query.hosts_period.resolve_days(today);
            Self::sync_calendar_entity(&self.hosts_calendar, lo, hi, window, cx);
        }
        if !self.vm.query.history_range_user_edited && !self.vm.view.history_calendar_open {
            Self::sync_calendar_entity(
                &self.history_calendar,
                self.vm.query.history_from_day,
                self.vm.query.history_to_day,
                window,
                cx,
            );
        }
    }

    fn render_sidebar(&self, pal: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_kit::{Animation, AnimationExt as _};
        let metrics = self.vm.prefs.metrics();
        let rail = self.vm.view.sidebar_collapsed;
        let width = if rail {
            54.0
        } else {
            self.vm.view.sidebar_width
        };
        let nav_button = |tab: NavTab| {
            let active = self.vm.view.active_tab == tab;
            let icon_name = nav_icon_for_tab(tab);
            let unread = if tab == NavTab::Notifications {
                self.vm.data.unread_notifications
            } else {
                0
            };
            let icon_color = if active { pal.accent } else { pal.text_2 };
            let text_color = if active { pal.accent_text } else { pal.text_2 };
            let hover_bg = if pal.is_dark {
                gpui_kit::Hsla {
                    a: 0.45,
                    ..pal.bg_hover
                }
            } else {
                gpui_kit::Hsla {
                    a: 0.55,
                    ..pal.bg_hover
                }
            };

            div()
                .id(("nav-tab", tab as usize))
                .test_support()
                .aria_label(tab.label())
                .relative()
                .w_full()
                .h(px(metrics.nav_item_h))
                .px(if rail { px(0.) } else { px(10.) })
                .rounded(px(metrics.radius))
                .cursor_pointer()
                .flex()
                .items_center()
                .when(rail, |el| el.justify_center())
                .when(!rail, |el| el.justify_start().gap_2())
                .when(active, |el| el.bg(pal.bg_selected))
                .when(!active, |el| el.hover(move |s| s.bg(hover_bg)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.switch_tab(tab, cx);
                }))
                .when(active, |el| {
                    el.child(
                        div()
                            .absolute()
                            .left(px(0.))
                            .top(px(7.))
                            .bottom(px(7.))
                            .w(px(3.))
                            .rounded_full()
                            .bg(pal.accent)
                            .with_animation(("nav-focus", tab as usize), Animation::new(Duration::from_millis(120)),
                                |bar, progress| {
                                    let padding = px(7. + 5. * (1. - progress).powi(3));
                                    bar.top(padding).bottom(padding)
                                }),
                    )
                })
                .child(ui_icon(icon_name, 16.0, icon_color))
                .when(!rail, |el| {
                    el.child(
                        div()
                            .flex_1()
                            .text_size(TypeToken::Body.rem())
                            .line_height(TypeToken::Body.line_height_rem())
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(text_color)
                            .child(tab.label()),
                    )
                })
                .when(!rail && unread > 0, |el| {
                    el.child(
                        div()
                            .px_1p5()
                            .py(px(1.))
                            .rounded_full()
                            .bg(pal.accent_soft)
                            .text_size(TypeToken::Micro.rem())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.accent_text)
                            .child(unread.to_string()),
                    )
                })
        };

        v_flex()
            .w(px(width))
            .h_full()
            .bg(pal.bg_sidebar)
            .px(if rail { px(6.) } else { px(8.) })
            .py_1p5()
            .justify_between()
            .child(
                v_flex()
                    .gap(px(2.))
                    .child(
                        h_flex()
                            .when(rail, |el| el.justify_center())
                            .when(!rail, |el| el.justify_between().px_1())
                            .pb_1()
                            .items_center()
                            .when(!rail, |el| {
                                el.child(
                                    div()
                                        .text_size(TypeToken::Micro.rem())
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(pal.text_3)
                                        .child("监控视图"),
                                )
                            })
                            .child(
                                Button::new("sidebar-collapse")
                                    .xsmall()
                                    .ghost()
                                    .compact()
                                    .child(ui_icon(
                                        if rail {
                                            IconName::PanelLeftOpen
                                        } else {
                                            IconName::PanelLeftClose
                                        },
                                        15.0,
                                        pal.text_2,
                                    ))
                                    .tooltip(if rail {
                                        "展开导航侧栏"
                                    } else {
                                        "折叠导航侧栏"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.vm.view.sidebar_collapsed =
                                            !this.vm.view.sidebar_collapsed;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .children(NavTab::TOP.into_iter().map(nav_button)),
            )
            .child(
                v_flex().gap(px(2.)).children(NavTab::BOTTOM.into_iter().map(nav_button)),
            )
    }

    fn render_status_bar(&self, pal: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = self.vm.prefs.metrics();
        let app_version = env!("CARGO_PKG_VERSION");
        let (priv_label, priv_color, priv_bg) = match (
            &self.vm.data.mode,
            &self.vm.data.connection,
        ) {
            (BackendMode::DemoMock, _) | (_, ServiceConnectionState::DemoMode) => {
                ("演示模式", pal.up, pal.up_fill)
            }
            (BackendMode::LiveService, ServiceConnectionState::Connected(info)) => {
                if info.permissions.manage_machine {
                    ("管理员模式", pal.ok, pal.ok_soft)
                } else {
                    ("标准权限 · 按需确认", pal.accent_text, pal.accent_soft)
                }
            }
            (BackendMode::LiveService, ServiceConnectionState::Connecting) => {
                ("正在连接服务", pal.text_2, pal.bg_subtle)
            }
            (BackendMode::LiveService, ServiceConnectionState::Disconnected { .. }) => {
                ("服务未连接", pal.err, pal.err_soft)
            }
        };
        let sample = self.vm.data.live_ring.back().filter(|s| s.available &&
            (self.vm.data.mode == BackendMode::DemoMock || (self.vm.data.connection.is_connected()
            && matches!(self.vm.data.live_latest_availability, Some(Availability::Complete | Availability::Partial)))));
        let speed = |v: Option<f64>| v.map(|n| fmt_rate(n, self.vm.prefs.rate_unit))
            .unwrap_or_else(|| "—".into());
        let today = if self.vm.data.mode == BackendMode::DemoMock {
            let day = current_service_today_day(&self.vm).unwrap_or(self.vm.query.history_to_day);
            let q = HistoryDatasetQuery {
                from_day: day, to_day: day, exact_hours: None, daily_window: None,
                scope: Scope::App, direction: Direction::Total, networks: &NetworkSelection::AllEligible {},
                granularity: Granularity::Day, week_start: self.vm.prefs.week_start, drill_app_id: None,
            };
            let data = HistoryDataset::build(&q, &self.vm.data.apps, &self.vm.data.networks);
            fmt_size(data.total_rx.saturating_add(data.total_tx), self.vm.prefs.size_base)
        } else { self.today_status.filter(|(range,scope,_)| {
            *scope == Scope::App && self.vm.data.connection.is_connected()
                && range.start_ms <= self.vm.data.now_ms && self.vm.data.now_ms < range.end_ms
        }).map(|(_,_,total)| fmt_size(total, self.vm.prefs.size_base)).unwrap_or_else(|| "—".into()) };

        h_flex()
            .id("netfacet-statusbar")
            .w_full()
            .h(px((24.0 * metrics.factor).round().clamp(22.0, 31.0)))
            .px_3()
            .bg(pal.bg_chrome)
            .border_t_1()
            .border_color(pal.border)
            .justify_between()
            .items_center()
            .gap_3()
            .text_size(TypeToken::Meta.rem())
            .text_color(pal.text_2)
            .child(
                h_flex()
                    .gap_2p5()
                    .items_center()
                    .whitespace_nowrap()
                    .child(div().id("status-up").test_support().font(crate::theme::mono_font(cx))
                        .min_w(px(73. * metrics.factor)).text_color(pal.up)
                        .child(format!("↑ {}", speed(sample.map(|s| s.up_bps)))))
                    .child(div().id("status-down").test_support().font(crate::theme::mono_font(cx))
                        .min_w(px(73. * metrics.factor)).text_color(pal.down)
                        .child(format!("↓ {}", speed(sample.map(|s| s.down_bps)))))
                    .child(div().h(px(13.)).w(px(1.)).bg(pal.border_strong))
                    .child(h_flex().items_center().gap_1p5()
                        .child(div().text_color(pal.text_2).child("今日累计"))
                        .child(div().id("status-today").test_support().text_color(pal.text_1)
                            .font(crate::theme::mono_font(cx)).font_weight(FontWeight::SEMIBOLD).child(today))),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .id("statusbar-priv-chip")
                            .px_2()
                            .py(px(1.))
                            .rounded_full()
                            .bg(priv_bg)
                            .text_size(TypeToken::Micro.rem())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(priv_color)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.vm.view.active_tab != NavTab::Settings {
                                    let lbl = this.vm.view.active_tab.label().to_string();
                                    this.push_quick_return(lbl);
                                    this.switch_tab_internal(NavTab::Settings, true, cx);
                                }
                            }))
                            .child(priv_label),
                    )
                    .child(div().text_color(pal.text_3).child(format!("v{app_version}"))),
            )
    }
}

impl OverviewPieHoverCheck for NetFacetApp {
    fn vm_pie_hovered_matches(&self, key: OverviewSliceKey) -> bool {
        self.vm.view.overview_pie_hovered == Some(key)
    }
}

impl Focusable for NetFacetApp {
    fn focus_handle(&self, _: &gpui_kit::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for NetFacetApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.needs_service_today_widget_sync {
            self.needs_service_today_widget_sync = false;
            self.sync_preset_date_widgets_for_service_today(window, cx);
        }

        if self.vm.view.active_tab == NavTab::Settings {
            if let Some(target_sec) = self.pending_settings_section_scroll {
                if self
                    .settings_tracker
                    .borrow()
                    .section_offsets
                    .contains_key(target_sec)
                {
                    let weak = cx.entity().downgrade();
                    window.defer(cx, move |_, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            if let Some(sec) = this.pending_settings_section_scroll {
                                this.scroll_settings_to_section(sec, cx);
                            }
                        });
                    });
                }
            } else {
                let offset_y = f32::from(self.settings_scroll.offset().y);
                let max_y = f32::from(self.settings_scroll.max_offset().y);
                if let Some(active) = self
                    .settings_tracker
                    .borrow_mut()
                    .sync_if_changed(offset_y, max_y)
                {
                    self.vm.view.settings_active_section = active;
                }
            }
        } else if self.vm.view.active_tab == NavTab::History {
            let offset_y = f32::from(self.history_scroll.offset().y);
            let max_y = f32::from(self.history_scroll.max_offset().y);
            let restoring = self.history_tracker.borrow().restoring_section;
            if let Some(section) = restoring {
                // Re-read the section position after the original range has been laid out.
                if !self.vm.data.history_loading && self.vm.data.history_section_loading.is_empty() {
                    let weak = cx.entity().downgrade();
                    window.on_next_frame(move |_, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            if this.history_tracker.borrow().restoring_section == Some(section)
                                && this.vm.view.active_tab == NavTab::History
                            {
                                this.scroll_history_to_section(section, cx);
                            }
                        });
                    });
                }
            } else if let Some(active) = self
                .history_tracker
                .borrow_mut()
                .sync_if_changed(offset_y, max_y)
            {
                self.vm.query.history_view = active;
            }
        }

        self.sync_live_waveform_panels(cx);

        let pal = self.current_palette();
        let metrics = self.vm.prefs.metrics();
        let viewport_w = f32::from(window.viewport_size().width);
        let detail_overlay = viewport_w < 980.0;
        let detail_open_for_tab = self.vm.view.detail.open
            && !matches!(self.vm.view.active_tab, NavTab::Settings | NavTab::About);
        let detail_docked = detail_open_for_tab && !detail_overlay;
        let est_table_w = Self::estimate_table_width(
            viewport_w,
            self.vm.view.sidebar_collapsed,
            self.vm.view.sidebar_width,
            detail_docked,
            self.vm.view.detail_width,
            metrics.page_pad_x,
        );
        let table_layout_sig = (
            viewport_w.round() as i32,
            self.vm.view.sidebar_collapsed,
            self.vm.view.sidebar_width.round() as i32,
            detail_docked,
            self.vm.view.detail_width.round() as i32,
            metrics.scale.pct(),
        );
        if table_layout_sig != self.last_table_layout_sig {
            self.last_table_layout_sig = table_layout_sig;
            if self.vm.view.active_tab == NavTab::Apps
                && (est_table_w - self.apps_table_width.get()).abs() > 8.0
            {
                self.apps_table_width.set(est_table_w);
                self.sync_apps_table_with_columns(cx);
            } else if self.vm.view.active_tab == NavTab::Connections
                && (est_table_w - self.conn_table_width.get()).abs() > 8.0
            {
                self.conn_table_width.set(est_table_w);
                self.sync_connections_tables_with_columns(cx);
            }
        }

        let main_view = match self.vm.view.active_tab {
            NavTab::Overview => {
                let ov_handlers = OverviewHandlers {
                    on_period: Rc::new(|this: &mut Self, period, window, cx| {
                        this.vm.query.overview_period = DateSelection::Preset(period);
                        this.vm.view.overview_calendar_open = false;
                        this.vm.view.overview_pie_hovered = None;
                        this.vm.view.overview_pie_hover_pos = None;
                        this.vm.view.overview_trend_view.hovered_idx = None;
                        this.vm.view.overview_trend_view.selected_idx = None;
                        if let Some(today) = current_service_today_day(&this.vm) {
                            let (lo, hi) = this.vm.query.overview_period.resolve_days(today);
                            Self::sync_calendar_entity(&this.overview_calendar, lo, hi, window, cx);
                        }
                        this.request_overview_history_if_live();
                        this.sync_open_detail_hosts();
                        cx.notify();
                    }),
                    on_calendar_open_change: Rc::new(|this: &mut Self, open, window, cx| {
                        this.vm.view.overview_calendar_open = open;
                        let today = current_service_today_day(&this.vm)
                            .unwrap_or(this.vm.query.history_to_day);
                        let (lo, hi) = this.vm.query.overview_period.resolve_days(today);
                        Self::sync_calendar_entity(&this.overview_calendar, lo, hi, window, cx);
                        cx.notify();
                    }),
                    on_apply_calendar_range: Rc::new(|this: &mut Self, lo, hi, window, cx| {
                        this.vm.query.overview_period = DateSelection::custom(lo, hi);
                        this.vm.view.overview_calendar_open = false;
                        this.vm.view.overview_pie_hovered = None;
                        this.vm.view.overview_pie_hover_pos = None;
                        this.vm.view.overview_trend_view.hovered_idx = None;
                        this.vm.view.overview_trend_view.selected_idx = None;
                        Self::sync_calendar_entity(&this.overview_calendar, lo, hi, window, cx);
                        this.request_overview_history_if_live();
                        this.sync_open_detail_hosts();
                        cx.notify();
                    }),
                    on_breakdown_scope: Rc::new(|this: &mut Self, scope, _, cx| {
                        if this.vm.query.overview_scope != Scope::App || this.pending_breakdown_scope == Some(scope)
                            || (this.pending_breakdown_scope.is_none() && this.vm.query.overview_breakdown_scope() == scope) {
                            return;
                        }
                        if this.vm.data.mode == BackendMode::DemoMock {
                            this.vm.query.breakdown_scope = Some(scope);
                            this.vm.view.overview_pie_hovered = None;
                            this.vm.view.overview_pie_selected = None;
                        } else {
                            this.pending_breakdown_scope = Some(scope);
                            let local_only = this.vm.data.matching_overview_trend(&this.vm.query).is_some();
                            this.request_overview_parts(local_only);
                        }
                        cx.notify();
                    }),
                    on_scope: Rc::new(|this: &mut Self, scope, _, cx| {
                        this.pending_breakdown_scope = None;
                        this.vm.query.breakdown_scope = None;
                        this.vm.query.overview_scope = scope;
                        this.vm.view.overview_pie_hovered = None;
                        this.vm.view.overview_pie_hover_pos = None;
                        this.vm.view.overview_pie_selected = None;
                        this.vm.view.overview_trend_view.hovered_idx = None;
                        this.vm.view.overview_trend_view.selected_idx = None;
                        this.request_live_subscribe_if_live();
                        this.request_overview_history_if_live();
                        this.sync_live_waveform_panels(cx);
                        cx.notify();
                    }),
                    on_toggle_network: Rc::new(|this: &mut Self, nid, _, cx| {
                        this.vm.view.overview_pie_hovered = None;
                        this.vm.view.overview_pie_hover_pos = None;
                        this.toggle_overview_network(nid);
                        this.sync_live_waveform_panels(cx);
                        cx.notify();
                    }),
                    on_select_all_networks: Rc::new(|this: &mut Self, _, cx| {
                        let s = this.vm.query.overview_scope;
                        this.vm
                            .query
                            .overview_nets_by_scope
                            .insert(s, NetworkSelection::AllEligible {});
                        this.vm.view.overview_pie_hovered = None;
                        this.vm.view.overview_pie_hover_pos = None;
                        this.request_live_subscribe_if_live();
                        this.request_overview_history_if_live();
                        this.sync_live_waveform_panels(cx);
                        cx.notify();
                    }),
                    on_clear_networks: Rc::new(|this: &mut Self, _, cx| {
                        let s = this.vm.query.overview_scope;
                        this.vm.query.overview_nets_by_scope.insert(
                            s,
                            NetworkSelection::Selected {
                                ids: Vec::new(),
                                include_unknown: false,
                            },
                        );
                        this.vm.view.overview_pie_hovered = None;
                        this.vm.view.overview_pie_hover_pos = None;
                        this.request_live_subscribe_if_live();
                        this.request_overview_history_if_live();
                        this.sync_live_waveform_panels(cx);
                        cx.notify();
                    }),
                    on_select_app: Rc::new(|this: &mut Self, app_id, explicit, _, cx| {
                        let key = OverviewSliceKey::App(app_id);
                        if explicit {
                            this.vm.view.overview_pie_selected = Some(key);
                        } else if this.vm.view.overview_pie_selected == Some(key) {
                            this.vm.view.overview_pie_selected = None;
                        } else {
                            this.vm.view.overview_pie_selected = Some(key);
                        }
                        let ctx = make_detail_source_ctx(
                            this.vm.query.overview_period,
                            this.vm.data.history_timezone.as_ref(),
                            this.vm.data.now_ms,
                            this.vm.data.mode == BackendMode::LiveService,
                            "概览当前口径",
                        );
                        if explicit {
                            this.vm
                                .view
                                .detail
                                .open_explicit(DetailTarget::App { app_id }, ctx);
                            this.request_detail_hosts(app_id);
                        } else {
                            this.vm.view.detail.on_list_select(
                                DetailTarget::App { app_id },
                                ctx,
                                this.vm.prefs.open_detail_on_single_click,
                            );
                            if this.vm.view.detail.open && !this.vm.view.detail.locked {
                                this.request_detail_hosts(app_id);
                            }
                        }
                        cx.notify();
                    }),
                    on_select_pie_slice: Rc::new(|this: &mut Self, slice_key, _, cx| {
                        if this.vm.view.overview_pie_selected == Some(slice_key) {
                            this.vm.view.overview_pie_selected = None;
                        } else {
                            this.vm.view.overview_pie_selected = Some(slice_key);
                        }
                        cx.notify();
                    }),
                    on_hover_pie_slice: Rc::new(|this: &mut Self, hovered, pos, _, cx| {
                        if this.vm.view.overview_pie_hovered != hovered
                            || this.vm.view.overview_pie_hover_pos != pos
                        {
                            this.vm.view.overview_pie_hovered = hovered;
                            this.vm.view.overview_pie_hover_pos = pos;
                            cx.notify();
                        }
                    }),
                    on_trend_hover: Rc::new(|this: &mut Self, hovered, cx| {
                        if this.vm.view.overview_trend_view.hovered_idx != hovered {
                            this.vm.view.overview_trend_view.hovered_idx = hovered;
                            cx.notify();
                        }
                    }),
                    on_trend_select: Rc::new(|this: &mut Self, selected, cx| {
                        if this.vm.view.overview_trend_view.selected_idx != selected {
                            this.vm.view.overview_trend_view.selected_idx = selected;
                            cx.notify();
                        }
                    }),
                    on_trend_drill: Rc::new(|this: &mut Self, bucket, window, cx| {
                        this.drill_overview_trend_bucket(bucket, window, cx);
                    }),
                    on_open_trend_focus: Rc::new(|this: &mut Self, window, cx| {
                        this.vm.view.focus_chart = Some(FocusChartKind::OverviewTrend);
                        this.focus.focus(window, cx);
                        this.sync_live_waveform_panels(cx);
                        cx.notify();
                    }),
                    on_jump_history: Rc::new(|this: &mut Self, window, cx| {
                        this.jump_overview_trend_to_history(window, cx);
                    }),
                    on_open_quota_settings: Rc::new(|this: &mut Self, window, cx| {
                        this.push_quick_return("概览");
                        this.open_settings_section_quick("notifications", window, cx);
                    }),
                    on_toggle_edit_mode: Rc::new(|this: &mut Self, _, cx| {
                        this.vm.view.overview_edit_mode = !this.vm.view.overview_edit_mode;
                        this.vm.view.overview_edit_drag = None;
                        cx.notify();
                    }),
                    on_reset_layout: Rc::new(|this: &mut Self, _, cx| {
                        this.vm.prefs.overview_widgets = OverviewLayoutPrefs::default();
                        this.vm.prefs.overview_layout = crate::state::OverviewLayout::Auto;
                        this.vm.view.overview_edit_drag = None;
                        this.save_preferences();
                        cx.notify();
                    }),
                    on_start_reorder: Rc::new(|this: &mut Self, widget_id, x, y, _, cx| {
                        if !this.vm.view.overview_edit_mode {
                            return;
                        }
                        let orig = this.vm.prefs.overview_widgets.clone();
                        this.vm.view.overview_edit_drag = Some(OverviewEditDrag::Reorder {
                            widget_id,
                            original_layout: orig.clone(),
                            preview_layout: orig,
                            start_x: x,
                            start_y: y,
                            cursor_x: x,
                            cursor_y: y,
                            has_moved: false,
                            last_swapped: None,
                        });
                        cx.notify();
                    }),
                    on_start_resize: Rc::new(|this: &mut Self, widget_id, edge: OverviewResizeEdge, x, y, _, cx| {
                        if !this.vm.view.overview_edit_mode {
                            return;
                        }
                        let orig = this.vm.prefs.overview_widgets.clone();
                        let grid_w = f32::from(this.overview_edit_bounds.grid.get().size.width);
                        let include_pie = scope_supports_app_breakdown(this.vm.query.overview_scope);
                        if grid_w <= 0. || (edge.horizontal() && OverviewWidgetLayout::fixed_width(widget_id, include_pie)) {
                            return;
                        }
                        this.vm.view.overview_edit_drag = Some(OverviewEditDrag::Resize {
                            widget_id,
                            edge,
                            original_layout: orig.clone(),
                            preview_layout: orig,
                            start_x: x,
                            start_y: y,
                            grid_width_px: grid_w,
                            include_pie,
                            live_width_delta: 0.,
                            width_peer: None,
                            snap_x: false,
                            snap_y: false,
                        });
                        cx.notify();
                    }),
                    on_move_edit_drag: Rc::new(|this: &mut Self, cur_x, cur_y, _, cx| {
                        let Some(drag) = this.vm.view.overview_edit_drag.as_mut() else {
                            return;
                        };
                        match drag {
                            OverviewEditDrag::Reorder {
                                widget_id,
                                preview_layout,
                                start_x,
                                start_y,
                                cursor_x,
                                cursor_y,
                                has_moved,
                                last_swapped,
                                ..
                            } => {
                                *cursor_x = cur_x;
                                *cursor_y = cur_y;
                                if !*has_moved && (cur_x - *start_x).hypot(cur_y - *start_y) >= 4.0 {
                                    *has_moved = true;
                                }
                                if *has_moved {
                                    let bounds_map = this.overview_edit_bounds.widgets.borrow();
                                    let contains = |b: &Bounds<Pixels>| -> bool {
                                        let x0 = f32::from(b.origin.x);
                                        let y0 = f32::from(b.origin.y);
                                        let x1 = x0 + f32::from(b.size.width);
                                        let y1 = y0 + f32::from(b.size.height);
                                        cur_x >= x0 && cur_x <= x1 && cur_y >= y0 && cur_y <= y1
                                    };
                                    let inside_self = bounds_map
                                        .get(widget_id)
                                        .is_some_and(contains);
                                    if !inside_self {
                                        // Prefer exact containment inside another widget; otherwise nearest widget within 48px.
                                        let target = bounds_map
                                            .iter()
                                            .find(|(id, b)| **id != *widget_id && contains(b))
                                            .map(|(id, _)| *id)
                                            .or_else(|| {
                                                bounds_map
                                                    .iter()
                                                    .filter(|(id, _)| **id != *widget_id)
                                                    .filter_map(|(id, b)| {
                                                        let x0 = f32::from(b.origin.x);
                                                        let y0 = f32::from(b.origin.y);
                                                        let x1 = x0 + f32::from(b.size.width);
                                                        let y1 = y0 + f32::from(b.size.height);
                                                        let dx = (x0 - cur_x).max(0.0).max(cur_x - x1);
                                                        let dy = (y0 - cur_y).max(0.0).max(cur_y - y1);
                                                        let dist = dx.hypot(dy);
                                                        (dist <= 48.0).then_some((*id, dist))
                                                    })
                                                    .min_by(|a, b| {
                                                        a.1.partial_cmp(&b.1)
                                                            .unwrap_or(std::cmp::Ordering::Equal)
                                                    })
                                                    .map(|(id, _)| id)
                                            });
                                        if let Some(target_id) = target {
                                            let blocked_by_hysteresis = last_swapped.is_some_and(
                                                |(prev_id, sx, sy)| {
                                                    prev_id == target_id
                                                        && (cur_x - sx).hypot(cur_y - sy) < 28.0
                                                },
                                            );
                                            if !blocked_by_hysteresis
                                                && preview_layout.move_widget(*widget_id, target_id)
                                            {
                                                *last_swapped = Some((target_id, cur_x, cur_y));
                                            }
                                        }
                                    }
                                }
                                cx.notify();
                            }
                            OverviewEditDrag::Resize { .. } => {
                                drag.resize_to(cur_x, cur_y);
                                cx.notify();
                            }
                        }
                    }),
                    on_end_edit_drag: Rc::new(|this: &mut Self, _, cx| {
                        if let Some(drag) = this.vm.view.overview_edit_drag.take() {
                            let (orig, next) = match drag {
                                OverviewEditDrag::Reorder {
                                    original_layout,
                                    preview_layout,
                                    ..
                                }
                                | OverviewEditDrag::Resize {
                                    original_layout,
                                    preview_layout,
                                    ..
                                } => (original_layout, preview_layout),
                            };
                            if next != orig {
                                this.vm.prefs.overview_widgets = next.normalized();
                                this.save_preferences();
                            }
                            cx.notify();
                        }
                    }),
                };
                let ov_today = current_service_today_day(&self.vm)
                    .unwrap_or(self.vm.query.history_to_day);
                let (ov_from, ov_to) = self.vm.query.overview_period.resolve_days(ov_today);
                let breakdown = scope_supports_app_breakdown(self.vm.query.overview_scope)
                    .then(|| build_overview_app_breakdown(&self.vm));
                if let Some(pie_breakdown) = &breakdown {
                    let pie_layout = self
                        .vm
                        .prefs
                        .overview_widgets
                        .widgets
                        .iter()
                        .find(|w| w.id == OverviewWidgetId::AppPie)
                        .copied()
                        .unwrap_or_else(|| OverviewWidgetId::AppPie.default_layout());
                    let est_pie_w =
                        (est_table_w * (pie_layout.col_span as f32 / 12.0) - 36.0).max(200.0);
                    let est_pie_h = (pie_layout.height_px - 56.0).max(140.0);
                    let hovered = self.vm.view.overview_pie_hovered;
                    let hover_pos = self.vm.view.overview_pie_hover_pos;
                    let selected_key = self.vm.view.overview_pie_selected;
                    let size_base = self.vm.prefs.size_base;
                    let font_scale = self.vm.prefs.ui_scale.factor();
                    let reconciled = self.overview_pie_panel.update(cx, |panel, cx| {
                        panel.sync_from_overview(
                            pie_breakdown,
                            hovered,
                            hover_pos,
                            selected_key,
                            size_base,
                            font_scale,
                            pal,
                            (est_pie_w, est_pie_h),
                            cx,
                        )
                    });
                    if let Some((next_hovered, next_hover_pos)) = reconciled {
                        self.vm.view.overview_pie_hovered = next_hovered;
                        self.vm.view.overview_pie_hover_pos = next_hover_pos;
                    }
                }
                render_overview_page(
                    &self.vm,
                    breakdown.as_ref(),
                    pal,
                    &self.icon_cache,
                    &self.live_waveform_panel,
                    &self.overview_pie_panel,
                    self.overview_edit_bounds.clone(),
                    OverviewScrollHandles {
                        root: &self.overview_scroll,
                        ranking: &self.overview_ranking_scroll,
                        physical: &self.overview_physical_scroll,
                        virtual_iface: &self.overview_virtual_scroll,
                    },
                    SharedCalendarRange {
                        calendar: &self.overview_calendar,
                        committed_from_day: ov_from,
                        committed_to_day: ov_to,
                        open: self.vm.view.overview_calendar_open,
                        week_start: self.vm.prefs.week_start,
                    },
                    cx,
                    ov_handlers,
                )
                .into_any_element()
            }
            NavTab::Apps => {
                let handlers = AppsPageHandlers {
                    on_segment: Rc::new(|this: &mut Self, seg, _, cx| {
                        this.vm.query.apps_segment = seg;
                        this.vm.view.apps_frozen_order.clear();
                        this.request_apps_if_live();
                        this.sync_apps_table(cx);
                        cx.notify();
                    }),
                    on_period: Rc::new(|this: &mut Self, p, window, cx| {
                        this.vm.query.apps_period = DateSelection::Preset(p);
                        this.vm.view.apps_calendar_open = false;
                        this.vm.view.apps_frozen_order.clear();
                        if let Some(today) = current_service_today_day(&this.vm) {
                            let (lo, hi) = this.vm.query.apps_period.resolve_days(today);
                            Self::sync_calendar_entity(&this.apps_calendar, lo, hi, window, cx);
                        }
                        if this.vm.data.mode == BackendMode::LiveService {
                            this.request_apps_if_live();
                        } else {
                            this.vm.data.refresh_all(&this.vm.query);
                        }
                        this.sync_apps_table(cx);
                        this.sync_open_detail_hosts();
                        cx.notify();
                    }),
                    on_calendar_open_change: Rc::new(|this: &mut Self, open, window, cx| {
                        this.vm.view.apps_calendar_open = open;
                        let today = current_service_today_day(&this.vm)
                            .unwrap_or(this.vm.query.history_to_day);
                        let (lo, hi) = this.vm.query.apps_period.resolve_days(today);
                        Self::sync_calendar_entity(&this.apps_calendar, lo, hi, window, cx);
                        cx.notify();
                    }),
                    on_apply_calendar_range: Rc::new(|this: &mut Self, lo, hi, window, cx| {
                        this.vm.query.apps_period = DateSelection::custom(lo, hi);
                        this.vm.view.apps_calendar_open = false;
                        this.vm.view.apps_frozen_order.clear();
                        Self::sync_calendar_entity(&this.apps_calendar, lo, hi, window, cx);
                        if this.vm.data.mode == BackendMode::LiveService {
                            this.request_apps_if_live();
                        } else {
                            this.vm.data.refresh_all(&this.vm.query);
                        }
                        this.sync_apps_table(cx);
                        this.sync_open_detail_hosts();
                        cx.notify();
                    }),
                    on_toggle_column: Rc::new(|this: &mut Self, key: &'static str, _, cx| {
                        this.toggle_apps_column(key, cx);
                    }),
                    on_toggle_grouping: Rc::new(|this: &mut Self, _, cx| {
                        this.vm.query.apps_grouping = match this.vm.query.apps_grouping {
                            AppGrouping::App => AppGrouping::Process,
                            AppGrouping::Process => AppGrouping::App,
                        };
                        this.vm.view.apps_selection.clear();
                        this.vm.view.apps_frozen_order.clear();
                        if this.vm.data.mode == BackendMode::LiveService {
                            this.request_apps_if_live();
                        } else {
                            this.vm.data.refresh_all(&this.vm.query);
                        }
                        this.sync_apps_table(cx);
                        cx.notify();
                    }),
                    on_table_hover: Rc::new(|this: &mut Self, hovered, _, cx| {
                        this.vm.view.apps_table_hovered = hovered;
                        if hovered {
                            this.capture_frozen_order_if_needed(cx);
                        } else if !this.vm.view.is_apps_reorder_deferred() {
                            this.vm.view.apps_frozen_order.clear();
                            this.sync_apps_table(cx);
                        }
                        cx.notify();
                    }),
                    on_toggle_rule_filter: Rc::new(|this: &mut Self, tag: &'static str, _, cx| {
                        if !this.vm.query.apps_rule_filters.remove(tag) {
                            this.vm.query.apps_rule_filters.insert(tag);
                        }
                        this.request_apps_if_live();
                        this.sync_apps_table(cx);
                        cx.notify();
                    }),
                    on_toggle_kind_filter: Rc::new(|this: &mut Self, kind: AppKind, _, cx| {
                        if let Some(pos) = this
                            .vm
                            .query
                            .apps_kind_filters
                            .iter()
                            .position(|k| *k == kind)
                        {
                            this.vm.query.apps_kind_filters.remove(pos);
                        } else {
                            this.vm.query.apps_kind_filters.push(kind);
                        }
                        this.request_apps_if_live();
                        this.sync_apps_table(cx);
                        cx.notify();
                    }),
                    on_clear_kind_filters: Rc::new(|this: &mut Self, _, cx| {
                        if !this.vm.query.apps_kind_filters.is_empty() {
                            this.vm.query.apps_kind_filters.clear();
                            this.request_apps_if_live();
                            this.sync_apps_table(cx);
                            cx.notify();
                        }
                    }),
                    on_toggle_running_only: Rc::new(|this: &mut Self, _, cx| {
                        this.vm.query.apps_running_only = !this.vm.query.apps_running_only;
                        this.request_apps_if_live();
                        this.sync_apps_table(cx);
                        cx.notify();
                    }),
                    on_toggle_has_conns_only: Rc::new(|this: &mut Self, _, cx| {
                        this.vm.query.apps_has_conns_only = !this.vm.query.apps_has_conns_only;
                        this.request_apps_if_live();
                        this.sync_apps_table(cx);
                        cx.notify();
                    }),
                    on_clear_filters: Rc::new(|this: &mut Self, _, cx| {
                        this.vm.query.apps_rule_filters.clear();
                        this.vm.query.apps_kind_filters.clear();
                        this.vm.query.apps_running_only = false;
                        this.vm.query.apps_has_conns_only = false;
                        this.request_apps_if_live();
                        this.sync_apps_table(cx);
                        cx.notify();
                    }),
                    on_open_selected_detail: Rc::new(|this: &mut Self, app_id, _, cx| {
                        let ctx = make_detail_source_ctx(
                            this.vm.query.apps_period,
                            this.vm.data.history_timezone.as_ref(),
                            this.vm.data.now_ms,
                            this.vm.data.mode == BackendMode::LiveService,
                            "全部可用网络",
                        );
                        this.vm
                            .view
                            .detail
                            .open_explicit(DetailTarget::App { app_id }, ctx);
                        this.request_detail_hosts(app_id);
                        cx.notify();
                    }),
                    on_open_selected_connections: Rc::new(|this: &mut Self, app_id, _, cx| {
                        this.push_quick_return("应用");
                        this.vm.query.connections_app_filter = Some(app_id);
                        this.switch_tab_internal(NavTab::Connections, true, cx);
                    }),
                    on_table_width_changed: Rc::new(|this: &mut Self, _width, cx| {
                        if this.vm.view.apps_columns_user_resized
                            || this.vm.view.apps_context_menu_open
                        {
                            return;
                        }
                        // Preserve any synchronous sort click recorded on the delegate before
                        // `on_sort_changed`'s deferred callback updates `vm.query`.
                        let (del_sort_field, del_sort_desc) = {
                            let d = this.apps_table.read(cx).delegate();
                            (d.sort_field, d.sort_desc)
                        };
                        if del_sort_field != this.vm.query.apps_sort_field
                            || del_sort_desc != this.vm.query.apps_sort_desc
                        {
                            this.vm.query.apps_sort_field = del_sort_field;
                            this.vm.query.apps_sort_desc = del_sort_desc;
                        }
                        this.sync_apps_table_with_columns(cx);
                    }),
                    on_copied: Rc::new(|this: &mut Self, msg, cx| {
                        this.vm.view.status_toast = Some(msg);
                        cx.notify();
                    }),
                };
                let apps_today = current_service_today_day(&self.vm)
                    .unwrap_or(self.vm.query.history_to_day);
                let (apps_from, apps_to) = self.vm.query.apps_period.resolve_days(apps_today);
                render_apps_page(
                    &self.vm,
                    pal,
                    &self.apps_search_input,
                    SharedCalendarRange {
                        calendar: &self.apps_calendar,
                        committed_from_day: apps_from,
                        committed_to_day: apps_to,
                        open: self.vm.view.apps_calendar_open,
                        week_start: self.vm.prefs.week_start,
                    },
                    &self.apps_table,
                    self.apps_table_width.clone(),
                    cx,
                    handlers,
                )
                .into_any_element()
            }
            NavTab::History => {
                let handlers = HistoryHandlers {
                    on_view: Rc::new(|this: &mut Self, view, _, cx| {
                        this.scroll_history_to_section(view, cx);
                        if this.vm.data.mode == BackendMode::LiveService
                            && !this.vm.data.history_section_loading.contains(&view)
                            && !this.section_has_matching_snapshot(view)
                        {
                            this.request_history_for_section(view, true);
                        }
                        cx.notify();
                    }),
                    on_scroll_sync: Rc::new(|this: &mut Self, window, cx| {
                        this.sync_history_scroll_anchor(cx);
                        let weak = cx.entity().downgrade();
                        window.defer(cx, move |_, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.sync_history_scroll_anchor(cx);
                            });
                        });
                    }),
                    on_direction: Rc::new(|this: &mut Self, dir, _, cx| {
                        this.vm.query.history_direction = dir;
                        this.request_history_if_live();
                        cx.notify();
                    }),
                    on_scope: Rc::new(|this: &mut Self, scope, _, cx| {
                        this.vm.query.history_scope = scope;
                        if matches!(scope, Scope::Physical | Scope::Virtual) {
                            this.vm.query.history_drill_app_id = None;
                        }
                        this.request_history_if_live();
                        cx.notify();
                    }),
                    on_source: Rc::new(|this: &mut Self, src, _, cx| {
                        this.vm.query.history_source = src;
                        this.request_history_if_live();
                        cx.notify();
                    }),
                    on_calendar_open_change: Rc::new(|this: &mut Self, open, window, cx| {
                        this.vm.view.history_calendar_open = open;
                        Self::sync_calendar_entity(
                            &this.history_calendar,
                            this.vm.query.history_from_day,
                            this.vm.query.history_to_day,
                            window,
                            cx,
                        );
                        cx.notify();
                    }),
                    on_apply_calendar_range: Rc::new(|this: &mut Self, lo, hi, window, cx| {
                        this.vm.query.history_from_day = lo;
                        this.vm.query.history_to_day = hi;
                        this.vm.view.history_calendar_selected = this.vm.view.history_calendar_selected
                            .filter(|day| (lo..=hi).contains(day));
                        this.vm.view.history_calendar_hovered = None;
                        this.vm.query.history_range_user_edited = true;
                        this.vm.query.history_exact_hours = None;
                        this.vm.query.history_exact_interval = None;
                        this.vm.view.history_exact_hours_error = None;
                        this.vm.view.history_calendar_open = false;
                        Self::sync_calendar_entity(&this.history_calendar, lo, hi, window, cx);
                        this.request_history_if_live();
                        cx.notify();
                    }),
                    on_apply_custom_exact_hours: Rc::new(|this: &mut Self, _, cx| {
                        let from_raw = this.hist_exact_from_input.read(cx).value().to_string();
                        let to_raw = this.hist_exact_to_input.read(cx).value().to_string();
                        match parse_and_validate_exact_hours(
                            this.vm.query.history_from_day,
                            this.vm.query.history_to_day,
                            &from_raw,
                            &to_raw,
                        ) {
                            Ok((ef, et)) => {
                                if let Some(tz) = this.vm.data.history_timezone.as_ref() {
                                    if let Err(tz_err) = tz.date_range_to_utc(
                                        this.vm.query.history_from_day,
                                        this.vm.query.history_to_day,
                                        Some((ef, et)),
                                        None,
                                    ) {
                                        this.vm.view.history_exact_hours_error = Some(tz_err);
                                        cx.notify();
                                        return;
                                    }
                                }
                                this.vm.query.history_exact_hours = Some((ef, et));
                                this.vm.query.history_exact_interval = None;
                                this.vm.view.history_exact_hours_error = None;
                                this.request_history_if_live();
                            }
                            Err(err) => {
                                this.vm.view.history_exact_hours_error = Some(err);
                            }
                        }
                        cx.notify();
                    }),
                    on_clear_exact_hours: Rc::new(|this: &mut Self, window, cx| {
                        this.vm.query.history_exact_hours = None;
                        this.vm.query.history_exact_interval = None;
                        this.vm.view.history_exact_hours_error = None;
                        this.hist_exact_from_input
                            .update(cx, |inp, cx| inp.set_value("", window, cx));
                        this.hist_exact_to_input
                            .update(cx, |inp, cx| inp.set_value("", window, cx));
                        this.request_history_if_live();
                        cx.notify();
                    }),
                    on_daily_hours: Rc::new(|this: &mut Self, dh, window, cx| {
                        this.vm.query.history_daily_hours = dh;
                        this.vm.view.history_daily_hours_error = None;
                        let (fs, ts) = match dh {
                            Some((f, t)) => (format!("{f:02}"), format!("{t:02}")),
                            None => (String::new(), String::new()),
                        };
                        this.hist_daily_from_input
                            .update(cx, |inp, cx| inp.set_value(fs, window, cx));
                        this.hist_daily_to_input
                            .update(cx, |inp, cx| inp.set_value(ts, window, cx));
                        this.request_history_if_live();
                        cx.notify();
                    }),
                    on_apply_custom_daily_hours: Rc::new(|this: &mut Self, _, cx| {
                        let from_raw = this.hist_daily_from_input.read(cx).value().to_string();
                        let to_raw = this.hist_daily_to_input.read(cx).value().to_string();
                        match parse_and_validate_daily_hours(&from_raw, &to_raw) {
                            Ok((df, dt)) => {
                                this.vm.query.history_daily_hours = Some((df, dt));
                                this.vm.view.history_daily_hours_error = None;
                                this.request_history_if_live();
                            }
                            Err(err) => {
                                this.vm.view.history_daily_hours_error = Some(err);
                            }
                        }
                        cx.notify();
                    }),
                    on_granularity: Rc::new(|this: &mut Self, gran, _, cx| {
                        if this.vm.query.history_granularity == gran { return; }
                        this.vm.query.history_granularity = gran;
                        this.vm.view.history_trend_hovered = None;
                        this.history_trend_scroll.set_offset(point(px(0.), px(0.)));
                        this.refresh_history_section(HistoryView::Trend);
                        cx.notify();
                    }),
                    on_toggle_trend_line: Rc::new(|this: &mut Self, line, _, cx| {
                        this.vm.query.history_trend_line = line;
                        this.vm.view.history_trend_hovered = None;
                        cx.notify();
                    }),
                    on_hover_trend_bucket: Rc::new(|this: &mut Self, hovered, _, cx| {
                        if this.vm.view.history_trend_hovered != hovered {
                            this.vm.view.history_trend_hovered = hovered;
                            cx.notify();
                        }
                    }),
                    on_hover_calendar_day: Rc::new(|this: &mut Self, hovered, _, cx| {
                        if this.vm.view.history_calendar_hovered != hovered {
                            this.vm.view.history_calendar_hovered = hovered;
                            cx.notify();
                        }
                    }),
                    on_select_calendar_day: Rc::new(|this: &mut Self, day, _, cx| {
                        if this.vm.view.history_calendar_selected != Some(day) {
                            this.vm.view.history_calendar_selected = Some(day);
                            cx.notify();
                        }
                    }),
                    on_breakdown_limit: Rc::new(|this: &mut Self, lim, _, cx| {
                        this.vm.query.history_breakdown_limit = lim;
                        this.refresh_history_section(HistoryView::Breakdown);
                        cx.notify();
                    }),
                    on_breakdown_sort: Rc::new(|this: &mut Self, dir, _, cx| {
                        this.vm.query.history_breakdown_sort = dir;
                        this.refresh_history_section(HistoryView::Breakdown);
                        cx.notify();
                    }),
                    on_table_group_by: Rc::new(|this: &mut Self, gb, _, cx| {
                        this.vm.query.history_view = HistoryView::Table;
                        this.vm.query.history_table_group_by = gb;
                        this.refresh_history_section(HistoryView::Table);
                        cx.notify();
                    }),
                    on_table_sort: Rc::new(|this: &mut Self, field, _, cx| {
                        this.vm.query.history_view = HistoryView::Table;
                        if this.vm.query.history_table_sort_field == field {
                            this.vm.query.history_table_sort_desc =
                                !this.vm.query.history_table_sort_desc;
                        } else {
                            this.vm.query.history_table_sort_field = field;
                            this.vm.query.history_table_sort_desc = field != SortField::Name;
                        }
                        this.refresh_history_section(HistoryView::Table);
                        cx.notify();
                    }),
                    on_toggle_network: Rc::new(|this: &mut Self, net_id, _, cx| {
                        this.toggle_history_network(net_id);
                        cx.notify();
                    }),
                    on_select_all_networks: Rc::new(|this: &mut Self, _, cx| {
                        this.select_all_history_networks();
                        cx.notify();
                    }),
                    on_clear_networks: Rc::new(|this: &mut Self, _, cx| {
                        this.clear_history_networks();
                        cx.notify();
                    }),
                    on_drill_bucket: Rc::new(|this: &mut Self, bucket_key, window, cx| {
                        let snap = this.capture_history_snapshot();
                        this.vm.view.history_drill_stack.push(snap);
                        this.vm.view.history_exact_hours_error = None;
                        this.vm.view.history_trend_hovered = None;
                        this.vm.query.history_range_user_edited = true;
                        match bucket_key {
                            HistoryBucketKey::Month {
                                start_day, end_day, ..
                            }
                            | HistoryBucketKey::Week { start_day, end_day } => {
                                this.vm.query.history_from_day = start_day;
                                this.vm.query.history_to_day = end_day;
                                this.vm.query.history_exact_hours = None;
                                this.vm.query.history_exact_interval = None;
                                this.vm.query.history_granularity = Granularity::Day;
                                Self::sync_calendar_entity(
                                    &this.history_calendar,
                                    start_day,
                                    end_day,
                                    window,
                                    cx,
                                );
                                this.hist_exact_from_input
                                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                                this.hist_exact_to_input
                                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                                this.scroll_history_to_section(HistoryView::Trend, cx);
                            }
                            HistoryBucketKey::Day { day } => {
                                this.vm.query.history_from_day = day;
                                this.vm.query.history_to_day = day;
                                this.vm.query.history_exact_hours = None;
                                this.vm.query.history_exact_interval = None;
                                this.vm.query.history_granularity = Granularity::Hour;
                                Self::sync_calendar_entity(
                                    &this.history_calendar,
                                    day,
                                    day,
                                    window,
                                    cx,
                                );
                                this.hist_exact_from_input
                                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                                this.hist_exact_to_input
                                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                                this.scroll_history_to_section(HistoryView::Trend, cx);
                            }
                            HistoryBucketKey::Hour {
                                day,
                                hour,
                                utc_interval,
                            } => {
                                let next_h = (hour + 1).min(24);
                                this.vm.query.history_from_day = day;
                                this.vm.query.history_to_day = day;
                                this.vm.query.history_exact_hours = Some((hour, next_h));
                                this.vm.query.history_exact_interval = utc_interval;
                                Self::sync_calendar_entity(
                                    &this.history_calendar,
                                    day,
                                    day,
                                    window,
                                    cx,
                                );
                                this.hist_exact_from_input.update(cx, |inp, cx| {
                                    inp.set_value(format!("{hour:02}"), window, cx);
                                });
                                this.hist_exact_to_input.update(cx, |inp, cx| {
                                    inp.set_value(format!("{next_h:02}"), window, cx);
                                });
                                this.scroll_history_to_section(HistoryView::Breakdown, cx);
                            }
                        }
                        this.request_history_if_live();
                        cx.notify();
                    }),
                    on_drill_day: Rc::new(|this: &mut Self, day_code, window, cx| {
                        this.vm.view.history_calendar_hovered = None;
                        this.vm.view.history_calendar_selected = Some(day_code);
                        let mut snap = this.capture_history_snapshot();
                        // The top of the viewport can still belong to the preceding section.
                        snap.view = HistoryView::Calendar;
                        this.vm.view.history_drill_stack.push(snap);
                        this.vm.query.history_from_day = day_code;
                        this.vm.query.history_to_day = day_code;
                        this.vm.query.history_range_user_edited = true;
                        this.vm.query.history_exact_hours = None;
                        this.vm.query.history_exact_interval = None;
                        this.vm.view.history_exact_hours_error = None;
                        this.vm.query.history_granularity = Granularity::Hour;
                        Self::sync_calendar_entity(
                            &this.history_calendar,
                            day_code,
                            day_code,
                            window,
                            cx,
                        );
                        this.hist_exact_from_input
                            .update(cx, |inp, cx| inp.set_value("", window, cx));
                        this.hist_exact_to_input
                            .update(cx, |inp, cx| inp.set_value("", window, cx));
                        this.scroll_history_to_section(HistoryView::Trend, cx);
                        this.request_history_if_live();
                        cx.notify();
                    }),
                    on_drill_app: Rc::new(|this: &mut Self, app_id, section, _, cx| {
                        if this.vm.query.history_drill_app_id == Some(app_id) { return; }
                        let mut snap = this.capture_history_snapshot();
                        snap.view = section;
                        this.vm.view.history_drill_stack.push(snap);
                        this.vm.query.history_drill_app_id = Some(app_id);
                        this.scroll_history_to_section(HistoryView::Trend, cx);
                        this.request_history_if_live();
                        cx.notify();
                    }),
                    on_pop_drill: Rc::new(|this: &mut Self, window, cx| {
                        if let Some(prev) = this.vm.view.history_drill_stack.pop() {
                            this.restore_history_snapshot(prev, window, cx);
                            this.request_history_if_live();
                        }
                        cx.notify();
                    }),
                    on_clear_filters: Rc::new(|this: &mut Self, window, cx| {
                        this.vm.view.history_drill_stack.clear();
                        this.history_tracker.borrow_mut().restore_levels = None;
                        this.history_tracker.borrow_mut().treemap_levels.clear();
                        this.vm.query.history_drill_app_id = None;
                        this.vm.query.history_exact_hours = None;
                        this.vm.query.history_exact_interval = None;
                        this.vm.query.history_daily_hours = None;
                        this.vm.view.history_exact_hours_error = None;
                        this.vm.view.history_daily_hours_error = None;
                        this.vm.query.history_direction = Direction::Total;
                        this.vm.query.history_source = DataSource::Captured;
                        let scope = this.vm.query.history_scope;
                        this.vm
                            .query
                            .history_nets_by_scope
                            .insert(scope, NetworkSelection::AllEligible {});
                        this.hist_exact_from_input
                            .update(cx, |inp, cx| inp.set_value("", window, cx));
                        this.hist_exact_to_input
                            .update(cx, |inp, cx| inp.set_value("", window, cx));
                        this.hist_daily_from_input
                            .update(cx, |inp, cx| inp.set_value("", window, cx));
                        this.hist_daily_to_input
                            .update(cx, |inp, cx| inp.set_value("", window, cx));
                        this.request_history_if_live();
                        cx.notify();
                    }),
                    on_export_csv: Rc::new(|this: &mut Self, _, cx| {
                        this.start_history_csv_export(cx);
                    }),
                };
                render_history_page(
                    &self.vm,
                    pal,
                    SharedCalendarRange {
                        calendar: &self.history_calendar,
                        committed_from_day: self.vm.query.history_from_day,
                        committed_to_day: self.vm.query.history_to_day,
                        open: self.vm.view.history_calendar_open,
                        week_start: self.vm.prefs.week_start,
                    },
                    HistoryTimeInputs {
                        exact_from: &self.hist_exact_from_input,
                        exact_to: &self.hist_exact_to_input,
                        daily_from: &self.hist_daily_from_input,
                        daily_to: &self.hist_daily_to_input,
                    },
                    &self.history_scroll,
                    &self.history_trend_scroll,
                    &self.history_tracker,
                    self.history_trend_bounds.clone(),
                    cx,
                    handlers,
                )
                .into_any_element()
            }
            NavTab::Connections => {
                let handlers = ConnectionsHandlers {
                    on_subtab: Rc::new(|this: &mut Self, sub, _, cx| {
                        this.vm.query.connections_subtab = sub;
                        if sub != ConnectionsSubTab::Active {
                            this.clear_connection_route_trace(true);
                        }
                        this.request_connections_current_subtab();
                        this.sync_connections_tables_with_columns(cx);
                        cx.notify();
                    }),
                    on_toggle_pause: Rc::new(|this: &mut Self, _, cx| {
                        this.vm.query.connections_paused = !this.vm.query.connections_paused;
                        if !this.vm.query.connections_paused {
                            this.request_connections_current_subtab();
                        }
                        cx.notify();
                    }),
                    on_transport: Rc::new(|this: &mut Self, t: Option<Transport>, _, cx| {
                        this.vm.query.connections_transport = t;
                        this.request_connections_current_subtab();
                        this.sync_connections_tables(cx);
                        cx.notify();
                    }),
                    on_state_filter: Rc::new(|this: &mut Self, st, _, cx| {
                        this.vm.query.connections_state_filter = st;
                        this.sync_connections_tables(cx);
                        cx.notify();
                    }),
                    on_hosts_period: Rc::new(|this: &mut Self, p, window, cx| {
                        this.vm.query.hosts_period = DateSelection::Preset(p);
                        this.vm.view.hosts_calendar_open = false;
                        if let Some(today) = current_service_today_day(&this.vm) {
                            let (lo, hi) = this.vm.query.hosts_period.resolve_days(today);
                            Self::sync_calendar_entity(&this.hosts_calendar, lo, hi, window, cx);
                        }
                        this.request_connections_current_subtab();
                        this.sync_connections_tables(cx);
                        cx.notify();
                    }),
                    on_hosts_calendar_open_change: Rc::new(|this: &mut Self, open, window, cx| {
                        this.vm.view.hosts_calendar_open = open;
                        let today = current_service_today_day(&this.vm)
                            .unwrap_or(this.vm.query.history_to_day);
                        let (lo, hi) = this.vm.query.hosts_period.resolve_days(today);
                        Self::sync_calendar_entity(&this.hosts_calendar, lo, hi, window, cx);
                        cx.notify();
                    }),
                    on_hosts_apply_calendar_range: Rc::new(|this: &mut Self, lo, hi, window, cx| {
                        this.vm.query.hosts_period = DateSelection::custom(lo, hi);
                        this.vm.view.hosts_calendar_open = false;
                        Self::sync_calendar_entity(&this.hosts_calendar, lo, hi, window, cx);
                        this.request_connections_current_subtab();
                        this.sync_connections_tables(cx);
                        cx.notify();
                    }),
                    on_hosts_grouping: Rc::new(|this: &mut Self, g, _, cx| {
                        this.vm.query.hosts_grouping = g;
                        this.request_connections_current_subtab();
                        this.sync_connections_tables(cx);
                        cx.notify();
                    }),
                    on_clear_app_filter: Rc::new(|this: &mut Self, _, cx| {
                        this.vm.query.connections_app_filter = None;
                        this.request_connections_current_subtab();
                        this.sync_connections_tables(cx);
                        cx.notify();
                    }),
                    on_toggle_column: Rc::new(|this: &mut Self, sub, key, _, cx| {
                        match sub {
                            ConnectionsSubTab::Active => {
                                let vis = !this
                                    .vm
                                    .prefs
                                    .conn_active_layout
                                    .is_visible_with_pinned(key, "app");
                                this.vm
                                    .prefs
                                    .conn_active_layout
                                    .set_visible_with_pinned(key, vis, "app");
                            }
                            ConnectionsSubTab::Hosts => {
                                let vis = !this
                                    .vm
                                    .prefs
                                    .conn_hosts_layout
                                    .is_visible_with_pinned(key, "host");
                                this.vm
                                    .prefs
                                    .conn_hosts_layout
                                    .set_visible_with_pinned(key, vis, "host");
                            }
                        }
                        this.save_preferences();
                        this.sync_connections_tables_with_columns(cx);
                        cx.notify();
                    }),
                    on_refresh_now: Rc::new(|this: &mut Self, _, cx| {
                        this.request_connections_current_subtab();
                        this.sync_connections_tables(cx);
                        cx.notify();
                    }),
                    on_open_row_detail: Rc::new(|this: &mut Self, aid, proc_opt, _, cx| {
                        let target = match proc_opt {
                            Some(pk) => DetailTarget::Process {
                                app_id: aid,
                                pid: pk.pid,
                                start_time_utc: pk.start_time_utc,
                            },
                            None => DetailTarget::App { app_id: aid },
                        };
                        let ctx = make_detail_source_ctx(
                            DateSelection::Preset(PeriodPreset::Today),
                            this.vm.data.history_timezone.as_ref(),
                            this.vm.data.now_ms,
                            this.vm.data.mode == BackendMode::LiveService,
                            "实时连接",
                        );
                        this.vm.view.detail.open_explicit(target, ctx);
                        this.request_detail_hosts(aid);
                        cx.notify();
                    }),
                    on_table_width_changed: Rc::new(|this: &mut Self, w, cx| {
                        this.conn_table_width.set(w);
                        this.sync_connections_tables_with_columns(cx);
                    }),
                    on_trace_selected: Rc::new(|this: &mut Self, _, cx| {
                        this.trigger_selected_connection_route_trace(cx);
                    }),
                    on_retry_trace: Rc::new(|this: &mut Self, _, cx| {
                        this.trigger_selected_connection_route_trace(cx);
                    }),
                    on_close_trace: Rc::new(|this: &mut Self, _, cx| {
                        this.clear_connection_route_trace(true);
                        cx.notify();
                    }),
                    on_toggle_core_config: Rc::new(|this: &mut Self, _, cx| {
                        this.cancel_pending_proxy_controller_config_op();
                        this.vm.view.conn_route_trace.core_config_open =
                            !this.vm.view.conn_route_trace.core_config_open;
                        this.vm.view.conn_route_trace.core_config_error = None;
                        cx.notify();
                    }),
                    on_detect_core_config: Rc::new(|this: &mut Self, _, cx| {
                        if this.vm.view.conn_route_trace.core_detecting {
                            return;
                        }
                        let op_ctx = this.begin_proxy_controller_config_op();
                        let bg = cx.background_executor().clone();
                        let task = cx.spawn(async move |weak, cx| {
                            let found = bg
                                .spawn(async move { proxy_trace::detect_flclash_controller() })
                                .await;
                            let _ = weak.update(cx, |this, cx| {
                                this.commit_proxy_controller_config_op(
                                    &op_ctx,
                                    found,
                                    "已检测：本机已知位置".into(),
                                    "未发现已启用的控制接口，可从配置文件读取或手动输入地址/管道",
                                    cx,
                                );
                            });
                        });
                        this.proxy_detect_task = Some(task);
                        cx.notify();
                    }),
                    on_pick_core_config_file: Rc::new(|this: &mut Self, window, cx| {
                        if this.vm.view.conn_route_trace.core_detecting {
                            return;
                        }
                        let prompt_rx = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
                            files: true,
                            directories: false,
                            multiple: false,
                            prompt: Some("选择 Mihomo / Clash YAML 或 sing-box JSON 运行配置".into()),
                        });
                        let op_ctx = this.begin_proxy_controller_config_op();
                        let bg = cx.background_executor().clone();
                        let task = cx.spawn_in(window, async move |weak, cx| {
                            let picked = prompt_rx.await.ok().and_then(|r| r.ok()).flatten();
                            let Some(path) = picked.and_then(|mut v| v.pop()) else {
                                let _ = weak.update(cx, |this, cx| {
                                    if this.vm.view.conn_route_trace.core_config_op_gen
                                        == op_ctx.op_gen
                                    {
                                        this.vm.view.conn_route_trace.core_detecting = false;
                                        cx.notify();
                                    }
                                });
                                return;
                            };
                            let still_valid = weak
                                .update(cx, |this, _| this.is_proxy_config_op_valid(&op_ctx))
                                .unwrap_or(false);
                            if !still_valid {
                                return;
                            }
                            let file_lbl = path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| "配置文件".into());
                            let found = bg
                                .spawn(async move {
                                    proxy_trace::detect_controller_from_config(&path)
                                })
                                .await;
                            let _ = weak.update(cx, |this, cx| {
                                this.commit_proxy_controller_config_op(
                                    &op_ctx,
                                    found,
                                    format!("已读取：{file_lbl}"),
                                    "文件中没有可用的本机 Clash 控制器",
                                    cx,
                                );
                            });
                        });
                        this.proxy_detect_task = Some(task);
                        cx.notify();
                    }),
                    on_apply_core_config: Rc::new(|this: &mut Self, _, cx| {
                        this.cancel_pending_proxy_controller_config_op();
                        let raw_addr = this
                            .proxy_trace_addr_input
                            .read(cx)
                            .value()
                            .trim()
                            .to_string();
                        let raw_secret = this.proxy_trace_secret_input.read(cx).value().to_string();
                        let secret = (!raw_secret.is_empty()).then_some(raw_secret);
                        let parsed = if raw_addr
                            .get(..9)
                            .is_some_and(|p| p.eq_ignore_ascii_case(r"\\.\pipe\"))
                        {
                            proxy_trace::ControllerEndpoint::from_named_pipe(
                                raw_addr.clone(),
                                secret,
                            )
                            .map(|ep| (ep, raw_addr.clone()))
                        } else {
                            match raw_addr.parse::<std::net::SocketAddr>() {
                                Ok(sa) => proxy_trace::ControllerEndpoint::new(sa, secret)
                                    .map(|ep| (ep, sa.to_string())),
                                Err(_) => Err(proxy_trace::ControllerConfigError::InvalidAddress),
                            }
                        };
                        match parsed {
                            Ok((ep, display_addr)) => {
                                this.proxy_trace_endpoint = Some(ep);
                                this.vm.view.conn_route_trace.core_configured_addr =
                                    Some(display_addr);
                                this.vm.view.conn_route_trace.core_config_error = None;
                                this.vm.view.conn_route_trace.core_config_open = false;
                                this.trigger_selected_connection_route_trace(cx);
                            }
                            Err(proxy_trace::ControllerConfigError::InvalidAddress) => {
                                this.vm.view.conn_route_trace.core_config_error = Some(
                                    r"仅允许本机数值回环地址（如 127.0.0.1:9090）或本地命名管道（\\.\pipe\...）"
                                        .into(),
                                );
                                cx.notify();
                            }
                            Err(proxy_trace::ControllerConfigError::InvalidSecret) => {
                                this.vm.view.conn_route_trace.core_config_error =
                                    Some("密钥含非法字符或首尾空白".into());
                                cx.notify();
                            }
                        }
                    }),
                    on_clear_core_config: Rc::new(|this: &mut Self, window, cx| {
                        this.cancel_pending_proxy_controller_config_op();
                        if let Some(cancel) = this.proxy_trace_cancel.take() {
                            cancel.cancel();
                        }
                        this.proxy_trace_task = None;
                        this.proxy_trace_endpoint = None;
                        this.vm.view.conn_route_trace.core_configured_addr = None;
                        this.vm.view.conn_route_trace.core_result = None;
                        this.vm.view.conn_route_trace.core_loading = false;
                        this.vm.view.conn_route_trace.core_config_error = None;
                        this.proxy_trace_secret_input
                            .update(cx, |inp, cx| inp.set_value("", window, cx));
                        cx.notify();
                    }),
                };
                let hosts_today = current_service_today_day(&self.vm)
                    .unwrap_or(self.vm.query.history_to_day);
                let (hosts_from, hosts_to) = self.vm.query.hosts_period.resolve_days(hosts_today);
                render_connections_page(
                    &self.vm,
                    pal,
                    &self.conn_search_input,
                    &self.proxy_trace_addr_input,
                    &self.proxy_trace_secret_input,
                    SharedCalendarRange {
                        calendar: &self.hosts_calendar,
                        committed_from_day: hosts_from,
                        committed_to_day: hosts_to,
                        open: self.vm.view.hosts_calendar_open,
                        week_start: self.vm.prefs.week_start,
                    },
                    &self.conn_active_table,
                    &self.conn_hosts_table,
                    self.conn_table_width.clone(),
                    cx,
                    handlers,
                )
                .into_any_element()
            }
            NavTab::Firewall => {
                let handlers = FirewallHandlers {
                    on_set_management: Rc::new(|this: &mut Self, enabled, window, cx| {
                        this.submit_set_firewall_management(enabled, window, cx);
                    }),
                    on_toggle_rule: Rc::new(|this: &mut Self, id, enabled, window, cx| {
                        this.submit_set_firewall_enabled(id, enabled, window, cx);
                    }),
                    on_new_rule: Rc::new(|this: &mut Self, window, cx| {
                        let pal = this.current_palette();
                        let weak = cx.entity().downgrade();
                        open_firewall_rule_dialog(
                            weak,
                            &this.vm.data.apps,
                            None,
                            None,
                            pal,
                            window,
                            cx,
                        );
                    }),
                    on_edit_rule: Rc::new(|this: &mut Self, row: FirewallRow, window, cx| {
                        let pal = this.current_palette();
                        let weak = cx.entity().downgrade();
                        open_firewall_rule_dialog(
                            weak,
                            &this.vm.data.apps,
                            Some(row),
                            None,
                            pal,
                            window,
                            cx,
                        );
                    }),
                    on_delete_rule: Rc::new(|this: &mut Self, id, name, window, cx| {
                        let pal = this.current_palette();
                        let weak = cx.entity().downgrade();
                        open_confirm_dialog(
                            "确认删除防火墙规则",
                            format!("即将从 NetFacet 防火墙规则组中永久删除规则「{name}」（不影响其他系统防火墙规则）。"),
                            "确认删除",
                            pal,
                            window,
                            cx,
                            move |win, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.submit_delete_firewall(id, win, cx);
                                });
                            },
                        );
                    }),
                    on_open_location: Rc::new(|this: &mut Self, path, _, cx| {
                        if let Err(err) = open_file_location(&path) {
                            this.vm.view.status_toast = Some(err);
                            cx.notify();
                        }
                    }),
                    on_disable_all: Rc::new(|this: &mut Self, window, cx| {
                        let pal = this.current_palette();
                        let weak = cx.entity().downgrade();
                        open_confirm_dialog(
                            "确认全部禁用防火墙规则",
                            "即将禁用 NetFacet 规则组中的所有规则（规则配置会保留，可随时重新启用）。",
                            "全部禁用",
                            pal,
                            window,
                            cx,
                            move |win, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.submit_disable_all_firewall(win, cx);
                                });
                            },
                        );
                    }),
                    on_delete_all: Rc::new(|this: &mut Self, window, cx| {
                        let pal = this.current_palette();
                        let weak = cx.entity().downgrade();
                        open_confirm_dialog(
                            "确认清空 NetFacet 规则组",
                            "此操作将永久删除 NetFacet 防火墙规则组中的全部规则（仅影响 NetFacet 规则组，绝不触碰其他 Windows 防火墙规则）。",
                            "确认清空",
                            pal,
                            window,
                            cx,
                            move |win, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.submit_delete_all_firewall(win, cx);
                                });
                            },
                        );
                    }),
                    on_refresh: Rc::new(|this: &mut Self, _, cx| {
                        this.request_firewall_if_live();
                        cx.notify();
                    }),
                };
                render_firewall_page(&self.vm, pal, cx, handlers).into_any_element()
            }
            NavTab::Devices => {
                let handlers = DevicesHandlers {
                    on_presence: Rc::new(|this: &mut Self, p: Option<DevicePresence>, _, cx| {
                        this.vm.query.devices_presence = p;
                        this.request_devices_if_live();
                        cx.notify();
                    }),
                    on_network: Rc::new(|this: &mut Self, nid, _, cx| {
                        this.vm.query.devices_network_id = nid;
                        this.vm.query.devices_scan_adapter_id = None;
                        this.vm.view.devices_scan_cidr_error = None;
                        this.request_devices_if_live();
                        cx.notify();
                    }),
                    on_select_scan_adapter: Rc::new(|this: &mut Self, adapter_id, _, cx| {
                        this.vm.query.devices_scan_adapter_id = Some(adapter_id);
                        this.vm.view.devices_scan_cidr_error = None;
                        cx.notify();
                    }),
                    on_sort: Rc::new(|this: &mut Self, field, _, cx| {
                        if this.vm.query.devices_sort_field == field {
                            this.vm.query.devices_sort_desc = !this.vm.query.devices_sort_desc;
                        } else {
                            this.vm.query.devices_sort_field = field;
                            this.vm.query.devices_sort_desc = field != SortField::Name;
                        }
                        cx.notify();
                    }),
                    on_toggle_view_mode: Rc::new(|this: &mut Self, _, cx| {
                        this.vm.query.devices_card_mode = !this.vm.query.devices_card_mode;
                        cx.notify();
                    }),
                    on_start_scan: Rc::new(|this: &mut Self, window, cx| {
                        this.submit_device_scan(window, cx);
                    }),
                    on_cancel_scan: Rc::new(|this: &mut Self, jid, window, cx| {
                        this.submit_cancel_job(jid, window, cx);
                    }),
                    on_select_device: Rc::new(|this: &mut Self, dev: DeviceRow, explicit, _, cx| {
                        let mac = dev
                            .addresses
                            .first()
                            .map(|a| a.mac.clone())
                            .unwrap_or_default();
                        let target = DetailTarget::Device {
                            device_id: dev.id,
                            mac,
                        };
                        let ctx = make_detail_source_ctx(
                            DateSelection::Preset(PeriodPreset::Today),
                            this.vm.data.history_timezone.as_ref(),
                            this.vm.data.now_ms,
                            this.vm.data.mode == BackendMode::LiveService,
                            "局域网设备",
                        );
                        if explicit {
                            this.vm.view.detail.open_explicit(target, ctx);
                            this.sync_open_detail_hosts();
                        } else {
                            this.vm.view.detail.on_list_select(
                                target,
                                ctx,
                                this.vm.prefs.open_detail_on_single_click,
                            );
                            if !this.vm.view.detail.locked {
                                this.sync_open_detail_hosts();
                            }
                        }
                        cx.notify();
                    }),
                    on_toggle_watch: Rc::new(|this: &mut Self, dev: DeviceRow, window, cx| {
                        this.submit_update_device(dev.id, dev.label, !dev.watched, window, cx);
                    }),
                    on_rename_device: Rc::new(|this: &mut Self, dev: DeviceRow, window, cx| {
                        let pal = this.current_palette();
                        let weak = cx.entity().downgrade();
                        open_device_rename_dialog(weak, dev, pal, window, cx);
                    }),
                    on_merge_device: Rc::new(|this: &mut Self, dev: DeviceRow, window, cx| {
                        let pal = this.current_palette();
                        let weak = cx.entity().downgrade();
                        let all = this.vm.data.devices.clone();
                        open_device_merge_dialog(weak, dev, all, pal, window, cx);
                    }),
                    on_remove_device: Rc::new(|this: &mut Self, dev: DeviceRow, window, cx| {
                        let pal = this.current_palette();
                        let weak = cx.entity().downgrade();
                        let id = dev.id;
                        open_confirm_dialog(
                            "确认删除设备记录",
                            format!("即将移除局域网设备记录「{}」。若设备重新上线，下次扫描会重新发现。", dev.label),
                            "确认删除",
                            pal,
                            window,
                            cx,
                            move |win, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.submit_remove_device(id, win, cx);
                                });
                            },
                        );
                    }),
                };
                render_devices_page(
                    &self.vm,
                    pal,
                    &self.dev_search_input,
                    &self.dev_scan_cidr_input,
                    cx,
                    handlers,
                )
                .into_any_element()
            }
            NavTab::Notifications => {
                let handlers = NotificationsHandlers {
                    on_unread_only: Rc::new(|this: &mut Self, unread_only, _, cx| {
                        this.vm.query.notifications_unread_only = unread_only;
                        this.request_notifications_if_live();
                        cx.notify();
                    }),
                    on_kind_filter: Rc::new(|this: &mut Self, k: Option<NotificationKind>, _, cx| {
                        this.vm.query.notifications_kind = k;
                        this.request_notifications_if_live();
                        cx.notify();
                    }),
                    on_mark_all_read: Rc::new(|this: &mut Self, window, cx| {
                        let sel = NotificationSelection::Matching {
                            kinds: this.vm.query.notifications_kind.into_iter().collect(),
                            before_ms: i64::MAX,
                        };
                        this.send_or_uac(
                            Request::NotificationsMarkRead {
                                selection: sel.clone(),
                                read: true,
                            },
                            PipeCommand::MarkNotificationsRead {
                                selection: sel,
                                read: true,
                            },
                            Some(window),
                            cx,
                        );
                    }),
                    on_dismiss_all: Rc::new(|this: &mut Self, window, cx| {
                        let pal = this.current_palette();
                        let weak = cx.entity().downgrade();
                        open_confirm_dialog(
                            "确认清空全部通知",
                            "此操作将清除当前全部通知记录，无法撤销。",
                            "清空通知",
                            pal,
                            window,
                            cx,
                            move |win, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    let sel = NotificationSelection::Matching {
                                        kinds: this.vm.query.notifications_kind.into_iter().collect(),
                                        before_ms: i64::MAX,
                                    };
                                    this.send_or_uac(
                                        Request::NotificationsDismiss {
                                            selection: sel.clone(),
                                        },
                                        PipeCommand::DismissNotifications { selection: sel },
                                        Some(win),
                                        cx,
                                    );
                                });
                            },
                        );
                    }),
                    on_toggle_read: Rc::new(|this: &mut Self, id, read, window, cx| {
                        let sel = NotificationSelection::Ids { ids: vec![id] };
                        this.send_or_uac(
                            Request::NotificationsMarkRead {
                                selection: sel.clone(),
                                read,
                            },
                            PipeCommand::MarkNotificationsRead {
                                selection: sel,
                                read,
                            },
                            Some(window),
                            cx,
                        );
                    }),
                    on_dismiss_one: Rc::new(|this: &mut Self, id, window, cx| {
                        let sel = NotificationSelection::Ids { ids: vec![id] };
                        this.send_or_uac(
                            Request::NotificationsDismiss {
                                selection: sel.clone(),
                            },
                            PipeCommand::DismissNotifications { selection: sel },
                            Some(window),
                            cx,
                        );
                    }),
                    on_toggle_expand: Rc::new(|this: &mut Self, id, _, cx| {
                        if !this.vm.view.expanded_notifications.remove(&id) {
                            this.vm.view.expanded_notifications.insert(id);
                        }
                        cx.notify();
                    }),
                    on_navigate: Rc::new(|this: &mut Self, target, row_opt, window, cx| {
                        if let Some(row) = row_opt.as_ref() {
                            if !row.read {
                                let sel = NotificationSelection::Ids { ids: vec![row.id] };
                                this.send_or_uac(
                                    Request::NotificationsMarkRead {
                                        selection: sel.clone(),
                                        read: true,
                                    },
                                    PipeCommand::MarkNotificationsRead {
                                        selection: sel,
                                        read: true,
                                    },
                                    Some(window),
                                    cx,
                                );
                            }
                        }
                        match target {
                            NotificationNavTarget::App { app_id } => {
                                this.push_quick_return("通知");
                                this.switch_tab_internal(NavTab::Apps, true, cx);
                                let ctx = make_detail_source_ctx(
                                    this.vm.query.apps_period,
                                    this.vm.data.history_timezone.as_ref(),
                                    this.vm.data.now_ms,
                                    this.vm.data.mode == BackendMode::LiveService,
                                    "通知跳转",
                                );
                                this.vm
                                    .view
                                    .detail
                                    .open_explicit(DetailTarget::App { app_id }, ctx);
                                this.request_detail_hosts(app_id);
                                cx.notify();
                            }
                            NotificationNavTarget::ProxyRuleSuggestion { app_id } => {
                                let app_opt = this
                                    .vm
                                    .data
                                    .apps
                                    .iter()
                                    .find(|a| a.app.id == app_id)
                                    .map(|a| a.app.clone());
                                let mut draft = default_draft_for_app(app_opt.as_ref());
                                draft.flags.is_proxy_core = true;
                                let pal = this.current_palette();
                                let weak = cx.entity().downgrade();
                                open_app_rule_dialog(weak, None, draft, app_opt, pal, window, cx);
                            }
                            NotificationNavTarget::Device { device_id } => {
                                this.push_quick_return("通知");
                                this.switch_tab_internal(NavTab::Devices, true, cx);
                                let mac = this
                                    .vm
                                    .data
                                    .devices
                                    .iter()
                                    .find(|d| d.id == device_id)
                                    .and_then(|d| d.addresses.first().map(|a| a.mac.clone()))
                                    .unwrap_or_default();
                                let ctx = make_detail_source_ctx(
                                    DateSelection::Preset(PeriodPreset::Today),
                                    this.vm.data.history_timezone.as_ref(),
                                    this.vm.data.now_ms,
                                    this.vm.data.mode == BackendMode::LiveService,
                                    "通知跳转",
                                );
                                this.vm.view.detail.open_explicit(
                                    DetailTarget::Device { device_id, mac },
                                    ctx,
                                );
                                this.vm.data.clear_detail_hosts();
                                cx.notify();
                            }
                            NotificationNavTarget::HistoryLimits => {
                                this.push_quick_return("通知");
                                this.switch_tab_internal(NavTab::History, true, cx);
                            }
                            NotificationNavTarget::AdvancedDiagnostics => {
                                this.push_quick_return("通知");
                                this.open_settings_section_quick("advanced", window, cx);
                            }
                        }
                    }),
                };
                render_notifications_page(&self.vm, pal, cx, handlers).into_any_element()
            }
            NavTab::Settings => {
                let handlers = SettingsHandlers {
                    on_search: Rc::new(|this: &mut Self, action, window, cx| {
                        this.handle_settings_search(action, window, cx);
                    }),
                    on_mutate_pref: Rc::new(|this: &mut Self, mutator, window, cx| {
                        let prev_eff = this
                            .vm
                            .prefs
                            .effective_theme(this.vm.view.system_theme);
                        let prev_accent = this.vm.prefs.accent;
                        let prev_scale = this.vm.prefs.ui_scale;
                        let prev_overlay = this.vm.prefs.overlay_proxy;
                        let prev_sample_ms = this.vm.prefs.sample_interval_ms;
                        let prev_ws = this.vm.prefs.week_start;
                        let prev_def_scope = this.vm.prefs.default_scope;
                        let prev_win_notif = this.vm.prefs.win_notifications;
                        mutator(&mut this.vm);
                        let next_eff = this
                            .vm
                            .prefs
                            .effective_theme(this.vm.view.system_theme);
                        if next_eff != prev_eff
                            || this.vm.prefs.accent != prev_accent
                            || this.vm.prefs.ui_scale != prev_scale
                        {
                            sync_kit_theme(
                                next_eff,
                                this.vm.prefs.accent,
                                this.vm.prefs.ui_scale,
                                window,
                                cx,
                            );
                        }
                        if this.vm.prefs.ui_scale != prev_scale {
                            let pct = this.vm.prefs.ui_scale.pct() as f32;
                            this.ui_scale_slider
                                .update(cx, |s, cx| s.set_value(pct, window, cx));
                        }
                        if this.vm.prefs.overlay_proxy != prev_overlay {
                            this.request_live_subscribe_if_live();
                        }
                        if this.vm.prefs.sample_interval_ms != prev_sample_ms
                            && this.vm.data.mode == BackendMode::DemoMock
                            && this.refresh_task.is_some()
                        {
                            this.start_live_timer(cx);
                        }
                        if this.vm.prefs.default_scope != prev_def_scope {
                            this.vm.query.overview_scope = this.vm.prefs.default_scope;
                            this.vm.query.history_scope = this.vm.prefs.default_scope;
                        }
                        {
                            let mut guard = this.notif_dedup.lock().unwrap();
                            guard.set_enabled(this.vm.prefs.win_notifications);
                            guard.size_base = this.vm.prefs.size_base;
                            if this.vm.prefs.win_notifications != prev_win_notif {
                                if !this.vm.prefs.win_notifications {
                                    let st = SystemNotificationDelivery::SuppressedByPreference;
                                    guard.last_delivery = Some(st.clone());
                                    this.vm.view.last_system_notification_status = Some(st);
                                } else if let Some(reason) =
                                    this.system_notifier.unavailable_reason()
                                {
                                    let st =
                                        SystemNotificationDelivery::UnavailableNoShellHost(reason);
                                    guard.last_delivery = Some(st.clone());
                                    this.vm.view.last_system_notification_status = Some(st);
                                } else {
                                    guard.last_delivery = None;
                                    this.vm.view.last_system_notification_status = None;
                                }
                            }
                        }
                        if this.vm.prefs.week_start != prev_ws {
                            this.rebuild_date_pickers(window, cx);
                        }
                        this.save_preferences();
                        this.sync_all_tables(cx);
                        this.sync_live_waveform_panels(cx);
                        cx.notify();
                    }),
                    on_toggle_autostart: Rc::new(|this: &mut Self, enabled, _, cx| {
                        this.submit_toggle_autostart(enabled, cx);
                    }),
                    on_update_service_section: Rc::new(|this: &mut Self, section, window, cx| {
                        this.submit_update_service_section(section, window, cx);
                    }),
                    on_reset_service_domain: Rc::new(|this: &mut Self, domain, window, cx| {
                        let pal = this.current_palette();
                        let weak = cx.entity().downgrade();
                        open_confirm_dialog(
                            "确认重置服务配置",
                            "即将把 NetFacetService 的采集、保留时长、限额与局域网配置恢复为默认值（不删除历史数据或规则）。",
                            "确认重置",
                            pal,
                            window,
                            cx,
                            move |win, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    let rev = this
                                        .vm
                                        .data
                                        .service_settings
                                        .as_ref()
                                        .map(|s| s.revision)
                                        .unwrap_or(0);
                                    this.send_or_uac(
                                        Request::SettingsReset {
                                            domain,
                                            expected_revision: rev,
                                        },
                                        PipeCommand::ResetSettings {
                                            domain,
                                            expected_revision: rev,
                                        },
                                        Some(win),
                                        cx,
                                    );
                                });
                            },
                        );
                    }),
                    on_add_rule: Rc::new(|this: &mut Self, window, cx| {
                        let pal = this.current_palette();
                        let weak = cx.entity().downgrade();
                        let draft = default_draft_for_app(None);
                        open_app_rule_dialog(weak, None, draft, None, pal, window, cx);
                    }),
                    on_edit_rule: Rc::new(|this: &mut Self, row: RuleRow, window, cx| {
                        let pal = this.current_palette();
                        let weak = cx.entity().downgrade();
                        open_app_rule_dialog(weak, Some(row.id), row.draft, None, pal, window, cx);
                    }),
                    on_delete_rule: Rc::new(|this: &mut Self, id, label, window, cx| {
                        let pal = this.current_palette();
                        let weak = cx.entity().downgrade();
                        open_confirm_dialog(
                            "确认删除应用统计规则",
                            format!("删除「{label}」的规则？历史统计将重新计算。"),
                            "确认删除",
                            pal,
                            window,
                            cx,
                            move |win, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.submit_delete_rules(vec![id], win, cx);
                                });
                            },
                        );
                    }),
                    on_open_proxy_catalog: Rc::new(|this: &mut Self, window, cx| {
                        this.vm.view.proxy_catalog_tab = ProxyCatalogTab::Builtin;
                        this.vm.view.settings_pre_modal_scroll_y =
                            Some(f32::from(this.settings_scroll.offset().y));
                        this.vm.view.proxy_catalog_modal_open = true;
                        this.focus.focus(window, cx);
                        cx.notify();
                    }),
                    on_open_custom_rules: Rc::new(|this: &mut Self, window, cx| {
                        this.vm.view.proxy_catalog_tab = ProxyCatalogTab::CustomRules;
                        this.proxy_catalog_scroll.set_offset(point(px(0.), px(0.)));
                        this.vm.view.settings_pre_modal_scroll_y =
                            Some(f32::from(this.settings_scroll.offset().y));
                        this.vm.view.proxy_catalog_modal_open = true;
                        this.focus.focus(window, cx);
                        cx.notify();
                    }),
                    on_srum_import: Rc::new(|this: &mut Self, window, cx| {
                        this.submit_srum_import(window, cx);
                    }),
                    on_cancel_job: Rc::new(|this: &mut Self, jid, window, cx| {
                        this.submit_cancel_job(jid, window, cx);
                    }),
                    on_storage_backup: Rc::new(|this: &mut Self, window, cx| {
                        this.submit_storage_backup(window, cx);
                    }),
                    on_storage_restore: Rc::new(|this: &mut Self, window, cx| {
                        this.submit_storage_restore(window, cx);
                    }),
                    on_storage_retry: Rc::new(|this: &mut Self, window, cx| {
                        this.send_or_uac(
                            Request::SettingsRetryStorage,
                            PipeCommand::RetryStorage,
                            Some(window),
                            cx,
                        );
                    }),
                    on_export_diagnostics: Rc::new(|this: &mut Self, window, cx| {
                        this.submit_export_diagnostics(window, cx);
                    }),
                    on_refresh_diagnostics: Rc::new(|this: &mut Self, _, cx| {
                        if let Some(pipe) = &this.pipe {
                            if this.vm.data.connection.is_connected() {
                                pipe.send(PipeCommand::FetchDiagnostics);
                            }
                        } else {
                            this.vm.data.refresh_all(&this.vm.query);
                        }
                        cx.notify();
                    }),
                    on_copy_diagnostics: Rc::new(|this: &mut Self, _, cx| {
                        if let Some(diag) = this.vm.data.diagnostics.as_ref() {
                            let text = format_diagnostics_raw_report(diag, this.vm.prefs.size_base);
                            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text));
                            this.vm.view.status_toast =
                                Some("已复制完整原始诊断详情到剪贴板".into());
                            cx.notify();
                        }
                    }),
                    on_toggle_diagnostics_raw: Rc::new(|this: &mut Self, _, cx| {
                        this.vm.view.diagnostics_expanded = !this.vm.view.diagnostics_expanded;
                        cx.notify();
                    }),
                    on_anchor: Rc::new(|this: &mut Self, sec, _, cx| {
                        this.scroll_settings_to_section(sec, cx);
                    }),
                    on_scroll_sync: Rc::new(|this: &mut Self, window, cx| {
                        this.sync_settings_scroll_anchor(cx);
                        let weak = cx.entity().downgrade();
                        window.defer(cx, move |_, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.sync_settings_scroll_anchor(cx);
                            });
                        });
                    }),
                };
                render_settings_page(
                    &self.vm,
                    pal,
                    &self.settings_search_input,
                    &self.ui_scale_slider,
                    &self.settings_scroll,
                    &self.settings_tracker,
                    cx,
                    handlers,
                )
                .into_any_element()
            }
            NavTab::About => render_about_page(
                &self.vm,
                pal,
                cx,
                Rc::new(|this: &mut Self, path: String, _, cx| {
                    if let Err(err) = open_file_location(&path) {
                        this.vm.view.status_toast = Some(err);
                        cx.notify();
                    }
                }),
            )
            .into_any_element(),
        };

        let detail = if self.vm.view.detail.open
            && !matches!(self.vm.view.active_tab, NavTab::Settings | NavTab::About)
        {
            let detail_handlers = DetailPanelHandlers {
                on_toggle_lock: Rc::new(|this: &mut Self, _, cx| {
                    this.vm.view.detail.toggle_lock();
                    cx.notify();
                }),
                on_close: Rc::new(|this: &mut Self, _, cx| {
                    this.vm.view.detail.close();
                    this.vm.data.clear_detail_hosts();
                    cx.notify();
                }),
                on_view_connections: Rc::new(|this: &mut Self, app_id, _, cx| {
                    let src_lbl = this.vm.view.active_tab.label().to_string();
                    this.push_quick_return(src_lbl);
                    this.vm.query.connections_app_filter = Some(app_id);
                    this.switch_tab_internal(NavTab::Connections, true, cx);
                }),
                on_edit_app_rule: Rc::new(|this: &mut Self, app: AppIdentity, window, cx| {
                    let (rid, draft) = app_rule_editor_target(&this.vm, &app);
                    let pal = this.current_palette();
                    let weak = cx.entity().downgrade();
                    open_app_rule_dialog(weak, rid, draft, Some(app), pal, window, cx);
                }),
                on_create_firewall: Rc::new(|this: &mut Self, app: AppIdentity, window, cx| {
                    let pal = this.current_palette();
                    let weak = cx.entity().downgrade();
                    open_firewall_rule_dialog(
                        weak,
                        &this.vm.data.apps,
                        None,
                        Some(app),
                        pal,
                        window,
                        cx,
                    );
                }),
                on_open_location: Rc::new(|this: &mut Self, path, _, cx| {
                    if let Err(err) = open_file_location(&path) {
                        this.vm.view.status_toast = Some(err);
                        cx.notify();
                    }
                }),
                on_rename_device: Rc::new(|this: &mut Self, dev, window, cx| {
                    let pal = this.current_palette();
                    let weak = cx.entity().downgrade();
                    open_device_rename_dialog(weak, dev, pal, window, cx);
                }),
                on_merge_device: Rc::new(|this: &mut Self, dev, window, cx| {
                    let pal = this.current_palette();
                    let weak = cx.entity().downgrade();
                    let all = this.vm.data.devices.clone();
                    open_device_merge_dialog(weak, dev, all, pal, window, cx);
                }),
                on_remove_device: Rc::new(|this: &mut Self, dev, window, cx| {
                    let pal = this.current_palette();
                    let weak = cx.entity().downgrade();
                    let id = dev.id;
                    open_confirm_dialog(
                        "确认删除设备记录",
                        format!("即将移除局域网设备记录「{}」。", dev.label),
                        "确认删除",
                        pal,
                        window,
                        cx,
                        move |win, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.submit_remove_device(id, win, cx);
                            });
                        },
                    );
                }),
                on_copied: Rc::new(|this: &mut Self, msg, cx| {
                    this.vm.view.status_toast = Some(msg);
                    cx.notify();
                }),
            };
            render_detail_panel(
                &self.vm,
                pal,
                &self.icon_cache,
                detail_overlay,
                cx,
                detail_handlers,
            )
        } else {
            None
        };

        if self.icon_cache.borrow().has_pending_work() {
            let weak = cx.entity().downgrade();
            cx.defer(move |cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.pump_icon_loads(cx);
                });
            });
        }

        let conn_chip = match (&self.vm.data.mode, &self.vm.data.connection, self.show_demo_badge) {
            (BackendMode::DemoMock, _, true) => Some(("演示模式", pal.up, pal.up_fill)),
            (BackendMode::LiveService, ServiceConnectionState::Connecting, _) => {
                Some(("连接中…", pal.text_2, pal.bg_subtle))
            }
            (BackendMode::LiveService, ServiceConnectionState::Connected(info), _) => {
                if info.permissions.manage_machine {
                    Some(("运行中 · 管理员", pal.ok, pal.ok_soft))
                } else {
                    Some(("运行中", pal.ok, pal.ok_soft))
                }
            }
            (BackendMode::LiveService, ServiceConnectionState::Disconnected { .. }, _) => {
                Some(("未连接服务", pal.err, pal.err_soft))
            }
            _ => None,
        };

        let brand_logo = img(brand_icon_small((24. * window.scale_factor()).round() as u32))
            .size(px(24.)).flex_shrink_0();

        let diag_svc_ver = match &self.vm.data.connection {
            ServiceConnectionState::Connected(info) => format!("v{}", info.service_version),
            ServiceConnectionState::Connecting => "正在连接…".into(),
            ServiceConnectionState::Disconnected { .. } => "未连接".into(),
            ServiceConnectionState::DemoMode => "演示模式".into(),
        };
        let diag_tz = match &self.vm.data.connection {
            ServiceConnectionState::Connected(info) => info.history_time_zone.clone(),
            _ => "—".into(),
        };
        let diag_perm = match &self.vm.data.connection {
            ServiceConnectionState::Connected(info) if info.permissions.manage_machine => {
                "管理员权限（可直接修改系统设置）"
            }
            ServiceConnectionState::Connected(_) => "标准权限（修改系统项时按需弹出 UAC 确认）",
            ServiceConnectionState::DemoMode => "演示模式（隔离数据，不影响系统）",
            _ => "未连接后台服务",
        };
        let diag_can_reconnect = self.vm.data.mode == BackendMode::LiveService
            && !self.vm.data.connection.is_connected();
        let weak_diag = cx.entity().downgrade();

        let status_diag_popover = conn_chip.map(|(lbl, fg, bg)| {
            Popover::new("titlebar-diag-popover")
                .trigger(
                    Button::new("connection-status-chip")
                        .ghost()
                        .compact()
                        .rounded_full()
                        .bg(bg)
                        .child(status_pill(lbl, fg, bg)),
                )
                .content(move |_, _, cx| {
                    let pop_weak = cx.entity().downgrade();
                    let w_rec = weak_diag.clone();
                    let w_set = weak_diag.clone();
                    v_flex()
                        .w(px(320.))
                        .p_1()
                        .gap_2p5()
                        .child(
                            div()
                                .text_size(text_rem(15.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.text_1)
                                .child("服务状态概览"),
                        )
                        .child(
                            v_flex()
                                .gap_1p5()
                                .p_2p5()
                                .rounded(px(8.))
                                .bg(pal.bg_subtle)
                                .border_1()
                                .border_color(pal.border)
                                .text_size(text_rem(13.5))
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .child(div().text_color(pal.text_3).child("后台服务"))
                                        .child(
                                            div()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(pal.text_1)
                                                .child(diag_svc_ver.clone()),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .child(div().text_color(pal.text_3).child("历史时区"))
                                        .child(div().text_color(pal.text_1).child(diag_tz.clone())),
                                )
                                .child(
                                    div()
                                        .pt_1()
                                        .border_t_1()
                                        .border_color(pal.border)
                                        .text_size(text_rem(13.))
                                        .text_color(pal.text_2)
                                        .child(diag_perm),
                                ),
                        )
                        .child(
                            h_flex()
                                .justify_end()
                                .gap_2()
                                .when(diag_can_reconnect, |el| {
                                    let w = w_rec.clone();
                                    let pw = pop_weak.clone();
                                    el.child(
                                        Button::new("diag-pop-reconnect")
                                            .small()
                                            .primary()
                                            .label("重新连接")
                                            .on_click(move |_, window, cx| {
                                                let _ = w.update(cx, |this, cx| {
                                                    this.reconnect_service(cx);
                                                });
                                                let _ = pw.update(cx, |p, cx| p.dismiss(window, cx));
                                            }),
                                    )
                                })
                                .child(
                                    Button::new("diag-pop-settings")
                                        .small()
                                        .ghost()
                                        .border_1()
                                        .border_color(pal.border)
                                        .label("前往系统设置")
                                        .on_click(move |_, window, cx| {
                                            let _ = w_set.update(cx, |this, cx| {
                                                if this.vm.view.active_tab != NavTab::Settings {
                                                    let lbl =
                                                        this.vm.view.active_tab.label().to_string();
                                                    this.push_quick_return(lbl);
                                                    this.switch_tab_internal(
                                                        NavTab::Settings,
                                                        true,
                                                        cx,
                                                    );
                                                }
                                            });
                                            let _ = pop_weak.update(cx, |p, cx| p.dismiss(window, cx));
                                        }),
                                ),
                        )
                })
        });

        let disconnected_banner = match (&self.vm.data.mode, &self.vm.data.connection) {
            (
                BackendMode::LiveService,
                ServiceConnectionState::Disconnected { reason, detail },
            ) => Some((reason.label(), detail.clone())),
            _ => None,
        };

        let focus_overlay = self.vm.view.focus_chart.map(|kind| {
            let scope_ctx_label = format!(
                "{} · {}",
                scope_label(self.vm.query.overview_scope),
                self.vm
                    .query
                    .overview_period
                    .label(current_service_today_day(&self.vm))
            );
            let trend_model = self.build_overview_trend_model_for_app();
            render_focus_chart_overlay(
                kind,
                &self.vm,
                scope_ctx_label,
                &self.focus_waveform_panel,
                trend_model,
                pal,
                metrics,
                cx,
                FocusOverlayHandlers {
                    on_close: Rc::new(|this: &mut Self, _, cx| {
                        this.vm.view.focus_chart = None;
                        this.sync_live_waveform_panels(cx);
                        cx.notify();
                    }),
                    on_mutate_pref: Rc::new(|this: &mut Self, mutator, window, cx| {
                        let prev_overlay = this.vm.prefs.overlay_proxy;
                        let prev_sample_ms = this.vm.prefs.sample_interval_ms;
                        mutator(&mut this.vm.prefs);
                        if this.vm.prefs.overlay_proxy != prev_overlay {
                            this.request_live_subscribe_if_live();
                        }
                        if this.vm.prefs.sample_interval_ms != prev_sample_ms {
                            if this.vm.data.mode == BackendMode::LiveService {
                                if let Some(snap) = this.vm.data.service_settings.as_ref() {
                                    let mut next_coll = snap.collection.clone();
                                    next_coll.sample_interval_ms = this.vm.prefs.sample_interval_ms;
                                    this.submit_update_service_section(
                                        SettingsSection::Collection(next_coll),
                                        window,
                                        cx,
                                    );
                                } else {
                                    this.vm.prefs.sample_interval_ms = prev_sample_ms;
                                    if this.vm.data.connection.is_connected() {
                                        if let Some(pipe) = &this.pipe {
                                            pipe.send(PipeCommand::FetchSettings);
                                        }
                                        this.vm.view.status_toast =
                                            Some("正在读取服务采样配置，请稍后再试".into());
                                    } else {
                                        this.vm.view.status_toast =
                                            Some("未连接监控服务，无法修改服务采样间隔".into());
                                    }
                                }
                            } else if this.refresh_task.is_some() {
                                this.start_live_timer(cx);
                            }
                        }
                        this.save_preferences();
                        this.sync_live_waveform_panels(cx);
                        cx.notify();
                    }),
                    trend_handlers: OverviewTrendHandlers {
                        on_hover: Rc::new(|this: &mut Self, hovered, cx| {
                            if this.vm.view.overview_trend_view.hovered_idx != hovered {
                                this.vm.view.overview_trend_view.hovered_idx = hovered;
                                cx.notify();
                            }
                        }),
                        on_select: Rc::new(|this: &mut Self, selected, cx| {
                            if this.vm.view.overview_trend_view.selected_idx != selected {
                                this.vm.view.overview_trend_view.selected_idx = selected;
                                cx.notify();
                            }
                        }),
                        on_drill_bucket: Rc::new(|this: &mut Self, bucket, window, cx| {
                            this.drill_overview_trend_bucket(bucket, window, cx);
                        }),
                        on_jump_history: Rc::new(|this: &mut Self, window, cx| {
                            this.jump_overview_trend_to_history(window, cx);
                        }),
                        on_open_focus: None,
                    },
                },
            )
            .into_any_element()
        });

        let proxy_modal = self.vm.view.proxy_catalog_modal_open.then(|| {
            render_proxy_catalog_modal(
                &self.vm,
                &self.builtin_proxy_search_input,
                &self.proxy_catalog_scroll,
                pal,
                metrics,
                cx,
                ProxyCatalogModalHandlers {
                    on_close: Rc::new(|this: &mut Self, _, cx| {
                        this.vm.view.proxy_catalog_modal_open = false;
                        if let Some(y) = this.vm.view.settings_pre_modal_scroll_y.take() {
                            this.settings_scroll.set_offset(point(px(0.), px(y)));
                        }
                        cx.notify();
                    }),
                    on_switch_tab: Rc::new(|this: &mut Self, tab: ProxyCatalogTab, cx| {
                        this.vm.view.proxy_catalog_tab = tab;
                        cx.notify();
                    }),
                    on_switch_filter: Rc::new(|this: &mut Self, flt: ProxyCatalogFilter, cx| {
                        this.vm.view.proxy_catalog_filter = flt;
                        cx.notify();
                    }),
                    on_toggle_family: Rc::new(|this: &mut Self, fam, _, cx| {
                        if !this.vm.view.expanded_proxy_families.remove(&fam) {
                            this.vm.view.expanded_proxy_families.insert(fam);
                        }
                        cx.notify();
                    }),
                    on_expand_all: Rc::new(|this: &mut Self, expand, cx| {
                        if expand {
                            for c in netfacet_protocol::proxy_catalog::BUILTIN_PROXY_CORES {
                                this.vm
                                    .view
                                    .expanded_proxy_families
                                    .insert(c.family.to_string());
                            }
                        } else {
                            this.vm.view.expanded_proxy_families.clear();
                        }
                        cx.notify();
                    }),
                    on_override_exe: Rc::new(|this: &mut Self, exe_name, window, cx| {
                        let pal = this.current_palette();
                        let weak = cx.entity().downgrade();
                        let draft = RuleDraft {
                            matcher: RuleMatch::Exe(exe_name),
                            flags: RuleFlags::default(),
                        };
                        open_app_rule_dialog(weak, None, draft, None, pal, window, cx);
                    }),
                    on_new_rule: Rc::new(|this: &mut Self, window, cx| {
                        let pal = this.current_palette();
                        let weak = cx.entity().downgrade();
                        let draft = default_draft_for_app(None);
                        open_app_rule_dialog(weak, None, draft, None, pal, window, cx);
                    }),
                    on_edit_rule: Rc::new(|this: &mut Self, row: RuleRow, window, cx| {
                        let pal = this.current_palette();
                        let weak = cx.entity().downgrade();
                        open_app_rule_dialog(weak, Some(row.id), row.draft, None, pal, window, cx);
                    }),
                    on_delete_rule: Rc::new(|this: &mut Self, id, label, window, cx| {
                        let pal = this.current_palette();
                        let weak = cx.entity().downgrade();
                        open_confirm_dialog(
                            "确认删除应用统计规则",
                            format!("删除「{label}」的规则？历史统计将重新计算。"),
                            "确认删除",
                            pal,
                            window,
                            cx,
                            move |win, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.submit_delete_rules(vec![id], win, cx);
                                });
                            },
                        );
                    }),
                    on_copied: Rc::new(|this: &mut Self, msg, cx| {
                        this.vm.view.status_toast = Some(msg);
                        cx.notify();
                    }),
                },
            )
            .into_any_element()
        });

        let quick_return_el = (focus_overlay.is_none() && proxy_modal.is_none())
            .then(|| self.vm.view.quick_return.as_ref())
            .flatten()
            .map(|ctx_ret| {
                render_quick_return_pill(
                    ctx_ret,
                    pal,
                    cx,
                    Rc::new(|this: &mut Self, window, cx| {
                        this.return_from_quick_jump(window, cx);
                    }),
                    Rc::new(|this: &mut Self, cx| {
                        this.vm.view.quick_return = None;
                        cx.notify();
                    }),
                )
                .into_any_element()
            });

        let (docked_detail, overlay_detail) = if detail_overlay {
            (None, detail)
        } else {
            (detail, None)
        };
        let docked_detail_visible = docked_detail.is_some();

        let root_font = ui_font(cx);
        v_flex()
            .id("netfacet-root")
            .test_support()
            .key_context("NetFacetApp")
            .track_focus(&self.focus)
            .size_full()
            .bg(pal.bg_canvas)
            .text_color(pal.text_1)
            .font(root_font)
            .text_sm()
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                if this.dragging_sidebar_split {
                    let x = f32::from(ev.position.x).clamp(140.0, 280.0);
                    this.vm.view.sidebar_width = x;
                    this.vm.prefs.sidebar_width = x;
                    cx.notify();
                } else if this.dragging_detail_split {
                    let win_w = f32::from(window.viewport_size().width);
                    let w = (win_w - f32::from(ev.position.x)).clamp(240.0, 480.0);
                    this.vm.view.detail_width = w;
                    this.vm.prefs.detail_width = w;
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    if this.dragging_sidebar_split || this.dragging_detail_split {
                        this.dragging_sidebar_split = false;
                        this.dragging_detail_split = false;
                        this.save_preferences();
                        cx.notify();
                    }
                }),
            )
            .on_action(cx.listener(|this, _: &ResetUiScale, window, cx| {
                if !this.vm.prefs.ui_scale.is_default() {
                    this.vm.prefs.set_ui_scale(UiScale::default());
                    let eff = this.vm.prefs.effective_theme(this.vm.view.system_theme);
                    sync_kit_theme(eff, this.vm.prefs.accent, this.vm.prefs.ui_scale, window, cx);
                    this.ui_scale_slider.update(cx, |s, cx| {
                        s.set_value(UiScale::DEFAULT_PCT as f32, window, cx)
                    });
                    this.save_preferences();
                    this.sync_all_tables(cx);
                    this.sync_live_waveform_panels(cx);
                    this.vm.view.status_toast = Some("界面比例已恢复默认 (100%)".into());
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &CloseOverlay, _, cx| {
                if this.vm.view.focus_chart.take().is_some() {
                    this.sync_live_waveform_panels(cx);
                    cx.notify();
                    return;
                }
                if this.vm.view.proxy_catalog_modal_open {
                    this.vm.view.proxy_catalog_modal_open = false;
                    if let Some(y) = this.vm.view.settings_pre_modal_scroll_y.take() {
                        this.settings_scroll.set_offset(point(px(0.), px(y)));
                    }
                    cx.notify();
                    return;
                }
                if this.vm.view.overview_edit_drag.take().is_some() {
                    cx.notify();
                    return;
                }
                if this.vm.view.live_chart.brush.is_some() {
                    this.vm.view.live_chart.clear_brush();
                    this.sync_live_waveform_panels(cx);
                    cx.notify();
                    return;
                }
                if this.vm.view.detail.open {
                    this.vm.view.detail.close();
                    this.vm.data.clear_detail_hosts();
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &CtxViewDetails, _, cx| {
                if let Some(app_id) = this.vm.view.apps_context_target.as_ref()
                    .and_then(LogicRowKey::app_id).or_else(|| this.effective_context_app_ids().first().copied()) {
                    let target = match this.vm.view.apps_context_target.as_ref() {
                        Some(LogicRowKey::Process { pid, start_time_utc, .. }) => DetailTarget::Process {
                            app_id, pid: *pid, start_time_utc: *start_time_utc,
                        },
                        _ => DetailTarget::App { app_id },
                    };
                    let ctx = make_detail_source_ctx(
                        this.vm.query.apps_period,
                        this.vm.data.history_timezone.as_ref(),
                        this.vm.data.now_ms,
                        this.vm.data.mode == BackendMode::LiveService,
                        "全部可用网络",
                    );
                    this.vm
                        .view
                        .detail
                        .open_explicit(target, ctx);
                    this.request_detail_hosts(app_id);
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &CtxViewConnections, _, cx| {
                if let Some(app_id) = this.effective_context_app_ids().first().copied() {
                    this.push_quick_return("应用");
                    this.vm.query.connections_app_filter = Some(app_id);
                    this.switch_tab_internal(NavTab::Connections, true, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CtxCopyAppName, _, cx| {
                if let Some(app) = this.effective_single_context_app() {
                    cx.write_to_clipboard(ClipboardItem::new_string(app.display_name.clone()));
                    this.vm.view.status_toast =
                        Some(format!("已复制应用名称：{}", app.display_name));
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &CtxCopyAppPath, _, cx| {
                if let Some(app) = this.effective_single_context_app() {
                    if let Some(raw) = app.exe_path.as_deref() {
                        let clean = clean_display_path(raw);
                        cx.write_to_clipboard(ClipboardItem::new_string(clean));
                        this.vm.view.status_toast = Some("已复制可执行文件路径".into());
                        cx.notify();
                    }
                }
            }))
            .on_action(cx.listener(|this, _: &CtxEditAppRule, window, cx| {
                if let Some(app) = this.effective_single_context_app() {
                    let (rid, draft) = app_rule_editor_target(&this.vm, &app);
                    let pal = this.current_palette();
                    let weak = cx.entity().downgrade();
                    open_app_rule_dialog(weak, rid, draft, Some(app), pal, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CtxCreateFirewallRule, window, cx| {
                if let Some(app) = this.effective_single_context_app() {
                    let pal = this.current_palette();
                    let weak = cx.entity().downgrade();
                    open_firewall_rule_dialog(
                        weak,
                        &this.vm.data.apps,
                        None,
                        Some(app),
                        pal,
                        window,
                        cx,
                    );
                }
            }))
            .on_action(cx.listener(|this, _: &CtxOpenFileLocation, _, cx| {
                if let Some(path) = this
                    .effective_single_context_app()
                    .and_then(|a| a.exe_path)
                {
                    if let Err(err) = open_file_location(&path) {
                        this.vm.view.status_toast = Some(err);
                        cx.notify();
                    }
                }
            }))
            .on_action(cx.listener(|this, _: &CtxToggleHideFromRanking, window, cx| {
                this.apply_tri_state_rule_toggle("hide", Some(window), cx);
            }))
            .on_action(cx.listener(|this, _: &CtxToggleExcludeFromTotal, window, cx| {
                this.apply_tri_state_rule_toggle("exclude", Some(window), cx);
            }))
            .on_action(cx.listener(|this, _: &CtxToggleProxyCore, window, cx| {
                this.apply_tri_state_rule_toggle("proxy", Some(window), cx);
            }))
            .on_action(cx.listener(|this, _: &CtxToggleDisableCapture, window, cx| {
                this.apply_tri_state_rule_toggle("disable", Some(window), cx);
            }))
            .child(
                TitleBar::new().child(
                    h_flex()
                        .gap_2p5()
                        .items_center()
                        .px_2p5()
                        .child(brand_logo)
                        .child(
                            div()
                                .text_size(text_rem(15.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.text_1)
                                .child("NetFacet"),
                        )
                        .children(status_diag_popover)
                        .children(quick_return_el)
                        .when_some(self.vm.view.status_toast.clone(), |el, msg| {
                            el.child(
                                h_flex()
                                    .id("status-toast")
                                    .test_support()
                                    .aria_label(msg.clone())
                                    .gap_1()
                                    .items_center()
                                    .px_2p5()
                                    .py(px(2.))
                                    .rounded_full()
                                    .bg(pal.bg_card)
                                    .border_1()
                                    .border_color(pal.border)
                                    .text_size(text_rem(13.))
                                    .text_color(pal.text_2)
                                    .child(msg)
                                    .child(
                                        Button::new("toast-dismiss")
                                            .ghost()
                                            .compact()
                                            .label("×")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.vm.view.status_toast = None;
                                                cx.notify();
                                            })),
                                    ),
                            )
                        }),
                ),
            )
            .when_some(disconnected_banner, |el, (reason_lbl, detail)| {
                el.child(
                    h_flex()
                        .id("service-disconnected-banner")
                        .test_support()
                        .px_4()
                        .py_2()
                        .bg(pal.err_soft)
                        .border_b_1()
                        .border_color(pal.border)
                        .justify_between()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .text_size(text_rem(13.5))
                                .text_color(pal.text_1)
                                .child(format!("未连接到后台服务（{reason_lbl}）：{detail}")),
                        )
                        .child(
                            Button::new("service-reconnect-btn")
                                .small()
                                .primary()
                                .label("重新连接")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.reconnect_service(cx);
                                })),
                        ),
                )
            })
            .child(
                h_flex()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .bg(pal.bg_sidebar)
                    .child(self.render_sidebar(pal, cx))
                    .when(!self.vm.view.sidebar_collapsed, |el| {
                        el.child(
                            div()
                                .id("sidebar-splitter")
                                .w(px(4.))
                                .h_full()
                                .cursor_col_resize()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _: &MouseDownEvent, _, _| {
                                        this.dragging_sidebar_split = true;
                                    }),
                                ),
                        )
                    })
                    .child(
                        div()
                            .id(("main-tab-pane", self.vm.view.active_tab as usize))
                            .relative()
                            .flex_1()
                            .h_full()
                            .min_w_0()
                            .bg(pal.bg_canvas)
                            .rounded_tl(px(10.))
                            .border_l_1()
                            .border_t_1()
                            .border_color(pal.border)
                            .overflow_hidden()
                            .child(main_view)
                            .when_some(overlay_detail, |el, drawer| {
                                el.child(
                                    div()
                                        .id("detail-overlay-backdrop")
                                        .test_support()
                                        .absolute()
                                        .inset_0()
                                        .bg(gpui_kit::Hsla {
                                            h: 0.0,
                                            s: 0.0,
                                            l: 0.0,
                                            a: 0.28,
                                        })
                                        .flex()
                                        .justify_end()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.vm.view.detail.close();
                                                this.vm.data.clear_detail_hosts();
                                                cx.notify();
                                            }),
                                        )
                                        .on_scroll(|_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .child(
                                            div()
                                                .h_full()
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation();
                                                })
                                                .child(drawer),
                                        ),
                                )
                            })
                            .children(focus_overlay)
                            .children(proxy_modal),
                    )
                    .when(docked_detail_visible, |el| {
                        el.child(
                            div()
                                .id("detail-splitter")
                                .w(px(4.))
                                .h_full()
                                .cursor_col_resize()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _: &MouseDownEvent, _, _| {
                                        this.dragging_detail_split = true;
                                    }),
                                ),
                        )
                    })
                    .children(docked_detail),
            )
            .child(self.render_status_bar(pal, cx))
    }
}

pub fn format_notification_toast(
    vm: &NetFacetViewModel,
    row: &netfacet_protocol::NotificationRow,
) -> (String, String) {
    let f = format_notification(
        row,
        &vm.data.app_names_map(),
        &vm.data.device_names_map(),
        vm.prefs.size_base,
    );
    (f.title, f.detail)
}
