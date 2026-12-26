//! Desktop entry point. Only `--demo` selects the mock backend.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::{cell::RefCell, path::PathBuf, rc::Rc};

use gpui_kit::QuitMode;
use netfacet_app::{
    autostart::AUTOSTART_ARG,
    elevation::ElevatedLaunchContext,
    pipe_client::WakeSignal,
    shell::{DesktopShell, hide_window_to_tray, open_main_window, show_or_restore_window},
    state::{BackendMode, NavTab, Preferences, default_prefs_path},
    tray::{SystemNotifier, TrayController, TrayEvent, TrayStatusSnapshot},
};

struct LaunchArgs {
    demo: bool,
    autostart: bool,
    start_hidden: bool,
    enable_autostart: bool,
    configure_autostart: bool,
    prefs_path: PathBuf,
    admin_ctx: Option<ElevatedLaunchContext>,
    #[cfg(debug_assertions)]
    service_smoke_test: bool,
}

impl LaunchArgs {
    fn should_start_hidden(&self, prefs: &Preferences) -> bool {
        self.start_hidden || (self.autostart && prefs.autostart_hidden)
    }
}

fn parse_args() -> LaunchArgs {
    parse_args_from(std::env::args().skip(1))
}

fn parse_args_from(mut args: impl Iterator<Item = String>) -> LaunchArgs {
    let mut demo = false;
    let mut autostart = false;
    let mut start_hidden = false;
    let mut enable_autostart = false;
    let mut configure_autostart = false;
    let mut prefs_path = default_prefs_path();
    let mut admin_pipe = None;
    let mut admin_parent_pid = None;
    let mut admin_parent_ctime = None;
    let mut admin_nonce = None;
    let mut admin_digest = None;
    #[cfg(debug_assertions)]
    let mut service_smoke_test = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--demo" => demo = true,
            AUTOSTART_ARG => autostart = true,
            "--start-hidden" => start_hidden = true,
            "--enable-autostart" => enable_autostart = true,
            "--configure-autostart" => {
                enable_autostart = true;
                configure_autostart = true;
            }
            #[cfg(debug_assertions)]
            "--service-smoke-test" => service_smoke_test = true,
            "--prefs-path" => {
                if let Some(p) = args.next() {
                    prefs_path = PathBuf::from(p);
                }
            }
            "--admin-pipe" => admin_pipe = args.next(),
            "--admin-parent-pid" => {
                admin_parent_pid = args.next().and_then(|v| v.parse::<u32>().ok());
            }
            "--admin-parent-ctime" => {
                admin_parent_ctime = args.next().and_then(|v| v.parse::<u64>().ok());
            }
            "--admin-nonce" => admin_nonce = args.next(),
            "--admin-digest" => admin_digest = args.next(),
            _ => {}
        }
    }
    let admin_ctx = match (
        admin_pipe,
        admin_parent_pid,
        admin_parent_ctime,
        admin_nonce,
        admin_digest,
    ) {
        (Some(pipe_name), Some(parent_pid), Some(parent_ctime), Some(nonce), Some(digest)) => {
            Some(ElevatedLaunchContext {
                pipe_name,
                parent_pid,
                parent_ctime,
                nonce,
                digest,
            })
        }
        _ => None,
    };
    LaunchArgs {
        demo,
        autostart,
        start_hidden,
        enable_autostart,
        configure_autostart,
        prefs_path,
        admin_ctx,
        #[cfg(debug_assertions)]
        service_smoke_test,
    }
}

