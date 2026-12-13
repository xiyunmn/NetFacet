use super::*;

#[gpui_kit::test]
fn live_service_disconnected_never_falls_back_to_mock_and_marks_service_unavailable(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    let mut content = None;
    let handle = cx.open_window(size(px(1280.), px(820.)), |window, cx: &mut Context<Root>| {
        let view = cx.new(|cx| {
            let mut app = NetFacetApp::with_preferences_and_mode(
                Preferences::default(),
                netfacet_app::state::BackendMode::LiveService,
                false,
                window,
                cx,
            );
            app.vm.data.connection = netfacet_app::pipe_client::ServiceConnectionState::Disconnected {
                reason: netfacet_app::pipe_client::DisconnectReason::ServiceUnavailable,
                detail: "服务未运行".into(),
            };
            app
        });
        content = Some(view.clone());
        Root::new(view, window, cx)
    });
    let app = content.unwrap();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(app.read(cx).vm.data.backend.is_none());
        assert!(app.read(cx).vm.data.apps.is_empty());
        assert!(window.try_find("service-disconnected-banner").is_some());

        // History page shows `—` (not fake 0 B) and explicit disconnected notice
        window.click(("nav-tab", NavTab::History as usize), cx);
        window.render_frame(cx);
        assert_eq!(window.find("hist-summary-total").label(), Some("—"));
        assert!(window.try_find("hist-disconnected-notice").is_some());

        // All pages are wired to real protocol states (zero legacy p2-*-unavailable stubs)
        // and display truthful disconnected status notices instead of fake rows.
        window.click(("nav-tab", NavTab::Connections as usize), cx);
        window.render_frame(cx);
        assert!(window.try_find("p2-connections-unavailable").is_none());
        assert!(window.try_find("conn-status-notice").is_some());

        window.click(("nav-tab", NavTab::Firewall as usize), cx);
        window.render_frame(cx);
        assert!(window.try_find("p2-firewall-unavailable").is_none());
        assert!(window.try_find("fw-status-notice").is_some());

        window.click(("nav-tab", NavTab::Devices as usize), cx);
        window.render_frame(cx);
        assert!(window.try_find("p2-devices-unavailable").is_none());
        assert!(window.try_find("dev-status-notice").is_some());

        window.click(("nav-tab", NavTab::Notifications as usize), cx);
        window.render_frame(cx);
        assert!(window.try_find("p2-notifications-unavailable").is_none());
        assert!(window.try_find("notif-status-notice").is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn start_hidden_balanced_first_restore_starts_live_backend_without_manual_reconnect(
    cx: &mut TestAppContext,
) {
    use netfacet_app::pipe_client::{PipeClientHandle, PipeCommand, PipeEvent, PipeTestDriver};
    use netfacet_protocol::{Hello, PROTOCOL_VERSION, Permissions};
    use std::cell::RefCell;
    use std::rc::Rc;

    cx.update(gpui_kit::init);
    let created_count = Rc::new(RefCell::new(0usize));
    let drivers: Rc<RefCell<Vec<PipeTestDriver>>> = Rc::new(RefCell::new(Vec::new()));
    let created_cb = created_count.clone();
    let drivers_cb = drivers.clone();

    let mut content = None;
    let handle = cx.open_window(size(px(1280.), px(820.)), |window, cx: &mut Context<Root>| {
        let view = cx.new(|cx| {
            let mut prefs = Preferences::default();
            prefs.start_hidden = true;
            prefs.tray_low_memory_mode = false;
            let mut app = NetFacetApp::with_preferences_and_mode(
                prefs,
                netfacet_app::state::BackendMode::LiveService,
                false,
                window,
                cx,
            );
            app.set_pipe_factory(move |wake| {
                *created_cb.borrow_mut() += 1;
                let (pipe, driver) = PipeClientHandle::controllable(wake);
                drivers_cb.borrow_mut().push(driver);
                pipe
            });
            // Mirrors `main.rs` Balanced `start_hidden = true` launch path.
            app.on_window_hidden_to_tray(cx);
            app
        });
        content = Some(view.clone());
        Root::new(view, window, cx)
    });
    let app = content.unwrap();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(app.read(cx).is_window_hidden());
        assert_eq!(
            *created_count.borrow(),
            0,
            "start_hidden=true must not create pipe client while hidden"
        );
        assert!(!app.read(cx).has_live_pipe());
        assert!(!app.read(cx).has_pipe_task());

        // First tray restore must start the live pipe backend automatically (no manual reconnect!).
        app.update(cx, |this, cx| {
            this.on_window_restored_from_tray(cx);
        });
        window.render_frame(cx);

        assert!(!app.read(cx).is_window_hidden());
        assert_eq!(
            *created_count.borrow(),
            1,
            "first restore from hidden Balanced mode must create exactly one pipe client"
        );
        assert!(app.read(cx).has_live_pipe());
        assert!(app.read(cx).has_pipe_task());

        // Verify initial connect + live subscription + notification watch commands were issued.
        let cmds = drivers.borrow()[0].drain_commands();
        assert!(
            cmds.iter().any(|c| matches!(c, PipeCommand::Connect)),
            "first restore must issue Connect"
        );
        assert!(
            cmds.iter().any(|c| matches!(c, PipeCommand::SubscribeLive(_))),
            "first restore must issue SubscribeLive"
        );
        assert!(
            cmds.iter()
                .any(|c| matches!(c, PipeCommand::WatchNotifications { enabled: true })),
            "first restore must issue WatchNotifications(true)"
        );

        // Deliver Connected event deterministically through the controllable pipe driver.
        drivers.borrow()[0].push_event(PipeEvent::Connected(Hello {
            protocol_version: PROTOCOL_VERSION,
            service_version: "0.1.0".into(),
            service_epoch: "epoch-start-hidden".into(),
            now_ms: 1_765_368_000_000,
            history_time_zone: "China Standard Time".into(),
            permissions: Permissions {
                read: true,
                manage_machine: false,
            },
            components: vec![],
            max_frame_bytes: 4 * 1024 * 1024,
        }));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            app.read(cx).vm.data.connection.is_connected(),
            "controllable pipe Connected event must transition UI into Connected state"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn standard_user_live_readonly_opens_uac_confirm_dialog_without_silent_elevation(
    cx: &mut TestAppContext,
) {
    use netfacet_app::pipe_client::{ServiceConnectionState, ServiceSessionInfo};
    use netfacet_protocol::Permissions;

    cx.update(gpui_kit::init);
    let mut content = None;
    let handle = cx.open_window(size(px(1280.), px(820.)), |window, cx: &mut Context<Root>| {
        let view = cx.new(|cx| {
            let mut app = NetFacetApp::with_preferences_and_mode(
                Preferences::default(),
                netfacet_app::state::BackendMode::LiveService,
                false,
                window,
                cx,
            );
            app.vm.data.connection = ServiceConnectionState::Connected(ServiceSessionInfo {
                service_version: "0.1.0".into(),
                service_epoch: "epoch-test".into(),
                history_time_zone: "China Standard Time".into(),
                permissions: Permissions {
                    read: true,
                    manage_machine: false,
                },
                components: vec![],
                live_subscription_id: None,
                live_bootstrapping: false,
                live_sample_interval_ms: 1000,
                live_retained_from_ms: None,
                live_gap_notice: None,
            });
            app.vm.data.firewall_management_enabled = true;
            app
        });
        content = Some(view.clone());
        Root::new(view, window, cx)
    });
    let app = content.unwrap();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::Firewall as usize), cx);
        window.render_frame(cx);

        // Standard user clicking admin switch must open explicit UAC confirmation dialog
        window.click("fw-mgmt-switch", cx);
        window.render_frame(cx);
        assert!(
            window.try_find("uac-confirm-body").is_some(),
            "read-only standard user must be shown explicit one-shot UAC confirmation dialog"
        );
        assert!(window.try_find("uac-dlg-run").is_some());
        assert!(window.try_find("uac-dlg-cancel").is_some());
        assert!(
            app.read(cx).vm.data.firewall_management_enabled,
            "state must NOT mutate before UAC elevation succeeds"
        );

        // Cancelling closes dialog without launching OS UAC
        window.click("uac-dlg-cancel", cx);
        window.render_frame(cx);
        assert!(window.try_find("uac-confirm-body").is_none());
        assert!(!app.read(cx).vm.view.uac_elevating);
    })
    .unwrap();
}

