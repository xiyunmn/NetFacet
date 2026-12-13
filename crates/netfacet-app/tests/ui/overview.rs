use super::*;

#[gpui_kit::test]
fn shared_date_range_dst_no_freeze_sort_and_realtime_honesty(cx: &mut TestAppContext) {
    use netfacet_app::{
        pipe_client::{PipeCommand, PipeEvent},
        state::{DateSelection},
    };
    use netfacet_protocol::{Hello, PROTOCOL_VERSION, Permissions};

    let (handle, app, drivers) = open_live(cx);

    // 1. Connect with Eastern Standard Time (has 23h spring-forward DST on 2026-03-08!)
    drivers.borrow()[0].push_event(PipeEvent::Connected(Hello {
        protocol_version: PROTOCOL_VERSION,
        service_version: "0.1.0".into(),
        service_epoch: "epoch-dst".into(),
        now_ms: 1_773_000_000_000, // 2026-03-08 UTC
        history_time_zone: "Eastern Standard Time".into(),
        permissions: Permissions {
            read: true,
            manage_machine: false,
        },
        components: vec![],
        max_frame_bytes: 4 * 1024 * 1024,
    }));
    cx.run_until_parked();
    let _ = drivers.borrow()[0].drain_commands();

    cx.update_window(handle.into(), |_, window, cx| {
        use gpui_kit::component::calendar::Date as KitDate;
        use jiff::civil;

        // Manual date inputs MUST be removed on every page; Calendar-only free range picker is active.
        assert!(window.try_find("ov-period-manual-date-btn").is_none());
        assert!(window.try_find("ov-period-calendar-btn").is_some());

        // Open Overview Calendar Popover -> partial range (start only) disables Apply & never auto-commits
        window.click("ov-period-calendar-btn", cx);
        window.render_frame(cx);
        let ov_cal = app.read(cx).overview_calendar.clone();
        ov_cal.update(cx, |cal, cx| {
            cal.set_date(KitDate::Range(Some(civil::date(2026, 3, 8)), None), window, cx);
        });
        window.render_frame(cx);
        assert_eq!(
            window.find("ov-period-calendar-status").label(),
            Some("请选择结束日期"),
            "Partial calendar selection must explicitly show end-date picking stage"
        );
        window.click("ov-period-calendar-apply", cx);
        window.render_frame(cx);
        assert_ne!(
            app.read(cx).vm.query.overview_period,
            DateSelection::custom(20260308, 20260308),
            "Incomplete range MUST NOT commit when Apply is disabled"
        );

        // Complete range (2026-03-08 .. 2026-03-08 DST spring-forward = exact 23h!) + click Apply
        ov_cal.update(cx, |cal, cx| {
            cal.set_date(
                KitDate::Range(Some(civil::date(2026, 3, 8)), Some(civil::date(2026, 3, 8))),
                window,
                cx,
            );
        });
        window.render_frame(cx);
        assert_eq!(window.find("ov-period-calendar-status").label(), Some("已选 1 天"));
        window.click("ov-period-calendar-apply", cx);
        window.render_frame(cx);

        assert_eq!(
            app.read(cx).vm.query.overview_period,
            DateSelection::custom(20260308, 20260308)
        );
        let cmds = drivers.borrow()[0].drain_commands();
        let ov_trend = cmds
            .iter()
            .find_map(|c| match c {
                PipeCommand::FetchHistoryBundle {
                    for_overview: true,
                    trend,
                    ..
                } => Some(trend.clone()),
                _ => None,
            })
            .expect("Overview custom date apply must trigger FetchHistoryBundle");
        assert_eq!(
            ov_trend.range.end_ms - ov_trend.range.start_ms,
            23 * 3_600_000,
            "US Eastern DST spring-forward day 2026-03-08 must be exactly 23 hours"
        );

        // Jump from Overview to History -> carries exact custom date range!
        window.click("ov-to-hist", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.view.active_tab, NavTab::History);
        assert_eq!(app.read(cx).vm.query.history_from_day, 20260308);
        assert_eq!(app.read(cx).vm.query.history_to_day, 20260308);
        assert!(window.try_find("hist-date-manual-date-btn").is_none());
        let _ = drivers.borrow()[0].drain_commands();

        // Switch to Apps page -> verify NO apps-freeze-btn / NO manual date input & calendar range updates AppsQuery.totals_range
        window.click(("nav-tab", NavTab::Apps as usize), cx);
        window.render_frame(cx);
        assert!(
            window.try_find("apps-freeze-btn").is_none(),
            "Apps page must NOT contain freeze-sort button"
        );
        assert!(window.try_find("apps-period-manual-date-btn").is_none());
        let _ = drivers.borrow()[0].drain_commands();

        window.click("apps-period-calendar-btn", cx);
        window.render_frame(cx);
        let apps_cal = app.read(cx).apps_calendar.clone();
        apps_cal.update(cx, |cal, cx| {
            cal.set_date(
                KitDate::Range(Some(civil::date(2026, 3, 8)), Some(civil::date(2026, 3, 8))),
                window,
                cx,
            );
        });
        window.render_frame(cx);
        window.click("apps-period-calendar-apply", cx);
        window.render_frame(cx);

        let cmds = drivers.borrow()[0].drain_commands();
        let apps_q = cmds
            .iter()
            .find_map(|c| match c {
                PipeCommand::FetchApps { query, .. } => Some(query.clone()),
                _ => None,
            })
            .expect("Apps custom date apply must send FetchApps with totals_range");
        assert_eq!(
            apps_q.totals_range.end_ms - apps_q.totals_range.start_ms,
            23 * 3_600_000,
            "AppsQuery.totals_range must respect DST 23h boundary"
        );

        // Switch to Connections -> Unified Real-Time Connections MUST NOT have date range picker;
        // Historical Hosts MUST have shared calendar range picker dispatching HostsQuery.range!
        window.click(("nav-tab", NavTab::Connections as usize), cx);
        window.render_frame(cx);
        assert!(
            window.try_find("hosts-period-calendar-btn").is_none(),
            "Real-time Connections must NOT fabricate historical date range controls"
        );

        window.click("conn-hosts", cx);
        window.render_frame(cx);
        let _ = drivers.borrow()[0].drain_commands();
        assert!(window.try_find("hosts-period-manual-date-btn").is_none());
        assert!(
            window.try_find("hosts-period-calendar-btn").is_some(),
            "Historical Hosts must show shared calendar range selector"
        );

        window.click("hosts-period-calendar-btn", cx);
        window.render_frame(cx);
        let hosts_cal = app.read(cx).hosts_calendar.clone();
        hosts_cal.update(cx, |cal, cx| {
            cal.set_date(
                KitDate::Range(Some(civil::date(2026, 3, 8)), Some(civil::date(2026, 3, 8))),
                window,
                cx,
            );
        });
        window.render_frame(cx);
        window.click("hosts-period-calendar-apply", cx);
        window.render_frame(cx);

        let cmds = drivers.borrow()[0].drain_commands();
        let hosts_q = cmds
            .iter()
            .find_map(|c| match c {
                PipeCommand::FetchHosts { query, .. } => Some(query.clone()),
                _ => None,
            })
            .expect("Historical Hosts custom date apply must send FetchHosts with range");
        assert_eq!(
            hosts_q.range.end_ms - hosts_q.range.start_ms,
            23 * 3_600_000,
            "HostsQuery.range must respect DST 23h boundary"
        );
    })
    .unwrap();

    // 2. Unknown service timezone must NEVER guess/fallback to local offset; must surface explicit error!
    drivers.borrow()[0].push_event(PipeEvent::Connected(Hello {
        protocol_version: PROTOCOL_VERSION,
        service_version: "0.1.0".into(),
        service_epoch: "epoch-bad-tz".into(),
        now_ms: 1_773_000_000_000,
        history_time_zone: "Mars/Olympus_Mons_Invalid_TZ".into(),
        permissions: Permissions {
            read: true,
            manage_machine: false,
        },
        components: vec![],
        max_frame_bytes: 4 * 1024 * 1024,
    }));
    cx.run_until_parked();
    let _ = drivers.borrow()[0].drain_commands();
    cx.update(|cx| {
        let vm = &app.read(cx).vm;
        assert!(vm.data.history_timezone.is_none());
        assert!(vm.data.apps_error.is_some());
        assert!(vm.data.overview_error.is_some());
        assert!(vm.data.hosts_error.is_some());
    });
}

