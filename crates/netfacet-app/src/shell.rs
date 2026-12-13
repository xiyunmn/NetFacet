//! The shell owns window subscriptions. In low-memory mode the tray takes over notifications until the window reopens.

use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex},
};

use gpui_kit::{
    AnyWindowHandle, App, Bounds, Context, Entity, Pixels, Subscription, Window, WindowBounds,
    WindowOptions, WindowVisibility, component::TitleBar, point, prelude::*, px, size,
};

use crate::{
    NetFacetApp,
    state::{BackendMode, NavTab},
    tray::{
        NotificationDedupState, SystemNotifier, TrayController, TrayNotificationWatcher, hide_hwnd,
        show_hwnd_async, window_hwnd,
    },
};

pub type AppCreatedHook = Rc<dyn Fn(&mut NetFacetApp, &mut Context<NetFacetApp>)>;
pub type LowMemWatcherFactory =
    Rc<dyn Fn(Arc<Mutex<NotificationDedupState>>, SystemNotifier) -> TrayNotificationWatcher>;

pub struct DesktopShell {
    pub mode: BackendMode,
    pub show_demo_badge: bool,
    pub prefs_path: Option<PathBuf>,
    pub tray: Option<TrayController>,
    pub tray_available_override: Option<bool>,
    pub system_notifier: SystemNotifier,
    pub notif_dedup: Arc<Mutex<NotificationDedupState>>,
    pub low_mem_notif_watcher: Option<TrayNotificationWatcher>,
    pub low_mem_watcher_factory: Option<LowMemWatcherFactory>,
    pub on_app_created: Option<AppCreatedHook>,
    pub window: Option<AnyWindowHandle>,
    pub app: Option<Entity<NetFacetApp>>,
    pub hwnd: Option<isize>,
    pub window_subscriptions: Vec<Subscription>,
    pub window_visible: bool,
    pub low_memory_mode: bool,
    pub quitting: bool,
    pub saved_tab: NavTab,
    pub saved_bounds: Option<WindowBounds>,
}

impl DesktopShell {
    pub fn new(
        mode: BackendMode,
        show_demo_badge: bool,
        prefs_path: Option<PathBuf>,
        tray: Option<TrayController>,
        system_notifier: SystemNotifier,
        win_notifications_enabled: bool,
        window_visible: bool,
        low_memory_mode: bool,
    ) -> Self {
        Self {
            mode,
            show_demo_badge,
            prefs_path,
            tray,
            tray_available_override: None,
            system_notifier,
            notif_dedup: Arc::new(Mutex::new(NotificationDedupState::new(
                win_notifications_enabled,
            ))),
            low_mem_notif_watcher: None,
            low_mem_watcher_factory: None,
            on_app_created: None,
            window: None,
            app: None,
            hwnd: None,
            window_subscriptions: Vec::new(),
            window_visible,
            low_memory_mode,
            quitting: false,
            saved_tab: NavTab::Overview,
            saved_bounds: None,
        }
    }

    pub fn is_tray_available(&self) -> bool {
        if let Some(ov) = self.tray_available_override {
            return ov;
        }
        self.tray
            .as_ref()
            .is_some_and(TrayController::is_icon_registered)
    }

    pub fn sync_tray_status(&self) {
        if let Some(tray) = &self.tray {
            tray.update_status(
                self.window_visible,
                self.low_memory_mode,
                self.mode == BackendMode::DemoMock,
            );
        }
    }

    pub fn stop_low_mem_watcher(&mut self) {
        if let Some(mut watcher) = self.low_mem_notif_watcher.take() {
            watcher.stop();
        }
    }

