use super::*;

#[gpui_kit::test]
fn firewall_full_crud_dialog_switch_and_destructive_confirm(cx: &mut TestAppContext) {
    let (handle, app) = open_netfacet(cx);

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::Firewall as usize), cx);
        window.render_frame(cx);

        let initial_count = app.read(cx).vm.data.firewall_rules.len();
        assert!(initial_count > 0);

        // 1. Create a new rule via real dialog click
        window.click("fw-new-rule", cx);
        window.render_frame(cx);
        assert!(window.try_find("fw-rule-dialog-body").is_some());
        assert!(window.try_find("fw-dlg-match-preview").is_some());

        window.click("fw-dlg-name", cx);
        window.input("测试拦截规则", cx);
        window.click("fw-dlg-target", cx);
        window.input("C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe", cx);
        window.render_frame(cx);

        window.click("fw-dlg-save", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.data.firewall_rules.len(), initial_count + 1);

        let created = app
            .read(cx)
            .vm
            .data
            .firewall_rules
            .iter()
            .find(|r| r.desired.name == "测试拦截规则")
            .expect("newly created firewall rule must exist");
        let created_id = created.id;
        assert!(created.desired.enabled);

        // 2. Inline switch toggles rule enabled state
        window.click(("fw-sw", created_id as usize), cx);
        window.render_frame(cx);
        let toggled = app
            .read(cx)
            .vm
            .data
            .firewall_rules
            .iter()
            .find(|r| r.id == created_id)
            .unwrap();
        assert!(!toggled.desired.enabled);

        // 3. Management master switch toggles distinct from rule deletion
        assert!(app.read(cx).vm.data.firewall_management_enabled);
        window.click("fw-mgmt-switch", cx);
        window.render_frame(cx);
        assert!(!app.read(cx).vm.data.firewall_management_enabled);
        window.click("fw-mgmt-switch", cx);
        window.render_frame(cx);
        assert!(app.read(cx).vm.data.firewall_management_enabled);

        // 4. Disable all opens confirmation dialog before executing
        window.click("fw-disable-all", cx);
        window.render_frame(cx);
        assert!(window.try_find("confirm-dialog-desc").is_some());
        window.click("confirm-dlg-ok", cx);
        window.render_frame(cx);
        assert!(
            app.read(cx)
                .vm
                .data
                .firewall_rules
                .iter()
                .all(|r| !r.desired.enabled)
        );

        // 5. Delete all opens confirmation dialog before executing
        window.click("fw-delete-all", cx);
        window.render_frame(cx);
        assert!(window.try_find("confirm-dialog-desc").is_some());
        window.click("confirm-dlg-ok", cx);
        window.render_frame(cx);
        assert!(app.read(cx).vm.data.firewall_rules.is_empty());
    })
    .unwrap();
}