#[gpui_kit::test]
fn freshness_unknown_pie_tz_and_custom_preset(cx: &mut TestAppContext) {
    use std::{cell::RefCell, rc::Rc};
    use gpui_kit::component::calendar::Date as KitDate;
    use jiff::civil;
    use netfacet_app::{
        pipe_client::{HistoryPartKind, PipeClientHandle, PipeCommand, PipeEvent},
        state::{BackendMode, DateSelection, PeriodPreset},
        views::{
            other_pages::build_overview_app_breakdown,
            ui_kit::active_preset_for_selection,
        },
    };
    use netfacet_protocol::{
        Amount, Availability, Bytes, Grain, GroupKey, Hello, HistoryResult, HistoryRow,
        HistorySummary, PROTOCOL_VERSION, Page, Permissions, TimeRange,
    };
    use netfacet_view_logic::overview_pie::{
        OverviewAppSlice, OverviewPieState, donut_slice_visual_arc, hit_test_donut_slice,
    };

    // Tiny 0.1% slice visual arc stays strictly inside [start_angle_rad, end_angle_rad] and hit-tests cleanly
    let tiny_span = std::f64::consts::TAU * 0.001;
    let tiny_slices = vec![
        OverviewAppSlice {
            app_id: Some(1),
            name: "Big".into(),
            exe_path: None,
            rx_bytes: 999_000,
            tx_bytes: 0,
            total_bytes: 999_000,
            share: 0.999,
            color_index: 0,
            is_other: false,
            is_unknown: false,
            start_angle_rad: 0.0,
            end_angle_rad: std::f64::consts::TAU - tiny_span,
        },
        OverviewAppSlice {
            app_id: Some(2),
            name: "Tiny".into(),
            exe_path: None,
            rx_bytes: 1_000,
            tx_bytes: 0,
            total_bytes: 1_000,
            share: 0.001,
            color_index: 1,
            is_other: false,
            is_unknown: false,
            start_angle_rad: std::f64::consts::TAU - tiny_span,
            end_angle_rad: std::f64::consts::TAU,
        },
    ];
    let (v_start, v_end) = donut_slice_visual_arc(&tiny_slices[1], tiny_slices.len());
    assert!(
        v_start >= tiny_slices[1].start_angle_rad
            && v_end <= tiny_slices[1].end_angle_rad
            && v_end > v_start
    );
    let mid_ang = (v_start + v_end) * 0.5;
    let r = 60.0_f64;
    // Clockwise from 12 o'clock: x = r * sin(a), y = -r * cos(a)
    let dx = (r * mid_ang.sin()) as f32;
    let dy = (-r * mid_ang.cos()) as f32;
    assert_eq!(hit_test_donut_slice(&tiny_slices, dx, dy, 40.0, 80.0), Some(1));

    cx.update(gpui_kit::init);
    let drivers = Rc::new(RefCell::new(Vec::new()));
    let drivers_cb = drivers.clone();
    let mut app_cell = None;
    let handle = cx.open_window(size(px(1280.), px(820.)), |window, cx: &mut Context<Root>| {
        let view = cx.new(|cx| {
            let mut app = NetFacetApp::with_preferences_and_mode(
                Preferences::default(),
                BackendMode::LiveService,
                false,
                window,
                cx,
            );
            // User already chose a custom Apps range before Hello arrives
            app.vm.query.apps_period = DateSelection::custom(20261201, 20261203);
            app.set_pipe_factory(move |wake| {
                let (pipe, driver) = PipeClientHandle::controllable(wake);
                drivers_cb.borrow_mut().push(driver);
                pipe
            });
            app.start_live_backend(cx);
            app
        });
        app_cell = Some(view.clone());
        Root::new(view, window, cx)
    });
    let app = app_cell.unwrap();

    // 2026-12-10T16:30:00Z -> UTC day is 2026-12-10, China Standard Time (UTC+8) civil day is 2026-12-11!
    let utc_1630_ms = jiff::tz::TimeZone::UTC
        .to_timestamp(civil::date(2026, 12, 10).at(16, 30, 0, 0))
        .unwrap()
        .as_millisecond();
    drivers.borrow()[0].push_event(PipeEvent::Connected(Hello {
        protocol_version: PROTOCOL_VERSION,
        service_version: "0.1.0".into(),
        service_epoch: "epoch-overview".into(),
        now_ms: utc_1630_ms,
        history_time_zone: "China Standard Time".into(),
        permissions: Permissions {
            read: true,
            manage_machine: false,
        },
        components: vec![],
        max_frame_bytes: 4 * 1024 * 1024,
    }));
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        // Service civil day is 2026-12-11: preset Overview calendar & unedited History default sync to it
        assert_eq!(
            app.read(cx).overview_calendar.read(cx).date(),
            KitDate::Range(Some(civil::date(2026, 12, 11)), Some(civil::date(2026, 12, 11))),
            "Overview preset calendar must sync to service civil day after Hello"
        );
        assert_eq!(app.read(cx).vm.query.history_from_day, 20261205);
        assert_eq!(app.read(cx).vm.query.history_to_day, 20261211);
        // Pre-existing user Custom range on Apps MUST be preserved
        assert_eq!(
            app.read(cx).vm.query.apps_period,
            DateSelection::custom(20261201, 20261203),
            "User-submitted custom range must not be overwritten by Hello"
        );

        // Custom range matching exact Last7Days (2026-12-05 .. 2026-12-11) must NEVER highlight Last7Days preset
        let custom_7 = DateSelection::custom(20261205, 20261211);
        assert_eq!(active_preset_for_selection(custom_7, Some(20261211)), None);
        assert_eq!(custom_7.label(Some(20261211)), "2026-12-05 ~ 2026-12-11");
        assert_eq!(
            active_preset_for_selection(DateSelection::Preset(PeriodPreset::Last7Days), Some(20261211)),
            Some(PeriodPreset::Last7Days)
        );
    })
    .unwrap();

    // Helper for building HistoryResult payloads
    let mk_amt = |rx: u64, tx: u64, av: Availability| Amount {
        bytes: Bytes { rx, tx },
        availability: av,
        quality_flags: 0,
    };
    let mk_res = |rx: u64, tx: u64, rows: Vec<HistoryRow>| HistoryResult {
        query_id: "q-overview".into(),
        rule_revision: 1,
        time_zone: "China Standard Time".into(),
        effective_windows: vec![TimeRange {
            start_ms: utc_1630_ms - 3_600_000,
            end_ms: utc_1630_ms,
        }],
        resolved_grain: Grain::Hour,
        summary: HistorySummary {
            net: mk_amt(rx, tx, Availability::Complete),
            captured: mk_amt(rx, tx, Availability::Complete),
            srum: mk_amt(0, 0, Availability::NoData),
            excluded_bytes: Bytes::default(),
            hidden_bytes: Bytes::default(),
            covered_ms: 3_600_000,
            requested_ms: 3_600_000,
        },
        page: Page {
            snapshot_id: "snap-overview".into(),
            as_of_ms: utc_1630_ms,
            rows,
            next_cursor: None,
        },
    };
    let iv = TimeRange {
        start_ms: utc_1630_ms - 3_600_000,
        end_ms: utc_1630_ms,
    };

    // Load Scope::App composition, then switch to Scope::Proxy via real UI popover and deliver ONLY Proxy trend first
    let init_cmds = drivers.borrow()[0].drain_commands();
    let app_seq = init_cmds
        .iter()
        .find_map(|c| match c {
            PipeCommand::FetchHistoryBundle {
                query_seq,
                for_overview: true,
                ..
            } => Some(*query_seq),
            _ => None,
        })
        .expect("initial overview bundle");
    drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
        query_seq: app_seq,
        for_overview: true,
        part: HistoryPartKind::Composition,
        result: Ok(mk_res(
            800,
            200,
            vec![HistoryRow {
                interval: iv,
                local_label: "2026-12-11".into(),
                utc_offset_minutes: 480,
                key: Some(GroupKey::App(10)),
                label: Some("Firefox".into()),
                amount: mk_amt(800, 200, Availability::Complete),
            }],
        )),
    });
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let bd = build_overview_app_breakdown(&app.read(cx).vm);
        assert_eq!(bd.state, OverviewPieState::Ready);
        assert_eq!(bd.slices[0].name, "Firefox");

        // Switch Overview scope App -> Proxy through real Scope Popover
        window.click("ov-scope-btn", cx);
        window.render_frame(cx);
        window.click("ov-sc-proxy", cx);
        window.render_frame(cx);
    })
    .unwrap();

    let proxy_cmds = drivers.borrow()[0].drain_commands();
    let proxy_seq = proxy_cmds
        .iter()
        .find_map(|c| match c {
            PipeCommand::FetchHistoryBundle {
                query_seq,
                for_overview: true,
                ..
            } => Some(*query_seq),
            _ => None,
        })
        .expect("proxy overview bundle");

    // Push ONLY Proxy Trend first (Composition hasn't arrived yet)
    drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
        query_seq: proxy_seq,
        for_overview: true,
        part: HistoryPartKind::Trend,
        result: Ok(mk_res(500, 100, vec![])),
    });
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let bd = build_overview_app_breakdown(&app.read(cx).vm);
        assert!(
            matches!(bd.state, OverviewPieState::Unavailable(_)),
            "Must show loading state rather than rendering stale Scope::App slices under Scope::Proxy (got {:?})",
            bd.state
        );
        assert!(window.try_find("ov-app-pie").is_none());
    })
    .unwrap();

    // Now push matching Scope::Proxy Composition -> renders Proxy data cleanly
    drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
        query_seq: proxy_seq,
        for_overview: true,
        part: HistoryPartKind::Composition,
        result: Ok(mk_res(
            500,
            100,
            vec![HistoryRow {
                interval: iv,
                local_label: "2026-12-11".into(),
                utc_offset_minutes: 480,
                key: Some(GroupKey::App(99)),
                label: Some("Mihomo".into()),
                amount: mk_amt(500, 100, Availability::Complete),
            }],
        )),
    });
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let bd = build_overview_app_breakdown(&app.read(cx).vm);
        assert_eq!(bd.state, OverviewPieState::Ready);
        assert_eq!(bd.slices[0].name, "Mihomo");
    })
    .unwrap();

    // Switch to Scope::Lan -> Unknown-only MUST enter NoData; mixed keeps "未知归属" separate from "其他应用"
    cx.update_window(handle.into(), |_, window, cx| {
        window.click("ov-scope-btn", cx);
        window.render_frame(cx);
        window.click("ov-sc-lan", cx);
        window.render_frame(cx);
    })
    .unwrap();
    let lan_cmds = drivers.borrow()[0].drain_commands();
    let lan_seq = lan_cmds
        .iter()
        .find_map(|c| match c {
            PipeCommand::FetchHistoryBundle {
                query_seq,
                for_overview: true,
                ..
            } => Some(*query_seq),
            _ => None,
        })
        .expect("lan overview bundle");

    // Case A: Unknown-only LAN traffic -> NoData (no attributed apps)
    drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
        query_seq: lan_seq,
        for_overview: true,
        part: HistoryPartKind::Composition,
        result: Ok(mk_res(
            400,
            0,
            vec![HistoryRow {
                interval: iv,
                local_label: "2026-12-11".into(),
                utc_offset_minutes: 480,
                key: Some(GroupKey::Unknown),
                label: Some("未归属".into()),
                amount: mk_amt(400, 0, Availability::Complete),
            }],
        )),
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let bd = build_overview_app_breakdown(&app.read(cx).vm);
        assert_eq!(
            bd.state,
            OverviewPieState::NoData,
            "Unknown-only LAN traffic must enter NoData instead of painting '其他应用 100%'"
        );
    });

    // Case B: Real app + Unknown -> "未知归属" shown as its own slice (`is_unknown: true, is_other: false`)
    drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
        query_seq: lan_seq,
        for_overview: true,
        part: HistoryPartKind::Composition,
        result: Ok(mk_res(
            700,
            300,
            vec![
                HistoryRow {
                    interval: iv,
                    local_label: "2026-12-11".into(),
                    utc_offset_minutes: 480,
                    key: Some(GroupKey::App(1)),
                    label: Some("Chrome".into()),
                    amount: mk_amt(500, 200, Availability::Complete),
                },
                HistoryRow {
                    interval: iv,
                    local_label: "2026-12-11".into(),
                    utc_offset_minutes: 480,
                    key: Some(GroupKey::Unknown),
                    label: Some("未归属".into()),
                    amount: mk_amt(200, 100, Availability::Complete),
                },
            ],
        )),
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let bd = build_overview_app_breakdown(&app.read(cx).vm);
        assert_eq!(bd.state, OverviewPieState::Ready);
        assert_eq!(bd.slices.len(), 2);
        assert_eq!(bd.slices[0].name, "Chrome");
        assert!(!bd.slices[0].is_unknown);
        assert_eq!(bd.slices[1].name, "未知归属");
        assert!(bd.slices[1].is_unknown);
        assert!(!bd.slices[1].is_other);
    });
}

