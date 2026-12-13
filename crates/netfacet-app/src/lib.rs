//! Root window, navigation, and service event handling.

mod app;
pub mod app_log;
pub mod autostart;
pub mod brand;
pub mod elevation;
mod features;
pub mod icons;
pub mod package_sid;
pub mod pipe_client;
pub mod proxy_trace;
#[cfg(debug_assertions)]
pub mod service_smoke;
mod session;
pub mod shell;
pub mod state;
pub mod theme;
pub mod timezone;
pub mod tray;
pub mod views;

pub use features::connections::ProxyConfigOpContext;
pub use features::notifications::format_notification_toast;
pub use session::{ElevatedSessionFactory, PipeClientFactory};

use crate::autostart::AutostartController;
use crate::brand::brand_icon_small;
use crate::elevation::open_file_location;
use crate::icons::ExeIconCache;
use crate::pipe_client::ServiceConnectionState;
use crate::state::{
    BackendMode, NavTab, NetFacetViewModel, Preferences, current_service_today_day,
    default_prefs_path,
};
use crate::theme::{Palette, ThemeMode, UiScale, sync_kit_theme, text_rem, ui_font};
use crate::views::apps_page::AppsTableDelegate;
use crate::views::connections_page::{ConnActiveDelegate, ConnHostsDelegate};
use crate::views::history_page::HistoryScrollTracker;
use crate::views::live_waveform_panel::LiveWaveformPanel;
use crate::views::other_pages::{OverviewEditBounds, OverviewPieHoverCheck, render_about_page};
use crate::views::overview_pie_panel::OverviewPiePanel;
use crate::views::settings_page::SettingsScrollTracker;
use crate::views::ui_kit::render_quick_return_pill;
use features::{
    apps::Apps, connections::Connections, history::History, notifications::Notifications,
    overview::Overview, settings::Settings,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::calendar::{CalendarState, Date as KitDate};
use gpui_kit::component::input::InputState;
use gpui_kit::component::slider::SliderState;
use gpui_kit::component::table::TableState;
use gpui_kit::component::{TitleBar, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    Bounds, Context, Entity, FocusHandle, Focusable, FontWeight, Modifiers, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, ScrollHandle, Subscription, Task, Window,
    WindowAppearance, actions, div, img, point, px,
};
use jiff::civil;
use netfacet_protocol::{TimeRange, WeekStart as ProtoWeekStart};
use netfacet_view_logic::history_nav::{WeekStart, yyyymmdd_to_ymd};
use netfacet_view_logic::overview_pie::OverviewSliceKey;
use session::Session;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

actions!(netfacet, [CloseOverlay, QuitApp, ResetUiScale]);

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
    settings: Settings,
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
    apps: Apps,
    connections: Connections,
    pub icon_cache: Rc<RefCell<ExeIconCache>>,
    icon_tasks: HashMap<String, Task<()>>,
    pub autostart: AutostartController,
    dragging_sidebar_split: bool,
    dragging_detail_split: bool,
    needs_service_today_widget_sync: bool,
    notifications: Notifications,
    overview: Overview,
    prefs_path: Option<PathBuf>,
    prefs_corrupt_pending_backup: bool,
    show_demo_badge: bool,
    session: Session,
    history: History,
    _date_picker_subs: [Subscription; 3],
    _appearance: Subscription,
    _device_inputs: [Subscription; 2],
}