#[gpui_kit::test]
fn devices_scan_job_cancel_watch_rename_merge_and_detail(cx: &mut TestAppContext) {
    let (handle, app) = open_netfacet(cx);

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::Devices as usize), cx);
        window.render_frame(cx);

        let initial_devices = app.read(cx).vm.data.devices.len();
        assert!(initial_devices >= 2);
        let first_id = app.read(cx).vm.data.devices[0].id;
        let second_id = app.read(cx).vm.data.devices[1].id;
        let initial_watched = app.read(cx).vm.data.devices[0].watched;

        // 1. Start LAN scan -> progress bar appears -> cancel scan cleanly
        window.click("dev-scan-btn", cx);
        window.render_frame(cx);
        assert!(app.read(cx).vm.view.devices_scanning);
        assert!(window.try_find("dev-scan-progress").is_some());
        window.click("dev-scan-cancel", cx);
        window.render_frame(cx);
        assert!(!app.read(cx).vm.view.devices_scanning);

        // 2. Toggle watch via real button click
        window.click(("dev-watch", first_id as usize), cx);
        window.render_frame(cx);
        let watched_after = app
            .read(cx)
            .vm
            .data
            .devices
            .iter()
            .find(|d| d.id == first_id)
            .unwrap()
            .watched;
        assert_ne!(watched_after, initial_watched);

        // 3. Rename via real dialog
        window.click(("dev-rename", first_id as usize), cx);
        window.render_frame(cx);
        window.click("dev-rename-input", cx);
        window.input("-主力机", cx);
        window.click("dev-ren-save", cx);
        window.render_frame(cx);
        let renamed = app
            .read(cx)
            .vm
            .data
            .devices
            .iter()
            .find(|d| d.id == first_id)
            .unwrap()
            .label
            .clone();
        assert!(renamed.contains("主力机"), "unexpected renamed label: {renamed}");

        // 4. Double-click device row -> opens DetailTarget::Device drawer
        window.double_click(("dev-row", first_id as usize), cx);
        window.render_frame(cx);
        assert!(matches!(
            app.read(cx).vm.view.detail.target,
            Some(DetailTarget::Device { device_id, .. }) if device_id == first_id
        ));
        assert!(window.try_find("detail-dev-scroll").is_some());

        // 5. Toggle table/card view mode
        assert!(!app.read(cx).vm.query.devices_card_mode);
        window.click("dev-view-toggle", cx);
        window.render_frame(cx);
        assert!(app.read(cx).vm.query.devices_card_mode);

        // 6. Manual merge via real merge dialog
        let before_merge = app.read(cx).vm.data.devices.len();
        window.click(("dev-merge", first_id as usize), cx);
        window.render_frame(cx);
        window.click(("dev-merge-cand", second_id as usize), cx);
        window.render_frame(cx);
        window.click("dev-merge-confirm", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.data.devices.len(), before_merge - 1);
        assert!(
            app.read(cx)
                .vm
                .data
                .devices
                .iter()
                .all(|d| d.id != second_id)
        );
        let merged = app
            .read(cx)
            .vm
            .data
            .devices
            .iter()
            .find(|d| d.id == first_id)
            .unwrap();
        assert!(
            merged.addresses.len() >= 2,
            "merged device must retain addresses from removed duplicate"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn notifications_unread_filter_read_dismiss_expand_and_target_jump(cx: &mut TestAppContext) {
    let (handle, app) = open_netfacet(cx);

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::Notifications as usize), cx);
        window.render_frame(cx);

        let initial_unread = app.read(cx).vm.data.unread_notifications;
        assert!(initial_unread > 0);
        assert!(window.try_find("notif-unread-badge").is_some());

        // 1. Filter unread only
        window.click("notif-filter-unread", cx);
        window.render_frame(cx);
        assert!(app.read(cx).vm.query.notifications_unread_only);
        window.click("notif-filter-all", cx);
        window.render_frame(cx);
        assert!(!app.read(cx).vm.query.notifications_unread_only);

        let first_id = app.read(cx).vm.data.notifications[0].id;

        // 2. Click body expands merged details
        window.click(("notif-body", first_id as usize), cx);
        window.render_frame(cx);
        assert!(app.read(cx).vm.view.expanded_notifications.contains(&first_id));

        // 3. Click toggle read updates unread count
        window.click(("notif-toggle-read", first_id as usize), cx);
        window.render_frame(cx);
        assert_ne!(app.read(cx).vm.data.unread_notifications, initial_unread);

        // 4. Click target jump navigates away from Notifications to target page
        if let Some(jump_row) = app
            .read(cx)
            .vm
            .data
            .notifications
            .iter()
            .find(|n| window.try_find(("notif-nav", n.id as usize)).is_some())
            .map(|n| n.id)
        {
            window.click(("notif-nav", jump_row as usize), cx);
            window.render_frame(cx);
            assert_ne!(app.read(cx).vm.view.active_tab, NavTab::Notifications);
        }

        // 5. Return to Notifications -> mark all read -> dismiss all
        window.click(("nav-tab", NavTab::Notifications as usize), cx);
        window.render_frame(cx);
        window.click("notif-mark-all-read", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.data.unread_notifications, 0);

        window.click("notif-dismiss-all", cx);
        window.render_frame(cx);
        assert!(
            window.try_find("confirm-dialog-desc").is_some(),
            "dismissing all notifications must require destructive confirmation"
        );
        window.click("confirm-dlg-ok", cx);
        window.render_frame(cx);
        assert!(app.read(cx).vm.data.notifications.is_empty());
    })
    .unwrap();
}

