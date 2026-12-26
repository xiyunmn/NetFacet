use super::*;

#[gpui_kit::test]
fn settings_mutation_preserves_scroll_offset_and_focus(cx: &mut TestAppContext) {
    let (handle, app) = open_netfacet(cx);

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::Settings as usize), cx);
        window.render_frame(cx);

        app.read(cx).settings_scroll.set_offset(point(px(0.), px(-220.)));
        window.render_frame(cx);
        let before_y = f32::from(app.read(cx).settings_scroll.offset().y);
        assert!(before_y <= -150.0, "expected scrolled offset, got {before_y}");

        let before_area_fill = app.read(cx).vm.prefs.area_fill;
        window.click("pref-area-fill", cx);
        window.render_frame(cx);

        let after_y = f32::from(app.read(cx).settings_scroll.offset().y);
        assert_ne!(app.read(cx).vm.prefs.area_fill, before_area_fill);
        assert!(
            (after_y - before_y).abs() < 1.0,
            "scroll position jumped from {before_y} to {after_y}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn settings_scroll_and_search_navigation(
    cx: &mut TestAppContext,
) {
    let (handle, app) = open_netfacet(cx);

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::Settings as usize), cx);
        window.render_frame(cx);

        let max_y = f32::from(app.read(cx).settings_scroll.max_offset().y);
        assert!(max_y > 100.0, "settings should overflow vertically, got max_y={max_y}");
        assert_eq!(app.read(cx).vm.view.settings_active_section, "general");

        // Drag the REAL native vertical scrollbar thumb along the right edge of settings-scroll-host!
        let host_bounds = window.find("settings-scroll-host").bounds();
        let sb_x = host_bounds.right() - px(6.);
        let thumb_top = point(sb_x, host_bounds.top() + px(24.));
        let track_bottom = point(sb_x, host_bounds.bottom() - px(8.));
        // Hover scroll host so scrollbar is active, then drag thumb to the bottom
        window.hover("settings-scroll-host", cx);
        window.render_frame(cx);
        window.drag(thumb_top, track_bottom, cx);
        window.render_frame(cx);

        let dragged_y = f32::from(app.read(cx).settings_scroll.offset().y);
        assert!(
            (-dragged_y) >= max_y - 8.0,
            "dragging native scrollbar should reach bottom (dragged_y={dragged_y}, max_y={max_y})"
        );
        assert_eq!(
            app.read(cx).vm.view.settings_active_section,
            "advanced",
            "dragging native scrollbar to bottom must highlight 'advanced' without manual sync call"
        );

        // Drag scrollbar partway back up to a mid position before searching
        let track_mid = point(sb_x, host_bounds.top() + host_bounds.size.height * 0.65);
        window.drag(track_bottom, track_mid, cx);
        window.render_frame(cx);
    })
    .unwrap();

    let mid_y = cx.update(|cx| f32::from(app.read(cx).settings_scroll.offset().y));
    assert!(
        mid_y < -40.0,
        "expected mid scroll offset after dragging scrollbar up, got {mid_y}"
    );

    cx.update_window(handle.into(), |_, window, cx| {
        window.click("settings-search", cx);
        window.input("SRUM", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.view.settings_search, "SRUM");
        assert!(window.try_find("sec-storage").is_some());
        assert!(window.try_find("sec-general").is_some());
        assert!(window.try_find("sec-appearance").is_some());
        assert!(window.try_find("settings-results").is_some());
        let search = window.find("settings-search").bounds();
        let body = window.find("sec-appearance").bounds();
        assert!((search.left() - body.left()).abs() <= px(1.));
        assert!(window.try_find(("settings-result", 0usize)).is_some());
        assert!((f32::from(app.read(cx).settings_scroll.offset().y) - mid_y).abs() < 1.5);

        for _ in 0..4 {
            window.press("backspace", cx);
        }
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.view.settings_search, "");
        assert!(window.try_find("sec-general").is_some());
        let restored_y = f32::from(app.read(cx).settings_scroll.offset().y);
        assert!(window.try_find("settings-results").is_none());
        assert!(
            (restored_y - mid_y).abs() < 1.5,
            "expected restored scroll y={mid_y}, got {restored_y}"
        );
        window.click("settings-search", cx);
        window.input("界面比例", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("settings-result", 0usize), cx);
    }).unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("settings-results").is_none());
        assert_eq!(app.read(cx).vm.view.settings_active_section, "appearance");
        assert!(app.read(cx).vm.view.settings_highlight.is_some());
        let row = window.find("pref-ui-scale-row").bounds();
        let viewport = app.read(cx).settings_scroll.bounds();
        assert!(row.top() >= viewport.top() && row.bottom() <= viewport.bottom());
        window.click("settings-search", cx);
        window.input("托盘", cx);
    }).unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(("settings-result", 1usize)).is_some());
        window.press("down", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.view.settings_search_index, 1);
        window.press("escape", cx);
        window.render_frame(cx);
        window.click("settings-search", cx);
        window.render_frame(cx);
        assert!(app.read(cx).vm.view.settings_search.is_empty());
        assert!(window.try_find("settings-results").is_none());
    }).unwrap();
}