    /// Starts the lightweight service notification watcher ONLY when no GPUI window/Entity is
    /// alive (Low-Memory hide or Low-Memory `start_hidden` startup) and `win_notifications` is on.
    pub fn start_low_mem_watcher_if_needed(&mut self) {
        if self.quitting
            || self.mode != BackendMode::LiveService
            || !self.low_memory_mode
            || self.window_visible
            || self.window.is_some()
            || self.app.is_some()
        {
            return;
        }
        let enabled = self.notif_dedup.lock().unwrap().enabled;
        if !enabled || self.low_mem_notif_watcher.is_some() {
            return;
        }
        let watcher = if let Some(factory) = &self.low_mem_watcher_factory {
            factory(Arc::clone(&self.notif_dedup), self.system_notifier.clone())
        } else {
            TrayNotificationWatcher::spawn_live(
                Arc::clone(&self.notif_dedup),
                self.system_notifier.clone(),
            )
        };
        self.low_mem_notif_watcher = Some(watcher);
    }

    /// Deterministically releases all GPUI window handles, Entity refs, and window subscriptions.
    pub fn release_window_handles(&mut self) {
        self.window_subscriptions.clear();
        self.window = None;
        self.app = None;
        self.hwnd = None;
        self.window_visible = false;
    }

    pub fn shutdown_tray(&mut self) {
        self.stop_low_mem_watcher();
        self.window_subscriptions.clear();
        if let Some(mut tray) = self.tray.take() {
            tray.shutdown();
        }
    }
}

/// Computes a comfortable, DPI-aware initial window size & centered position strictly inside
/// the display's usable work area (`display.visible_bounds()`, which already applies Windows DPI
/// scaling and excludes the taskbar).
pub fn compute_comfortable_initial_bounds(work_area: Bounds<Pixels>) -> Bounds<Pixels> {
    let work_w = f32::from(work_area.size.width).max(320.0);
    let work_h = f32::from(work_area.size.height).max(240.0);
    let pad_x = if work_w >= 1400.0 { 48.0 } else { 32.0 };
    let pad_y = if work_h >= 780.0 { 40.0 } else { 28.0 };
    let max_w = (work_w - pad_x).max(work_w * 0.90).min(work_w);
    let max_h = (work_h - pad_y).max(work_h * 0.90).min(work_h);

    let frac_w = if work_w <= 1360.0 { 0.86 } else { 0.80 };
    let frac_h = if work_h <= 740.0 { 0.88 } else { 0.85 };

    let w = (work_w * frac_w).clamp(960.0, 1440.0).min(max_w).round();
    let h = (work_h * frac_h).clamp(600.0, 880.0).min(max_h).round();

    let origin_x = f32::from(work_area.origin.x) + ((work_w - w).max(0.0) * 0.5).floor();
    let origin_y = f32::from(work_area.origin.y) + ((work_h - h).max(0.0) * 0.5).floor();
    Bounds::new(point(px(origin_x), px(origin_y)), size(px(w), px(h)))
}