#[gpui_kit::test]
fn devices_profile_linked_adapter_multi_picker_and_cidr_validation(cx: &mut TestAppContext) {
    use netfacet_app::{
        pipe_client::{PipeCommand, PipeEvent},
    };
    use netfacet_protocol::{
        AdapterClass, Hello, NetworkIdentity, NetworkRow, PROTOCOL_VERSION, Page, Permissions,
    };

    let (handle, app, drivers) = open_live(cx);

    drivers.borrow()[0].push_event(PipeEvent::Connected(Hello {
        protocol_version: PROTOCOL_VERSION,
        service_version: "0.1.0".into(),
        service_epoch: "epoch-dev".into(),
        now_ms: 1_765_368_000_000,
        history_time_zone: "China Standard Time".into(),
        permissions: Permissions {
            read: true,
            manage_machine: true,
        },
        components: vec![],
        max_frame_bytes: 4 * 1024 * 1024,
    }));
    drivers.borrow()[0].push_event(PipeEvent::NetworksLoaded(Ok(Page {
        rows: vec![
            NetworkRow {
                id: 11,
                name: "Ethernet".into(),
                identity: NetworkIdentity::Adapter {
                    interface_guid: "{11000000-0000-0000-0000-000000000001}".into(),
                    class: AdapterClass::Physical,
                },
                connected: true,
                removed: false,
                linked_ids: vec![20, 21],
            },
            NetworkRow {
                id: 12,
                name: "Wi-Fi".into(),
                identity: NetworkIdentity::Adapter {
                    interface_guid: "{12000000-0000-0000-0000-000000000002}".into(),
                    class: AdapterClass::Physical,
                },
                connected: true,
                removed: false,
                linked_ids: vec![21],
            },
            NetworkRow {
                id: 20,
                name: "Office_LAN".into(),
                identity: NetworkIdentity::Profile {
                    profile_guid: "guid-office".into(),
                    ssid_bytes: None,
                },
                connected: true,
                removed: false,
                linked_ids: vec![11],
            },
            NetworkRow {
                id: 21,
                name: "Dual_Profile".into(),
                identity: NetworkIdentity::Profile {
                    profile_guid: "guid-dual".into(),
                    ssid_bytes: None,
                },
                connected: true,
                removed: false,
                linked_ids: vec![11, 12],
            },
        ],
        next_cursor: None,
        snapshot_id: "net-multi".into(),
        as_of_ms: 1_765_368_000_000,
    })));
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("nav-tab", NavTab::Devices as usize), cx);
        window.render_frame(cx);
        let _ = drivers.borrow()[0].drain_commands();

        // Multiple connected adapters -> picker shown; scanning before choosing is blocked.
        assert!(window.try_find("dev-scan-adapter-picker").is_some());
        window.click("dev-scan-btn", cx);
        window.render_frame(cx);
        assert!(
            !drivers.borrow()[0]
                .drain_commands()
                .iter()
                .any(|c| matches!(c, PipeCommand::StartDeviceScan(_))),
            "must NOT guess first adapter when multiple adapters exist"
        );

        // Select Profile #20 (linked_ids=[11]) -> resolves unambiguously to adapter #11.
        window.click("dev-net-btn", cx);
        window.render_frame(cx);
        window.click(("dev-net-item", 20_usize), cx);
        window.render_frame(cx);
        assert!(window.try_find("dev-scan-adapter-info").is_some());

        // Oversized CIDR /16 rejected locally before sending scan.
        let cidr_inp = app.read(cx).dev_scan_cidr_input.clone();
        cidr_inp.update(cx, |inp, cx| inp.set_value("10.0.0.0/16", window, cx));
        window.render_frame(cx);
        window.click("dev-scan-btn", cx);
        window.render_frame(cx);
        assert!(window.try_find("dev-scan-cidr-error").is_some());
        assert!(!drivers.borrow()[0]
            .drain_commands()
            .iter()
            .any(|c| matches!(c, PipeCommand::StartDeviceScan(_))));

        // Narrowed /24 CIDR accepted and forwarded with adapter_id=11.
        cidr_inp.update(cx, |inp, cx| inp.set_value("10.0.1.0/24", window, cx));
        window.render_frame(cx);
        window.click("dev-scan-btn", cx);
        window.render_frame(cx);
        let cmds = drivers.borrow()[0].drain_commands();
        let scan = cmds
            .iter()
            .find_map(|c| match c {
                PipeCommand::StartDeviceScan(s) => Some(s.clone()),
                _ => None,
            })
            .expect("valid profile + /24 CIDR must emit StartDeviceScan");
        assert_eq!(scan.adapter_id, 11);
        assert_eq!(scan.ipv4_cidr.as_deref(), Some("10.0.1.0/24"));

        // Clear scanning flag and pick Dual_Profile #21 -> explicitly select adapter #12.
        app.update(cx, |this, _| this.vm.view.devices_scanning = false);
        window.render_frame(cx);
        window.click("dev-net-btn", cx);
        window.render_frame(cx);
        window.click(("dev-net-item", 21_usize), cx);
        window.render_frame(cx);
        assert!(window.try_find("dev-scan-adapter-picker").is_some());
        window.click(("dev-scan-adapter", 12_usize), cx);
        window.render_frame(cx);
        window.click("dev-scan-btn", cx);
        window.render_frame(cx);
        let cmds = drivers.borrow()[0].drain_commands();
        let scan2 = cmds
            .iter()
            .find_map(|c| match c {
                PipeCommand::StartDeviceScan(s) => Some(s.clone()),
                _ => None,
            })
            .expect("explicitly picked adapter #12 must emit StartDeviceScan");
        assert_eq!(scan2.adapter_id, 12);
    })
    .unwrap();
}