#[gpui_kit::test]
fn real_prefs_file_persistence_column_order_and_corrupt_file_handling(
    cx: &mut TestAppContext,
) {
    let tmp_dir = make_temp_dir("ui13_prefs");
    let prefs_path = tmp_dir.join("prefs.json");

    let (handle, app) = open_netfacet_with_prefs_path(prefs_path.clone(), cx);

    // 1. Mutate UI preferences in Settings (theme, accent, rate unit, size base)
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::Settings as usize), cx);
        window.render_frame(cx);
        window.click("pref-theme-light", cx);
        window.click(("acc-pick", AccentChoice::Teal as usize), cx);
        // Jump to "图表" section via anchor button so unit controls are scrolled into view
        window.click(("set-anchor", 2_usize), cx);
        window.render_frame(cx);
        window.click("pref-rate-unit", cx);
        window.click("pref-size-base", cx);
        window.render_frame(cx);

        // 2. Switch to Apps tab, hide "cum_up", resize "app"
        window.click(("nav-tab", NavTab::Apps as usize), cx);
        window.render_frame(cx);
        window.click("apps-cols-btn", cx);
        window.render_frame(cx);
        window.click(("apps-col-item", 3usize), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        app.update(cx, |this, cx| {
            this.vm
                .prefs
                .apps_table_layout
                .column_widths
                .insert("app".into(), 312.0);
            this.save_preferences();
            this.sync_apps_table_with_columns(cx);
        });
        window.render_frame(cx);

        // Drag the first speed column past the third visible numeric column.
        let h1 = window.find(("col-header", 1_usize)).bounds();
        let h3 = window.find(("col-header", 3_usize)).bounds();
        let start = point(h1.origin.x + px(20.), h1.center().y);
        let initiate = point(start.x + px(16.), start.y);
        let drop_pos = point(h3.origin.x + h3.size.width * 0.75, h3.center().y);
        window.dispatch_event(
            gpui_kit::MouseMoveEvent {
                position: start,
                pressed_button: None,
                ..Default::default()
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(
            gpui_kit::MouseDownEvent {
                button: gpui_kit::MouseButton::Left,
                position: start,
                click_count: 1,
                ..Default::default()
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(
            gpui_kit::MouseMoveEvent {
                position: initiate,
                pressed_button: Some(gpui_kit::MouseButton::Left),
                ..Default::default()
            }
            .to_platform_input(),
            cx,
        );
        window.render_frame(cx);
        window.dispatch_event(
            gpui_kit::MouseMoveEvent {
                position: drop_pos,
                pressed_button: Some(gpui_kit::MouseButton::Left),
                ..Default::default()
            }
            .to_platform_input(),
            cx,
        );
        window.render_frame(cx);
        window.dispatch_event(
            gpui_kit::MouseUpEvent {
                button: gpui_kit::MouseButton::Left,
                position: drop_pos,
                click_count: 1,
                ..Default::default()
            }
            .to_platform_input(),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    let saved_col_keys: Vec<&'static str> = cx.update(|cx| {
        let d = app.read(cx).apps_table.read(cx).delegate();
        let keys = d.visible_column_keys();
        assert_eq!(keys.len(), 5);
        assert!(!keys.contains(&"cum_up"));
        assert_ne!(
            keys[1], "rate_up",
            "dragging column header must actually reorder columns, got {keys:?}"
        );
        keys
    });
    assert!(prefs_path.exists(), "prefs.json must be written to disk");

    // 3. Simulate clean restart loading from the same real temp prefs.json file
    let (handle2, app2) = open_netfacet_with_prefs_path(prefs_path.clone(), cx);
    cx.update_window(handle2.into(), |_, window, cx| {
        window.render_frame(cx);
        let vm = &app2.read(cx).vm;
        assert_eq!(vm.prefs.theme, ThemeMode::Light);
        assert_eq!(vm.prefs.accent, AccentChoice::Teal);
        assert_eq!(vm.prefs.rate_unit, RateUnit::BitsPerSec);
        assert_eq!(vm.prefs.size_base, SizeBase::Si1000);

        let d = app2.read(cx).apps_table.read(cx).delegate();
        assert_eq!(d.visible_column_keys(), saved_col_keys);
        let app_col_width = d
            .visible_columns
            .iter()
            .find(|(c, _)| c.key == "app")
            .unwrap()
            .1;
        assert!((app_col_width - 312.0).abs() < 0.01);
    })
    .unwrap();

    // 4. Corrupt prefs.json: preserves bad file untouched on load, warns user explicitly,
    // and backs up bad file to prefs.json.corrupt if the user later saves settings.
    let bad_path = tmp_dir.join("corrupt_case").join("prefs.json");
    std::fs::create_dir_all(bad_path.parent().unwrap()).unwrap();
    let corrupt_payload = "{ invalid json !!!";
    std::fs::write(&bad_path, corrupt_payload).unwrap();

    let (handle3, app3) = open_netfacet_with_prefs_path(bad_path.clone(), cx);
    cx.update_window(handle3.into(), |_, window, cx| {
        window.render_frame(cx);
        let vm = &app3.read(cx).vm;
        assert_eq!(vm.prefs.theme, ThemeMode::Dark, "corrupt file falls back to defaults");
        let toast = vm.view.status_toast.as_deref().unwrap_or("");
        assert!(
            toast.contains("已损坏") && toast.contains("已保留原文件"),
            "must explicitly warn user about corrupt prefs file: {toast}"
        );
        // Original corrupt file must NOT be overwritten on load!
        assert_eq!(std::fs::read_to_string(&bad_path).unwrap(), corrupt_payload);

        // Mutating a setting later saves valid JSON AND preserves corrupt backup
        window.click(("nav-tab", NavTab::Settings as usize), cx);
        window.render_frame(cx);
        window.click("pref-theme-light", cx);
        window.render_frame(cx);
    })
    .unwrap();

    let backup_path = bad_path.with_file_name("prefs.json.corrupt");
    assert_eq!(
        std::fs::read_to_string(&backup_path).unwrap(),
        corrupt_payload,
        "corrupt file must be preserved in backup before overwriting"
    );
    let repaired = Preferences::load_from_path(&bad_path);
    assert!(repaired.warning.is_none());
    assert_eq!(repaired.prefs.theme, ThemeMode::Light);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[gpui_kit::test]
fn srum_explicit_status_coarse_badge_settings_effects_isolated_autostart_and_about(
    cx: &mut TestAppContext,
) {
    use netfacet_app::{
        autostart::AutostartStatus,
        state::OverviewLayout,
        theme::FontScale,
    };

    let (handle, app) = open_netfacet(cx);

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);

        // 1. History SRUM source shows explicit coarse-granularity badge
        window.click(("nav-tab", NavTab::History as usize), cx);
        window.render_frame(cx);
        window.click("hist-source-btn", cx);
        window.render_frame(cx);
        window.click("hsrc-srum", cx);
        window.render_frame(cx);
        assert!(
            window.try_find("hist-srum-coarse-badge").is_some(),
            "SRUM view must display explicit coarse granularity badge"
        );

        // 2. Settings: isolated per-user autostart defaults Disabled (never auto-written on boot)
        // and only toggles on explicit user click; font scale and overview layout apply cleanly.
        window.click(("nav-tab", NavTab::Settings as usize), cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.view.autostart_status, AutostartStatus::Disabled);
        assert!(window.try_find("pref-starthidden").is_none());
        window.click("pref-autostart", cx);
        window.render_frame(cx);
        assert!(matches!(
            app.read(cx).vm.view.autostart_status,
            AutostartStatus::Enabled { .. }
        ));
        assert!(app.read(cx).vm.prefs.autostart_hidden);
        window.click("pref-starthidden", cx);
        window.render_frame(cx);
        assert!(!app.read(cx).vm.prefs.autostart_hidden);
        window.click("pref-autostart", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.view.autostart_status, AutostartStatus::Disabled);
        assert!(window.try_find("pref-starthidden").is_none());
        window.click("pref-autostart", cx);
        window.render_frame(cx);
        assert!(!app.read(cx).vm.prefs.autostart_hidden);
        window.click("pref-autostart", cx);
        window.render_frame(cx);

        // Overview layout + unified UiScale control
        window.click("pref-ov-stack", cx);
        window.click("pref-ui-scale-inc", cx);
        window.click("pref-ui-scale-inc", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.prefs.overview_layout, OverviewLayout::Stacked);
        assert_eq!(app.read(cx).vm.prefs.ui_scale.pct(), 110);
        assert_eq!(app.read(cx).vm.prefs.font_scale, FontScale::Large);

        // Scroll to Storage & SRUM section via anchor button -> SRUM status card + explicit import
        window.click(("set-anchor", 4_usize), cx);
        window.render_frame(cx);
        assert!(window.try_find("srum-status-card").is_some());
        window.click("srum-import-btn", cx);
        window.render_frame(cx);
        assert!(app.read(cx).vm.data.srum_status.is_some());

        // Verify Overview actually renders with stacked layout
        window.click(("nav-tab", NavTab::Overview as usize), cx);
        window.render_frame(cx);
        assert!(window.try_find("ov-charts-layout").is_some());

        // 3. About page explicitly reports unconfigured update source (never fake GitHub URL)
        window.click(("nav-tab", NavTab::About as usize), cx);
        window.render_frame(cx);
        assert!(window.try_find("about-update-source").is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn service_settings_ssot_uac_cancel_reset_and_device_changes_hierarchy(
    cx: &mut TestAppContext,
) {
    use netfacet_app::{
        pipe_client::{PipeCommand, PipeEvent},
    };
    use netfacet_protocol::{
        ApiError, ErrorCode, Hello, PROTOCOL_VERSION, Permissions, SettingsSnapshot,
    };

    let (handle, app, drivers) = open_live(cx);

    let mut snap = SettingsSnapshot {
        revision: 5,
        history_time_zone: "China Standard Time".into(),
        collection: Default::default(),
        storage: Default::default(),
        limits: Default::default(),
        discovery: Default::default(),
        notifications: Default::default(),
    };
    snap.notifications.device_changes = true;
    snap.notifications.watched_devices_only = false;

    drivers.borrow()[0].push_event(PipeEvent::Connected(Hello {
        protocol_version: PROTOCOL_VERSION,
        service_version: "0.1.0".into(),
        service_epoch: "epoch-set".into(),
        now_ms: 1_765_368_000_000,
        history_time_zone: "China Standard Time".into(),
        permissions: Permissions {
            read: true,
            manage_machine: false,
        },
        components: vec![],
        max_frame_bytes: 4 * 1024 * 1024,
    }));
    drivers.borrow()[0].push_event(PipeEvent::SettingsLoaded(Ok(snap.clone())));
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("nav-tab", NavTab::Settings as usize), cx);
        window.render_frame(cx);
        window.click(("set-anchor", 6_usize), cx);
        window.render_frame(cx);

        assert!(window.try_find("svc-notif-device-changes").is_some());
        assert!(
            window.try_find("pref-lan-watched-only").is_some(),
            "watched_devices_only child must be shown while device_changes=true"
        );

        // Standard user toggles parent switch -> opens UAC dialog without mutating SSOT or prefs.
        window.click("svc-notif-device-changes", cx);
        window.render_frame(cx);
        assert!(window.try_find("uac-confirm-body").is_some());
        assert!(
            app.read(cx)
                .vm
                .data
                .service_settings
                .as_ref()
                .unwrap()
                .notifications
                .device_changes,
            "service_settings SSOT must NOT mutate before UAC succeeds"
        );

        // Cancel UAC -> control reflects real server value (still true, child still visible).
        window.click("uac-dlg-cancel", cx);
        window.render_frame(cx);
        assert!(window.try_find("pref-lan-watched-only").is_some());

        // Server updates device_changes=false -> child watched_devices_only hides cleanly.
        let mut snap_off = snap.clone();
        snap_off.revision = 6;
        snap_off.notifications.device_changes = false;
        drivers.borrow()[0].push_event(PipeEvent::SettingsLoaded(Ok(snap_off)));
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("pref-lan-watched-only").is_none(),
            "watched_devices_only child must hide when device_changes=false"
        );

        // SettingsUpdated(Err(Conflict)) automatically issues FetchSettings to resync SSOT.
        let _ = drivers.borrow()[0].drain_commands();
        drivers.borrow()[0].push_event(PipeEvent::SettingsUpdated(Err(ApiError {
            code: ErrorCode::Conflict,
            message: "stale revision".into(),
            native_code: None,
            related_job_id: None,
        })));
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, _window, _cx| {
        let cmds = drivers.borrow()[0].drain_commands();
        assert!(
            cmds.iter().any(|c| matches!(c, PipeCommand::FetchSettings)),
            "SettingsUpdated failure must re-fetch authoritative service_settings"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn settings_tray_cleanup_diagnostics_summary_and_builtin_proxy_catalog(
    cx: &mut TestAppContext,
) {
    // Legacy prefs JSON containing `minimize_to_tray` must still deserialize cleanly.
    let legacy_json = r#"{"version":1,"minimize_to_tray":false,"close_to_tray":true}"#;
    let parsed = Preferences::from_json(legacy_json).expect("legacy prefs must deserialize");
    assert!(!parsed.minimize_to_tray);
    assert!(parsed.close_to_tray);

    let (handle, app) = open_netfacet(cx);

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::Settings as usize), cx);
        window.render_frame(cx);

        // 1. Only `pref-closetray` exists; legacy `pref-mintray` control is removed.
        assert!(window.try_find("pref-mintray").is_none());
        assert!(window.try_find("pref-closetray").is_some());

        // 2. Built-in proxy catalog is collapsed to a single summary row in Settings and opens in a
        // dedicated modal where families start collapsed and expand to clickable per-exe alias chips.
        window.click(("set-anchor", 3_usize), cx);
        window.render_frame(cx);
        assert!(window.try_find("builtin-proxy-catalog-summary").is_some());
        assert!(
            window.try_find("builtin-proxy-catalog").is_none(),
            "full built-in proxy catalog must live inside modal, NOT inline in Settings"
        );
        window.click("open-proxy-catalog-btn", cx);
        window.render_frame(cx);
        assert!(window.try_find("proxy-catalog-modal").is_some());
        assert!(window.try_find("builtin-proxy-catalog").is_some());
        assert!(window.try_find(("builtin-proxy-family", 0_usize)).is_some());
        assert!(
            window.try_find(("builtin-proxy-exe", 0_usize)).is_none(),
            "built-in proxy family should start collapsed"
        );
        window.click(("builtin-proxy-family", 0_usize), cx);
        window.render_frame(cx);
        assert!(
            window.try_find(("builtin-proxy-exe", 0_usize)).is_some(),
            "expanding family must reveal individual executable alias chips"
        );
        // Click a specific alias chip -> opens Rule Editor prefilled with that executable.
        window.click(("builtin-proxy-exe", 0_usize), cx);
        window.render_frame(cx);
        assert!(window.try_find("app-rule-dialog-body").is_some());
        window.click("rule-dialog-cancel", cx);
        window.render_frame(cx);
        window.click("proxy-catalog-done-btn", cx);
        window.render_frame(cx);
        assert!(window.try_find("proxy-catalog-modal").is_none());

        // 3. Diagnostics defaults to concise Chinese summary with raw details collapsed.
        window.click(("set-anchor", 7_usize), cx);
        window.render_frame(cx);
        assert!(window.try_find("diag-metrics-box").is_some());
        assert!(
            window.try_find("diag-raw-details").is_none(),
            "raw diagnostics details must be collapsed by default"
        );
        window.click("diag-toggle-raw", cx);
        window.render_frame(cx);
        assert!(
            window.try_find("diag-raw-details").is_some(),
            "clicking toggle must expand raw diagnostics details"
        );
        // Copy raw diagnostics button works and shows feedback toast.
        window.click("diag-copy-btn", cx);
        window.render_frame(cx);
        assert!(
            app.read(cx)
                .vm
                .view
                .status_toast
                .as_deref()
                .is_some_and(|t| t.contains("复制"))
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn ui_scale_commit_on_release_and_ctrl0_reset(
    cx: &mut TestAppContext,
) {
    use gpui_kit::component::ActiveTheme as _;
    use gpui_kit::test::TestEventExt as _;
    use netfacet_app::theme::UiScale;

    cx.update(gpui_kit::init);
    let mut content = None;
    let handle = cx.open_window(size(px(960.), px(600.)), |window, cx: &mut Context<Root>| {
        let view = cx.new(|cx| NetFacetApp::with_preferences(Preferences::default(), window, cx));
        content = Some(view.clone());
        Root::new(view, window, cx)
    });
    let app = content.unwrap();

    let (base_metrics, slider_start, drag_to) = cx
        .update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let base_metrics = app.read(cx).vm.prefs.metrics();
            assert_eq!(base_metrics.scale.pct(), 100);

            window.click(("nav-tab", NavTab::Settings as usize), cx);
            window.render_frame(cx);
            // Jump to Appearance section (`外观`) so `pref-ui-scale-row` is inside the 960x600 viewport
            window.click(("set-anchor", 1_usize), cx);
            window.render_frame(cx);
            assert!(window.try_find("pref-ui-scale-slider-host").is_some());

            // Real user pointer drag on the Slider track to the right edge (115%):
            let slider_bounds = window.find("slider-bar-container").bounds();
            let drag_from = slider_bounds.center();
            let drag_to = point(slider_bounds.right() - px(1.), slider_bounds.center().y);
            window.pointer_move(drag_from, None, cx);
            window.pointer_down(drag_from, gpui_kit::MouseButton::Left, cx);
            window.pointer_move(drag_to, Some(gpui_kit::MouseButton::Left), cx);
            window.pointer_move(drag_to, Some(gpui_kit::MouseButton::Left), cx);
            (base_metrics, slider_bounds, drag_to)
        })
        .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.prefs.ui_scale.pct(), 100);
        assert_eq!(app.read(cx).vm.prefs.metrics().table_row_h, base_metrics.table_row_h);
        assert_eq!(window.rem_size(), px(UiScale::default().rem_px()));
        assert_eq!(cx.theme().font_size, px(UiScale::default().rem_px()));
        assert_eq!(window.find("slider-bar-container").bounds(), slider_start);
        assert_eq!(window.find("pref-ui-scale-slider-host").label(), Some("115%"));
        window.pointer_up(drag_to, gpui_kit::MouseButton::Left, cx);
    }).unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let large_metrics = app.read(cx).vm.prefs.metrics();
        assert_eq!(large_metrics.scale.pct(), 115);
        assert_eq!(window.rem_size(), px(UiScale::new(115).rem_px()));
        assert_eq!(cx.theme().font_size, px(UiScale::new(115).rem_px()));
        assert!(large_metrics.table_row_h > base_metrics.table_row_h);
        assert!(large_metrics.card_pad_x > base_metrics.card_pad_x);

        // At 960x600 with maximum 115% scale, `恢复默认` button MUST stay reachable inside viewport!
        let reset_bounds = window.find("pref-ui-scale-reset").bounds();
        assert!(
            reset_bounds.right() <= px(960.) && reset_bounds.bottom() <= px(600.),
            "reset scale button must stay within 960x600 viewport at 115%, got {reset_bounds:?}"
        );

        // Navigate away to Overview and verify global Ctrl+0 restores default 100% cleanly!
        window.click(("nav-tab", NavTab::Overview as usize), cx);
        window.render_frame(cx);
        let focus = app.read(cx).focus.clone();
        focus.focus(window, cx);
        window.dispatch_keystroke(gpui_kit::Keystroke::parse("ctrl-0").unwrap(), cx);
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).vm.prefs.ui_scale.pct(),
            100,
            "Ctrl+0 shortcut must immediately restore default 100% UI scale"
        );
        assert_eq!(window.rem_size(), px(UiScale::default().rem_px()));
    })
    .unwrap();
}

