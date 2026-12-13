use super::*;

#[gpui_kit::test]
fn tooltip_closes_on_target_destruction_and_leave(cx: &mut TestAppContext) {
    // This test counts palette-specific popover quads; keep its palette explicit.
    let (handle, app) = open_netfacet_with_prefs(Preferences {
        theme: ThemeMode::Dark,
        follow_system_theme: false,
        ..Preferences::default()
    }, cx);
    cx.update(|cx| cx.set_reduce_motion(true));

    let count_popover_quads = |window: &mut gpui_kit::Window, cx: &mut gpui_kit::App| -> usize {
        use gpui_kit::component::ActiveTheme as _;
        window.refresh();
        let _ = window.draw(cx);
        let bg: gpui_kit::Background = cx.theme().tokens.popover.into();
        window
            .painted_quads()
            .iter()
            .filter(|q| q.background == bg)
            .count()
    };

    let base_settings_quads = cx
        .update_window(handle.into(), |_, window, cx| {
            app.update(cx, |this, cx| this.switch_tab(NavTab::Settings, cx));
            count_popover_quads(window, cx)
        })
        .unwrap();

    let base_ov_quads = cx
        .update_window(handle.into(), |_, window, cx| {
            app.update(cx, |this, cx| this.switch_tab(NavTab::Overview, cx));
            window.render_frame(cx);
            assert_eq!(
                window.find("ov-live-pause-btn").description(),
                Some("暂停波形刷新（后台继续采集）")
            );
            count_popover_quads(window, cx)
        })
        .unwrap();

    cx.update_window(handle.into(), |_, window, cx| {
        window.hover("ov-live-pause-btn", cx);
    })
    .unwrap();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        let hovered_quads = count_popover_quads(window, cx);
        assert!(hovered_quads > base_ov_quads);
        app.update(cx, |this, cx| this.switch_tab(NavTab::Settings, cx));
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        let after_destroy = count_popover_quads(window, cx);
        assert_eq!(after_destroy, base_settings_quads);
    })
    .unwrap();

    let base_apps_quads = cx
        .update_window(handle.into(), |_, window, cx| {
            window.click(("nav-tab", NavTab::Apps as usize), cx);
            count_popover_quads(window, cx)
        })
        .unwrap();

    cx.update_window(handle.into(), |_, window, cx| {
        assert!(
            window.try_find("apps-freeze-btn").is_none(),
            "Freeze-sort button must be removed from Apps page"
        );
        assert!(
            window.try_find("apps-period-manual-date-btn").is_none(),
            "Manual date-input button must be removed from Apps page"
        );
        window.hover("apps-cols-btn", cx);
    })
    .unwrap();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        let hovered_apps = count_popover_quads(window, cx);
        assert!(hovered_apps > base_apps_quads);
        app.update(cx, |this, cx| this.tick_live_sample(cx));
        window.hover("apps-table-wrap", cx);
    })
    .unwrap();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        let after_leave = count_popover_quads(window, cx);
        assert_eq!(after_leave, base_apps_quads);
    })
    .unwrap();
}