#[gpui_kit::test]
fn windows_system_notifications_dedup_and_no_shell_error(cx: &mut TestAppContext) {
    use netfacet_app::{
        pipe_client::{PipeClientHandle, PipeEvent, PipeTestDriver},
        state::BackendMode,
        tray::{
            NotificationDedupState, SystemNotificationDelivery, SystemNotificationLevel,
            SystemNotifier,
        },
    };
    use netfacet_protocol::{
        Hello, Level, NotificationKind, NotificationPayload, NotificationRow,
        NotificationsSnapshot, PROTOCOL_VERSION, Page, Permissions,
    };
    use std::{
        cell::RefCell,
        rc::Rc,
        sync::{Arc, Mutex},
    };

    cx.update(gpui_kit::init);
    let drivers: Rc<RefCell<Vec<PipeTestDriver>>> = Rc::new(RefCell::new(Vec::new()));
    let drivers_cb = drivers.clone();
    let delivered: Arc<Mutex<Vec<(String, String, SystemNotificationLevel)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let delivered_cb = Arc::clone(&delivered);
    let dedup = Arc::new(Mutex::new(NotificationDedupState::new(true)));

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
            app.set_system_notifier(
                SystemNotifier::custom(move |title, body, level| {
                    delivered_cb
                        .lock()
                        .unwrap()
                        .push((title.to_string(), body.to_string(), level));
                    SystemNotificationDelivery::AcceptedByOsShell
                }),
                Arc::clone(&dedup),
            );
            app.set_pipe_factory(move |wake| {
                let (pipe, driver) = PipeClientHandle::controllable(wake);
                drivers_cb.borrow_mut().push(driver);
                pipe
            });
            app.start_live_backend(cx);
            app
        });
        content = Some(view.clone());
        Root::new(view, window, cx)
    });
    let app = content.unwrap();

    let mk_row = |id: i64| NotificationRow {
        id,
        first_ms: 1_765_368_000_000 + id * 1000,
        last_ms: 1_765_368_000_000 + id * 1000,
        occurrences: 1,
        kind: NotificationKind::NewApp,
        level: Level::Info,
        read: false,
        payload: NotificationPayload::App {
            app_id: 1,
            process: None,
        },
    };

    drivers.borrow()[0].push_event(PipeEvent::Connected(Hello {
        protocol_version: PROTOCOL_VERSION,
        service_version: "0.1.0".into(),
        service_epoch: "epoch-notif".into(),
        now_ms: 1_765_368_000_000,
        history_time_zone: "China Standard Time".into(),
        permissions: Permissions {
            read: true,
            manage_machine: false,
        },
        components: vec![],
        max_frame_bytes: 4 * 1024 * 1024,
    }));
    cx.run_until_parked();

    // Baseline load (id=10) seeds cursor without flooding.
    let seq1 = cx.read(|cx| app.read(cx).vm.data.notifications_query_seq);
    drivers.borrow()[0].push_event(PipeEvent::NotificationsLoaded {
        query_seq: seq1,
        result: Ok(NotificationsSnapshot {
            unread_count: 1,
            page: Page {
                rows: vec![mk_row(10)],
                next_cursor: None,
                snapshot_id: "n-1".into(),
                as_of_ms: 1_765_368_010_000,
            },
        }),
    });
    cx.run_until_parked();
    assert!(delivered.lock().unwrap().is_empty());

    // New notification (id=11) dispatches ONCE through SystemNotifier.
    drivers.borrow()[0].push_event(PipeEvent::NotificationsChanged {
        unread_count: 2,
        last_id: Some(11),
    });
    cx.run_until_parked();
    let seq2 = cx.read(|cx| app.read(cx).vm.data.notifications_query_seq);
    drivers.borrow()[0].push_event(PipeEvent::NotificationsLoaded {
        query_seq: seq2,
        result: Ok(NotificationsSnapshot {
            unread_count: 2,
            page: Page {
                rows: vec![mk_row(11), mk_row(10)],
                next_cursor: None,
                snapshot_id: "n-2".into(),
                as_of_ms: 1_765_368_011_000,
            },
        }),
    });
    cx.run_until_parked();
    assert_eq!(delivered.lock().unwrap().len(), 1);
    assert_eq!(
        cx.read(|cx| app.read(cx).vm.view.last_system_notification_status.clone()),
        Some(SystemNotificationDelivery::AcceptedByOsShell)
    );

    // Re-delivering the same list produces ZERO duplicate notifications.
    drivers.borrow()[0].push_event(PipeEvent::NotificationsLoaded {
        query_seq: seq2,
        result: Ok(NotificationsSnapshot {
            unread_count: 2,
            page: Page {
                rows: vec![mk_row(11), mk_row(10)],
                next_cursor: None,
                snapshot_id: "n-2b".into(),
                as_of_ms: 1_765_368_012_000,
            },
        }),
    });
    cx.run_until_parked();
    assert_eq!(delivered.lock().unwrap().len(), 1);

    // When Explorer shell host is absent, new notification reports honest UnavailableNoShellHost.
    cx.update_window(handle.into(), |_, window, cx| {
        app.update(cx, |this, _| {
            this.set_system_notifier(
                SystemNotifier::unavailable("未找到 Explorer Shell_TrayWnd"),
                Arc::clone(&dedup),
            );
        });
        drivers.borrow()[0].push_event(PipeEvent::NotificationsChanged {
            unread_count: 3,
            last_id: Some(12),
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    let seq3 = cx.read(|cx| app.read(cx).vm.data.notifications_query_seq);
    drivers.borrow()[0].push_event(PipeEvent::NotificationsLoaded {
        query_seq: seq3,
        result: Ok(NotificationsSnapshot {
            unread_count: 3,
            page: Page {
                rows: vec![mk_row(12), mk_row(11), mk_row(10)],
                next_cursor: None,
                snapshot_id: "n-3".into(),
                as_of_ms: 1_765_368_013_000,
            },
        }),
    });
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("nav-tab", NavTab::Settings as usize), cx);
        window.render_frame(cx);
        window.click(("set-anchor", 5_usize), cx);
        window.render_frame(cx);
        assert!(matches!(
            app.read(cx).vm.view.last_system_notification_status,
            Some(SystemNotificationDelivery::UnavailableNoShellHost(_))
        ));
        assert!(window.try_find("win-notify-status").is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
#[cfg(windows)]
fn msix_firewall_dialog_derives_winapi_package_sid_for_preview_and_save(
    cx: &mut TestAppContext,
) {
    use netfacet_app::package_sid::derive_package_sid_from_family;
    use netfacet_protocol::{
        Amount, AppIdentity, AppKind, AppRow, Availability, Bytes, EffectiveRule, FirewallTarget,
        RowKey, RuleFlags,
    };

    const STORE_FAMILY: &str = "Microsoft.WindowsStore_8wekyb3d8bbwe";
    let expected_sid =
        derive_package_sid_from_family(STORE_FAMILY).expect("WinAPI must derive MSIX Package SID");
    assert!(expected_sid.starts_with("S-1-15-2-"));

    cx.update(gpui_kit::init);
    let mut content = None;
    let handle = cx.open_window(size(px(1280.), px(820.)), |window, cx: &mut Context<Root>| {
        let view = cx.new(|cx| {
            let mut app = NetFacetApp::with_preferences(Preferences::default(), window, cx);
            app.vm.data.apps.push(AppRow {
                key: RowKey::App(9001),
                app: AppIdentity {
                    id: 9001,
                    display_name: "Microsoft Store".into(),
                    kind: AppKind::Store,
                    exe_path: None,
                    msix_key: Some(STORE_FAMILY.into()),
                },
                running_processes: 1,
                connections: 1,
                active_last_five_seconds: true,
                rate: None,
                rate_state: Availability::NoData,
                total: Amount {
                    bytes: Bytes { rx: 1024, tx: 512 },
                    availability: Availability::Complete,
                    quality_flags: 0,
                },
                total_share: None,
                rank_share: None,
                rule: EffectiveRule {
                    flags: RuleFlags::default(),
                    rule_id: None,
                    revision: 1,
                },
            });
            app
        });
        content = Some(view.clone());
        Root::new(view, window, cx)
    });
    let app = content.unwrap();

    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("nav-tab", NavTab::Firewall as usize), cx);
        window.render_frame(cx);

        window.click("fw-new-rule", cx);
        window.render_frame(cx);
        assert!(window.try_find("fw-rule-dialog-body").is_some());

        // Switch to Store Package SID and pick the verified MSIX app -> populates WinAPI SID.
        window.click("fw-dlg-tgt-sid", cx);
        window.render_frame(cx);
        window.click(("fw-dlg-msix-pick", 0_usize), cx);
        window.render_frame(cx);

        // Live match preview must match Microsoft Store via the derived SID.
        assert!(window.try_find("fw-dlg-match-preview").is_some());

        // Type rule name and save -> saved FirewallRow target equals exact WinAPI SID.
        window.click("fw-dlg-name", cx);
        window.render_frame(cx);
        window.input("Block Store MSIX", cx);
        window.render_frame(cx);

        window.click("fw-dlg-save", cx);
        window.render_frame(cx);

        let saved = app
            .read(cx)
            .vm
            .data
            .firewall_rules
            .iter()
            .find(|r| r.desired.name == "Block Store MSIX")
            .expect("MSIX Package SID rule must save cleanly");
        assert_eq!(
            saved.desired.target,
            FirewallTarget::PackageSid(expected_sid.clone())
        );

        // Re-open dialog and attempt raw family name in PackageSid mode -> rejected!
        window.click("fw-new-rule", cx);
        window.render_frame(cx);
        window.click("fw-dlg-name", cx);
        window.input("Invalid Raw Family", cx);
        window.click("fw-dlg-tgt-sid", cx);
        window.render_frame(cx);
        window.click("fw-dlg-target", cx);
        window.render_frame(cx);
        // Append raw family text so target is not a valid S-1-15-2-... SID.
        window.input("INVALID_RAW_FAMILY", cx);
        window.render_frame(cx);
        window.click("fw-dlg-save", cx);
        window.render_frame(cx);
        assert!(
            window.try_find("fw-dlg-error").is_some(),
            "non-SID string in PackageSid mode must be rejected with validation error"
        );
        assert!(!app
            .read(cx)
            .vm
            .data
            .firewall_rules
            .iter()
            .any(|r| r.desired.name == "Invalid Raw Family"));
    })
    .unwrap();
}