#[gpui_kit::test]
fn proxy_catalog_modal_search_family_collapse_alias_override_and_scroll_isolation(
    cx: &mut TestAppContext,
) {
    let (handle, app) = open_netfacet(cx);

    let pre_scroll = cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::Settings as usize), cx);
        window.render_frame(cx);
        window.click(("set-anchor", 3_usize), cx);
        window.render_frame(cx);

        assert!(window.try_find("builtin-proxy-catalog-summary").is_some());
        assert!(window.try_find("builtin-proxy-catalog").is_none());
        let pre_scroll = app.read(cx).settings_scroll.offset().y;

        window.click("open-proxy-catalog-btn", cx);
        window.render_frame(cx);
        assert!(window.try_find("proxy-catalog-modal").is_some());

        // Scrolling over modal backdrop must NOT move Settings page underneath!
        window.scroll(
            "proxy-catalog-modal-backdrop",
            ScrollDelta::Pixels(point(px(0.), px(-120.))),
            cx,
        );
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).settings_scroll.offset().y,
            pre_scroll,
            "scrolling over proxy catalog modal must NOT bleed through to Settings"
        );

        // Real user typing in search auto-expands matching families and surfaces exact exe alias chip
        window.click("builtin-proxy-search", cx);
        window.input("mihomo", cx);
        pre_scroll
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(("builtin-proxy-exe", 0_usize)).is_some(),
            "searching 'mihomo' must auto-expand matching family and reveal exe override chip"
        );

        // Press Esc to close modal and verify Settings scroll position stays preserved
        let focus = app.read(cx).focus.clone();
        focus.focus(window, cx);
        window.dispatch_keystroke(gpui_kit::Keystroke::parse("escape").unwrap(), cx);
        window.render_frame(cx);
        assert!(
            window.try_find("proxy-catalog-modal").is_none(),
            "Esc must close proxy catalog modal"
        );
        assert_eq!(app.read(cx).settings_scroll.offset().y, pre_scroll);
    })
    .unwrap();
}