#[gpui_kit::test]
fn overview_editable_grid_persistence_quota_jump_and_top20_pie(
    cx: &mut TestAppContext,
) {
    use gpui_kit::test::TestEventExt as _;
    use netfacet_app::{
        state::{OverviewWidgetId, Preferences},
        theme::{AccentChoice, ThemeMode},
        views::other_pages::build_overview_app_breakdown,
    };
    use netfacet_protocol::{Bytes, RowKey, RuleFlags};

    let (handle, app) = open_netfacet(cx);
    let tmp_dir = make_temp_dir("ov_edit_prefs");
    let prefs_path = tmp_dir.join("prefs.json");

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        // 1. Pie persistent bottom hint box MUST be removed; floating overlay appears on hover
        assert!(window.try_find("ov-pie-hover-hint").is_none());
        assert!(window.try_find("ov-ranking-scroll").is_some());
        assert!(window.try_find("ov-edit-banner").is_none());

        // 2. Monthly quota card: clicking card body MUST NOT jump; ONLY explicit action button jumps to Settings -> notifications
        window.click("ov-quota-card", cx);
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).vm.view.active_tab,
            NavTab::Overview,
            "clicking quota card body must NOT accidentally jump away from Overview"
        );
        window.click("ov-quota-action-btn", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.view.active_tab, NavTab::Settings);
        assert_eq!(app.read(cx).vm.view.settings_active_section, "notifications");
        assert!(
            window.try_find("quick-return-pill").is_some(),
            "quick jump must present temporary quick-return pill"
        );

        // Return to Overview via quick-return pill (and confirm pill clears)
        window.click("quick-return-btn", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.view.active_tab, NavTab::Overview);
        assert!(window.try_find("quick-return-pill").is_none());
        assert!(window.try_find("ov-drag-handle-kpi").is_none());
        assert!(window.try_find("ov-resize-w-live").is_none());
        assert!(window.try_find("ov-resize-h-live").is_none());

        window.click("ov-edit-layout", cx);
        window.render_frame(cx);
        assert!(app.read(cx).vm.view.overview_edit_mode);
        assert!(window.try_find("ov-edit-banner").is_some());
        assert!(window.try_find("ov-reset-layout").is_some());
        // Removed cluttered button bar must NOT exist anymore
        assert!(window.try_find("ov-move-down-kpi").is_none());
        assert!(window.try_find("ov-span-live-6").is_none());
        assert!(window.try_find("ov-h-inc-live").is_none());
        assert!(window.try_find("ov-h-dec-live").is_none());
        // Direct handles must exist
        assert!(window.try_find("ov-drag-handle-kpi").is_some());
        assert!(window.try_find("ov-resize-w-live").is_some());
        assert!(window.try_find("ov-resize-h-live").is_some());
        assert!(window.try_find("ov-resize-corner-live").is_some());

        // 2a. Drag KpiStrip handle over LiveChart -> live preview reorders BEFORE mouse up, commits on release
        // Pull the chart past the snap threshold, then approach its peer from below.
        let edge = window.find("ov-resize-h-live").bounds().center();
        let point_at = |dy| point(edge.x, edge.y + px(dy));
        window.pointer_down(edge, gpui_kit::MouseButton::Left, cx);
        for (dy, snapped) in [(16., false), (5., true), (13., false), (3., true)] {
            window.pointer_move(point_at(dy), Some(gpui_kit::MouseButton::Left), cx);
            window.render_frame(cx);
            let drag = app.read(cx).vm.view.overview_edit_drag.as_ref().unwrap();
            let preview = &drag.preview_layout().widgets;
            assert_eq!(preview[1].height_px == preview[2].height_px, snapped);
        }
        window.pointer_up(point_at(3.), gpui_kit::MouseButton::Left, cx);
        window.render_frame(cx);
        assert!(app.read(cx).vm.prefs.overview_widgets.is_default());
        let kpi_handle = window.find("ov-drag-handle-kpi").bounds().center();
        let live_bounds = window.find("ov-widget-live").bounds();
        let drop_target = live_bounds.center();
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseDown(gpui_kit::MouseDownEvent {
                button: gpui_kit::MouseButton::Left,
                position: kpi_handle,
                modifiers: Modifiers::none(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.render_frame(cx);
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseMove(gpui_kit::MouseMoveEvent {
                position: drop_target,
                pressed_button: Some(gpui_kit::MouseButton::Left),
                modifiers: Modifiers::none(),
            }),
            cx,
        );
        window.render_frame(cx);
        // Live preview MUST already move KpiStrip while prefs are still untouched before release!
        assert_eq!(
            app.read(cx).vm.prefs.overview_widgets.widgets[0].id,
            OverviewWidgetId::KpiStrip
        );
        let preview_widgets = app
            .read(cx)
            .vm
            .view
            .overview_edit_drag
            .as_ref()
            .expect("active reorder drag")
            .preview_layout()
            .widgets
            .clone();
        assert_eq!(
            preview_widgets[1].id,
            OverviewWidgetId::KpiStrip,
            "live preview must reorder KpiStrip immediately during drag"
        );
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseUp(gpui_kit::MouseUpEvent {
                button: gpui_kit::MouseButton::Left,
                position: drop_target,
                modifiers: Modifiers::none(),
                click_count: 1,
            }),
            cx,
        );
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).vm.prefs.overview_widgets.widgets[1].id,
            OverviewWidgetId::KpiStrip
        );

        // 2b. Drag LiveChart right resize handle leftward -> live continuous span preview & commit on release
        let grid_w = f32::from(window.find("ov-charts-layout").bounds().size.width);
        let w_handle = window.find("ov-resize-w-live").bounds().center();
        let delta_two_cols = -(grid_w / 12.0) * 2.0;
        let w_target = point(w_handle.x + px(delta_two_cols), w_handle.y);
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseDown(gpui_kit::MouseDownEvent {
                button: gpui_kit::MouseButton::Left,
                position: w_handle,
                modifiers: Modifiers::none(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.render_frame(cx);
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseMove(gpui_kit::MouseMoveEvent {
                position: w_target,
                pressed_button: Some(gpui_kit::MouseButton::Left),
                modifiers: Modifiers::none(),
            }),
            cx,
        );
        window.render_frame(cx);
        let preview_live_span = app
            .read(cx)
            .vm
            .view
            .overview_edit_drag
            .as_ref()
            .expect("active width resize drag")
            .preview_layout()
            .widgets
            .iter()
            .find(|w| w.id == OverviewWidgetId::LiveChart)
            .unwrap()
            .col_span;
        assert_eq!(
            preview_live_span, 6,
            "dragging right handle by -2/12 must live-preview col_span=6"
        );
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseUp(gpui_kit::MouseUpEvent {
                button: gpui_kit::MouseButton::Left,
                position: w_target,
                modifiers: Modifiers::none(),
                click_count: 1,
            }),
            cx,
        );
        window.render_frame(cx);

        // 2c. Drag LiveChart bottom resize handle downward +40px -> live height preview & commit on release
        let h_handle = window.find("ov-resize-h-live").bounds().center();
        let h_target = point(h_handle.x, h_handle.y + px(40.0));
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseDown(gpui_kit::MouseDownEvent {
                button: gpui_kit::MouseButton::Left,
                position: h_handle,
                modifiers: Modifiers::none(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.render_frame(cx);
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseMove(gpui_kit::MouseMoveEvent {
                position: h_target,
                pressed_button: Some(gpui_kit::MouseButton::Left),
                modifiers: Modifiers::none(),
            }),
            cx,
        );
        window.render_frame(cx);
        let preview_live_h = app
            .read(cx)
            .vm
            .view
            .overview_edit_drag
            .as_ref()
            .expect("active height resize drag")
            .preview_layout()
            .widgets
            .iter()
            .find(|w| w.id == OverviewWidgetId::LiveChart)
            .unwrap()
            .height_px;
        let expected_h = OverviewWidgetId::LiveChart.default_layout().height_px + 40.0;
        assert!(
            (preview_live_h - expected_h).abs() < 0.5,
            "live height preview should be ~{expected_h}px, got {preview_live_h}"
        );
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseUp(gpui_kit::MouseUpEvent {
                button: gpui_kit::MouseButton::Left,
                position: h_target,
                modifiers: Modifiers::none(),
                click_count: 1,
            }),
            cx,
        );
        window.render_frame(cx);

        let widgets = &app.read(cx).vm.prefs.overview_widgets.widgets;
        assert_eq!(widgets[1].id, OverviewWidgetId::KpiStrip);
        let live = widgets
            .iter()
            .find(|w| w.id == OverviewWidgetId::LiveChart)
            .unwrap();
        assert_eq!(live.col_span, 6);
        assert!((live.height_px - expected_h).abs() < 0.5);

        // Save to disk and reload -> order & dimensions survive restart!
        app.read(cx)
            .vm
            .prefs
            .save_to_path(&prefs_path, false)
            .expect("save overview layout prefs");
        let reloaded = Preferences::load_from_path(&prefs_path);
        assert!(reloaded.warning.is_none());
        assert_eq!(
            reloaded.prefs.overview_widgets.widgets[1].id,
            OverviewWidgetId::KpiStrip
        );
        let reloaded_live = reloaded
            .prefs
            .overview_widgets
            .widgets
            .iter()
            .find(|w| w.id == OverviewWidgetId::LiveChart)
            .unwrap();
        assert_eq!(reloaded_live.col_span, 6);
        assert!((reloaded_live.height_px - expected_h).abs() < 0.5);

        // Reset layout restores exact defaults
        window.click("ov-reset-layout", cx);
        window.render_frame(cx);
        assert!(app.read(cx).vm.prefs.overview_widgets.is_default());

        // Exit edit mode -> drag handles & banner disappear
        window.click("ov-edit-layout", cx);
        window.render_frame(cx);
        assert!(!app.read(cx).vm.view.overview_edit_mode);
        assert!(window.try_find("ov-edit-banner").is_none());
    })
    .unwrap();

    // 3. Old prefs.json without `overview_widgets` loads cleanly & preserves existing user fields
    let legacy_path = tmp_dir.join("legacy_prefs.json");
    std::fs::write(
        &legacy_path,
        r#"{
            "theme": "Light",
            "accent": "Teal",
            "apps_table_layout": { "column_widths": { "app": 444.0 } }
        }"#,
    )
    .unwrap();
    let legacy = Preferences::load_from_path(&legacy_path);
    assert!(legacy.warning.is_none());
    assert_eq!(legacy.prefs.theme, ThemeMode::Light);
    assert_eq!(legacy.prefs.accent, AccentChoice::Teal);
    assert_eq!(
        legacy.prefs.apps_table_layout.column_widths.get("app"),
        Some(&444.0)
    );
    assert!(legacy.prefs.overview_widgets.is_default());

    // 4. Top 20 ranking cap + explicit "其他应用" tail preserving full grand total across 25 apps
    cx.update(|cx| {
        app.update(cx, |this, cx| {
            let template = this.vm.data.apps[0].clone();
            this.vm.data.apps = (1_i64..=25)
                .map(|i| {
                    let mut row = template.clone();
                    row.key = RowKey::App(i);
                    row.app.id = i;
                    row.app.display_name = format!("TestApp {i:02}");
                    row.rule.flags = RuleFlags::default();
                    row.total.bytes = Bytes {
                        rx: (30 - i as u64) * 10_000_000,
                        tx: (30 - i as u64) * 2_000_000,
                    };
                    row
                })
                .collect();
            cx.notify();
        });
        let bd = build_overview_app_breakdown(&app.read(cx).vm);
        let named_count = bd.slices.iter().filter(|s| !s.is_other && !s.is_unknown).count();
        assert_eq!(named_count, 20, "Overview must display up to 20 named apps");
        assert_eq!(bd.other_tail_count, 5, "Remaining 5 apps must be explicitly tracked");
        assert!(bd.slices.iter().any(|s| s.is_other && s.total_bytes > 0));
        let sum_slices: u64 = bd.slices.iter().map(|s| s.total_bytes).sum();
        assert_eq!(sum_slices, bd.total_bytes, "Pie total must include all 25 apps");
    });

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[gpui_kit::test]
#[cfg(windows)]
fn overview_midnight_rollover_invalidates_today_not_custom_and_not_per_frame(
    cx: &mut TestAppContext,
) {
    use netfacet_app::{
        pipe_client::{PipeCommand, PipeEvent},
        state::{DateSelection, PeriodPreset},
    };
    use netfacet_protocol::{
        Hello, LiveAccepted, LiveSample as ProtoLiveSample, MAX_FRAME_BYTES, PROTOCOL_VERSION,
        Permissions, TimeRange,
    };

    let make_live_event = |ts_ms: i64, seq: u64| PipeEvent::LiveFrame {
        subscription_id: 1,
        stream_epoch: "ov-midnight".into(),
        sample: ProtoLiveSample {
            seq,
            start_ms: ts_ms - 1_000,
            ts_ms,
            elapsed_ms: 1_000,
            scope_rates: vec![],
            per_app_rates: vec![],
            per_network_rates: vec![],
        },
        scope: Scope::App,
        overlay_proxy: false,
    };

    let (handle, app, drivers) = open_live(cx);

    // 2026-12-10 15:59:50 UTC == 2026-12-10 23:59:50 China Standard Time
    let t_before = jiff::tz::TimeZone::UTC
        .to_timestamp(jiff::civil::date(2026, 12, 10).at(15, 59, 50, 0))
        .unwrap()
        .as_millisecond();
    let sub_query = cx.update(|cx| app.read(cx).build_live_subscribe());
    drivers.borrow()[0].push_event(PipeEvent::Connected(Hello {
        protocol_version: PROTOCOL_VERSION,
        service_version: "0.1.0".into(),
        service_epoch: "ov-midnight".into(),
        now_ms: t_before,
        history_time_zone: "China Standard Time".into(),
        permissions: Permissions {
            read: true,
            manage_machine: false,
        },
        max_frame_bytes: MAX_FRAME_BYTES,
        components: vec![],
    }));
    drivers.borrow()[0].push_event(PipeEvent::LiveAccepted {
        accepted: LiveAccepted {
            subscription_id: 1,
            stream_epoch: "ov-midnight".into(),
            next_seq: 1,
            sample_interval_ms: 1000,
            retained_from_ms: t_before - 60_000,
            rule_revision: 1,
        },
        query: sub_query,
        scope: Scope::App,
        overlay_proxy: false,
    });
    cx.run_until_parked();

    // Drain initial bootstrap overview query
    let init_cmds = drivers.borrow()[0].drain_commands();
    let init_ov_range = init_cmds
        .iter()
        .find_map(|c| match c {
            PipeCommand::FetchHistoryBundle {
                for_overview: true,
                trend,
                ..
            } => Some(trend.range),
            _ => None,
        })
        .expect("initial bootstrap must fetch Overview bundle");

    // 1. Multiple live frames on the SAME CST day (23:59:51..23:59:54) + render frames -> ZERO requeries!
    for i in 1..=4 {
        drivers.borrow()[0].push_event(make_live_event(t_before + i * 1_000, i as u64));
    }
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
    })
    .unwrap();
    let same_day_ov = drivers.borrow()[0]
        .drain_commands()
        .into_iter()
        .filter(|c| matches!(c, PipeCommand::FetchHistoryBundle { for_overview: true, .. }))
        .count();
    assert_eq!(same_day_ov, 0, "same civil day frames must NEVER trigger Overview requery");

    // 2. Cross CST midnight -> 2026-12-11 00:00:02 CST -> MUST trigger EXACTLY ONE Overview requery with new UTC range!
    let t_after = t_before + 12_000;
    drivers.borrow()[0].push_event(make_live_event(t_after, 5));
    cx.run_until_parked();
    let rollover_ov: Vec<TimeRange> = drivers.borrow()[0]
        .drain_commands()
        .into_iter()
        .filter_map(|c| match c {
            PipeCommand::FetchHistoryBundle {
                for_overview: true,
                trend,
                ..
            } => Some(trend.range),
            _ => None,
        })
        .collect();
    assert_eq!(
        rollover_ov.len(),
        1,
        "crossing CST midnight must trigger exactly 1 Overview requery for Preset(Today)"
    );
    assert_eq!(rollover_ov[0].start_ms - init_ov_range.start_ms, 86_400_000);

    // 3. Subsequent frames on the new day -> ZERO extra requeries!
    for i in 1..=3 {
        drivers.borrow()[0].push_event(make_live_event(t_after + i * 1_000, 5 + i as u64));
    }
    cx.run_until_parked();
    assert_eq!(
        drivers.borrow()[0]
            .drain_commands()
            .into_iter()
            .filter(|c| matches!(c, PipeCommand::FetchHistoryBundle { for_overview: true, .. }))
            .count(),
        0
    );

    // 4. Custom range stays immutable across a second midnight rollover!
    cx.update(|cx| {
        app.update(cx, |this, cx| {
            this.vm.query.overview_period = DateSelection::custom(20261208, 20261209);
            cx.notify();
        });
    });
    // One tick stabilizes the newly selected custom range; subsequent midnight rollover MUST NOT requery!
    drivers.borrow()[0].push_event(make_live_event(t_after + 5_000, 10));
    cx.run_until_parked();
    drivers.borrow()[0].drain_commands();

    let t_next_day = t_after + 86_400_000;
    drivers.borrow()[0].push_event(make_live_event(t_next_day, 20));
    cx.run_until_parked();
    assert_eq!(
        drivers.borrow()[0]
            .drain_commands()
            .into_iter()
            .filter(|c| matches!(c, PipeCommand::FetchHistoryBundle { for_overview: true, .. }))
            .count(),
        0,
        "Custom Overview range must NOT requery across midnight"
    );
    let _ = PeriodPreset::Today;
}