fn main() {
    let args = parse_args();
    if let Some(ctx) = args.admin_ctx.as_ref() {
        std::process::exit(netfacet_app::elevation::run_elevated_cli(ctx));
    }
    #[cfg(debug_assertions)]
    if args.service_smoke_test {
        std::process::exit(netfacet_app::service_smoke::run_service_smoke_test());
    }
    // The elevated helper never opens user-selected log paths. Normal desktop startup
    // records diagnostics beside its preferences, including isolated --prefs-path runs.
    if let Err(err) = netfacet_app::app_log::init(&args.prefs_path) {
        eprintln!("NetFacet diagnostics could not be initialized: {err}");
    }
    log::info!("desktop_start version={}", env!("CARGO_PKG_VERSION"));
    let loaded_prefs = Preferences::load_from_path(&args.prefs_path);
    let mut initial_prefs = loaded_prefs.prefs;
    let mut autostart_ok = true;
    if args.enable_autostart {
        let mut configured = initial_prefs.clone();
        configured.autostart_hidden = true;
        configured.start_with_windows = true;
        let result = netfacet_app::autostart::AutostartController::system_default()
            .enable_with_commit(|| {
                configured.save_to_path(&args.prefs_path, loaded_prefs.corrupt_source_preserved)
            });
        match result {
            Ok(_) => {
                log::info!("autostart_enabled");
                // Explicit installer selection only. Later Settings changes remain authoritative.
                initial_prefs = configured;
            }
            Err(error) => {
                log::error!("autostart_configuration_failed: {error}");
                autostart_ok = false;
                #[cfg(windows)]
                if !args.configure_autostart {
                    unsafe {
                        use windows::{Win32::UI::WindowsAndMessaging::*, core::w};
                        let _ = MessageBoxW(
                            None,
                            w!("无法注册登录时启动。请打开 NetFacet 设置重试。"),
                            w!("NetFacet"),
                            MB_OK | MB_ICONWARNING,
                        );
                    }
                }
            }
        }
    }
    if args.configure_autostart {
        log::info!("autostart_configuration_complete success={autostart_ok}");
        log::logger().flush();
        std::process::exit(if autostart_ok { 0 } else { 1 });
    }
    let mode = if args.demo {
        BackendMode::DemoMock
    } else {
        BackendMode::LiveService
    };
    let start_hidden_requested = args.should_start_hidden(&initial_prefs);

    gpui_kit::application()
        .with_quit_mode(QuitMode::Explicit)
        .with_assets(netfacet_app::brand::NetFacetAssets)
        .run(move |cx| {
            gpui_kit::init(cx);

            let tray_wake = WakeSignal::new();
            let tray = match TrayController::spawn(
                TrayStatusSnapshot {
                    window_visible: !start_hidden_requested,
                    low_memory_mode: initial_prefs.tray_low_memory_mode,
                    demo_mode: args.demo,
                },
                tray_wake.clone(),
            ) {
                Ok(t) => Some(t),
                Err(err) => {
                    log::error!("tray_initialization_failed: {err}");
                    None
                }
            };

            let system_notifier = tray
                .as_ref()
                .map(TrayController::system_notifier)
                .unwrap_or_else(|| SystemNotifier::unavailable("托盘宿主初始化失败"));

            let tray_registered = tray
                .as_ref()
                .is_some_and(TrayController::is_icon_registered);
            if let Some(err) = tray.as_ref().and_then(TrayController::registration_error) {
                log::warn!("tray_registration_failed: {err}");
            }

            log::info!("tray_registered={tray_registered}");
            let start_hidden_effective = start_hidden_requested && tray_registered;

            let shell = Rc::new(RefCell::new(DesktopShell::new(
                mode,
                args.demo,
                Some(args.prefs_path.clone()),
                tray,
                system_notifier,
                initial_prefs.win_notifications,
                !start_hidden_effective,
                initial_prefs.tray_low_memory_mode,
            )));

            // Ensure tray icon is deterministically removed (`NIM_DELETE`) on any app exit path.
            let shell_quit = shell.clone();
            cx.on_app_quit(move |_| {
                log::info!("desktop_exit service_unchanged=true");
                shell_quit.borrow_mut().shutdown_tray();
                async {}
            })
            .detach();

            // Event-driven tray message handler (0% idle CPU via `WakeSignal`).
            let shell_tray = shell.clone();
            cx.spawn(async move |cx| loop {
                tray_wake.wait().await;
                let events = {
                    let sh = shell_tray.borrow();
                    sh.tray
                        .as_ref()
                        .map(TrayController::drain_events)
                        .unwrap_or_default()
                };
                for ev in events {
                    let _ = cx.update(|cx| match ev {
                        TrayEvent::ShowWindow => {
                            show_or_restore_window(&shell_tray, None, cx);
                        }
                        TrayEvent::OpenNotifications => {
                            show_or_restore_window(
                                &shell_tray,
                                Some(NavTab::Notifications),
                                cx,
                            );
                        }
                        TrayEvent::HideToTray => {
                            hide_window_to_tray(&shell_tray, cx);
                        }
                        TrayEvent::SetLowMemoryMode(low_mem) => {
                            let app_opt = {
                                let mut sh = shell_tray.borrow_mut();
                                sh.low_memory_mode = low_mem;
                                sh.sync_tray_status();
                                if low_mem && !sh.window_visible && sh.window.is_none() {
                                    sh.start_low_mem_watcher_if_needed();
                                }
                                sh.app.clone()
                            };
                            if let Some(app) = app_opt {
                                let _ = app.update(cx, |this, cx| {
                                    this.vm.prefs.tray_low_memory_mode = low_mem;
                                    this.save_preferences();
                                    cx.notify();
                                });
                            }
                        }
                        TrayEvent::QuitApp => {
                            let mut sh = shell_tray.borrow_mut();
                            sh.quitting = true;
                            sh.release_window_handles();
                            sh.shutdown_tray();
                            drop(sh);
                            cx.quit();
                        }
                    });
                }
                if shell_tray.borrow().quitting {
                    break;
                }
            })
            .detach();

            if start_hidden_effective && initial_prefs.tray_low_memory_mode {
                shell.borrow_mut().start_low_mem_watcher_if_needed();
            } else {
                open_main_window(shell, start_hidden_effective, cx);
            }
        });
}

#[cfg(test)]
mod launch_tests {
    use super::*;

    #[test]
    fn tray_preference_only_applies_to_sign_in() {
        let mut prefs = Preferences::from_json(r#"{"start_with_windows":true,"start_hidden":false}"#)
            .unwrap();
        let login = parse_args_from(["--autostart".to_owned()].into_iter());
        assert!(login.should_start_hidden(&prefs));
        for args in [vec![], vec!["--demo"], vec!["--enable-autostart"]] {
            let launch = parse_args_from(args.into_iter().map(str::to_owned));
            assert!(!launch.should_start_hidden(&prefs));
        }

        prefs.autostart_hidden = false;
        let saved = Preferences::from_json(&prefs.to_json().unwrap()).unwrap();
        assert!(!login.should_start_hidden(&saved));
        let explicit = parse_args_from(["--start-hidden".to_owned()].into_iter());
        assert!(explicit.should_start_hidden(&saved));
    }

    #[test]
    fn installer_configuration_is_explicit_and_does_not_require_a_window() {
        let plain = parse_args_from(std::iter::empty());
        assert!(!plain.configure_autostart && !plain.enable_autostart);
        let configured = parse_args_from(["--configure-autostart".to_owned()].into_iter());
        assert!(configured.configure_autostart && configured.enable_autostart);
        assert!(configured.admin_ctx.is_none());
    }
}