#[gpui_kit::test]
fn icon_render_path_zero_sync_io_and_async_on_demand_load(cx: &mut TestAppContext) {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    cx.update(gpui_kit::init);
    let extract_calls = Arc::new(AtomicUsize::new(0));
    let calls_cb = Arc::clone(&extract_calls);

    let mut content = None;
    let handle = cx.open_window(size(px(1280.), px(820.)), |window, cx: &mut Context<Root>| {
        let view = cx.new(|cx| {
            let app = NetFacetApp::with_preferences(Preferences::default(), window, cx);
            app.icon_cache.borrow_mut().set_extractor(Arc::new(move |_path| {
                calls_cb.fetch_add(1, Ordering::SeqCst);
                None
            }));
            app
        });
        content = Some(view.clone());
        Root::new(view, window, cx)
    });
    let app = content.unwrap();

    // During synchronous render_frame, ZERO extractor calls may happen.
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            extract_calls.load(Ordering::SeqCst),
            0,
            "Overview render_frame must NEVER perform synchronous icon extraction"
        );
    })
    .unwrap();

    // Deferred async background loads run after render completes.
    cx.run_until_parked();
    let after_overview = extract_calls.load(Ordering::SeqCst);
    assert!(
        after_overview > 0,
        "deferred background icon loader should populate visible Overview apps"
    );

    // Re-rendering Overview must hit cache with 0 additional extractor calls.
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        extract_calls.load(Ordering::SeqCst),
        after_overview,
        "cached icons must not re-extract on subsequent renders"
    );

    // Switch to Apps tab: render_frame stays 0 sync calls, background loads any newly visible apps.
    let before_apps = extract_calls.load(Ordering::SeqCst);
    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("nav-tab", NavTab::Apps as usize), cx);
        window.render_frame(cx);
        assert_eq!(
            extract_calls.load(Ordering::SeqCst),
            before_apps,
            "Apps render_frame must NEVER perform synchronous icon extraction"
        );
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| app.read(cx).icon_cache.borrow().len()) >= after_overview);
}

#[gpui_kit::test]
fn verbatim_exe_icon_notifies_apps_table_and_theme_font_sync(cx: &mut TestAppContext) {
    use gpui_kit::component::ActiveTheme as _;
    use netfacet_app::{
        icons::IconLookup,
        theme::{UiScale, resolve_ui_font_family},
    };

    let (handle, app) = open_netfacet(cx);

    // Point app #1 to real Windows notepad.exe with verbatim `\\?\` prefix (as returned by service)
    // and observe `apps_table` directly to prove `pump_icon_loads` notifies the table entity!
    #[cfg(windows)]
    let table_notify_count = std::rc::Rc::new(std::cell::Cell::new(0_usize));
    #[cfg(windows)]
    let _table_obs = {
        let cnt = table_notify_count.clone();
        let table_ent = cx.update(|cx| app.read(cx).apps_table.clone());
        cx.update(|cx| {
            cx.observe(&table_ent, move |_, _| {
                cnt.set(cnt.get() + 1);
            })
        })
    };

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);

        // Verify Theme.font_family and Theme.font_size are properly configured and scale with UiScale
        let expected_family = resolve_ui_font_family(cx);
        assert!(!expected_family.is_empty());
        assert_eq!(cx.theme().font_family, expected_family);
        assert_eq!(cx.theme().font_size, px(17.6));

        window.click(("nav-tab", NavTab::Settings as usize), cx);
        window.render_frame(cx);
        window.click("pref-ui-scale-inc", cx);
        window.click("pref-ui-scale-inc", cx);
        window.render_frame(cx);
        assert_eq!(
            cx.theme().font_size,
            px(UiScale::new(110).rem_px()),
            "Changing UiScale must update Theme.font_size so WindowState::prepare preserves it"
        );

        #[cfg(windows)]
        {
            let verbatim_notepad = r"\\?\C:\Windows\System32\notepad.exe";
            if std::path::Path::new(r"C:\Windows\System32\notepad.exe").exists() {
                app.update(cx, |this, cx| {
                    if let Some(first) = this.vm.data.apps.first_mut() {
                        first.app.exe_path = Some(verbatim_notepad.to_string());
                    }
                    this.sync_apps_table(cx);
                    cx.notify();
                });
                window.click(("nav-tab", NavTab::Apps as usize), cx);
                window.render_frame(cx);
                table_notify_count.set(0);
            }
        }
    })
    .unwrap();

    // Let background executor complete real Shell32 extraction & pump_icon_loads notification
    #[cfg(windows)]
    if std::path::Path::new(r"C:\Windows\System32\notepad.exe").exists() {
        for _ in 0..20 {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(25));
            let loaded = cx.update(|cx| {
                let cache = app.read(cx).icon_cache.clone();
                let res = cache
                    .borrow_mut()
                    .lookup_for_render(r"\\?\C:\Windows\System32\notepad.exe");
                matches!(res, IconLookup::Hit(Some(_)))
            });
            if loaded {
                break;
            }
        }
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let cache = app.read(cx).icon_cache.clone();
            let lookup = cache
                .borrow_mut()
                .lookup_for_render(r"\\?\C:\Windows\System32\notepad.exe");
            assert!(
                matches!(lookup, IconLookup::Hit(Some(_))),
                "Verbatim \\\\?\\ EXE path must decode a real Windows icon image (not placeholder)"
            );
            assert!(
                table_notify_count.get() >= 1,
                "pump_icon_loads must notify apps_table entity when async icon finishes"
            );
        })
        .unwrap();
    }
}