#[gpui_kit::test]
fn nested_scroll_overview_ranking_and_history_trend_axis(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let mut content = None;
    // Compact window height (640px) guarantees both outer page & inner ranking list overflow.
    let handle = cx.open_window(size(px(1280.), px(640.)), |window, cx: &mut Context<Root>| {
        let view = cx.new(|cx| NetFacetApp::with_preferences(Preferences::default(), window, cx));
        content = Some(view.clone());
        Root::new(view, window, cx)
    });
    let app = content.expect("NetFacetApp mounted");

    cx.update_window(handle.into(), |_, window, cx| {
        // Seed 14 additional regular apps in DemoMock so `ov-ranking-scroll` genuinely overflows
        // its 296px card height (18 rows * ~40px > 240px viewport).
        app.update(cx, |this, cx| {
            let base = this.vm.data.apps[0].clone();
            for i in 0..14_i64 {
                let mut row = base.clone();
                let id = 1000 + i;
                row.key = netfacet_protocol::RowKey::App(id);
                row.app.id = id;
                row.app.display_name = format!("ExtraApp-{i:02}");
                row.app.exe_path = Some(format!(r"C:\Apps\extra_{i:02}.exe"));
                row.total.bytes = netfacet_protocol::Bytes {
                    rx: (20_000_000 - i * 800_000) as u64,
                    tx: (4_000_000 - i * 100_000) as u64,
                };
                this.vm.data.apps.push(row);
            }
            cx.notify();
        });
        window.render_frame(cx);

        // Scroll outer overview slightly so `ov-ranking-scroll` is comfortably inside the 640px viewport.
        let outer_max = app.read(cx).overview_scroll.max_offset().y;
        assert!(
            outer_max > px(20.),
            "overview-scroll-root should overflow vertically in a 640px window, got max={outer_max:?}"
        );
        app.read(cx)
            .overview_scroll
            .set_offset(point(px(0.), -outer_max.min(px(180.))));
        window.render_frame(cx);

        let inner_max = app.read(cx).overview_ranking_scroll.max_offset().y;
        assert!(
            inner_max > px(20.),
            "ov-ranking-scroll should overflow vertically with DemoMock apps, got max={inner_max:?}"
        );

        let outer_y_before = app.read(cx).overview_scroll.offset().y;
        assert_eq!(app.read(cx).overview_ranking_scroll.offset().y, px(0.));

        // 1a. Downward wheel over `ov-ranking-scroll`: inner consumes, outer stays rock solid.
        window.scroll(
            "ov-ranking-scroll",
            ScrollDelta::Pixels(point(px(0.), px(-40.))),
            cx,
        );
        window.render_frame(cx);
        let inner_y_after_down = app.read(cx).overview_ranking_scroll.offset().y;
        assert!(
            inner_y_after_down < px(0.),
            "inner ranking list must scroll down on vertical wheel"
        );
        assert_eq!(
            app.read(cx).overview_scroll.offset().y,
            outer_y_before,
            "outer overview page MUST NOT scroll while inner ranking list has remaining vertical room"
        );

        // 1b. Precision touchpad diagonal gesture (Started -> Moved with slight X jitter -> Ended)
        //     must stay locked on Y and only scroll `ov-ranking-scroll`.
        let rank_center = window.find("ov-ranking-scroll").bounds().center();
        for (phase, dx, dy) in [
            (gpui_kit::TouchPhase::Started, px(-2.), px(-12.)),
            (gpui_kit::TouchPhase::Moved, px(-2.), px(-14.)),
            (gpui_kit::TouchPhase::Ended, px(0.), px(0.)),
        ] {
            window.dispatch_event(
                gpui_kit::ScrollEvent {
                    position: rank_center,
                    delta: ScrollDelta::Pixels(point(dx, dy)),
                    modifiers: Modifiers::none(),
                    touch_phase: phase,
                    ..Default::default()
                }
                .to_platform_input(),
                cx,
            );
        }
        window.render_frame(cx);
        assert!(
            app.read(cx).overview_ranking_scroll.offset().y < inner_y_after_down,
            "touchpad Y-dominant gesture must keep scrolling inner ranking list"
        );
        assert_eq!(
            app.read(cx).overview_scroll.offset().y,
            outer_y_before,
            "outer overview page must remain still during inner touchpad gesture"
        );

        // 1c. Move `ov-ranking-scroll` to its bottom boundary -> downward wheel hands off to outer page,
        //     then immediate upward reverse wheel returns scroll control to the inner ranking list!
        app.read(cx)
            .overview_ranking_scroll
            .set_offset(point(px(0.), -inner_max));
        // Ensure outer still has remaining room below `outer_y_at_edge`.
        app.read(cx)
            .overview_scroll
            .set_offset(point(px(0.), -(outer_max - px(80.)).max(px(0.))));
        window.render_frame(cx);
        let outer_y_at_edge = app.read(cx).overview_scroll.offset().y;
        window.scroll(
            "ov-ranking-scroll",
            ScrollDelta::Pixels(point(px(0.), px(-40.))),
            cx,
        );
        window.render_frame(cx);
        let outer_y_after_handoff = app.read(cx).overview_scroll.offset().y;
        assert!(
            outer_y_after_handoff < outer_y_at_edge,
            "at bottom boundary of inner ranking list, downward wheel must cleanly hand off to outer overview page"
        );
        // Immediate upward reverse wheel must scroll inner list back up without dragging outer up.
        window.scroll(
            "ov-ranking-scroll",
            ScrollDelta::Pixels(point(px(0.), px(40.))),
            cx,
        );
        window.render_frame(cx);
        assert!(
            app.read(cx).overview_ranking_scroll.offset().y > -inner_max,
            "immediate reverse wheel must return control to inner ranking list"
        );
        assert_eq!(
            app.read(cx).overview_scroll.offset().y,
            outer_y_after_handoff,
            "reverse wheel inside inner ranking list must NOT move outer overview page"
        );

        // 1d. No-overflow passthrough: switch to `Scope::Proxy` (1 row in DemoMock -> no inner overflow)
        //     and confirm vertical wheel over `ov-ranking-scroll` passes directly through to outer page.
        window.click("ov-view-proxy-scope", cx);
        window.render_frame(cx);
        let outer_max_proxy = app.read(cx).overview_scroll.max_offset().y;
        assert!(
            outer_max_proxy > px(20.),
            "overview-scroll-root should still have room to test wheel passthrough, got max={outer_max_proxy:?}"
        );
        // Start with at least 40px of remaining outer downward scroll room (compact layout has smaller outer_max!)
        let start_y = -(outer_max_proxy - px(45.)).max(px(0.));
        app.read(cx)
            .overview_scroll
            .set_offset(point(px(0.), start_y));
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).overview_ranking_scroll.max_offset().y,
            px(0.),
            "proxy scope with single row should have zero inner overflow"
        );
        let outer_before_passthrough = app.read(cx).overview_scroll.offset().y;
        window.scroll(
            "ov-ranking-scroll",
            ScrollDelta::Pixels(point(px(0.), px(-40.))),
            cx,
        );
        window.render_frame(cx);
        assert!(
            app.read(cx).overview_scroll.offset().y < outer_before_passthrough,
            "non-overflowing inner list must pass vertical wheel straight through to outer page"
        );

        // 2. Switch to History with a wide 60-day Day range so `hist-trend-scroll` overflows horizontally
        //    and `hist-sections-scroll` overflows vertically.
        window.click(("nav-tab", NavTab::History as usize), cx);
        app.update(cx, |this, cx| {
            this.vm.query.history_from_day = 20261010;
            this.vm.query.history_to_day = 20261211;
            this.vm.query.history_granularity = Granularity::Day;
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);

        let trend_max_x = app.read(cx).history_trend_scroll.max_offset().x;
        let hist_max_y = app.read(cx).history_scroll.max_offset().y;
        assert!(
            trend_max_x > px(20.),
            "hist-trend-scroll must overflow horizontally for 60+ daily bars, got max_x={trend_max_x:?}"
        );
        assert!(
            hist_max_y > px(20.),
            "hist-sections-scroll must overflow vertically in a 640px window, got max_y={hist_max_y:?}"
        );

        // 2a. Vertical wheel over `hist-trend-scroll` -> scrolls outer History vertically, NOT trend X.
        window.scroll(
            "hist-trend-scroll",
            ScrollDelta::Lines(point(0.0, -3.0)),
            cx,
        );
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).history_trend_scroll.offset().x,
            px(0.),
            "vertical wheel over horizontal trend chart must NOT scroll trend horizontally"
        );
        assert!(
            app.read(cx).history_scroll.offset().y < px(0.),
            "vertical wheel over horizontal trend chart must pass through to vertical History page"
        );

        // 2b. Horizontal wheel & touchpad X gesture over `hist-trend-scroll` -> scrolls trend X,
        //     outer History Y stays completely untouched even at X right edge.
        app.read(cx)
            .history_scroll
            .set_offset(point(px(0.), px(0.)));
        window.render_frame(cx);
        let hist_y_before_x = app.read(cx).history_scroll.offset().y;
        let trend_center = window.find("hist-trend-scroll").bounds().center();
        for (phase, dx, dy) in [
            (gpui_kit::TouchPhase::Started, px(-30.), px(-3.)),
            (gpui_kit::TouchPhase::Moved, px(-35.), px(-3.)),
            (gpui_kit::TouchPhase::Ended, px(0.), px(0.)),
        ] {
            window.dispatch_event(
                gpui_kit::ScrollEvent {
                    position: trend_center,
                    delta: ScrollDelta::Pixels(point(dx, dy)),
                    modifiers: Modifiers::none(),
                    touch_phase: phase,
                    ..Default::default()
                }
                .to_platform_input(),
                cx,
            );
        }
        window.render_frame(cx);
        assert!(
            app.read(cx).history_trend_scroll.offset().x < px(0.),
            "horizontal gesture over hist-trend-scroll must scroll trend chart horizontally"
        );
        assert_eq!(
            app.read(cx).history_scroll.offset().y,
            hist_y_before_x,
            "horizontal gesture over hist-trend-scroll must NOT scroll vertical History page"
        );
        // Push to right X edge and verify further horizontal wheel still does NOT push History Y.
        app.read(cx)
            .history_trend_scroll
            .set_offset(point(-trend_max_x, px(0.)));
        window.render_frame(cx);
        window.scroll(
            "hist-trend-scroll",
            ScrollDelta::Pixels(point(px(-80.), px(0.))),
            cx,
        );
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).history_scroll.offset().y,
            hist_y_before_x,
            "horizontal wheel at X edge of trend chart must NOT bleed into vertical History page"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn overview_trend_axes_hover_drilldown_missing_vs_zero_and_focus_zoom(
    cx: &mut TestAppContext,
) {
    use netfacet_app::{
        pipe_client::{HistoryPartKind, PipeCommand, PipeEvent},
        state::{FocusChartKind},
    };
    use netfacet_protocol::{
        Amount, Availability, Bytes, Grain, Hello, HistoryResult, HistoryRow, HistorySummary,
        PROTOCOL_VERSION, Page, Permissions, TimeRange,
    };

    let (handle, app, drivers) = open_live(cx);

    drivers.borrow()[0].push_event(PipeEvent::Connected(Hello {
        protocol_version: PROTOCOL_VERSION,
        service_version: "0.1.3".into(),
        service_epoch: "epoch-trend".into(),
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

    let cmds = drivers.borrow()[0].drain_commands();
    let (ov_seq, tq) = cmds
        .iter()
        .find_map(|c| match c {
            PipeCommand::FetchHistoryBundle {
                query_seq,
                for_overview: true,
                trend,
                ..
            } => Some((*query_seq, trend.clone())),
            _ => None,
        })
        .expect("Overview must fetch trend bundle");

    let mk_amt = |rx: u64, tx: u64, av: Availability| Amount {
        bytes: Bytes { rx, tx },
        availability: av,
        quality_flags: 0,
    };
    let mk_row = |idx: i64, lbl: &str, rx: u64, tx: u64, av: Availability| HistoryRow {
        interval: TimeRange {
            start_ms: tq.range.start_ms + idx * 3_600_000,
            end_ms: tq.range.start_ms + (idx + 1) * 3_600_000,
        },
        local_label: lbl.into(),
        utc_offset_minutes: 480,
        key: None,
        label: None,
        amount: mk_amt(rx, tx, av),
    };

    drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
        query_seq: ov_seq,
        for_overview: true,
        part: HistoryPartKind::Trend,
        result: Ok(HistoryResult {
            query_id: "ov-trend-1".into(),
            rule_revision: 1,
            time_zone: "China Standard Time".into(),
            effective_windows: vec![tq.range],
            resolved_grain: Grain::Hour,
            summary: HistorySummary {
                net: mk_amt(4_000_000, 500_000, Availability::Partial),
                captured: mk_amt(4_000_000, 500_000, Availability::Partial),
                srum: mk_amt(0, 0, Availability::NoData),
                excluded_bytes: Bytes::default(),
                hidden_bytes: Bytes::default(),
                covered_ms: 7_200_000,
                requested_ms: 10_800_000,
            },
            page: Page {
                snapshot_id: "snap-trend-1".into(),
                as_of_ms: 1_765_368_000_000,
                rows: vec![
                    mk_row(0, "2025-12-10 00:00", 0, 0, Availability::NoData),
                    mk_row(1, "2025-12-10 01:00", 0, 0, Availability::Complete),
                    mk_row(2, "2025-12-10 02:00", 4_000_000, 500_000, Availability::Complete),
                ],
                next_cursor: None,
            },
        }),
    });
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let canvas_b = window.find("ov-trend-canvas").bounds();
        // Hover bucket 0 (NoData), bucket 1 (0 B), bucket 2 (positive traffic)
        let pt_b0 = point(canvas_b.origin.x + canvas_b.size.width * 0.16, canvas_b.center().y);
        let pt_b1 = point(canvas_b.origin.x + canvas_b.size.width * 0.50, canvas_b.center().y);
        let pt_b2 = point(canvas_b.origin.x + canvas_b.size.width * 0.84, canvas_b.center().y);

        window.simulate_mouse_move(pt_b0, cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.view.overview_trend_view.hovered_idx, Some(0));

        window.simulate_mouse_move(pt_b1, cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.view.overview_trend_view.hovered_idx, Some(1));

        // Click bucket 2 -> selects bucket & reveals explicit drill button
        window.click_at(
            "ov-trend-canvas",
            point(canvas_b.size.width * 0.84, canvas_b.size.height * 0.5),
            cx,
        );
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.view.overview_trend_view.selected_idx, Some(2));
        assert!(window.try_find("ov-trend-drill-btn").is_some());

        // Open Focus zoom for Trend -> verify overlay renders & Esc returns cleanly
        window.click("ov-trend-focus-btn", cx);
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).vm.view.focus_chart,
            Some(FocusChartKind::OverviewTrend)
        );
        assert!(window.try_find("focus-chart-overlay").is_some());
        assert!(window.try_find("focus-trend-canvas").is_some());

        window.dispatch_keystroke(gpui_kit::Keystroke::parse("escape").unwrap(), cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.view.focus_chart, None);
        assert!(window.try_find("focus-chart-overlay").is_none());

        // Drill bucket -> switches to History with quick-return pill
        let _ = pt_b2;
        window.click("ov-trend-drill-btn", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.view.active_tab, NavTab::History);
        assert!(window.try_find("quick-return-pill").is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
#[cfg(windows)]
fn overview_periodic_refresh_today_no_overlap_and_fixed_history_idle(
    cx: &mut TestAppContext,
) {
    use netfacet_app::{
        pipe_client::{HistoryPartKind, PipeCommand, PipeEvent},
        state::{DateSelection, PeriodPreset},
    };
    use netfacet_protocol::{
        Amount, Availability, Bytes, Grain, Hello, HistoryResult, HistoryRow, HistorySummary,
        MAX_FRAME_BYTES, PROTOCOL_VERSION, Page, Permissions, TimeRange,
    };

    let (handle, app, drivers) = open_live(cx);

    // 2026-12-11 10:00:00 CST == 2026-12-11 02:00:00 UTC
    let t_today = jiff::tz::TimeZone::UTC
        .to_timestamp(jiff::civil::date(2026, 12, 11).at(2, 0, 0, 0))
        .unwrap()
        .as_millisecond();
    drivers.borrow()[0].push_event(PipeEvent::Connected(Hello {
        protocol_version: PROTOCOL_VERSION,
        service_version: "0.1.3".into(),
        service_epoch: "epoch-p22".into(),
        now_ms: t_today,
        history_time_zone: "China Standard Time".into(),
        permissions: Permissions {
            read: true,
            manage_machine: false,
        },
        components: vec![],
        max_frame_bytes: MAX_FRAME_BYTES,
    }));
    cx.run_until_parked();

    let mk_hist = |qid: &str, range: TimeRange, rx: u64| HistoryResult {
        query_id: qid.into(),
        rule_revision: 1,
        time_zone: "China Standard Time".into(),
        effective_windows: vec![range],
        resolved_grain: Grain::Hour,
        summary: HistorySummary {
            net: Amount {
                bytes: Bytes { rx, tx: 0 },
                availability: Availability::Complete,
                quality_flags: 0,
            },
            captured: Amount {
                bytes: Bytes { rx, tx: 0 },
                availability: Availability::Complete,
                quality_flags: 0,
            },
            srum: Amount {
                bytes: Bytes::default(),
                availability: Availability::NoData,
                quality_flags: 0,
            },
            excluded_bytes: Bytes::default(),
            hidden_bytes: Bytes::default(),
            covered_ms: 3_600_000,
            requested_ms: 3_600_000,
        },
        page: Page {
            snapshot_id: format!("snap-{qid}"),
            as_of_ms: t_today,
            rows: vec![HistoryRow {
                interval: TimeRange {
                    start_ms: range.start_ms,
                    end_ms: range.start_ms + 3_600_000,
                },
                local_label: "2026-12-11 00:00".into(),
                utc_offset_minutes: 480,
                key: None,
                label: None,
                amount: Amount {
                    bytes: Bytes { rx, tx: 0 },
                    availability: Availability::Complete,
                    quality_flags: 0,
                },
            }],
            next_cursor: None,
        },
    };

    let init_cmds = drivers.borrow()[0].drain_commands();
    let (seq1, range1) = init_cmds
        .iter()
        .find_map(|c| match c {
            PipeCommand::FetchHistoryBundle {
                query_seq,
                for_overview: true,
                trend,
                ..
            } => Some((*query_seq, trend.range)),
            _ => None,
        })
        .expect("initial connect must request Overview bundle");

    // 1. While seq1 is STILL IN FLIGHT (no reply yet), advancing 16s MUST NOT overlap another Overview request!
    for _ in 0..8 {
        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
    }
    let overlap_cnt = drivers.borrow()[0]
        .drain_commands()
        .into_iter()
        .filter(|c| matches!(c, PipeCommand::FetchHistoryBundle { for_overview: true, .. }))
        .count();
    assert_eq!(
        overlap_cnt, 0,
        "in-flight Overview bundle must NOT overlap with concurrent periodic refreshes"
    );

    // Complete seq1 (both Trend and Composition)
    drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
        query_seq: seq1,
        for_overview: true,
        part: HistoryPartKind::Trend,
        result: Ok(mk_hist("ov-1", range1, 10_000)),
    });
    drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
        query_seq: seq1,
        for_overview: true,
        part: HistoryPartKind::Composition,
        result: Ok(mk_hist("ov-comp-1", range1, 10_000)),
    });
    cx.run_until_parked();

    // Render frames alone MUST NEVER dispatch Overview requests.
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
    })
    .unwrap();
    let render_ov = drivers.borrow()[0]
        .drain_commands()
        .into_iter()
        .filter(|c| matches!(c, PipeCommand::FetchHistoryBundle { for_overview: true, .. }))
        .count();
    assert_eq!(render_ov, 0, "render frames must NEVER trigger Overview queries");

    // 2. Now idle on Preset(Today): advance 8s (4 × 2s ticks) -> MUST dispatch exactly 1 periodic refresh!
    for _ in 0..4 {
        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
    }
    let periodic_seqs: Vec<u64> = drivers.borrow()[0]
        .drain_commands()
        .into_iter()
        .filter_map(|c| match c {
            PipeCommand::FetchHistoryBundle {
                query_seq,
                for_overview: true,
                ..
            } => Some(query_seq),
            _ => None,
        })
        .collect();
    assert_eq!(
        periodic_seqs.len(),
        1,
        "Preset(Today) must dispatch 1 bounded periodic Overview refresh after 8s"
    );
    let seq2 = periodic_seqs[0];
    assert!(seq2 > seq1, "periodic refresh must advance overview query_seq");

    // Stale old-seq reply MUST be ignored while seq2 is active.
    drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
        query_seq: seq1,
        for_overview: true,
        part: HistoryPartKind::Trend,
        result: Ok(mk_hist("ov-stale", range1, 1)),
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(
            app.read(cx).vm.data.overview_trend.as_ref().unwrap().query_id,
            "ov-1"
        );
    });

    // Fresh seq2 reply updates Overview trend cleanly.
    drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
        query_seq: seq2,
        for_overview: true,
        part: HistoryPartKind::Trend,
        result: Ok(mk_hist("ov-2", range1, 25_000)),
    });
    drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
        query_seq: seq2,
        for_overview: true,
        part: HistoryPartKind::Composition,
        result: Ok(mk_hist("ov-comp-2", range1, 25_000)),
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(
            app.read(cx).vm.data.overview_trend.as_ref().unwrap().query_id,
            "ov-2"
        );
    });

    // 3. Switch to strictly historical Custom range (20261208..20261209) and Preset(Yesterday):
    //    complete the initial fetch for each historical range, then advancing 20s MUST trigger ZERO periodic refreshes!
    for hist_period in [
        DateSelection::Preset(PeriodPreset::Yesterday),
        DateSelection::custom(20261208, 20261209),
    ] {
        cx.update(|cx| {
            app.update(cx, |this, cx| {
                this.vm.query.overview_period = hist_period;
                this.switch_tab(NavTab::Overview, cx);
            });
        });
        let (h_seq, h_range) = drivers.borrow()[0]
            .drain_commands()
            .into_iter()
            .rev()
            .find_map(|c| match c {
                PipeCommand::FetchHistoryBundle {
                    query_seq,
                    for_overview: true,
                    trend,
                    ..
                } => Some((query_seq, trend.range)),
                _ => None,
            })
            .expect("switching to historical Overview period must trigger 1 initial fetch");
        drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
            query_seq: h_seq,
            for_overview: true,
            part: HistoryPartKind::Trend,
            result: Ok(mk_hist("ov-hist", h_range, 5_000)),
        });
        drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
            query_seq: h_seq,
            for_overview: true,
            part: HistoryPartKind::Composition,
            result: Ok(mk_hist("ov-hist-comp", h_range, 5_000)),
        });
        cx.run_until_parked();
        let _ = drivers.borrow()[0].drain_commands();

        for _ in 0..10 {
            cx.executor().advance_clock(Duration::from_secs(2));
            cx.run_until_parked();
        }
        let hist_periodic_cnt = drivers.borrow()[0]
            .drain_commands()
            .into_iter()
            .filter(|c| matches!(c, PipeCommand::FetchHistoryBundle { for_overview: true, trend, .. } if trend.range == h_range))
            .count();
        assert_eq!(
            hist_periodic_cnt, 0,
            "pure historical Overview period {hist_period:?} must NEVER periodically refresh"
        );
    }
}