#[gpui_kit::test]
fn uac_run_job_streaming_cancel_and_owner_direct_cancel(cx: &mut TestAppContext) {
    use netfacet_app::{
        elevation::{
            ElevatedAction, ElevatedOutcome, ElevatedSessionHandle, ElevatedSessionTestDriver,
            ElevatedUiEvent,
        },
        pipe_client::{JobPurpose, PipeClientHandle, PipeCommand, PipeEvent, PipeTestDriver},
        state::{BackendMode, JobOwner},
    };
    use netfacet_protocol::{
        AdapterClass, ApiError, ErrorCode, Hello, JobAccepted, JobKind, JobState, JobStatus,
        NetworkIdentity, NetworkRow, PROTOCOL_VERSION, Page, Permissions, Request,
    };
    use std::{cell::RefCell, rc::Rc};

    cx.update(gpui_kit::init);
    let pipe_drivers: Rc<RefCell<Vec<PipeTestDriver>>> = Rc::new(RefCell::new(Vec::new()));
    let pipe_drivers_cb = pipe_drivers.clone();
    let uac_actions: Rc<RefCell<Vec<ElevatedAction>>> = Rc::new(RefCell::new(Vec::new()));
    let uac_actions_cb = uac_actions.clone();
    let uac_drivers: Rc<RefCell<Vec<ElevatedSessionTestDriver>>> =
        Rc::new(RefCell::new(Vec::new()));
    let uac_drivers_cb = uac_drivers.clone();

    let mut content = None;
    let handle = cx.open_window(size(px(1280.), px(820.)), |window, cx: &mut Context<Root>| {
        let view = cx.new(|cx| {
            let mut app = NetFacetApp::with_preferences_and_mode(
                Preferences::default(),
                BackendMode::LiveService,
                false,
                window,
                cx,
            );
            app.set_pipe_factory(move |wake| {
                let (pipe, driver) = PipeClientHandle::controllable(wake);
                pipe_drivers_cb.borrow_mut().push(driver);
                pipe
            });
            app.set_elevated_session_factory(move |action, wake| {
                uac_actions_cb.borrow_mut().push(action.clone());
                let (sess, driver) = ElevatedSessionHandle::controllable(wake);
                uac_drivers_cb.borrow_mut().push(driver);
                sess
            });
            app.start_live_backend(cx);
            app
        });
        content = Some(view.clone());
        Root::new(view, window, cx)
    });
    let app = content.unwrap();

    // Connect as standard user (read-only) with 1 connected physical adapter.
    pipe_drivers.borrow()[0].push_event(PipeEvent::Connected(Hello {
        protocol_version: PROTOCOL_VERSION,
        service_version: "0.1.0".into(),
        service_epoch: "epoch-uac".into(),
        now_ms: 1_765_368_000_000,
        history_time_zone: "China Standard Time".into(),
        permissions: Permissions {
            read: true,
            manage_machine: false,
        },
        components: vec![],
        max_frame_bytes: 4 * 1024 * 1024,
    }));
    pipe_drivers.borrow()[0].push_event(PipeEvent::NetworksLoaded(Ok(Page {
        rows: vec![NetworkRow {
            id: 11,
            name: "Ethernet".into(),
            identity: NetworkIdentity::Adapter {
                interface_guid: "{11000000-0000-0000-0000-000000000001}".into(),
                class: AdapterClass::Physical,
            },
            connected: true,
            removed: false,
            linked_ids: vec![],
        }],
        next_cursor: None,
        snapshot_id: "net-1".into(),
        as_of_ms: 1_765_368_000_000,
    })));
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let _ = pipe_drivers.borrow()[0].drain_commands();

        window.click(("nav-tab", NavTab::Devices as usize), cx);
        window.render_frame(cx);

        // Standard user clicking scan opens UAC confirmation dialog.
        window.click("dev-scan-btn", cx);
        window.render_frame(cx);
        assert!(window.try_find("uac-confirm-body").is_some());

        // Confirm UAC -> starts ElevatedAction::RunJob (NEVER SingleRequest).
        window.click("uac-dlg-run", cx);
        window.render_frame(cx);
        assert_eq!(uac_actions.borrow().len(), 1);
        assert!(
            matches!(
                &uac_actions.borrow()[0],
                ElevatedAction::RunJob {
                    request: Request::DevicesScan(_)
                }
            ),
            "standard-user DevicesScan MUST use ElevatedAction::RunJob"
        );

        // Helper reports JobAccepted + Running progress.
        uac_drivers.borrow()[0].push_event(ElevatedUiEvent::JobAccepted(JobAccepted {
            job_id: 77,
            kind: JobKind::DeviceScan,
        }));
        uac_drivers.borrow()[0].push_event(ElevatedUiEvent::JobProgress(JobStatus {
            job_id: 77,
            kind: JobKind::DeviceScan,
            state: JobState::Running,
            completed_units: 12,
            total_units: Some(64),
            artifact_id: None,
            error: None,
        }));
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let entry = app.read(cx).vm.view.active_jobs.get(&77).unwrap();
        assert_eq!(entry.owner, JobOwner::ElevatedHelper);
        assert_eq!(entry.status.completed_units, 12);
        assert!(window.try_find("dev-scan-progress").is_some());

        // Main pipe must NEVER poll or cancel helper-owned job #77.
        let main_cmds = pipe_drivers.borrow()[0].drain_commands();
        assert!(
            !main_cmds
                .iter()
                .any(|c| matches!(c, PipeCommand::PollJob { job_id: 77 })),
            "main pipe must NOT poll UAC-helper-owned job"
        );

        // Clicking Cancel forwards to helper cancel_queue without opening another UAC dialog!
        window.click("dev-scan-cancel", cx);
        window.render_frame(cx);
        assert!(window.try_find("uac-confirm-body").is_none());
        assert_eq!(uac_drivers.borrow()[0].drain_cancel_requests(), vec![77]);
        assert!(
            !pipe_drivers.borrow()[0]
                .drain_commands()
                .iter()
                .any(|c| matches!(c, PipeCommand::CancelJob { .. }))
        );

        // CancelResult(Ok) sets cancelling=true and KEEPS job tracked until terminal Finished.
        uac_drivers.borrow()[0].push_event(ElevatedUiEvent::CancelResult {
            job_id: 77,
            result: Ok(()),
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let entry = app
            .read(cx)
            .vm
            .view
            .active_jobs
            .get(&77)
            .expect("job must remain tracked after cancel Ack until terminal state");
        assert!(entry.cancelling);

        // Helper streams terminal Cancelled -> job removed & devices_scanning cleared.
        uac_drivers.borrow()[0].push_event(ElevatedUiEvent::Finished(
            ElevatedOutcome::JobCompleted {
                status: JobStatus {
                    job_id: 77,
                    kind: JobKind::DeviceScan,
                    state: JobState::Cancelled,
                    completed_units: 12,
                    total_units: Some(64),
                    artifact_id: None,
                    error: None,
                },
            },
        ));
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(!app.read(cx).vm.view.active_jobs.contains_key(&77));
        assert!(!app.read(cx).vm.view.devices_scanning);

        // MainPipe-owned job (standard user owns DiagnosticsExport #88):
        pipe_drivers.borrow()[0].push_event(PipeEvent::JobAccepted {
            purpose: JobPurpose::DiagnosticsExport,
            result: Ok(JobAccepted {
                job_id: 88,
                kind: JobKind::DiagnosticsExport,
            }),
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        let _ = pipe_drivers.borrow()[0].drain_commands();
        assert_eq!(
            app.read(cx).vm.view.active_jobs.get(&88).unwrap().owner,
            JobOwner::MainPipe
        );

        // Standard user cancels own job #88 -> direct PipeCommand::CancelJob (NO UAC!).
        app.update(cx, |this, cx| {
            this.submit_cancel_job(88, window, cx);
        });
        window.render_frame(cx);
        assert!(window.try_find("uac-confirm-body").is_none());
        assert_eq!(uac_actions.borrow().len(), 1);
        let cmds = pipe_drivers.borrow()[0].drain_commands();
        assert!(cmds
            .iter()
            .any(|c| matches!(c, PipeCommand::CancelJob { job_id: 88 })));

        // Cancel returns Conflict -> clears cancelling, keeps tracking, immediately polls!
        pipe_drivers.borrow()[0].push_event(PipeEvent::JobCancelled {
            job_id: 88,
            result: Err(ApiError {
                code: ErrorCode::Conflict,
                message: "cancelling race".into(),
                native_code: None,
                related_job_id: Some(88),
            }),
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let entry = app
            .read(cx)
            .vm
            .view
            .active_jobs
            .get(&88)
            .expect("Conflict on cancel must keep tracking job");
        assert!(!entry.cancelling);
        let cmds = pipe_drivers.borrow()[0].drain_commands();
        assert!(cmds
            .iter()
            .any(|c| matches!(c, PipeCommand::PollJob { job_id: 88 })));

        // Cancel Ack keeps job tracked in cancelling=true and polls again.
        pipe_drivers.borrow()[0].push_event(PipeEvent::JobCancelled {
            job_id: 88,
            result: Ok(()),
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(app.read(cx).vm.view.active_jobs.get(&88).unwrap().cancelling);

        // Non-NotFound poll error must NOT drop active job prematurely.
        pipe_drivers.borrow()[0].push_event(PipeEvent::JobStatusLoaded {
            job_id: 88,
            result: Err(ApiError {
                code: ErrorCode::Internal,
                message: "transient".into(),
                native_code: None,
                related_job_id: Some(88),
            }),
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(app.read(cx).vm.view.active_jobs.contains_key(&88));

        // Actual terminal Cancelled removes the job cleanly.
        pipe_drivers.borrow()[0].push_event(PipeEvent::JobStatusLoaded {
            job_id: 88,
            result: Ok(JobStatus {
                job_id: 88,
                kind: JobKind::DiagnosticsExport,
                state: JobState::Cancelled,
                completed_units: 0,
                total_units: None,
                artifact_id: None,
                error: None,
            }),
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(!app.read(cx).vm.view.active_jobs.contains_key(&88));
    })
    .unwrap();
}

#[gpui_kit::test]
fn low_memory_tray_releases_window_and_pipe(
    cx: &mut TestAppContext,
) {
    use netfacet_app::{
        pipe_client::{PipeClientHandle, PipeTestDriver},
        shell::{DesktopShell, hide_window_to_tray, open_main_window, show_or_restore_window},
        state::BackendMode,
        tray::{SystemNotificationDelivery, SystemNotifier, TrayNotificationWatcher},
    };
    use std::{
        cell::RefCell,
        rc::Rc,
        sync::Arc,
    };

    cx.update(gpui_kit::init);
    let pipe_drivers: Rc<RefCell<Vec<PipeTestDriver>>> = Rc::new(RefCell::new(Vec::new()));
    let watcher_drivers: Rc<RefCell<Vec<PipeTestDriver>>> = Rc::new(RefCell::new(Vec::new()));

    let shell = Rc::new(RefCell::new(DesktopShell::new(
        BackendMode::LiveService,
        false,
        None,
        None,
        SystemNotifier::custom(|_, _, _| SystemNotificationDelivery::AcceptedByOsShell),
        true,
        true,
        true,
    )));
    {
        let mut sh = shell.borrow_mut();
        sh.tray_available_override = Some(true);
        let pd_cb = pipe_drivers.clone();
        sh.on_app_created = Some(Rc::new(move |app, _| {
            app.vm.prefs.tray_low_memory_mode = true;
            app.vm.prefs.close_to_tray = true;
            let pd_inner = pd_cb.clone();
            app.set_pipe_factory(move |wake| {
                let (pipe, driver) = PipeClientHandle::controllable(wake);
                pd_inner.borrow_mut().push(driver);
                pipe
            });
        }));
        let wd_cb = watcher_drivers.clone();
        sh.low_mem_watcher_factory = Some(Rc::new(move |dedup, notifier| {
            let wake = netfacet_app::pipe_client::WakeSignal::new();
            let (pipe, driver) = PipeClientHandle::controllable(Arc::clone(&wake));
            wd_cb.borrow_mut().push(driver);
            TrayNotificationWatcher::with_pipe_for_test(pipe, wake, dedup, notifier)
        }));
    }

    cx.update(|cx| {
        open_main_window(shell.clone(), false, cx);
    });
    cx.run_until_parked();

    let first = shell.borrow().app.as_ref().unwrap().downgrade();
    assert_eq!(pipe_drivers.borrow().len(), 1);
    assert!(!pipe_drivers.borrow()[0].is_handle_dropped());
    assert_eq!(shell.borrow().window_subscriptions.len(), 1);
    assert!(shell.borrow().low_mem_notif_watcher.is_none());

    // Low-Memory hide: must destroy GPUI window, drop old Entity + pipe, clear subscriptions,
    // and start Low-Memory notification watcher.
    cx.update(|cx| {
        hide_window_to_tray(&shell, cx);
    });
    cx.run_until_parked();

    assert!(shell.borrow().window.is_none());
    assert!(shell.borrow().app.is_none());
    assert!(shell.borrow().window_subscriptions.is_empty());
    assert!(first.upgrade().is_none());
    assert!(
        pipe_drivers.borrow()[0].is_handle_dropped(),
        "old PipeClientHandle must genuinely Drop in Low-Memory hide"
    );
    assert!(shell.borrow().low_mem_notif_watcher.is_some());
    assert_eq!(watcher_drivers.borrow().len(), 1);

    // Restore from tray: stops Low-Memory watcher and creates fresh window + Entity.
    cx.update(|cx| {
        show_or_restore_window(&shell, None, cx);
    });
    cx.run_until_parked();

    assert!(shell.borrow().low_mem_notif_watcher.is_none());
    assert!(watcher_drivers.borrow()[0].is_handle_dropped());
    let restored = shell.borrow().app.as_ref().unwrap().downgrade();
    assert_eq!(pipe_drivers.borrow().len(), 2);
    assert!(!pipe_drivers.borrow()[1].is_handle_dropped());
    assert_eq!(shell.borrow().window_subscriptions.len(), 1);

    // Clean shutdown drops everything deterministically.
    cx.update(|cx| {
        if let Some(w) = shell.borrow().window {
            let _ = w.update(cx, |_, window, _| window.remove_window());
        }
        shell.borrow_mut().release_window_handles();
    });
    cx.run_until_parked();
    assert!(restored.upgrade().is_none());
    assert!(pipe_drivers.borrow()[1].is_handle_dropped());
}

#[gpui_kit::test]
fn epoch_switch_clears_selection_table_and_trace_and_same_epoch_relocates_or_revokes(
    cx: &mut TestAppContext,
) {
    use netfacet_app::pipe_client::{PipeClientHandle, PipeCommand, PipeEvent};
    use netfacet_protocol::*;
    use std::{cell::RefCell, rc::Rc};

    let make_hello = |epoch: &str| Hello {
        protocol_version: PROTOCOL_VERSION,
        service_version: "0.1.2".into(),
        service_epoch: epoch.into(),
        now_ms: 1_765_368_000_000,
        history_time_zone: "China Standard Time".into(),
        permissions: Permissions {
            read: true,
            manage_machine: false,
        },
        components: vec![],
        max_frame_bytes: 4 * 1024 * 1024,
    };
    let make_conn = |id: u64, pid: u32, remote_ip: &str, rx: u64| ConnectionRow {
        connection_id: id,
        app_id: Some(id as i64),
        process: Some(ProcessKey {
            pid,
            start_time_utc: 1000 + pid as i64,
        }),
        transport: Transport::Tcp,
        local: Endpoint {
            address: "192.168.1.10".into(),
            port: 50_000 + id as u16,
        },
        remote: Endpoint {
            address: remote_ip.into(),
            port: 443,
        },
        state: ConnectionState::Established,
        adapter_id: None,
        profile_id: None,
        observed_from_ms: 1_765_367_900_000,
        total: Amount {
            bytes: Bytes { rx, tx: 100 },
            availability: Availability::Complete,
            quality_flags: 0,
        },
        host_label: None,
    };

    let (handle, app) = open_netfacet(cx);
    let drivers = Rc::new(RefCell::new(Vec::new()));
    let callbacks = drivers.clone();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::Connections as usize), cx);
        window.render_frame(cx);

        app.update(cx, |this, cx| {
            this.vm.data.mode = netfacet_app::state::BackendMode::LiveService;
            this.set_pipe_factory(move |wake| {
                let (pipe, driver) = PipeClientHandle::controllable(wake);
                callbacks.borrow_mut().push(driver);
                pipe
            });
            this.start_live_backend(cx);
            this.apply_pipe_event(PipeEvent::Connected(make_hello("epoch-1")), cx);
        });
        let cmds1 = drivers.borrow()[0].drain_commands();
        let gen1 = cmds1
            .iter()
            .find_map(|c| match c {
                PipeCommand::FetchConnections { query_seq, .. } => Some(*query_seq),
                _ => None,
            })
            .expect("Connected on Connections tab must request connections");

        // Publish epoch-1 dual snapshot: conn 10 (rx=5000) and conn 20 (rx=1000).
        app.update(cx, |this, cx| {
            this.vm.query.connections_sort_field =
                netfacet_view_logic::pages_logic::RealtimeConnSortField::TotalBytes;
            this.vm.query.connections_sort_desc = true;
            this.apply_pipe_event(
                PipeEvent::ConnectionsLoaded {
                    query_seq: gen1,
                    result: Ok(Page {
                        snapshot_id: "s1".into(),
                        as_of_ms: 1,
                        rows: vec![
                            make_conn(10, 1000, "1.1.1.1", 5000),
                            make_conn(20, 2000, "8.8.8.8", 1000),
                        ],
                        next_cursor: None,
                    }),
                },
                cx,
            );
            this.apply_pipe_event(
                PipeEvent::PortsLoaded {
                    query_seq: gen1,
                    result: Ok(Page {
                        snapshot_id: "p1".into(),
                        as_of_ms: 1,
                        rows: vec![],
                        next_cursor: None,
                    }),
                },
                cx,
            );
        });
        window.render_frame(cx);

        // Select row 0 (conn 10) via real table row click (effect flushes once update_window returns).
        assert_eq!(
            app.read(cx).conn_active_table.read(cx).delegate().rows.len(),
            2,
            "delegate must have 2 published epoch-1 connections"
        );
        window.click(("conn-rt-row", 0usize), cx);
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).conn_active_table.read(cx).selected_row(),
            Some(0),
            "table must mark row 0 selected"
        );
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            app.read(cx)
                .vm
                .view
                .selected_realtime_conn
                .as_ref()
                .and_then(|r| r.connection_id),
            Some(10)
        );
        assert_eq!(
            app.read(cx).vm.view.selected_realtime_conn_epoch.as_deref(),
            Some("epoch-1")
        );
        window.click("conn-trace-btn", cx);
        window.render_frame(cx);
        assert!(app.read(cx).vm.view.conn_route_trace.open);
        drivers.borrow()[0].drain_commands();

        // 1. Same-epoch refresh reorders rows (conn 20 overtakes conn 10 -> conn 10 moves to index 1).
        window.click("conn-refresh-btn", cx);
        let gen2 = drivers.borrow()[0]
            .drain_commands()
            .iter()
            .find_map(|c| match c {
                PipeCommand::FetchConnections { query_seq, .. } => Some(*query_seq),
                _ => None,
            })
            .unwrap();
        app.update(cx, |this, cx| {
            this.apply_pipe_event(
                PipeEvent::ConnectionsLoaded {
                    query_seq: gen2,
                    result: Ok(Page {
                        snapshot_id: "s2".into(),
                        as_of_ms: 2,
                        rows: vec![
                            make_conn(20, 2000, "8.8.8.8", 9000),
                            make_conn(10, 1000, "1.1.1.1", 6000),
                        ],
                        next_cursor: None,
                    }),
                },
                cx,
            );
            this.apply_pipe_event(
                PipeEvent::PortsLoaded {
                    query_seq: gen2,
                    result: Ok(Page {
                        snapshot_id: "p2".into(),
                        as_of_ms: 2,
                        rows: vec![],
                        next_cursor: None,
                    }),
                },
                cx,
            );
        });
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).conn_active_table.read(cx).selected_row(),
            Some(1),
            "same-epoch reorder must relocate table cursor to conn 10's new index"
        );
        assert_eq!(
            app.read(cx)
                .vm
                .view
                .selected_realtime_conn
                .as_ref()
                .and_then(|r| r.total)
                .map(|t| t.bytes.rx),
            Some(6000)
        );
        assert!(app.read(cx).vm.view.conn_route_trace.open);

        // 2. Filtering out conn 10 must clear selection, table selection, and revoke trace.
        app.update(cx, |this, cx| {
            this.vm.query.connections_search = "8.8.8.8".into();
            this.sync_connections_tables(cx);
        });
        window.render_frame(cx);
        assert!(app.read(cx).vm.view.selected_realtime_conn.is_none());
        assert!(app.read(cx).conn_active_table.read(cx).selected_row().is_none());
        assert!(!app.read(cx).vm.view.conn_route_trace.open);
        assert!(
            drivers.borrow()[0]
                .drain_commands()
                .iter()
                .any(|c| matches!(c, PipeCommand::CancelConnectionRoute)),
            "filtering out traced row must cancel in-flight ConnectionRoute"
        );

        // 3. Re-select conn 10 and trace, then switch to epoch-2 reusing connection_id=10.
        app.update(cx, |this, cx| {
            this.vm.query.connections_search.clear();
            this.sync_connections_tables(cx);
        });
        window.render_frame(cx);
        window.click(("conn-rt-row", 1usize), cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("conn-trace-btn", cx);
        window.render_frame(cx);
        drivers.borrow()[0].drain_commands();

        app.update(cx, |this, cx| {
            this.apply_pipe_event(PipeEvent::Connected(make_hello("epoch-2")), cx);
        });
        let cmds3 = drivers.borrow()[0].drain_commands();
        assert!(
            cmds3
                .iter()
                .any(|c| matches!(c, PipeCommand::CancelConnectionRoute)),
            "epoch switch must cancel old trace"
        );
        let gen3 = cmds3
            .iter()
            .find_map(|c| match c {
                PipeCommand::FetchConnections { query_seq, .. } => Some(*query_seq),
                _ => None,
            })
            .unwrap();
        // Epoch-2 delivers a completely different process reusing connection_id = 10.
        app.update(cx, |this, cx| {
            this.apply_pipe_event(
                PipeEvent::ConnectionsLoaded {
                    query_seq: gen3,
                    result: Ok(Page {
                        snapshot_id: "s3".into(),
                        as_of_ms: 3,
                        rows: vec![make_conn(10, 9999, "9.9.9.9", 777)],
                        next_cursor: None,
                    }),
                },
                cx,
            );
            this.apply_pipe_event(
                PipeEvent::PortsLoaded {
                    query_seq: gen3,
                    result: Ok(Page {
                        snapshot_id: "p3".into(),
                        as_of_ms: 3,
                        rows: vec![],
                        next_cursor: None,
                    }),
                },
                cx,
            );
        });
        window.render_frame(cx);
        assert!(
            app.read(cx).vm.view.selected_realtime_conn.is_none(),
            "epoch switch must NOT retain old selected_realtime_conn"
        );
        assert!(app.read(cx).vm.view.selected_realtime_conn_epoch.is_none());
        assert!(
            app.read(cx).conn_active_table.read(cx).selected_row().is_none(),
            "epoch switch must clear table selection"
        );
        assert!(!app.read(cx).vm.view.conn_route_trace.open);
    })
    .unwrap();
}

#[gpui_kit::test]
fn rule_mutation_cancels_inflight_waves_export_and_rejects_stale_rule_revision(
    cx: &mut TestAppContext,
) {
    use netfacet_app::pipe_client::{HistoryPartKind, JobPurpose, PipeClientHandle, PipeCommand, PipeEvent};
    use netfacet_protocol::*;
    use std::{cell::RefCell, rc::Rc};

    let make_hist_res = |qid: &str, rev: u64, bytes: u64| HistoryResult {
        query_id: qid.into(),
        rule_revision: rev,
        time_zone: "China Standard Time".into(),
        effective_windows: vec![],
        resolved_grain: Grain::Day,
        summary: HistorySummary {
            net: Amount {
                bytes: Bytes { rx: bytes, tx: 0 },
                availability: Availability::Complete,
                quality_flags: 0,
            },
            captured: Amount {
                bytes: Bytes { rx: bytes, tx: 0 },
                availability: Availability::Complete,
                quality_flags: 0,
            },
            srum: Amount {
                bytes: Bytes::default(),
                availability: Availability::NotApplicable,
                quality_flags: 0,
            },
            excluded_bytes: Bytes::default(),
            hidden_bytes: Bytes::default(),
            covered_ms: 86_400_000,
            requested_ms: 86_400_000,
        },
        page: Page {
            snapshot_id: qid.into(),
            as_of_ms: 1_765_368_000_000,
            rows: vec![HistoryRow {
                interval: TimeRange {
                    start_ms: 1_765_296_000_000,
                    end_ms: 1_765_382_400_000,
                },
                local_label: "2026-12-10".into(),
                utc_offset_minutes: 480,
                key: None,
                label: Some("App".into()),
                amount: Amount {
                    bytes: Bytes { rx: bytes, tx: 0 },
                    availability: Availability::Complete,
                    quality_flags: 0,
                },
            }],
            next_cursor: None,
        },
    };

    let (handle, app) = open_netfacet(cx);
    let drivers = Rc::new(RefCell::new(Vec::new()));
    let callbacks = drivers.clone();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        app.update(cx, |this, cx| {
            this.vm.data.mode = netfacet_app::state::BackendMode::LiveService;
            this.set_pipe_factory(move |wake| {
                let (pipe, driver) = PipeClientHandle::controllable(wake);
                callbacks.borrow_mut().push(driver);
                pipe
            });
            this.start_live_backend(cx);
            this.apply_pipe_event(
                PipeEvent::Connected(Hello {
                    protocol_version: PROTOCOL_VERSION,
                    service_version: "0.1.2".into(),
                    service_epoch: "rev-epoch".into(),
                    now_ms: 1_765_368_000_000,
                    history_time_zone: "China Standard Time".into(),
                    permissions: Permissions {
                        read: true,
                        manage_machine: true,
                    },
                    components: vec![],
                    max_frame_bytes: 4 * 1024 * 1024,
                }),
                cx,
            );
            this.vm.data.rule_revision = 2;
            this.switch_tab(NavTab::History, cx);
            this.vm
                .view
                .pending_export_dests
                .insert(JobPurpose::HistoryExport, std::path::PathBuf::from("out.csv"));
        });
        let cmds_before = drivers.borrow()[0].drain_commands();
        let old_hist_seq = cmds_before
            .iter()
            .find_map(|c| match c {
                PipeCommand::FetchHistoryBundle {
                    query_seq,
                    for_overview: false,
                    ..
                } => Some(*query_seq),
                _ => None,
            })
            .expect("History tab must dispatch primary wave");

        // Trigger rule invalidation advancing revision 2 -> 3.
        app.update(cx, |this, cx| {
            this.apply_pipe_event(PipeEvent::LiveInvalidated { rule_revision: 3 }, cx);
        });
        assert!(
            !app.read(cx)
                .vm
                .view
                .pending_export_dests
                .contains_key(&JobPurpose::HistoryExport),
            "rule mutation must revoke pending history export binding"
        );
        let cmds_after = drivers.borrow()[0].drain_commands();
        let new_hist_seq = cmds_after
            .iter()
            .find_map(|c| match c {
                PipeCommand::FetchHistoryBundle {
                    query_seq,
                    for_overview: false,
                    ..
                } => Some(*query_seq),
                _ => None,
            })
            .expect("rule mutation on History tab must dispatch fresh wave");
        let new_ov_seq = cmds_after
            .iter()
            .find_map(|c| match c {
                PipeCommand::FetchHistoryBundle {
                    query_seq,
                    for_overview: true,
                    ..
                } => Some(*query_seq),
                _ => None,
            })
            .expect("rule mutation must refresh Overview");
        assert!(new_hist_seq > old_hist_seq);

        // 1. Late old-seq reply must be ignored.
        app.update(cx, |this, cx| {
            this.apply_pipe_event(
                PipeEvent::HistoryPartLoaded {
                    query_seq: old_hist_seq,
                    for_overview: false,
                    part: HistoryPartKind::Trend,
                    result: Ok(make_hist_res("old-seq", 2, 111)),
                },
                cx,
            );
        });
        assert!(app.read(cx).vm.data.history_trend.is_none());

        // 2. Stale rule_revision=2 arriving even under the NEW query_seq must be rejected on BOTH
        //    Overview AND History!
        app.update(cx, |this, cx| {
            this.apply_pipe_event(
                PipeEvent::HistoryPartLoaded {
                    query_seq: new_ov_seq,
                    for_overview: true,
                    part: HistoryPartKind::Trend,
                    result: Ok(make_hist_res("stale-ov", 2, 222)),
                },
                cx,
            );
            this.apply_pipe_event(
                PipeEvent::HistoryPartLoaded {
                    query_seq: new_hist_seq,
                    for_overview: false,
                    part: HistoryPartKind::Trend,
                    result: Ok(make_hist_res("stale-h", 2, 333)),
                },
                cx,
            );
        });
        assert!(
            app.read(cx).vm.data.overview_trend.is_none(),
            "Overview must reject stale rule_revision < current"
        );
        assert!(
            app.read(cx).vm.data.history_trend.is_none(),
            "History must reject stale rule_revision < current"
        );
        assert!(!app.read(cx).vm.data.history_loading);

        // 3. Fresh rule_revision=3 on Overview is accepted cleanly.
        app.update(cx, |this, cx| {
            this.apply_pipe_event(
                PipeEvent::HistoryPartLoaded {
                    query_seq: new_ov_seq,
                    for_overview: true,
                    part: HistoryPartKind::Trend,
                    result: Ok(make_hist_res("fresh-ov", 3, 999)),
                },
                cx,
            );
        });
        assert_eq!(
            app.read(cx)
                .vm
                .data
                .overview_trend
                .as_ref()
                .map(|r| r.summary.net.bytes.rx),
            Some(999)
        );
    })
    .unwrap();
}