#[gpui_kit::test]
fn all_tabs_dialogs_and_small_window_large_font(cx: &mut TestAppContext) {
    use gpui_kit::component::ActiveTheme as _;
    use netfacet_app::theme::UiScale;

    cx.update(gpui_kit::init);
    let mut app_cell = None;
    let handle = cx.open_window(size(px(960.), px(640.)), |window, cx: &mut Context<Root>| {
        let view = cx.new(|cx| {
            let mut prefs = Preferences::default();
            prefs.set_ui_scale(UiScale::new(115));
            NetFacetApp::with_preferences_and_mode(
                prefs,
                netfacet_app::state::BackendMode::DemoMock,
                false,
                window,
                cx,
            )
        });
        app_cell = Some(view.clone());
        Root::new(view, window, cx)
    });
    let app = app_cell.unwrap();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(cx.theme().font_size, px(UiScale::new(115).rem_px()));
        assert_eq!(window.rem_size(), px(UiScale::new(115).rem_px()));

        // Toggle Overview Edit Mode at 960x640
        window.click("ov-edit-layout", cx);
        window.render_frame(cx);
        assert!(window.try_find("ov-edit-banner").is_some());
        window.click("ov-edit-layout", cx);
        window.render_frame(cx);

        // Sweep all 9 navigation tabs cleanly
        for tab in [
            NavTab::Overview,
            NavTab::Apps,
            NavTab::Connections,
            NavTab::History,
            NavTab::Devices,
            NavTab::Firewall,
            NavTab::Notifications,
            NavTab::Settings,
            NavTab::About,
        ] {
            window.click(("nav-tab", tab as usize), cx);
            window.render_frame(cx);
            assert_eq!(app.read(cx).vm.view.active_tab, tab);
        }

        // Open Firewall Rule Editor dialog at 960x640 + FontScale::Large
        window.click(("nav-tab", NavTab::Firewall as usize), cx);
        window.render_frame(cx);
        window.click("fw-new-rule", cx);
        window.render_frame(cx);
        assert!(window.try_find("fw-dlg-name").is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn dialogs_render_centered_inside_owner_viewport(cx: &mut TestAppContext) {
    let (handle, _app) = open_netfacet(cx);

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::Firewall as usize), cx);
        window.render_frame(cx);
        window.click("fw-delete-all", cx);
        window.render_frame(cx);

        let ok_bounds = window.find("confirm-dlg-ok").bounds();
        let ok_y = f32::from(ok_bounds.center().y);
        let ok_x = f32::from(ok_bounds.center().x);
        // In a 1280x820 viewport, a centered dialog places its footer button well below the top
        // quarter (default non-centered dialog pinned the whole box to y=82px, footer ~210px).
        assert!(
            ok_y > 320.0 && ok_y < 620.0,
            "Confirmation dialog must be vertically centered in 820px viewport (confirm button y={ok_y})"
        );
        assert!(
            ok_x > 300.0 && ok_x < 980.0,
            "Confirmation dialog must stay horizontally centered inside 1280px viewport (x={ok_x})"
        );
        window.press("escape", cx);
        window.render_frame(cx);
    })
    .unwrap();
}