#[gpui_kit::test]
#[cfg(windows)]
fn overview_trend_drilldown_compact_and_focus_overrides_stale_history_filters(
    cx: &mut TestAppContext,
) {
    use netfacet_app::{
        pipe_client::{HistoryPartKind, PipeCommand, PipeEvent},
        state::{FocusChartKind},
    };
    use netfacet_protocol::{
        Amount, Availability, Bytes, DataSource, Grain, Hello, HistoryResult, HistoryRow,
        HistorySummary, MAX_FRAME_BYTES, PROTOCOL_VERSION, Page, Permissions, TimeRange,
    };

    let (handle, app, drivers) = open_live(cx);

    let t_now = jiff::tz::TimeZone::UTC
        .to_timestamp(jiff::civil::date(2026, 12, 11).at(4, 0, 0, 0))
        .unwrap()
        .as_millisecond();
    drivers.borrow()[0].push_event(PipeEvent::Connected(Hello {
        protocol_version: PROTOCOL_VERSION,
        service_version: "0.1.3".into(),
        service_epoch: "epoch-p23".into(),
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

    // Configure Overview to Scope::App with selected network [7], and fetch matching Overview trend.
    let ov_net = NetworkSelection::Selected {
        ids: vec![7],
        include_unknown: false,
    };
    cx.update(|cx| {
        app.update(cx, |this, cx| {
            this.vm.query.overview_scope = Scope::App;
            this.vm
                .query
                .overview_nets_by_scope
                .insert(Scope::App, ov_net.clone());
            this.switch_tab(NavTab::Overview, cx);
        });
    });
    let cmds = drivers.borrow()[0].drain_commands();
    let (ov_seq, ov_trend_q) = cmds
        .iter()
        .rev()
        .find_map(|c| match c {
            PipeCommand::FetchHistoryBundle {
                query_seq,
                for_overview: true,
                trend,
                ..
            } => Some((*query_seq, trend.clone())),
            _ => None,
        })
        .expect("Overview must send trend query");

    let target_bucket_range = TimeRange {
        start_ms: ov_trend_q.range.start_ms + 2 * 3_600_000,
        end_ms: ov_trend_q.range.start_ms + 3 * 3_600_000,
    };
    let mk_amt = |rx: u64| Amount {
        bytes: Bytes { rx, tx: 100 },
        availability: Availability::Complete,
        quality_flags: 0,
    };
    drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
        query_seq: ov_seq,
        for_overview: true,
        part: HistoryPartKind::Trend,
        result: Ok(HistoryResult {
            query_id: "ov-p23".into(),
            rule_revision: 1,
            time_zone: "China Standard Time".into(),
            effective_windows: vec![ov_trend_q.range],
            resolved_grain: Grain::Hour,
            summary: HistorySummary {
                net: mk_amt(9_000),
                captured: mk_amt(9_000),
                srum: Amount {
                    bytes: Bytes::default(),
                    availability: Availability::NoData,
                    quality_flags: 0,
                },
                excluded_bytes: Bytes::default(),
                hidden_bytes: Bytes::default(),
                covered_ms: 10_800_000,
                requested_ms: 10_800_000,
            },
            page: Page {
                snapshot_id: "snap-p23".into(),
                as_of_ms: t_now,
                rows: vec![
                    HistoryRow {
                        interval: TimeRange {
                            start_ms: ov_trend_q.range.start_ms,
                            end_ms: ov_trend_q.range.start_ms + 3_600_000,
                        },
                        local_label: "2026-12-11 00:00".into(),
                        utc_offset_minutes: 480,
                        key: None,
                        label: None,
                        amount: mk_amt(1_000),
                    },
                    HistoryRow {
                        interval: TimeRange {
                            start_ms: ov_trend_q.range.start_ms + 3_600_000,
                            end_ms: ov_trend_q.range.start_ms + 2 * 3_600_000,
                        },
                        local_label: "2026-12-11 01:00".into(),
                        utc_offset_minutes: 480,
                        key: None,
                        label: None,
                        amount: mk_amt(2_000),
                    },
                    HistoryRow {
                        interval: target_bucket_range,
                        local_label: "2026-12-11 02:00".into(),
                        utc_offset_minutes: 480,
                        key: None,
                        label: None,
                        amount: mk_amt(6_000),
                    },
                ],
                next_cursor: None,
            },
        }),
    });
    cx.run_until_parked();

    let contaminate_history_filters = |this: &mut NetFacetApp| {
        this.vm.query.history_direction = Direction::Upload;
        this.vm.query.history_source = DataSource::Srum;
        this.vm.query.history_drill_app_id = Some(42);
        this.vm.query.history_daily_hours = Some((9, 18));
        this.vm.query.history_scope = Scope::Physical;
        this.vm.query.history_nets_by_scope.insert(
            Scope::App,
            NetworkSelection::Selected {
                ids: vec![999],
                include_unknown: true,
            },
        );
    };

    cx.update_window(handle.into(), |_, window, cx| {
        // 1. Compact Overview Trend bucket drill-down with contaminated History filters
        app.update(cx, |this, cx| {
            contaminate_history_filters(this);
            this.vm.view.overview_trend_view.selected_idx = Some(2);
            cx.notify();
        });
        window.render_frame(cx);
        let _ = drivers.borrow()[0].drain_commands();

        window.click("ov-trend-drill-btn", cx);
        window.render_frame(cx);

        let hist_q_compact = drivers.borrow()[0]
            .drain_commands()
            .into_iter()
            .find_map(|c| match c {
                PipeCommand::FetchHistoryBundle {
                    for_overview: false,
                    trend,
                    ..
                } => Some(trend),
                _ => None,
            })
            .expect("compact trend drill-down must dispatch History trend query");
        assert_eq!(hist_q_compact.traffic.scope, Scope::App);
        assert_eq!(hist_q_compact.traffic.networks, ov_net);
        assert_eq!(hist_q_compact.traffic.direction, Direction::Total);
        assert!(hist_q_compact.traffic.app_ids.is_empty());
        assert_eq!(hist_q_compact.source, DataSource::Captured);
        assert_eq!(hist_q_compact.daily_hours, None);
        assert_eq!(hist_q_compact.range, target_bucket_range);

        // Quick return, re-contaminate History filters, then drill from Focus Trend overlay!
        window.click("quick-return-btn", cx);
        window.render_frame(cx);
        app.update(cx, |this, cx| {
            contaminate_history_filters(this);
            this.vm.view.overview_trend_view.selected_idx = Some(2);
            cx.notify();
        });
        window.render_frame(cx);
        window.click("ov-trend-focus-btn", cx);
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).vm.view.focus_chart,
            Some(FocusChartKind::OverviewTrend)
        );
        let _ = drivers.borrow()[0].drain_commands();

        window.click("focus-trend-drill-btn", cx);
        window.render_frame(cx);
        let hist_q_focus = drivers.borrow()[0]
            .drain_commands()
            .into_iter()
            .find_map(|c| match c {
                PipeCommand::FetchHistoryBundle {
                    for_overview: false,
                    trend,
                    ..
                } => Some(trend),
                _ => None,
            })
            .expect("focus trend drill-down must dispatch History trend query");
        assert_eq!(hist_q_focus.traffic.scope, Scope::App);
        assert_eq!(hist_q_focus.traffic.networks, ov_net);
        assert_eq!(hist_q_focus.traffic.direction, Direction::Total);
        assert!(hist_q_focus.traffic.app_ids.is_empty());
        assert_eq!(hist_q_focus.source, DataSource::Captured);
        assert_eq!(hist_q_focus.daily_hours, None);
        assert_eq!(hist_q_focus.range, target_bucket_range);

        // Quick return, re-contaminate, then verify "历史 →" jump ALSO overrides stale filters!
        window.click("quick-return-btn", cx);
        window.render_frame(cx);
        app.update(cx, |this, cx| {
            contaminate_history_filters(this);
            cx.notify();
        });
        window.render_frame(cx);
        let _ = drivers.borrow()[0].drain_commands();
        window.click("ov-to-hist", cx);
        window.render_frame(cx);
        let hist_q_jump = drivers.borrow()[0]
            .drain_commands()
            .into_iter()
            .find_map(|c| match c {
                PipeCommand::FetchHistoryBundle {
                    for_overview: false,
                    trend,
                    ..
                } => Some(trend),
                _ => None,
            })
            .expect("Overview '历史 →' jump must dispatch History trend query");
        assert_eq!(hist_q_jump.traffic.direction, Direction::Total);
        assert_eq!(hist_q_jump.source, DataSource::Captured);
        assert!(hist_q_jump.traffic.app_ids.is_empty());
        assert_eq!(hist_q_jump.daily_hours, None);
        assert_eq!(hist_q_jump.traffic.networks, ov_net);
    })
    .unwrap();
}