#[gpui_kit::test]
#[cfg(windows)]
fn live_stream_rapid_network_switch_queued_stale_events_and_same_epoch_rule_change(
    cx: &mut TestAppContext,
) {
    use netfacet_app::{
        pipe_client::{PipeCommand, PipeEvent},
    };
    use netfacet_protocol::{
        Amount, Availability, Bytes, Hello, LiveAccepted, LiveSubscribe, MAX_FRAME_BYTES,
        PROTOCOL_VERSION, Permissions, Rates, ScopeRate, TrafficFilter,
    };

    let (_handle, app, drivers) = open_live(cx);

    let mk_sample = |seq: u64, ts_ms: i64, rx: f64| netfacet_protocol::LiveSample {
        seq,
        start_ms: ts_ms - 1_000,
        ts_ms,
        elapsed_ms: 1_000,
        scope_rates: vec![ScopeRate {
            scope: Scope::App,
            amount: Amount {
                bytes: Bytes::default(),
                availability: Availability::Complete,
                quality_flags: 0,
            },
            rate: Some(Rates {
                rx_bytes_per_sec: rx,
                tx_bytes_per_sec: 100.0,
            }),
        }],
        per_app_rates: vec![],
        per_network_rates: vec![],
    };

    drivers.borrow()[0].push_event(PipeEvent::Connected(Hello {
        protocol_version: PROTOCOL_VERSION,
        service_version: "0.1.3".into(),
        service_epoch: "epoch-p21".into(),
        now_ms: 1_765_368_300_000,
        history_time_zone: "China Standard Time".into(),
        permissions: Permissions {
            read: true,
            manage_machine: true,
        },
        components: vec![],
        max_frame_bytes: MAX_FRAME_BYTES,
    }));
    cx.run_until_parked();
    let _ = drivers.borrow()[0].drain_commands();

    let sub_net_a = LiveSubscribe {
        traffic: TrafficFilter {
            scope: Scope::App,
            networks: NetworkSelection::Selected {
                ids: vec![101],
                include_unknown: false,
            },
            app_ids: vec![],
            direction: Direction::Total,
        },
        window_seconds: 300,
        include_per_app: false,
        include_per_network: false,
        overlay_proxy: false,
    };
    let sub_net_b = LiveSubscribe {
        traffic: TrafficFilter {
            scope: Scope::App,
            networks: NetworkSelection::Selected {
                ids: vec![202],
                include_unknown: false,
            },
            app_ids: vec![],
            direction: Direction::Total,
        },
        window_seconds: 300,
        include_per_app: false,
        include_per_network: false,
        overlay_proxy: false,
    };

    // Rapidly switch from Net 101 -> Net 202 before Net 101's queued LiveAccepted/Bootstrap/Frame arrive.
    cx.update(|cx| {
        app.update(cx, |this, _| {
            this.vm.query.overview_nets_by_scope.insert(
                Scope::App,
                sub_net_b.traffic.networks.clone(),
            );
            this.vm.view.live_chart.temp_window_secs = 900;
        });
    });

    // Queued stale events from Net 101 MUST ALL BE DROPPED (must not pollute key, window, or ring!).
    drivers.borrow()[0].push_event(PipeEvent::LiveAccepted {
        accepted: LiveAccepted {
            subscription_id: 11,
            stream_epoch: "epoch-p21".into(),
            next_seq: 10,
            sample_interval_ms: 1000,
            retained_from_ms: 1_765_368_000_000,
            rule_revision: 1,
        },
        query: sub_net_a.clone(),
        scope: Scope::App,
        overlay_proxy: false,
    });
    drivers.borrow()[0].push_event(PipeEvent::LiveBootstrap {
        subscription_id: 11,
        stream_epoch: "epoch-p21".into(),
        samples: vec![mk_sample(9, 1_765_368_290_000, 9_999_000.0)],
        complete: true,
        scope: Scope::App,
        overlay_proxy: false,
    });
    drivers.borrow()[0].push_event(PipeEvent::LiveFrame {
        subscription_id: 11,
        stream_epoch: "epoch-p21".into(),
        sample: mk_sample(10, 1_765_368_291_000, 8_888_000.0),
        scope: Scope::App,
        overlay_proxy: false,
    });
    cx.run_until_parked();

    cx.update(|cx| {
        let data = &app.read(cx).vm.data;
        assert!(
            data.live_ring.is_empty(),
            "queued stale Net-A events after rapid switch to Net-B must NEVER enter live_ring"
        );
        assert!(data.live_active_subscription.is_none());
        assert_eq!(
            data.live_subscribed_window_secs, 0,
            "rejected LiveAccepted must NOT set subscribed window from UI's temp_window_secs"
        );
    });

    // Now accept Net 202 with query.window_seconds = 300 (even though UI wants 900s):
    // subscribed window MUST reflect accepted query (300), NOT UI temp_window_secs (900).
    drivers.borrow()[0].push_event(PipeEvent::LiveAccepted {
        accepted: LiveAccepted {
            subscription_id: 12,
            stream_epoch: "epoch-p21".into(),
            next_seq: 20,
            sample_interval_ms: 1000,
            retained_from_ms: 1_765_368_000_000,
            rule_revision: 1,
        },
        query: sub_net_b.clone(),
        scope: Scope::App,
        overlay_proxy: false,
    });
    drivers.borrow()[0].push_event(PipeEvent::LiveBootstrap {
        subscription_id: 12,
        stream_epoch: "epoch-p21".into(),
        samples: vec![
            mk_sample(18, 1_765_368_100_000, 1_000_000.0),
            mk_sample(19, 1_765_368_299_000, 2_000_000.0),
        ],
        complete: true,
        scope: Scope::App,
        overlay_proxy: false,
    });
    // Stray frame with wrong subscription_id (11) or wrong stream_epoch ("epoch-old") must be dropped!
    drivers.borrow()[0].push_event(PipeEvent::LiveFrame {
        subscription_id: 11,
        stream_epoch: "epoch-p21".into(),
        sample: mk_sample(20, 1_765_368_300_000, 7_777_000.0),
        scope: Scope::App,
        overlay_proxy: false,
    });
    drivers.borrow()[0].push_event(PipeEvent::LiveFrame {
        subscription_id: 12,
        stream_epoch: "epoch-old".into(),
        sample: mk_sample(21, 1_765_368_301_000, 6_666_000.0),
        scope: Scope::App,
        overlay_proxy: false,
    });
    cx.run_until_parked();

    cx.update(|cx| {
        let data = &app.read(cx).vm.data;
        assert_eq!(data.live_subscribed_window_secs, 300);
        assert_eq!(data.live_ring.len(), 2);
        assert_eq!(data.live_ring[0].ts_ms, 1_765_368_100_000);
    });

    // Same epoch + SAME query + SAME rule_revision=1 window expansion (300 -> 900) MUST preserve ring & bump high-water!
    let mut sub_net_b_900 = sub_net_b.clone();
    sub_net_b_900.window_seconds = 900;
    drivers.borrow()[0].push_event(PipeEvent::LiveAccepted {
        accepted: LiveAccepted {
            subscription_id: 13,
            stream_epoch: "epoch-p21".into(),
            next_seq: 22,
            sample_interval_ms: 1000,
            retained_from_ms: 1_765_367_400_000,
            rule_revision: 1,
        },
        query: sub_net_b_900.clone(),
        scope: Scope::App,
        overlay_proxy: false,
    });
    drivers.borrow()[0].push_event(PipeEvent::LiveBootstrap {
        subscription_id: 13,
        stream_epoch: "epoch-p21".into(),
        samples: vec![mk_sample(5, 1_765_367_600_000, 500_000.0)],
        complete: true,
        scope: Scope::App,
        overlay_proxy: false,
    });
    cx.run_until_parked();

    cx.update(|cx| {
        let data = &app.read(cx).vm.data;
        assert_eq!(data.live_subscribed_window_secs, 900);
        assert_eq!(
            data.live_ring.len(),
            3,
            "same query + same epoch + same rule expansion must merge backfill into ring"
        );
    });

    // Same epoch ("epoch-p21") + rule_revision change (1 -> 2) MUST wipe ALL old rule_revision=1 samples
    // so old-rule history outside new backfill can NEVER be dragged out to the left!
    drivers.borrow()[0].push_event(PipeEvent::LiveAccepted {
        accepted: LiveAccepted {
            subscription_id: 14,
            stream_epoch: "epoch-p21".into(),
            next_seq: 30,
            sample_interval_ms: 1000,
            retained_from_ms: 1_765_368_280_000,
            rule_revision: 2,
        },
        query: sub_net_b.clone(),
        scope: Scope::App,
        overlay_proxy: false,
    });
    drivers.borrow()[0].push_event(PipeEvent::LiveBootstrap {
        subscription_id: 14,
        stream_epoch: "epoch-p21".into(),
        samples: vec![mk_sample(29, 1_765_368_305_000, 3_333_000.0)],
        complete: true,
        scope: Scope::App,
        overlay_proxy: false,
    });
    // Late old-rule LiveAccepted (rule_revision 1 < 2) MUST be dropped!
    drivers.borrow()[0].push_event(PipeEvent::LiveAccepted {
        accepted: LiveAccepted {
            subscription_id: 15,
            stream_epoch: "epoch-p21".into(),
            next_seq: 31,
            sample_interval_ms: 1000,
            retained_from_ms: 1_765_367_400_000,
            rule_revision: 1,
        },
        query: sub_net_b_900,
        scope: Scope::App,
        overlay_proxy: false,
    });
    cx.run_until_parked();

    cx.update(|cx| {
        let data = &app.read(cx).vm.data;
        assert_eq!(data.rule_revision, 2);
        assert_eq!(
            data.live_subscribed_window_secs, 300,
            "rule revision change must reset high-water subscribed window"
        );
        assert_eq!(
            data.live_ring.len(),
            1,
            "old rule_revision=1 samples outside backfill must be completely cleared"
        );
        assert_eq!(data.live_ring[0].ts_ms, 1_765_368_305_000);
        assert_eq!(
            data.live_active_subscription.as_ref().map(|a| a.subscription_id),
            Some(14)
        );
    });

    // Hidden window MUST reject incoming live events.
    cx.update(|cx| {
        app.update(cx, |this, cx| this.on_window_hidden_to_tray(cx));
    });
    drivers.borrow()[0].push_event(PipeEvent::LiveFrame {
        subscription_id: 14,
        stream_epoch: "epoch-p21".into(),
        sample: mk_sample(30, 1_765_368_306_000, 4_444_000.0),
        scope: Scope::App,
        overlay_proxy: false,
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(app.read(cx).vm.data.live_ring.is_empty());
    });
    let _ = PipeCommand::Connect;
}