impl Drop for NetFacetApp {
    fn drop(&mut self) {
        self.icon_tasks.clear();
        self.connections.stop_proxy_tasks();
        self.session.close();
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
        let conn_search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("进程、PID、地址、端口或状态"));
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
        let hist_exact_to_input = cx.new(|cx| InputState::new(window, cx).placeholder("止(0-24)"));
        let hist_daily_from_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("起(0-23)"));
        let hist_daily_to_input = cx.new(|cx| InputState::new(window, cx).placeholder("止(0-24)"));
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

        let make_range_calendar = |from_c: civil::Date,
                                   to_c: civil::Date,
                                   window: &mut Window,
                                   cx: &mut Context<Self>| {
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
                    sync_kit_theme(
                        sys,
                        this.vm.prefs.accent,
                        this.vm.prefs.ui_scale,
                        window,
                        cx,
                    );
                    this.sync_all_tables(cx);
                    this.sync_live_waveform_panels(cx);
                    cx.notify();
                }
            });
        });

        let settings = Settings::bind(
            &ui_scale_slider,
            &settings_search_input,
            &builtin_proxy_search_input,
            window,
            cx,
        );

        let apps = Apps::bind(
            &apps_search_input,
            &apps_calendar,
            &apps_table,
            awaiting_apps_root_menu,
            window,
            cx,
        );

        let device_inputs = Self::bind_device_inputs(&dev_search_input, &dev_scan_cidr_input, cx);

        // Observe CalendarState entities so every day click (both Start and End) live-updates
        // the controlled Popover's phase cue, selected summary, and Apply button enabled state.
        let s_ov_date = cx.observe(&overview_calendar, |_, _, cx| cx.notify());
        let s_hosts_date = cx.observe(&hosts_calendar, |_, _, cx| cx.notify());
        let s_date = cx.observe(&history_calendar, |_, _, cx| cx.notify());

        let connections = Connections::bind(
            &conn_search_input,
            &conn_active_table,
            &conn_hosts_table,
            window,
            cx,
        );

        let win_notif_enabled = vm.prefs.win_notifications;
        let pie_canvas_bounds = Rc::new(Cell::new(Bounds::default()));
        let (live_waveform_panel, focus_waveform_panel) = Self::build_waveforms(&vm, cx);
        let overview_pie_panel = Self::build_pie_panel(pie_canvas_bounds.clone(), pal, cx);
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
            settings,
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
            apps,
            connections,
            icon_cache,
            icon_tasks: HashMap::new(),
            autostart,
            dragging_sidebar_split: false,
            dragging_detail_split: false,
            needs_service_today_widget_sync: false,
            notifications: Notifications::new(win_notif_enabled),
            overview: Overview::default(),
            prefs_path,
            prefs_corrupt_pending_backup,
            show_demo_badge,
            session: Session::default(),
            history: History::default(),
            _date_picker_subs: [s_ov_date, s_hosts_date, s_date],
            _appearance: s_appearance,
            _device_inputs: device_inputs,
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

    const PART_TREND: u8 = 1 << 0;
    const PART_COMPOSITION: u8 = 1 << 1;
    const PART_CALENDAR: u8 = 1 << 2;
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
            self.sync_settings_for_render(window, cx);
        } else if self.vm.view.active_tab == NavTab::History {
            self.sync_history_scroll_for_render(window, cx);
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
            NavTab::Overview => self.render_overview(pal, est_table_w, cx),
            NavTab::Apps => self.render_apps(pal, cx),
            NavTab::History => self.render_history(pal, cx).into_any_element(),
            NavTab::Connections => self.render_connections(pal, cx),
            NavTab::Firewall => self.render_firewall(pal, cx),
            NavTab::Devices => self.render_devices(pal, cx),
            NavTab::Notifications => self.render_notifications(pal, cx),
            NavTab::Settings => self.render_settings(pal, cx),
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

        let detail = self.render_detail(pal, detail_overlay, cx);

        if self.icon_cache.borrow().has_pending_work() {
            let weak = cx.entity().downgrade();
            cx.defer(move |cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.pump_icon_loads(cx);
                });
            });
        }

        let brand_logo = img(brand_icon_small(
            (24. * window.scale_factor()).round() as u32
        ))
        .size(px(24.))
        .flex_shrink_0();

        let status_diag_popover = self.render_service_status(pal, cx);
        let disconnected_banner = match (&self.vm.data.mode, &self.vm.data.connection) {
            (BackendMode::LiveService, ServiceConnectionState::Disconnected { reason, detail }) => {
                Some((reason.label(), detail.clone()))
            }
            _ => None,
        };

        let focus_overlay = self.render_focus_overlay(pal, metrics, cx);

        let proxy_modal = self.render_proxy_catalog(pal, metrics, cx);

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
                    sync_kit_theme(
                        eff,
                        this.vm.prefs.accent,
                        this.vm.prefs.ui_scale,
                        window,
                        cx,
                    );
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
            .map(|root| Self::bind_apps_actions(root, cx))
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