#[gpui_kit::test]
#[cfg(windows)]
fn overview_trend_x_axis_ticks_align_to_bucket_frac_without_overflow(
    cx: &mut TestAppContext,
) {
    use netfacet_app::{
        pipe_client::{HistoryPartKind, PipeCommand, PipeEvent, PipeTestDriver},
    };
    use netfacet_protocol::{
        Amount, Availability, Bytes, Grain, Hello, HistoryResult, HistoryRow, HistorySummary,
        MAX_FRAME_BYTES, PROTOCOL_VERSION, Page, Permissions, TimeRange,
    };

    let (handle, app, drivers) = open_live(cx);

    let t_now = jiff::tz::TimeZone::UTC
        .to_timestamp(jiff::civil::date(2026, 12, 11).at(4, 0, 0, 0))
        .unwrap()
        .as_millisecond();
    drivers.borrow()[0].push_event(PipeEvent::Connected(Hello {
        protocol_version: PROTOCOL_VERSION,
        service_version: "0.1.3".into(),
        service_epoch: "epoch-p24".into(),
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

    let cmds = drivers.borrow()[0].drain_commands();
    let (ov_seq, ov_range) = cmds
        .iter()
        .find_map(|c| match c {
            PipeCommand::FetchHistoryBundle {
                query_seq,
                for_overview: true,
                trend,
                ..
            } => Some((*query_seq, trend.range)),
            _ => None,
        })
        .expect("initial overview trend request");

    let push_hourly_rows = |driver: &PipeTestDriver, count: usize| {
        let rows: Vec<HistoryRow> = (0..count)
            .map(|h| HistoryRow {
                interval: TimeRange {
                    start_ms: ov_range.start_ms + (h as i64) * 3_600_000,
                    end_ms: ov_range.start_ms + ((h + 1) as i64) * 3_600_000,
                },
                local_label: format!("2026-12-11 {:02}:00", h),
                utc_offset_minutes: 480,
                key: None,
                label: None,
                amount: Amount {
                    bytes: Bytes {
                        rx: ((h + 1) as u64) * 1_000_000,
                        tx: 100_000,
                    },
                    availability: Availability::Complete,
                    quality_flags: 0,
                },
            })
            .collect();
        driver.push_event(PipeEvent::HistoryPartLoaded {
            query_seq: ov_seq,
            for_overview: true,
            part: HistoryPartKind::Trend,
            result: Ok(HistoryResult {
                query_id: format!("ov-p24-{count}"),
                rule_revision: 1,
                time_zone: "China Standard Time".into(),
                effective_windows: vec![ov_range],
                resolved_grain: Grain::Hour,
                summary: HistorySummary {
                    net: Amount {
                        bytes: Bytes::default(),
                        availability: Availability::Complete,
                        quality_flags: 0,
                    },
                    captured: Amount {
                        bytes: Bytes::default(),
                        availability: Availability::Complete,
                        quality_flags: 0,
                    },
                    srum: Amount {
                        bytes: Bytes::default(),
                        availability: Availability::NoData,
                        quality_flags: 0,
                    },
                    excluded_bytes: Bytes::default(),
                    hidden_bytes: Bytes::default(),
                    covered_ms: (count as u64) * 3_600_000,
                    requested_ms: (count as u64) * 3_600_000,
                },
                page: Page {
                    snapshot_id: format!("snap-p24-{count}"),
                    as_of_ms: t_now,
                    rows,
                    next_cursor: None,
                },
            }),
        });
    };

    // Case 1: 24 hourly buckets (sparse ticks [0, 6, 12, 18, 23])
    push_hourly_rows(&drivers.borrow()[0], 24);
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let canvas_b = window.find("ov-trend-canvas").bounds();
        let axis_b = window.find("ov-trend-x-axis").bounds();
        assert!(
            (f32::from(axis_b.origin.x) - f32::from(canvas_b.origin.x)).abs() <= 1.5,
            "X-axis track must align with plot canvas left edge"
        );
        assert!(
            (f32::from(axis_b.size.width) - f32::from(canvas_b.size.width)).abs() <= 1.5,
            "X-axis track width must equal plot canvas width"
        );

        let plot_x = f32::from(canvas_b.origin.x);
        let plot_w = f32::from(canvas_b.size.width);
        for ti in 0..5 {
            let tb = window.find(format!("ov-trend-x-tick-{ti}")).bounds();
            assert!(
                f32::from(tb.origin.x) >= plot_x - 1.0,
                "tick {ti} overflowed left plot bound"
            );
            assert!(
                f32::from(tb.right()) <= plot_x + plot_w + 1.0,
                "tick {ti} overflowed right plot bound"
            );
        }
        // Interior ticks [6, 12, 18] must center on `(idx + 0.5) / 24`, NOT `0.25 / 0.50 / 0.75`!
        for (ti, idx) in [(1, 6_usize), (2, 12_usize), (3, 18_usize)] {
            let tb = window.find(format!("ov-trend-x-tick-{ti}")).bounds();
            let expected_cx = plot_x + ((idx as f32 + 0.5) / 24.0) * plot_w;
            let actual_cx = f32::from(tb.center().x);
            assert!(
                (actual_cx - expected_cx).abs() <= 2.0,
                "hourly tick idx={idx} center {actual_cx} must match bucket center {expected_cx}"
            );
        }
    })
    .unwrap();

    // Case 2: Short day with 1 bucket -> centered at 0.5 * W (NOT left edge 0.0!)
    push_hourly_rows(&drivers.borrow()[0], 1);
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let canvas_b = window.find("ov-trend-canvas").bounds();
        let t0 = window.find("ov-trend-x-tick-0").bounds();
        let expected_cx = f32::from(canvas_b.center().x);
        assert!(
            (f32::from(t0.center().x) - expected_cx).abs() <= 2.0,
            "single-bucket X tick must sit at plot center {expected_cx}, got {}",
            f32::from(t0.center().x)
        );
    })
    .unwrap();

    // Case 3: Short day with 2 buckets -> centered at 0.25 * W and 0.75 * W (NOT 0.0 and 1.0!)
    push_hourly_rows(&drivers.borrow()[0], 2);
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let canvas_b = window.find("ov-trend-canvas").bounds();
        let plot_x = f32::from(canvas_b.origin.x);
        let plot_w = f32::from(canvas_b.size.width);
        let t0 = window.find("ov-trend-x-tick-0").bounds();
        let t1 = window.find("ov-trend-x-tick-1").bounds();
        assert!((f32::from(t0.center().x) - (plot_x + 0.25 * plot_w)).abs() <= 2.0);
        assert!((f32::from(t1.center().x) - (plot_x + 0.75 * plot_w)).abs() <= 2.0);
    })
    .unwrap();

    // Case 4: Empty (0 buckets) -> no x-axis ticks rendered, clean empty message
    push_hourly_rows(&drivers.borrow()[0], 0);
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("ov-trend-x-axis").is_none());
        assert!(window.try_find("ov-trend-x-tick-0").is_none());
    })
    .unwrap();
    let _ = app;
}