#[gpui_kit::test]
fn tab_switch_layout_stability_zero_frame_jump(cx: &mut TestAppContext) {
    use netfacet_app::{
        pipe_client::{PipeEvent},
    };
    use netfacet_protocol::{Hello, PROTOCOL_VERSION, Permissions};

    let (handle, app, drivers) = open_live(cx);

    drivers.borrow()[0].push_event(PipeEvent::Connected(Hello {
        protocol_version: PROTOCOL_VERSION,
        service_version: "0.1.1".into(),
        service_epoch: "epoch-stable".into(),
        now_ms: 1_765_368_000_000,
        history_time_zone: "China Standard Time".into(),
        permissions: Permissions {
            read: true,
            manage_machine: true,
        },
        components: vec![],
        max_frame_bytes: 4 * 1024 * 1024,
    }));
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);

        // 1. Switch to Apps while loading -> Frame 1 bounds & column widths must match Frame 2!
        window.click(("nav-tab", NavTab::Apps as usize), cx);
        window.render_frame(cx);
        let apps_b1 = window.try_find("apps-table-wrap").expect("apps table wrap").bounds();
        let apps_cols_1: Vec<f32> = app
            .read(cx)
            .apps_table
            .read(cx)
            .delegate()
            .visible_columns
            .iter()
            .map(|(_, w)| *w)
            .collect();
        window.render_frame(cx);
        let apps_b2 = window.try_find("apps-table-wrap").expect("apps table wrap").bounds();
        let apps_cols_2: Vec<f32> = app
            .read(cx)
            .apps_table
            .read(cx)
            .delegate()
            .visible_columns
            .iter()
            .map(|(_, w)| *w)
            .collect();
        assert!(
            (f32::from(apps_b1.origin.y) - f32::from(apps_b2.origin.y)).abs() <= 1.0,
            "Apps table Y origin must not jump between Frame 1 and Frame 2"
        );
        assert_eq!(
            apps_cols_1, apps_cols_2,
            "Apps initial column widths must be pre-seeded on Frame 1 without Frame 2 snap"
        );

        // 2. Switch to Connections while loading -> Frame 1 bounds & columns match Frame 2!
        window.click(("nav-tab", NavTab::Connections as usize), cx);
        window.render_frame(cx);
        let conn_b1 = window
            .try_find("conn-realtime-table-wrap")
            .expect("conn table wrap")
            .bounds();
        let conn_cols_1 = app.read(cx).conn_active_table.read(cx).delegate().col_widths();
        window.render_frame(cx);
        let conn_b2 = window
            .try_find("conn-realtime-table-wrap")
            .expect("conn table wrap")
            .bounds();
        let conn_cols_2 = app.read(cx).conn_active_table.read(cx).delegate().col_widths();
        assert!(
            (f32::from(conn_b1.origin.y) - f32::from(conn_b2.origin.y)).abs() <= 1.0,
            "Connections table Y origin must not jump between Frame 1 and Frame 2"
        );
        assert_eq!(conn_cols_1, conn_cols_2);

        // 3. Switch to Firewall / Devices / Notifications while loading -> zero transient loading notice strip!
        for (tab, notice_id) in [
            (NavTab::Firewall, "fw-status-notice"),
            (NavTab::Devices, "dev-status-notice"),
            (NavTab::Notifications, "notif-status-notice"),
        ] {
            window.click(("nav-tab", tab as usize), cx);
            window.render_frame(cx);
            assert!(
                window.try_find(notice_id).is_none(),
                "Tab {tab:?} must NOT inject a transient loading notice strip that shifts page layout"
            );
        }
    })
    .unwrap();
}