/// Preserves user's saved bounds across Low-Memory hide/restore while clamping its size and
/// origin into the best matching visible display work area so it never restores off-screen or
/// behind the taskbar after display/DPI changes.
pub fn clamp_saved_window_bounds(
    saved: WindowBounds,
    work_areas: &[Bounds<Pixels>],
) -> WindowBounds {
    if work_areas.is_empty() {
        return saved;
    }
    let overlap_area = |a: Bounds<Pixels>, b: Bounds<Pixels>| -> f32 {
        let x0 = f32::from(a.origin.x).max(f32::from(b.origin.x));
        let y0 = f32::from(a.origin.y).max(f32::from(b.origin.y));
        let x1 = (f32::from(a.origin.x) + f32::from(a.size.width))
            .min(f32::from(b.origin.x) + f32::from(b.size.width));
        let y1 = (f32::from(a.origin.y) + f32::from(a.size.height))
            .min(f32::from(b.origin.y) + f32::from(b.size.height));
        (x1 - x0).max(0.0) * (y1 - y0).max(0.0)
    };
    let clamp_rect = |b: Bounds<Pixels>| -> Bounds<Pixels> {
        let target = work_areas
            .iter()
            .copied()
            .max_by(|a, c| {
                overlap_area(b, *a)
                    .partial_cmp(&overlap_area(b, *c))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .filter(|r| overlap_area(b, *r) > 0.0)
            .unwrap_or(work_areas[0]);

        let work_x = f32::from(target.origin.x);
        let work_y = f32::from(target.origin.y);
        let work_w = f32::from(target.size.width).max(320.0);
        let work_h = f32::from(target.size.height).max(240.0);
        let w = f32::from(b.size.width).clamp(320.0, work_w);
        let h = f32::from(b.size.height).clamp(240.0, work_h);
        let x = f32::from(b.origin.x).clamp(work_x, work_x + (work_w - w).max(0.0));
        let y = f32::from(b.origin.y).clamp(work_y, work_y + (work_h - h).max(0.0));
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    };

    match saved {
        WindowBounds::Windowed(b) => WindowBounds::Windowed(clamp_rect(b)),
        WindowBounds::Maximized(b) => WindowBounds::Maximized(clamp_rect(b)),
        WindowBounds::Fullscreen(b) => WindowBounds::Fullscreen(clamp_rect(b)),
    }
}

pub fn build_window_options(saved_bounds: Option<WindowBounds>, cx: &App) -> WindowOptions {
    let mut work_areas: Vec<Bounds<Pixels>> = Vec::new();
    let mut primary_id = None;
    if let Some(primary) = cx.primary_display() {
        primary_id = Some(primary.id());
        work_areas.push(primary.visible_bounds());
    }
    for disp in cx.displays() {
        if primary_id != Some(disp.id()) {
            work_areas.push(disp.visible_bounds());
        }
    }

    let resolved_bounds = match saved_bounds {
        Some(sb) => clamp_saved_window_bounds(sb, &work_areas),
        None => match work_areas.first().copied() {
            Some(wa) => WindowBounds::Windowed(compute_comfortable_initial_bounds(wa)),
            None => WindowBounds::Windowed(Bounds::centered(None, size(px(1220.), px(760.)), cx)),
        },
    };

    let (min_w, min_h) = match work_areas.first().copied() {
        Some(wa) => (
            f32::from(wa.size.width).min(960.0).max(640.0),
            f32::from(wa.size.height).min(600.0).max(460.0),
        ),
        None => (960.0, 600.0),
    };

    let mut opts = WindowOptions {
        window_bounds: Some(resolved_bounds),
        window_min_size: Some(size(px(min_w), px(min_h))),
        // Visible monitoring charts follow the display cadence, including a second monitor.
        // Hidden/minimized windows stop their animation loops via visibility notifications.
        inactive_frame_interval: None,
        low_power_frame_interval: None,
        ..TitleBar::window_options()
    };
    if let Some(tb) = opts.titlebar.as_mut() {
        tb.title = Some("NetFacet".into());
    }
    opts
}

/// Attaches weak-referenced close and visibility lifecycle handlers to `window` and stores the
/// visibility `Subscription` explicitly on `DesktopShell` (never `std::mem::forget`).
fn attach_window_to_shell(
    shell_rc: Rc<RefCell<DesktopShell>>,
    window: &mut Window,
    app: &Entity<NetFacetApp>,
    launch: Launch,
    cx: &mut App,
) {
    let hwnd = window_hwnd(window);
    if let Some(h) = hwnd {
        crate::brand::apply_window_brand_icon(h);
    }
    {
        let mut sh = shell_rc.borrow_mut();
        sh.stop_low_mem_watcher();
        sh.window_subscriptions.clear();
        sh.window = Some(window.window_handle());
        sh.app = Some(app.clone());
        sh.hwnd = hwnd;
        sh.low_memory_mode = app.read(cx).vm.prefs.tray_low_memory_mode;
        sh.window_visible = launch != Launch::Hidden;
        sh.sync_tray_status();
    }

    if launch == Launch::Hidden {
        if let Some(h) = hwnd {
            hide_hwnd(h);
        }
    } else if launch == Launch::Restore {
        if let Some(h) = hwnd {
            show_hwnd_async(h);
        }
        window.activate_window();
    }

    // Intercept native window Close button according to `close_to_tray` and memory mode.
    // Captures ONLY `WeakEntity<NetFacetApp>` so the callback never prolongs Entity lifetime.
    let app_close = app.downgrade();
    let shell_close = shell_rc.clone();
    window.on_window_should_close(cx, move |window, cx| {
        let (quitting, tray_available) = {
            let sh = shell_close.borrow();
            (sh.quitting, sh.is_tray_available())
        };
        if quitting {
            return true;
        }
        let Some(app_ent) = app_close.upgrade() else {
            return true;
        };
        let (close_to_tray, low_mem) = {
            let prefs = &app_ent.read(cx).vm.prefs;
            (prefs.close_to_tray, prefs.tray_low_memory_mode)
        };
        // Never strand the user with a hidden window if no tray icon is registered!
        if !close_to_tray || !tray_available {
            let mut sh = shell_close.borrow_mut();
            sh.quitting = true;
            sh.release_window_handles();
            sh.shutdown_tray();
            cx.quit();
            return true;
        }
        {
            let mut sh = shell_close.borrow_mut();
            sh.saved_tab = app_ent.read(cx).vm.view.active_tab;
            sh.saved_bounds = Some(window.window_bounds());
            sh.low_memory_mode = low_mem;
        }
        let _ = app_ent.update(cx, |this, cx| {
            this.save_preferences();
            this.on_window_hidden_to_tray(cx);
        });
        drop(app_ent);
        if low_mem {
            let mut sh = shell_close.borrow_mut();
            sh.release_window_handles();
            sh.sync_tray_status();
            sh.start_low_mem_watcher_if_needed();
            true
        } else {
            if let Some(h) = window_hwnd(window) {
                hide_hwnd(h);
            }
            let mut sh = shell_close.borrow_mut();
            sh.window_visible = false;
            sh.sync_tray_status();
            false
        }
    });

    // Observe minimize / hide / restore transitions: always unsubscribe live pipe while hidden.
    // Captures ONLY `WeakEntity<NetFacetApp>`, and the Subscription is stored on `DesktopShell`.
    let app_vis = app.downgrade();
    let shell_vis = shell_rc.clone();
    let vis_sub = window.observe_window_visibility(move |visibility, _window, cx| {
        let Some(app_ent) = app_vis.upgrade() else {
            return;
        };
        match visibility {
            WindowVisibility::Hidden => {
                // Native minimization keeps the window and taskbar button alive. Only an
                // explicit Close/Hide-to-tray action may hide or destroy the HWND.
                // Suspending foreground updates here also covers native minimization.
                let _ = app_ent.update(cx, |this, cx| {
                    this.on_window_hidden_to_tray(cx);
                });
            }
            WindowVisibility::Visible => {
                let was_hidden =
                    !shell_vis.borrow().window_visible || app_ent.read(cx).is_window_hidden();
                if was_hidden {
                    {
                        let mut sh = shell_vis.borrow_mut();
                        sh.window_visible = true;
                        sh.sync_tray_status();
                    }
                    let _ = app_ent.update(cx, |this, cx| {
                        this.on_window_restored_from_tray(cx);
                    });
                }
            }
        }
    });
    shell_rc.borrow_mut().window_subscriptions.push(vis_sub);
}

pub fn hide_window_to_tray(shell_rc: &Rc<RefCell<DesktopShell>>, cx: &mut App) {
    let (win_handle, app_ent, hwnd_opt, low_mem) = {
        let mut sh = shell_rc.borrow_mut();
        let low_mem = sh
            .app
            .as_ref()
            .map(|a| a.read(cx).vm.prefs.tray_low_memory_mode)
            .unwrap_or(sh.low_memory_mode);
        sh.low_memory_mode = low_mem;
        if let Some(app) = sh.app.as_ref() {
            sh.saved_tab = app.read(cx).vm.view.active_tab;
        }
        (sh.window, sh.app.clone(), sh.hwnd, low_mem)
    };

    if let Some(app) = app_ent {
        let _ = app.update(cx, |this, cx| {
            this.save_preferences();
            this.on_window_hidden_to_tray(cx);
        });
    }

    if low_mem {
        // Low-Memory mode: genuinely destroy GPUI window + D3D11 surface, release all subscriptions
        // and strong Entity handles, and hand off notification watching to `TrayNotificationWatcher`.
        if let Some(handle) = win_handle {
            let _ = handle.update(cx, |_, window, _| {
                shell_rc.borrow_mut().saved_bounds = Some(window.window_bounds());
                window.remove_window();
            });
        }
        let mut sh = shell_rc.borrow_mut();
        sh.release_window_handles();
        sh.sync_tray_status();
        sh.start_low_mem_watcher_if_needed();
    } else {
        // Balanced mode: keep warm window handle & GPUI tree, hide HWND immediately (<200ms wake).
        if let Some(hwnd) = hwnd_opt {
            hide_hwnd(hwnd);
        }
        let mut sh = shell_rc.borrow_mut();
        sh.window_visible = false;
        sh.sync_tray_status();
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Launch { Visible, Hidden, Restore }

pub fn open_main_window(shell: Rc<RefCell<DesktopShell>>, start_hidden: bool, cx: &mut App) {
    let launch = if start_hidden { Launch::Hidden } else { Launch::Visible };
    open_window(shell, launch, None, cx);
}

fn open_window(
    shell_rc: Rc<RefCell<DesktopShell>>,
    launch: Launch,
    target_tab: Option<NavTab>,
    cx: &mut App,
) {
    let (
        mode,
        show_demo_badge,
        prefs_path,
        saved_tab,
        saved_bounds,
        notifier,
        notif_dedup,
        on_app_created,
    ) = {
        let mut sh = shell_rc.borrow_mut();
        // Always stop the Low-Memory watcher BEFORE opening the main window so we never run two watchers.
        sh.stop_low_mem_watcher();
        (
            sh.mode,
            sh.show_demo_badge,
            sh.prefs_path.clone(),
            target_tab.unwrap_or(sh.saved_tab),
            sh.saved_bounds,
            sh.system_notifier.clone(),
            Arc::clone(&sh.notif_dedup),
            sh.on_app_created.clone(),
        )
    };
    let opts = build_window_options(saved_bounds, cx);
    let shell_for_open = shell_rc.clone();

    let task = gpui_kit::open_window(opts, cx, move |window, cx| {
        let app = cx.new(|cx| {
            let mut app = if let Some(path) = prefs_path.clone() {
                NetFacetApp::with_prefs_path_and_mode(path, mode, show_demo_badge, window, cx)
            } else {
                NetFacetApp::with_preferences_and_mode(
                    crate::state::Preferences::default(),
                    mode,
                    show_demo_badge,
                    window,
                    cx,
                )
            };
            app.set_system_notifier(notifier.clone(), Arc::clone(&notif_dedup));
            if let Some(hook) = &on_app_created {
                hook(&mut app, cx);
            }
            if saved_tab != NavTab::Overview {
                app.switch_tab(saved_tab, cx);
            }
            if launch == Launch::Hidden {
                app.on_window_hidden_to_tray(cx);
            } else {
                app.start_live_backend(cx);
            }
            app
        });

        attach_window_to_shell(
            shell_for_open,
            window,
            &app,
            launch,
            cx,
        );

        app
    });
    task.detach_and_log_err(cx);
}

pub fn show_or_restore_window(
    shell_rc: &Rc<RefCell<DesktopShell>>,
    target_tab: Option<NavTab>,
    cx: &mut App,
) {
    let existing = {
        let sh = shell_rc.borrow();
        (sh.window, sh.app.clone(), sh.hwnd)
    };
    if let (Some(win_handle), Some(app_ent), hwnd_opt) = existing {
        // Balanced mode fast restore (<200ms target): show existing HWND, activate, resume live bootstrap.
        if let Some(hwnd) = hwnd_opt {
            show_hwnd_async(hwnd);
        }
        {
            let mut sh = shell_rc.borrow_mut();
            sh.window_visible = true;
            sh.sync_tray_status();
        }
        let _ = app_ent.update(cx, |this, cx| {
            this.on_window_restored_from_tray(cx);
            if let Some(tab) = target_tab {
                this.switch_tab(tab, cx);
            }
        });
        let _ = win_handle.update(cx, |_, window, _| {
            window.activate_window();
        });
    } else {
        // Low-Memory mode restore: recreate GPUI window & D3D11 surface from saved state and re-bootstrap.
        open_window(shell_rc.clone(), Launch::Restore, target_tab, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comfortable_initial_bounds_scales_cleanly_and_centers_in_work_area() {
        let cases = [
            // (label, work_origin_x, work_origin_y, work_w, work_h)
            ("1080p@100%", 0.0_f32, 0.0_f32, 1920.0_f32, 1040.0_f32),
            ("1080p@125%", 0.0, 0.0, 1536.0, 824.0),
            ("1080p@150%", 0.0, 0.0, 1280.0, 680.0),
            ("1440p@125%", 0.0, 0.0, 2048.0, 1112.0),
            ("768p@100%_top_taskbar", 0.0, 40.0, 1366.0, 728.0),
        ];
        for (label, ox, oy, ww, wh) in cases {
            let wa = Bounds::new(point(px(ox), px(oy)), size(px(ww), px(wh)));
            let b = compute_comfortable_initial_bounds(wa);
            let x = f32::from(b.origin.x);
            let y = f32::from(b.origin.y);
            let w = f32::from(b.size.width);
            let h = f32::from(b.size.height);

            assert!(
                w <= ww && h <= wh,
                "{label}: {w}x{h} overflowed work area {ww}x{wh}"
            );
            assert!(
                x >= ox && y >= oy && x + w <= ox + ww + 0.5 && y + h <= oy + wh + 0.5,
                "{label}: bounds ({x},{y}) {w}x{h} outside work area ({ox},{oy}) {ww}x{wh}"
            );
            // Centered horizontally & vertically within 1px rounding tolerance
            let center_x = x + w * 0.5;
            let center_y = y + h * 0.5;
            assert!(
                (center_x - (ox + ww * 0.5)).abs() <= 1.0,
                "{label}: x not centered"
            );
            assert!(
                (center_y - (oy + wh * 0.5)).abs() <= 1.0,
                "{label}: y not centered"
            );
            assert!(
                w >= 1000.0 && h >= 580.0,
                "{label}: unexpectedly tiny {w}x{h}"
            );
        }
    }

    #[test]
    fn clamp_saved_window_bounds_keeps_visible_bounds_and_recovers_offscreen_window() {
        let primary = Bounds::new(point(px(0.), px(0.)), size(px(1536.), px(824.)));
        let areas = [primary];

        // Normal visible bounds preserved intact
        let good = WindowBounds::Windowed(Bounds::new(
            point(px(120.), px(60.)),
            size(px(1280.), px(720.)),
        ));
        let restored = clamp_saved_window_bounds(good, &areas);
        assert_eq!(restored, good);

        // Off-screen (e.g. disconnected second display) and oversized bounds clamped cleanly inside primary
        let offscreen = WindowBounds::Windowed(Bounds::new(
            point(px(2600.), px(-200.)),
            size(px(1900.), px(1100.)),
        ));
        let WindowBounds::Windowed(clamped) = clamp_saved_window_bounds(offscreen, &areas) else {
            panic!("expected Windowed");
        };
        assert!(f32::from(clamped.origin.x) >= 0.0);
        assert!(f32::from(clamped.origin.y) >= 0.0);
        assert!(f32::from(clamped.size.width) <= 1536.0);
        assert!(f32::from(clamped.size.height) <= 824.0);
        assert!(f32::from(clamped.origin.x + clamped.size.width) <= 1536.5);
        assert!(f32::from(clamped.origin.y + clamped.size.height) <= 824.5);
    }
}