#[gpui_kit::test]
fn quota_button_only_jump_and_quick_return_restores_full_context(
    cx: &mut TestAppContext,
) {
    use netfacet_app::state::PeriodPreset;
    use netfacet_view_logic::detail_state::DetailTarget;

    cx.update(gpui_kit::init);
    let mut content = None;
    let handle = cx.open_window(size(px(1280.), px(640.)), |window, cx: &mut Context<Root>| {
        let view = cx.new(|cx| NetFacetApp::with_preferences(Preferences::default(), window, cx));
        content = Some(view.clone());
        Root::new(view, window, cx)
    });
    let app = content.unwrap();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("quick-return-pill").is_none(),
            "quick-return pill must NOT appear before a quick jump"
        );

        // Set distinctive Overview context: Last7Days period, scroll offset, Detail panel open
        app.update(cx, |this, cx| {
            this.vm.query.overview_period =
                netfacet_app::state::DateSelection::Preset(PeriodPreset::Last7Days);
            this.vm.view.detail.open_explicit(
                DetailTarget::App { app_id: 1 },
                netfacet_view_logic::detail_state::DetailSourceContext {
                    period_label: "近 7 天".into(),
                    from_unix: 0,
                    to_unix: 1000,
                    network_label: "全部可用网络".into(),
                },
            );
            cx.notify();
        });
        window.render_frame(cx);
        let max_y = app.read(cx).overview_scroll.max_offset().y;
        let saved_scroll_y = -(max_y.min(px(50.)));
        app.read(cx)
            .overview_scroll
            .set_offset(point(px(0.), saved_scroll_y));
        window.render_frame(cx);

        // Clicking quota card body (not the button) MUST NOT navigate
        window.click("ov-quota-card", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.view.active_tab, NavTab::Overview);
        assert!(window.try_find("quick-return-pill").is_none());

        // Clicking explicit quota button navigates to Settings -> notifications and shows temporary pill
        window.click("ov-quota-action-btn", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.view.active_tab, NavTab::Settings);
        assert_eq!(app.read(cx).vm.view.settings_active_section, "notifications");
        assert!(window.try_find("quick-return-pill").is_some());

        // Clicking quick-return pill restores Overview, Last7Days filter, Detail panel, scroll offset, and clears pill
        window.click("quick-return-btn", cx);
        window.render_frame(cx);
        let state = app.read(cx);
        assert_eq!(state.vm.view.active_tab, NavTab::Overview);
        assert_eq!(
            state.vm.query.overview_period,
            netfacet_app::state::DateSelection::Preset(PeriodPreset::Last7Days)
        );
        assert!(state.vm.view.detail.open);
        assert_eq!(
            state.vm.view.detail.target,
            Some(DetailTarget::App { app_id: 1 })
        );
        assert!((f32::from(state.overview_scroll.offset().y) - f32::from(saved_scroll_y)).abs() <= 2.0);
        assert!(window.try_find("quick-return-pill").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn lightweight_copy_entries_and_narrow_window_overlay_drawer(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let mut content = None;
    let handle = cx.open_window(size(px(960.), px(600.)), |window, cx: &mut Context<Root>| {
        let view = cx.new(|cx| NetFacetApp::with_preferences(Preferences::default(), window, cx));
        content = Some(view.clone());
        Root::new(view, window, cx)
    });
    let app = content.unwrap();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        // Open Detail panel at narrow 960x600 -> must render as overlay drawer (never crush Overview)
        app.read(cx).overview_scroll.set_offset(point(px(0.), -px(170.)));
        window.render_frame(cx);
        window.double_click(("ov-rank", 1_u64), cx);
        window.render_frame(cx);
        assert!(window.try_find("detail-panel").is_some());
        assert!(
            window.try_find("detail-overlay-backdrop").is_some(),
            "narrow 960x600 window must render Detail panel as overlay drawer"
        );

        // Copy name & stats buttons write clean text to clipboard and show toast feedback
        window.click("detail-copy-name", cx);
        window.render_frame(cx);
        let copied_name = cx.read_from_clipboard().and_then(|c| c.text());
        assert!(
            copied_name.as_deref().is_some_and(|s| !s.is_empty()),
            "detail-copy-name must write app name to clipboard"
        );

        window.click("detail-copy-stats", cx);
        window.render_frame(cx);
        let copied_stats = cx.read_from_clipboard().and_then(|c| c.text());
        assert!(
            copied_stats.as_deref().is_some_and(|s| s.contains("下载")),
            "detail-copy-stats must write formatted traffic stats to clipboard"
        );

        // Esc closes overlay drawer cleanly
        let focus = app.read(cx).focus.clone();
        focus.focus(window, cx);
        window.dispatch_keystroke(gpui_kit::Keystroke::parse("escape").unwrap(), cx);
        window.render_frame(cx);
        assert!(window.try_find("detail-panel").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
#[cfg(windows)]
fn quick_return_preserves_waveform_pause_brush_and_rebinds_detail_hosts(
    cx: &mut TestAppContext,
) {
    use netfacet_app::{
        pipe_client::{PipeCommand, PipeEvent},
    };
    use netfacet_protocol::{
        Amount, AppIdentity, AppKind, AppRow, Availability, Bytes, EffectiveRule, Hello, HostRow,
        MAX_FRAME_BYTES, NameEvidence, PROTOCOL_VERSION, Page, Permissions, RuleFlags,
    };
    use netfacet_view_logic::{
        detail_state::DetailSourceContext,
        live_chart::{LiveBrushSelection, LiveInteractionMode},
    };

    let (handle, app, drivers) = open_live(cx);

    let t_now = jiff::tz::TimeZone::UTC
        .to_timestamp(jiff::civil::date(2026, 12, 11).at(4, 0, 0, 0))
        .unwrap()
        .as_millisecond();
    drivers.borrow()[0].push_event(PipeEvent::Connected(Hello {
        protocol_version: PROTOCOL_VERSION,
        service_version: "0.1.3".into(),
        service_epoch: "epoch-p25".into(),
        now_ms: t_now,
        history_time_zone: "China Standard Time".into(),
        permissions: Permissions {
            read: true,
            manage_machine: false,
        },
        components: vec![],
        max_frame_bytes: MAX_FRAME_BYTES,
    }));
    cx.run_until_parked();

    let mk_app = |id: i64, name: &str| AppRow {
        key: netfacet_protocol::RowKey::App(id),
        app: AppIdentity {
            id,
            kind: AppKind::Desktop,
            display_name: name.into(),
            exe_path: Some(format!(r"C:\Apps\{name}.exe")),
            msix_key: None,
        },
        rule: EffectiveRule {
            rule_id: None,
            revision: 1,
            flags: RuleFlags::default(),
        },
        running_processes: 1,
        connections: 1,
        active_last_five_seconds: true,
        rate: None,
        rate_state: Availability::NoData,
        total: Amount {
            bytes: Bytes {
                rx: 5_000_000,
                tx: 500_000,
            },
            availability: Availability::Complete,
            quality_flags: 0,
        },
        total_share: None,
        rank_share: None,
    };
    let mk_host = |app_id: i64, host: &str| HostRow {
        app_id: Some(app_id),
        host: host.into(),
        evidence: NameEvidence::Dns,
        remote_ips: vec!["1.2.3.4".into()],
        total: Amount {
            bytes: Bytes {
                rx: 1_000_000,
                tx: 100_000,
            },
            availability: Availability::Complete,
            quality_flags: 0,
        },
        first_seen_ms: t_now - 60_000,
        last_seen_ms: t_now,
    };

    // Seed App 1 & App 2 plus paused waveform context with brush selection, then open Detail for App 1.
    let saved_anchor = t_now - 42_000;
    let saved_brush = LiveBrushSelection::normalized(saved_anchor - 20_000, saved_anchor - 5_000);
    let saved_ctx = DetailSourceContext {
        period_label: "今日".into(),
        from_unix: t_now - 3_600_000,
        to_unix: t_now,
        network_label: "概览当前口径".into(),
    };

    let init_apps_seq = drivers.borrow()[0]
        .drain_commands()
        .into_iter()
        .rev()
        .find_map(|c| match c {
            PipeCommand::FetchApps { query_seq, .. } => Some(query_seq),
            _ => None,
        })
        .expect("initial connect must fetch Apps");
    drivers.borrow()[0].push_event(PipeEvent::AppsLoaded {
        query_seq: init_apps_seq,
        result: Ok(Page {
            snapshot_id: "apps-p25".into(),
            as_of_ms: t_now,
            rows: vec![mk_app(1, "AppAlpha"), mk_app(2, "AppBeta")],
            next_cursor: None,
        }),
    });
    cx.run_until_parked();

    cx.update(|cx| {
        app.update(cx, |this, cx| {
            this.vm.view.live_chart.set_window_secs(60);
            this.vm.view.live_chart.enter_manual_pause_at(saved_anchor);
            this.vm.view.live_chart.brush = Some(saved_brush);
            this.vm.view.live_chart.interaction_mode = LiveInteractionMode::Pan;
            this.vm
                .view
                .detail
                .open_explicit(DetailTarget::App { app_id: 1 }, saved_ctx.clone());
            this.sync_live_waveform_panels(cx);
        });
    });

    // Trigger App 1 hosts request via click on Overview ranking or explicit detail open -> quick-jump!
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        // Click quota action button on Overview -> jumps to Settings with quick-return pill
        window.click("ov-quota-action-btn", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.view.active_tab, NavTab::Settings);
        assert!(window.try_find("quick-return-pill").is_some());
    })
    .unwrap();

    // While away from Overview, inspect App 2's detail (loads App 2 hosts & leaves a second in-flight query!).
    let _ = drivers.borrow()[0].drain_commands();
    cx.update(|cx| {
        app.update(cx, |this, cx| {
            this.vm
                .view
                .detail
                .open_explicit(DetailTarget::App { app_id: 2 }, saved_ctx.clone());
            // Use Overview/Apps detail hosts request path via open detail sync
            this.vm.view.active_tab = NavTab::Apps;
            this.vm.query.apps_period = this.vm.query.overview_period;
            cx.notify();
        });
    });
    // Open App 2 detail via double-click/request path so App 2 hosts load into detail_hosts
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        // Directly open detail on App 2 via Apps double-click / context action
        app.update(cx, |this, cx| {
            this.vm.view.apps_selection.clear();
            this.vm.view.apps_context_target = Some(LogicRowKey::App(2));
            cx.notify();
        });
        window.dispatch_action(
            Box::new(netfacet_app::views::apps_page::CtxViewDetails),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();

    let seq_app2_first = drivers.borrow()[0]
        .drain_commands()
        .into_iter()
        .rev()
        .find_map(|c| match c {
            PipeCommand::FetchHosts {
                query_seq,
                for_detail: true,
                query,
            } if query.traffic.app_ids == vec![2] => Some(query_seq),
            _ => None,
        })
        .expect("opening App 2 detail must fetch App 2 hosts");

    // Deliver App 2 hosts so `detail_hosts` is populated with App 2's host!
    drivers.borrow()[0].push_event(PipeEvent::HostsLoaded {
        query_seq: seq_app2_first,
        for_detail: true,
        result: Ok(Page {
            snapshot_id: "h-app2".into(),
            as_of_ms: t_now,
            rows: vec![mk_host(2, "beta-only.example.com")],
            next_cursor: None,
        }),
    });
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .find("detail-hosts-list")
                .label()
                .unwrap_or("")
                .contains("beta-only.example.com")
        );
    })
    .unwrap();

    // Start a second in-flight App 2 hosts request right before clicking Quick-Return!
    cx.update_window(handle.into(), |_, window, cx| {
        window.dispatch_action(
            Box::new(netfacet_app::views::apps_page::CtxViewDetails),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    let seq_app2_inflight = drivers.borrow()[0]
        .drain_commands()
        .into_iter()
        .rev()
        .find_map(|c| match c {
            PipeCommand::FetchHosts {
                query_seq,
                for_detail: true,
                query,
            } if query.traffic.app_ids == vec![2] => Some(query_seq),
            _ => None,
        })
        .expect("second App 2 detail hosts query must be dispatched");

    // Click Quick-Return back to Overview!
    cx.update_window(handle.into(), |_, window, cx| {
        window.click("quick-return-btn", cx);
        window.render_frame(cx);

        let st = app.read(cx);
        // 1. Waveform pause anchor, brush selection, window, and interaction mode MUST be restored intact!
        assert_eq!(st.vm.view.active_tab, NavTab::Overview);
        assert_eq!(st.vm.view.live_chart.mode, LiveMode::ManualPaused);
        assert_eq!(st.vm.view.live_chart.anchor_end_ms, Some(saved_anchor));
        assert_eq!(st.vm.view.live_chart.brush, Some(saved_brush));
        assert_eq!(st.vm.view.live_chart.temp_window_secs, 60);
        assert_eq!(
            st.vm.view.live_chart.interaction_mode,
            LiveInteractionMode::Pan
        );
        let panel_vs = st.live_waveform_panel.read(cx).view_state();
        assert_eq!(panel_vs.mode, LiveMode::ManualPaused);
        assert_eq!(panel_vs.anchor_end_ms, Some(saved_anchor));
        assert_eq!(panel_vs.brush, Some(saved_brush));

        // 2. Detail target restored to App 1 AND App 2's host MUST NOT be rendered!
        assert_eq!(st.vm.view.detail.target, Some(DetailTarget::App { app_id: 1 }));
        let hosts_desc = window
            .find("detail-hosts-list")
            .label()
            .unwrap_or("")
            .to_string();
        assert!(
            !hosts_desc.contains("beta-only.example.com"),
            "restored App 1 detail must NEVER show App 2's cached hosts ({hosts_desc})"
        );
        assert!(hosts_desc.contains("app_id=1"));
    })
    .unwrap();

    // Must have dispatched a fresh FetchHosts for App 1!
    let seq_app1_rebound = drivers.borrow()[0]
        .drain_commands()
        .into_iter()
        .rev()
        .find_map(|c| match c {
            PipeCommand::FetchHosts {
                query_seq,
                for_detail: true,
                query,
            } if query.traffic.app_ids == vec![1] => Some(query_seq),
            _ => None,
        })
        .expect("quick-return must re-query detail hosts for restored App 1");

    // Late async reply for App 2 MUST be dropped!
    drivers.borrow()[0].push_event(PipeEvent::HostsLoaded {
        query_seq: seq_app2_inflight,
        for_detail: true,
        result: Ok(Page {
            snapshot_id: "h-app2-late".into(),
            as_of_ms: t_now,
            rows: vec![mk_host(2, "beta-late-poison.example.com")],
            next_cursor: None,
        }),
    });
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let hosts_desc = window
            .find("detail-hosts-list")
            .label()
            .unwrap_or("")
            .to_string();
        assert!(
            !hosts_desc.contains("beta-late-poison.example.com"),
            "late App 2 async reply must NEVER poison restored App 1 detail hosts"
        );
    })
    .unwrap();

    // Valid reply for App 1 arrives -> displayed cleanly under App 1!
    drivers.borrow()[0].push_event(PipeEvent::HostsLoaded {
        query_seq: seq_app1_rebound,
        for_detail: true,
        result: Ok(Page {
            snapshot_id: "h-app1".into(),
            as_of_ms: t_now,
            rows: vec![mk_host(1, "alpha-authentic.example.com")],
            next_cursor: None,
        }),
    });
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let hosts_desc = window
            .find("detail-hosts-list")
            .label()
            .unwrap_or("")
            .to_string();
        assert!(
            hosts_desc.contains("alpha-authentic.example.com"),
            "authentic App 1 hosts must render after quick-return re-query ({hosts_desc})"
        );
    })
    .unwrap();
}
