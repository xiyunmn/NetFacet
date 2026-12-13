use super::*;

#[gpui_kit::test]
fn tree_drill_returns_to_zoom_and_cannot_push_the_same_app_twice(cx: &mut TestAppContext) {
    use netfacet_view_logic::history_nav::HistoryView;
    let (handle, app) = open_netfacet(cx);
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::History as usize), cx);
        window.render_frame(cx);
        window.click("hv-tree", cx);
        window.render_frame(cx);
        window.click("hist-treemap-zoom-rest", cx);
        window.render_frame(cx);
        let zoomed = window.find(("hist-treemap-tile", 0usize)).label().unwrap().to_owned();
        window.click(("hist-treemap-tile", 0usize), cx);
        window.render_frame(cx);
        assert!(app.read(cx).vm.query.history_drill_app_id.is_some());
        window.click("hv-tree", cx);
        window.render_frame(cx);
        window.click(("hist-treemap-tile", 0usize), cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.view.history_drill_stack.depth(), 1);
        window.click("hist-treemap-back", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.query.history_view, HistoryView::Treemap);
        assert!(app.read(cx).vm.query.history_drill_app_id.is_none());
        assert_eq!(window.find(("hist-treemap-tile", 0usize)).label(), Some(zoomed.as_str()));
        window.click("hist-treemap-prev", cx);
        window.render_frame(cx);
        assert!(window.try_find(("hist-treemap-tile", 1usize)).is_some());
        assert!(window.try_find("hist-back").is_none());
    }).unwrap();
}

#[gpui_kit::test]
fn history_cross_month_hourly_treemap_drill_restore_and_csv_export(cx: &mut TestAppContext) {
    let (handle, app) = open_netfacet(cx);
    let tmp_dir = make_temp_dir("ui12_csv");

    // 1. Open History and pick preset #6 ("近 3 个月": 2026-09-11 .. 2026-12-10, 91 days across 4 months)
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::History as usize), cx);
        window.render_frame(cx);

        window.click("hist-date-calendar-btn", cx);
        window.render_frame(cx);
        window.click("hist-date-cal-preset-last90", cx);
        window.render_frame(cx);
        window.click("hist-date-calendar-apply", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        // Switch to Day granularity explicitly -> must render ALL 91 bars without 31-day truncation!
        window.click("gran-day", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.query.history_from_day, 20260911);
        assert_eq!(app.read(cx).vm.query.history_to_day, 20261210);
        assert_eq!(window.find("hist-trend-bars").label(), Some("91"));
        assert!(
            window.try_find(("hist-day-bar", 90_usize)).is_some(),
            "91st day bar must exist (zero 31-day truncation)"
        );

        // Switch to Calendar -> must render ALL 4 covered months (2026-09 .. 2026-12)!
        window.click("hv-cal", cx);
        window.render_frame(cx);
        assert_eq!(window.find("hist-calendar-grid").label(), Some("4"));
        assert_eq!(
            window.find(("hist-cal-month", 0_usize)).label(),
            Some("2026-09")
        );
        assert_eq!(
            window.find(("hist-cal-month", 3_usize)).label(),
            Some("2026-12")
        );

        // Switch to Treemap -> verify proportional areas match directional bytes (NOT equal-area flex_1)!
        window.click("hv-tree", cx);
        window.render_frame(cx);
        let ds = build_history_dataset(&app.read(cx).vm);
        let b0 = window.find(("hist-treemap-tile", 0_usize)).bounds();
        let b1 = window.find(("hist-treemap-tile", 1_usize)).bounds();
        let area0 = f32::from(b0.size.width) * f32::from(b0.size.height);
        let area1 = f32::from(b1.size.width) * f32::from(b1.size.height);
        let expected_ratio =
            ds.items[0].value(Direction::Total) as f32 / ds.items[1].value(Direction::Total) as f32;
        let actual_ratio = area0 / area1.max(1.0);
        assert!(
            (actual_ratio - expected_ratio).abs() / expected_ratio < 0.08,
            "treemap tile areas must match byte ratio (expected {expected_ratio:.3}, got {actual_ratio:.3})"
        );
    })
    .unwrap();
    cx.run_until_parked();

    // 2. Configure daily_window + Direction::Download + specific network selection, drill into a single day,
    // verify real hourly buckets, mutate direction/scope inside drill, then pop back and assert lossless restore!
    let selected_nets = NetworkSelection::Selected {
        ids: vec![10],
        include_unknown: false,
    };
    cx.update(|cx| {
        app.update(cx, |this, cx| {
            this.vm.query.history_daily_hours = Some((8, 18));
            this.vm
                .query
                .history_nets_by_scope
                .insert(Scope::App, selected_nets.clone());
            cx.notify();
        });
    });

    cx.update_window(handle.into(), |_, window, cx| {
        window.click("dir-down", cx);
        window.click("hv-cal", cx);
        window.render_frame(cx);

        // Double-clicking a date is idempotent, even in a multi-month range.
        let cell = window.find(("hist-cal-day", 20261210_usize)).bounds().center();
        let offset = app.read(cx).history_scroll.offset().y;
        app.read(cx).history_scroll.set_offset(point(px(0.), offset + px(410.) - cell.y));
        window.render_frame(cx);
        let before = app.read(cx).history_scroll.offset();
        let depth = app.read(cx).vm.view.history_drill_stack.depth();
        window.double_click(("hist-cal-day", 20261210_usize), cx);
        window.render_frame(cx);
        let state = app.read(cx);
        assert_eq!(state.vm.query.history_from_day, 20260911);
        assert_eq!(state.vm.query.history_to_day, 20261210);
        assert_eq!(state.vm.view.history_calendar_selected, Some(20261210));
        assert_eq!(state.vm.view.history_drill_stack.depth(), depth);
        assert_eq!(state.history_scroll.offset(), before);
        let hours = window.find("hist-cal-hours").bounds().center();
        state.history_scroll.set_offset(point(px(0.), before.y + px(300.) - hours.y));
        window.render_frame(cx);
        window.click("hist-cal-hours", cx);
        window.render_frame(cx);

        let vm = &app.read(cx).vm;
        assert_eq!(vm.query.history_from_day, 20261210);
        assert_eq!(vm.query.history_to_day, 20261210);
        let ds_hourly = build_history_dataset(vm);
        assert_eq!(ds_hourly.resolved_granularity, Granularity::Hour);
        // daily_window (8, 18) -> exactly 10 hourly buckets (08:00..17:00), NOT 1 day bar!
        assert_eq!(ds_hourly.trend_buckets.len(), 10);
        assert_eq!(window.find("hist-trend-bars").label(), Some("10"));
        let expected_lbl = fmt_size(ds_hourly.shown_total(), vm.prefs.size_base);
        assert_eq!(
            window.find("hist-summary-total").label(),
            Some(expected_lbl.as_str())
        );

        // Mutate direction, daily_window, and scope while drilled in
        window.click("dir-up", cx);
        window.click("hist-scope-btn", cx);
        window.render_frame(cx);
        window.click("scope-phys", cx);
        window.render_frame(cx);
        app.update(cx, |this, cx| {
            this.vm.query.history_daily_hours = None;
            cx.notify();
        });
        window.render_frame(cx);

        // Click "← 返回上一级" -> MUST restore range, daily_window, direction, scope, networks, granularity, view!
        window.click("hist-back", cx);
        window.render_frame(cx);

        let vm = &app.read(cx).vm;
        assert_eq!(vm.query.history_from_day, 20260911);
        assert_eq!(vm.query.history_to_day, 20261210);
        assert_eq!(vm.query.history_daily_hours, Some((8, 18)));
        assert_eq!(vm.query.history_direction, Direction::Download);
        assert_eq!(vm.query.history_scope, Scope::App);
        assert_eq!(vm.query.history_network_selection(), &selected_nets);
        assert_eq!(vm.query.history_granularity, Granularity::Day);
        assert_eq!(vm.query.history_view, HistoryView::Calendar);
    })
    .unwrap();
    cx.run_until_parked();

    // 3. Native Save Dialog CSV Export: Success -> real file written to disk matching on-screen totals
    let expected_total = cx.update(|cx| build_history_dataset(&app.read(cx).vm).shown_total());
    let csv_path = tmp_dir.join("export_ok.csv");

    cx.update_window(handle.into(), |_, window, cx| {
        window.click("hist-export-csv", cx);
        window.render_frame(cx);
    })
    .unwrap();
    assert!(
        cx.did_prompt_for_new_path(),
        "export button must invoke native platform save dialog"
    );
    let p_ok = csv_path.clone();
    cx.simulate_new_path_selection(move |_| Some(p_ok));
    cx.run_until_parked();

    assert!(csv_path.exists(), "CSV file must actually exist on disk");
    let written = std::fs::read_to_string(&csv_path).expect("read written CSV");
    let csv_sum: u64 = written
        .lines()
        .skip(1)
        .map(|l| l.rsplit(',').next().unwrap().parse::<u64>().unwrap())
        .sum();
    assert_eq!(csv_sum, expected_total);
    cx.update(|cx| {
        let toast = app.read(cx).vm.view.status_toast.as_deref().unwrap_or("");
        assert!(toast.contains("已导出"), "unexpected toast: {toast}");
    });

    // 4. Native Save Dialog Cancel -> NO success toast!
    cx.update_window(handle.into(), |_, window, cx| {
        window.click("hist-export-csv", cx);
    })
    .unwrap();
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    cx.update(|cx| {
        let toast = app.read(cx).vm.view.status_toast.as_deref().unwrap_or("");
        assert!(
            toast.contains("已取消") && !toast.contains("已导出"),
            "cancelled export must NOT report success: {toast}"
        );
    });

    // 5. Write Failure (target path inside nonexistent directory) -> failure toast, NOT success!
    let bad_path = tmp_dir.join("missing_subdir_xyz").join("fail.csv");
    cx.update_window(handle.into(), |_, window, cx| {
        window.click("hist-export-csv", cx);
    })
    .unwrap();
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(move |_| Some(bad_path));
    cx.run_until_parked();
    cx.update(|cx| {
        let toast = app.read(cx).vm.view.status_toast.as_deref().unwrap_or("");
        assert!(
            toast.contains("失败") && !toast.contains("已导出"),
            "failed CSV write must report failure, not success: {toast}"
        );
    });

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[gpui_kit::test]
fn history_network_empty_selection_stays_empty_and_explicit_clear_all_work(
    cx: &mut TestAppContext,
) {
    let (handle, app) = open_netfacet(cx);

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::History as usize), cx);
        window.render_frame(cx);

        // Select one network (id=10), then toggle it off -> must become Selected { ids: [], include_unknown: false }
        app.update(cx, |this, cx| {
            this.toggle_history_network(10);
            cx.notify();
        });
        assert_eq!(
            app.read(cx).vm.query.history_network_selection(),
            &NetworkSelection::Selected {
                ids: vec![10],
                include_unknown: false,
            }
        );

        app.update(cx, |this, cx| {
            this.toggle_history_network(10);
            cx.notify();
        });
        window.render_frame(cx);

        assert_eq!(
            app.read(cx).vm.query.history_network_selection(),
            &NetworkSelection::Selected {
                ids: vec![],
                include_unknown: false,
            },
            "unchecking last network must NOT silently revert to AllEligible"
        );
        let ds_empty = build_history_dataset(&app.read(cx).vm);
        assert_eq!(ds_empty.shown_total(), 0);
        assert!(ds_empty.items.is_empty());

        // Explicit select-all restores AllEligible, and explicit clear restores empty Selected
        app.update(cx, |this, cx| {
            this.select_all_history_networks();
            cx.notify();
        });
        assert_eq!(
            app.read(cx).vm.query.history_network_selection(),
            &NetworkSelection::AllEligible {}
        );
        assert!(build_history_dataset(&app.read(cx).vm).shown_total() > 0);

        app.update(cx, |this, cx| {
            this.clear_history_networks();
            cx.notify();
        });
        assert_eq!(
            app.read(cx).vm.query.history_network_selection(),
            &NetworkSelection::Selected {
                ids: vec![],
                include_unknown: false,
            }
        );
        assert_eq!(build_history_dataset(&app.read(cx).vm).shown_total(), 0);
    })
    .unwrap();
}

#[gpui_kit::test]
#[cfg(windows)]
fn live_service_timezone_staging_and_real_week_month_drilldown(cx: &mut TestAppContext) {
    use netfacet_app::pipe_client::{HistoryPartKind, PipeEvent};
    use netfacet_protocol::{
        Amount, Availability, Bytes, Grain, GroupKey, Hello, HistoryResult, HistoryRow,
        HistorySummary, Page, Permissions, TimeRange,
    };
    use netfacet_view_logic::history_nav::ymd_to_ordinal;

    const HOUR_MS: i64 = 3_600_000;
    const DAY_MS: i64 = 86_400_000;
    let utc_ms = |y: i32, m: u8, d: u8, h: u8| -> i64 {
        ymd_to_ordinal(y, m, d) * DAY_MS + i64::from(h) * HOUR_MS
    };

    cx.update(gpui_kit::init);
    let mut content = None;
    let handle = cx.open_window(size(px(1280.), px(820.)), |window, cx: &mut Context<Root>| {
        let view = cx.new(|cx| {
            NetFacetApp::with_preferences_and_mode(
                Preferences::default(),
                netfacet_app::state::BackendMode::LiveService,
                false,
                window,
                cx,
            )
        });
        content = Some(view.clone());
        Root::new(view, window, cx)
    });
    let app = content.unwrap();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);

        // 1. Connect with China Standard Time -> 2026-12-10 MUST map to 2026-12-09 16:00Z .. 2026-12-10 16:00Z
        let cst_hello = Hello {
            protocol_version: netfacet_protocol::PROTOCOL_VERSION,
            service_version: "0.1.0".into(),
            service_epoch: "epoch-cst".into(),
            now_ms: utc_ms(2026, 12, 10, 4),
            history_time_zone: "China Standard Time".into(),
            permissions: Permissions {
                read: true,
                manage_machine: true,
            },
            max_frame_bytes: netfacet_protocol::MAX_FRAME_BYTES,
            components: vec![],
        };
        app.update(cx, |this, cx| {
            this.apply_pipe_event(PipeEvent::Connected(cst_hello), cx);
        });
        let cst_range = app.read(cx).history_day_range_utc(20261210, 20261210).unwrap();
        assert_eq!(cst_range.start_ms, utc_ms(2026, 12, 9, 16));
        assert_eq!(cst_range.end_ms, utc_ms(2026, 12, 10, 16));

        // 2. Connect with Eastern Standard Time -> DST 23h spring-forward & 25h fall-back preserved
        let est_hello = Hello {
            protocol_version: netfacet_protocol::PROTOCOL_VERSION,
            service_version: "0.1.0".into(),
            service_epoch: "epoch-est".into(),
            now_ms: utc_ms(2026, 11, 1, 12),
            history_time_zone: "Eastern Standard Time".into(),
            permissions: Permissions {
                read: true,
                manage_machine: true,
            },
            max_frame_bytes: netfacet_protocol::MAX_FRAME_BYTES,
            components: vec![],
        };
        app.update(cx, |this, cx| {
            this.apply_pipe_event(PipeEvent::Connected(est_hello), cx);
        });
        let spring = app.read(cx).history_day_range_utc(20260308, 20260308).unwrap();
        assert_eq!(spring.end_ms - spring.start_ms, 23 * HOUR_MS);
        let fall = app.read(cx).history_day_range_utc(20261101, 20261101).unwrap();
        assert_eq!(fall.end_ms - fall.start_ms, 25 * HOUR_MS);

        // 3. Switch back to China Standard Time & navigate to History tab -> starts query_seq, Loading=true
        let cst_hello2 = Hello {
            protocol_version: netfacet_protocol::PROTOCOL_VERSION,
            service_version: "0.1.0".into(),
            service_epoch: "epoch-cst-2".into(),
            now_ms: utc_ms(2026, 12, 10, 4),
            history_time_zone: "China Standard Time".into(),
            permissions: Permissions {
                read: true,
                manage_machine: true,
            },
            max_frame_bytes: netfacet_protocol::MAX_FRAME_BYTES,
            components: vec![],
        };
        app.update(cx, |this, cx| {
            this.vm.query.history_from_day = 20261001;
            this.vm.query.history_to_day = 20261130;
            this.apply_pipe_event(PipeEvent::Connected(cst_hello2), cx);
            this.switch_tab(NavTab::History, cx);
        });
        window.render_frame(cx);
        let active_seq = app.read(cx).vm.data.history_query_seq;
        assert!(app.read(cx).vm.data.history_loading);

        let summary = HistorySummary {
            net: Amount {
                bytes: Bytes { rx: 3000, tx: 1000 },
                availability: Availability::Complete,
                quality_flags: 0,
            },
            captured: Amount {
                bytes: Bytes { rx: 3000, tx: 1000 },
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
            covered_ms: 0,
            requested_ms: 0,
        };
        let month_trend = HistoryResult {
            query_id: "q-hist".into(),
            rule_revision: 1,
            time_zone: "China Standard Time".into(),
            effective_windows: vec![],
            resolved_grain: Grain::Month,
            summary: summary.clone(),
            page: Page {
                snapshot_id: "q-hist".into(),
                as_of_ms: 0,
                rows: vec![
                    HistoryRow {
                        interval: TimeRange {
                            start_ms: utc_ms(2026, 9, 30, 16),
                            end_ms: utc_ms(2026, 10, 31, 16),
                        },
                        local_label: "2026-10".into(),
                        utc_offset_minutes: 480,
                        key: None,
                        label: None,
                        amount: Amount {
                            bytes: Bytes { rx: 1000, tx: 400 },
                            availability: Availability::Complete,
                            quality_flags: 0,
                        },
                    },
                    HistoryRow {
                        interval: TimeRange {
                            start_ms: utc_ms(2026, 10, 31, 16),
                            end_ms: utc_ms(2026, 11, 30, 16),
                        },
                        local_label: "2026-11".into(),
                        utc_offset_minutes: 480,
                        key: None,
                        label: None,
                        amount: Amount {
                            bytes: Bytes { rx: 2000, tx: 600 },
                            availability: Availability::Complete,
                            quality_flags: 0,
                        },
                    },
                ],
                next_cursor: None,
            },
        };
        let comp = HistoryResult {
            query_id: "q-comp".into(),
            rule_revision: 1,
            time_zone: "China Standard Time".into(),
            effective_windows: vec![],
            resolved_grain: Grain::Month,
            summary,
            page: Page {
                snapshot_id: "q-comp".into(),
                as_of_ms: 0,
                rows: vec![HistoryRow {
                    interval: TimeRange {
                        start_ms: utc_ms(2026, 9, 30, 16),
                        end_ms: utc_ms(2026, 11, 30, 16),
                    },
                    local_label: String::new(),
                    utc_offset_minutes: 480,
                    key: Some(GroupKey::App(1)),
                    label: Some("Chrome".into()),
                    amount: Amount {
                        bytes: Bytes { rx: 3000, tx: 1000 },
                        availability: Availability::Complete,
                        quality_flags: 0,
                    },
                }],
                next_cursor: None,
            },
        };

        // Stale sequence is ignored
        app.update(cx, |this, cx| {
            this.apply_pipe_event(
                PipeEvent::HistoryPartLoaded {
                    query_seq: active_seq.saturating_sub(1),
                    for_overview: false,
                    part: HistoryPartKind::Trend,
                    result: Ok(month_trend.clone()),
                },
                cx,
            );
        });
        assert!(app.read(cx).vm.data.history_loading);
        assert!(app.read(cx).vm.data.history_trend.is_none());

        // Trend alone keeps history_loading = true (atomic bundle staging!)
        app.update(cx, |this, cx| {
            this.apply_pipe_event(
                PipeEvent::HistoryPartLoaded {
                    query_seq: active_seq,
                    for_overview: false,
                    part: HistoryPartKind::Trend,
                    result: Ok(month_trend),
                },
                cx,
            );
        });
        assert!(app.read(cx).vm.data.history_loading);
        assert!(app.read(cx).vm.data.history_trend.is_none());

        // Composition completes bundle -> atomically published, history_loading = false!
        app.update(cx, |this, cx| {
            this.apply_pipe_event(
                PipeEvent::HistoryPartLoaded {
                    query_seq: active_seq,
                    for_overview: false,
                    part: HistoryPartKind::Composition,
                    result: Ok(comp),
                },
                cx,
            );
        });
        window.render_frame(cx);
        assert!(!app.read(cx).vm.data.history_loading);
        assert!(app.read(cx).vm.data.history_error.is_none());

        // Click 2nd month bar ("2026-11") -> MUST drill into 20261101..=20261130 (NOT duplicated from_day!)
        window.click(("hist-day-bar", 1_usize), cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.query.history_from_day, 20261101);
        assert_eq!(app.read(cx).vm.query.history_to_day, 20261130);
    })
    .unwrap();
}

#[gpui_kit::test]
fn history_scheduler_errors_end_loading_and_allow_latest_bundle_to_publish(cx: &mut TestAppContext) {
    use netfacet_app::pipe_client::{HistoryPartKind, PipeEvent, QueryScheduler};
    use netfacet_protocol::{
        Amount, ApiError, Availability, Bytes, DataSource, Direction, ErrorCode, Grain, GroupBy,
        GroupKey, Hello, HistoryQuery, HistoryResult, HistoryRow, HistorySummary,
        HistoryView as ProtoHistoryView, NetworkSelection, Outcome, Page, PageRequest, Permissions,
        Reply, TimeRange, TrafficFilter, WeekStart,
    };
    use netfacet_view_logic::history_nav::ymd_to_ordinal;

    const HOUR_MS: i64 = 3_600_000;
    const DAY_MS: i64 = 86_400_000;
    let utc_ms = |y: i32, m: u8, d: u8, h: u8| -> i64 {
        ymd_to_ordinal(y, m, d) * DAY_MS + i64::from(h) * HOUR_MS
    };

    cx.update(gpui_kit::init);
    let mut content = None;
    let handle = cx.open_window(size(px(1280.), px(820.)), |window, cx: &mut Context<Root>| {
        let view = cx.new(|cx| {
            NetFacetApp::with_preferences_and_mode(
                Preferences::default(),
                netfacet_app::state::BackendMode::LiveService,
                false,
                window,
                cx,
            )
        });
        content = Some(view.clone());
        Root::new(view, window, cx)
    });
    let app = content.unwrap();

    let make_query = |view: ProtoHistoryView, end_ms: i64| HistoryQuery {
        traffic: TrafficFilter {
            scope: Scope::App,
            networks: NetworkSelection::AllEligible {},
            app_ids: vec![],
            direction: Direction::Total,
        },
        range: TimeRange {
            start_ms: utc_ms(2026, 12, 9, 16),
            end_ms,
        },
        daily_hours: None,
        source: DataSource::Captured,
        view,
        grain: Grain::Day,
        group_by: GroupBy::App,
        week_start: WeekStart::Monday,
        top_n: None,
        sort: vec![],
        page: PageRequest {
            limit: 500,
            cursor: None,
        },
    };
    let summary = HistorySummary {
        net: Amount {
            bytes: Bytes { rx: 2048, tx: 1024 },
            availability: Availability::Complete,
            quality_flags: 0,
        },
        captured: Amount {
            bytes: Bytes { rx: 2048, tx: 1024 },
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
        covered_ms: DAY_MS as u64,
        requested_ms: DAY_MS as u64,
    };

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let hello = Hello {
            protocol_version: netfacet_protocol::PROTOCOL_VERSION,
            service_version: "0.1.0".into(),
            service_epoch: "epoch-sched-ui".into(),
            now_ms: utc_ms(2026, 12, 10, 4),
            history_time_zone: "China Standard Time".into(),
            permissions: Permissions {
                read: true,
                manage_machine: true,
            },
            max_frame_bytes: netfacet_protocol::MAX_FRAME_BYTES,
            components: vec![],
        };
        app.update(cx, |this, cx| {
            this.vm.query.history_from_day = 20261210;
            this.vm.query.history_to_day = 20261210;
            this.apply_pipe_event(PipeEvent::Connected(hello), cx);
            this.switch_tab(NavTab::History, cx);
        });
        window.render_frame(cx);

        // 1. QueryExpired from production QueryScheduler ends history_loading and records error.
        let seq1 = app.read(cx).vm.data.history_query_seq;
        assert!(app.read(cx).vm.data.history_loading);

        let mut sched = QueryScheduler::with_max_pages(1);
        sched.enqueue_history_bundle(
            seq1,
            false,
            make_query(ProtoHistoryView::Trend, utc_ms(2026, 12, 10, 16)),
            Some(make_query(
                ProtoHistoryView::Composition,
                utc_ms(2026, 12, 10, 16),
            )),
            None,
        );
        assert!(sched.pump_next().is_some());
        sched.mark_sent(1);
        let (evs1, next1) = sched.on_response(
            1,
            Outcome::Error(ApiError {
                code: ErrorCode::QueryExpired,
                message: "历史快照已过期".into(),
                native_code: None,
                related_job_id: None,
            }),
        );
        assert!(next1.is_none(), "aborted bundle must not dispatch Composition");
        assert_eq!(evs1.len(), 1);
        app.update(cx, |this, cx| {
            for ev in evs1 {
                this.apply_pipe_event(ev, cx);
            }
        });
        assert!(!app.read(cx).vm.data.history_loading);
        assert!(app
            .read(cx)
            .vm
            .data
            .history_error
            .as_deref()
            .is_some_and(|e| e.contains("过期")));
        // Guard check: a stray Composition response for already-failed seq1 must NOT clear error or publish.
        let stray_comp = HistoryResult {
            query_id: "stray-c".into(),
            rule_revision: 1,
            time_zone: "China Standard Time".into(),
            effective_windows: vec![],
            resolved_grain: Grain::Day,
            summary: summary.clone(),
            page: Page {
                snapshot_id: "stray-c".into(),
                as_of_ms: utc_ms(2026, 12, 10, 16),
                rows: vec![],
                next_cursor: None,
            },
        };
        app.update(cx, |this, cx| {
            this.apply_pipe_event(
                PipeEvent::HistoryPartLoaded {
                    query_seq: seq1,
                    for_overview: false,
                    part: HistoryPartKind::Composition,
                    result: Ok(stray_comp),
                },
                cx,
            );
        });
        assert!(!app.read(cx).vm.data.history_loading);
        assert!(app
            .read(cx)
            .vm
            .data
            .history_error
            .as_deref()
            .is_some_and(|e| e.contains("过期")));
        assert!(app.read(cx).vm.data.history_composition.is_none());

        // 2. Next filter change hits max_pages (ResponseTooLarge) -> Loading ends cleanly.
        app.update(cx, |this, _cx| {
            this.select_all_history_networks();
        });
        let seq2 = app.read(cx).vm.data.history_query_seq;
        assert!(seq2 > seq1);
        assert!(app.read(cx).vm.data.history_loading);

        sched.enqueue_history_bundle(
            seq2,
            false,
            make_query(ProtoHistoryView::Trend, utc_ms(2026, 12, 10, 16)),
            Some(make_query(
                ProtoHistoryView::Composition,
                utc_ms(2026, 12, 10, 16),
            )),
            None,
        );
        assert!(sched.pump_next().is_some());
        sched.mark_sent(2);
        let truncated_page = HistoryResult {
            query_id: "cap-q1".into(),
            rule_revision: 1,
            time_zone: "China Standard Time".into(),
            effective_windows: vec![],
            resolved_grain: Grain::Day,
            summary: summary.clone(),
            page: Page {
                snapshot_id: "cap-q1".into(),
                as_of_ms: utc_ms(2026, 12, 10, 16),
                rows: vec![],
                next_cursor: Some("cap-q1:500".into()),
            },
        };
        let (evs2, next2) = sched.on_response(2, Outcome::Ok(Reply::History(truncated_page)));
        assert!(next2.is_none());
        app.update(cx, |this, cx| {
            for ev in evs2 {
                this.apply_pipe_event(ev, cx);
            }
        });
        assert!(!app.read(cx).vm.data.history_loading);
        assert!(app
            .read(cx)
            .vm
            .data
            .history_error
            .as_deref()
            .is_some_and(|e| e.contains("上限")));

        // 3. Latest filter change completes Trend -> Composition serially and publishes atomically!
        app.update(cx, |this, cx| {
            this.switch_tab(NavTab::History, cx);
        });
        let seq3 = app.read(cx).vm.data.history_query_seq;
        assert!(seq3 > seq2);
        assert!(app.read(cx).vm.data.history_loading);

        let mut sched_ok = QueryScheduler::new();
        sched_ok.enqueue_history_bundle(
            seq3,
            false,
            make_query(ProtoHistoryView::Trend, utc_ms(2026, 12, 10, 16)),
            Some(make_query(
                ProtoHistoryView::Composition,
                utc_ms(2026, 12, 10, 16),
            )),
            None,
        );
        assert!(sched_ok.pump_next().is_some());
        sched_ok.mark_sent(3);
        let trend_ok = HistoryResult {
            query_id: "ok-t".into(),
            rule_revision: 1,
            time_zone: "China Standard Time".into(),
            effective_windows: vec![],
            resolved_grain: Grain::Day,
            summary: summary.clone(),
            page: Page {
                snapshot_id: "ok-t".into(),
                as_of_ms: utc_ms(2026, 12, 10, 16),
                rows: vec![HistoryRow {
                    interval: TimeRange {
                        start_ms: utc_ms(2026, 12, 9, 16),
                        end_ms: utc_ms(2026, 12, 10, 16),
                    },
                    local_label: "2026-12-10".into(),
                    utc_offset_minutes: 480,
                    key: None,
                    label: None,
                    amount: Amount {
                        bytes: Bytes { rx: 2048, tx: 1024 },
                        availability: Availability::Complete,
                        quality_flags: 0,
                    },
                }],
                next_cursor: None,
            },
        };
        let (evs3_t, next3_c) = sched_ok.on_response(3, Outcome::Ok(Reply::History(trend_ok)));
        assert!(next3_c.is_some(), "Composition must start after Trend completes");
        sched_ok.mark_sent(4);
        app.update(cx, |this, cx| {
            for ev in evs3_t {
                this.apply_pipe_event(ev, cx);
            }
        });
        assert!(app.read(cx).vm.data.history_loading);

        let comp_ok = HistoryResult {
            query_id: "ok-c".into(),
            rule_revision: 1,
            time_zone: "China Standard Time".into(),
            effective_windows: vec![],
            resolved_grain: Grain::Day,
            summary,
            page: Page {
                snapshot_id: "ok-c".into(),
                as_of_ms: utc_ms(2026, 12, 10, 16),
                rows: vec![HistoryRow {
                    interval: TimeRange {
                        start_ms: utc_ms(2026, 12, 9, 16),
                        end_ms: utc_ms(2026, 12, 10, 16),
                    },
                    local_label: "2026-12-10".into(),
                    utc_offset_minutes: 480,
                    key: Some(GroupKey::App(1)),
                    label: Some("Chrome".into()),
                    amount: Amount {
                        bytes: Bytes { rx: 2048, tx: 1024 },
                        availability: Availability::Complete,
                        quality_flags: 0,
                    },
                }],
                next_cursor: None,
            },
        };
        let (evs3_c, next_done) = sched_ok.on_response(4, Outcome::Ok(Reply::History(comp_ok)));
        assert!(next_done.is_none());
        app.update(cx, |this, cx| {
            for ev in evs3_c {
                this.apply_pipe_event(ev, cx);
            }
        });
        window.render_frame(cx);
        assert!(!app.read(cx).vm.data.history_loading);
        assert!(app.read(cx).vm.data.history_error.is_none());
        assert!(app.read(cx).vm.data.history_trend.is_some());
        assert!(app.read(cx).vm.data.history_composition.is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn history_projection_other_csv_columns_and_query_expiry_bounded_retry(
    cx: &mut TestAppContext,
) {
    use netfacet_app::{
        pipe_client::{
            HistoryPartKind, JobPurpose, PipeCommand, PipeEvent,
        },
    };
    use netfacet_protocol::{
        Amount, ApiError, Availability, Bytes, ErrorCode, Grain, GroupBy, GroupKey, Hello,
        HistoryResult, HistoryRow, HistorySummary, HistoryView as ProtoHistoryView, JobAccepted,
        JobKind, PROTOCOL_VERSION, Page, Permissions, Sort, SortField, TimeRange,
    };
    use std::{path::PathBuf, time::Duration};

    let (handle, app, drivers) = open_live(cx);

    let mk_amount = |rx: u64, tx: u64| Amount {
        bytes: Bytes { rx, tx },
        availability: Availability::Complete,
        quality_flags: 0,
    };
    let mk_summary = |rx: u64, tx: u64, covered_ms: u64| HistorySummary {
        net: mk_amount(rx, tx),
        captured: mk_amount(rx, tx),
        srum: Amount {
            bytes: Bytes::default(),
            availability: Availability::NoData,
            quality_flags: 0,
        },
        excluded_bytes: Bytes::default(),
        hidden_bytes: Bytes::default(),
        covered_ms,
        requested_ms: covered_ms,
    };
    let mk_trend = |qid: &str, grain: Grain, local_label: &str| HistoryResult {
        query_id: qid.into(),
        rule_revision: 1,
        resolved_grain: grain,
        time_zone: "China Standard Time".into(),
        effective_windows: vec![TimeRange {
            start_ms: 1_765_324_800_000,
            end_ms: 1_765_328_400_000,
        }],
        summary: mk_summary(3000, 1000, 3_600_000),
        page: Page {
            rows: vec![HistoryRow {
                interval: TimeRange {
                    start_ms: 1_765_324_800_000,
                    end_ms: 1_765_328_400_000,
                },
                local_label: local_label.into(),
                utc_offset_minutes: 480,
                key: None,
                label: None,
                amount: mk_amount(3000, 1000),
            }],
            next_cursor: None,
            snapshot_id: format!("snap-{qid}"),
            as_of_ms: 1_765_368_000_000,
        },
    };
    let mk_comp_with_other = |qid: &str| HistoryResult {
        query_id: qid.into(),
        rule_revision: 1,
        resolved_grain: Grain::Auto,
        time_zone: "China Standard Time".into(),
        effective_windows: vec![TimeRange {
            start_ms: 1_765_296_000_000,
            end_ms: 1_765_382_400_000,
        }],
        summary: mk_summary(3000, 1000, 86_400_000),
        page: Page {
            rows: vec![
                HistoryRow {
                    interval: TimeRange { start_ms: 0, end_ms: 0 },
                    local_label: String::new(),
                    utc_offset_minutes: 480,
                    key: Some(GroupKey::App(1)),
                    label: Some("Chrome".into()),
                    amount: mk_amount(2000, 600),
                },
                HistoryRow {
                    interval: TimeRange { start_ms: 0, end_ms: 0 },
                    local_label: String::new(),
                    utc_offset_minutes: 480,
                    key: Some(GroupKey::Other),
                    label: Some("Other (including hidden)".into()),
                    amount: mk_amount(1000, 400),
                },
            ],
            next_cursor: None,
            snapshot_id: format!("snap-{qid}"),
            as_of_ms: 1_765_368_000_000,
        },
    };

    drivers.borrow()[0].push_event(PipeEvent::Connected(Hello {
        protocol_version: PROTOCOL_VERSION,
        service_version: "0.1.0".into(),
        service_epoch: "epoch-hist".into(),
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

    // Breakdown TopN/sort & Table group_by/sort drive the real HistoryQuery + Other note.
    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("nav-tab", NavTab::History as usize), cx);
        window.render_frame(cx);
        let _ = drivers.borrow()[0].drain_commands();

        window.click("hv-comp", cx);
        window.render_frame(cx);
        let seq = app.read(cx).vm.data.history_query_seq;
        drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
            query_seq: seq,
            for_overview: false,
            part: HistoryPartKind::Trend,
            result: Ok(mk_trend("q-t1", Grain::Day, "2026-12-10")),
        });
        drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
            query_seq: seq,
            for_overview: false,
            part: HistoryPartKind::Composition,
            result: Ok(mk_comp_with_other("q-c1")),
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("hist-other-note").is_some(),
            "Breakdown must explicitly explain the Other remainder bucket"
        );
        let _ = drivers.borrow()[0].drain_commands();

        // Click Top 10 & Sort by Download -> must emit HistoryQuery with top_n=10 & sort=RxBytes.
        window.click("hb-top10", cx);
        window.click("hb-sort-down", cx);
        window.render_frame(cx);
        let cmds = drivers.borrow()[0].drain_commands();
        let last_comp = cmds
            .iter()
            .rev()
            .find_map(|c| match c {
                PipeCommand::FetchHistoryBundle {
                    for_overview: false,
                    trend: q, composition: None,
                    ..
                } => Some(q.clone()),
                _ => None,
            })
            .expect("changing Breakdown TopN/sort must re-query service");
        assert_eq!(last_comp.view, ProtoHistoryView::Composition);
        assert_eq!(last_comp.top_n, Some(10));
        assert_eq!(
            last_comp.sort,
            vec![Sort {
                field: SortField::RxBytes,
                descending: true
            }]
        );

        // Switch to Table -> must emit ProtoHistoryView::Details with group_by + sort.
        window.click("hv-table", cx);
        window.render_frame(cx);
        let seq_tbl = app.read(cx).vm.data.history_query_seq;
        drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
            query_seq: seq_tbl,
            for_overview: false,
            part: HistoryPartKind::Trend,
            result: Ok(mk_trend("q-t-tbl", Grain::Day, "2026-12-10")),
        });
        drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
            query_seq: seq_tbl,
            for_overview: false,
            part: HistoryPartKind::Composition,
            result: Ok(mk_comp_with_other("q-c-tbl")),
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let _ = drivers.borrow()[0].drain_commands();
        window.click("ht-gb-host", cx);
        window.click("ht-sort-rx", cx);
        window.render_frame(cx);
        let cmds = drivers.borrow()[0].drain_commands();
        let last_det = cmds
            .iter()
            .rev()
            .find_map(|c| match c {
                PipeCommand::FetchHistoryBundle {
                    for_overview: false,
                    trend: q, composition: None,
                    ..
                } => Some(q.clone()),
                _ => None,
            })
            .expect("changing Table group_by/sort must re-query service");
        assert_eq!(last_det.view, ProtoHistoryView::Details);
        assert_eq!(last_det.group_by, GroupBy::Host);
        assert_eq!(last_det.top_n, None);
        assert_eq!(
            last_det.sort,
            vec![Sort {
                field: SortField::RxBytes,
                descending: true
            }]
        );
    })
    .unwrap();

    // Hourly Trend CSV export requests local_label, start_ms, end_ms, utc_offset_minutes.
    cx.update_window(handle.into(), |_, window, cx| {
        window.click("hv-trend", cx);
        window.render_frame(cx);
        window.click("gran-hour", cx);
        window.render_frame(cx);
        let seq = drivers.borrow()[0].drain_commands().into_iter().rev().find_map(|cmd| {
            match cmd {
                PipeCommand::FetchHistoryBundle { query_seq, for_overview: false, trend,
                    composition: None, calendar: None } if trend.grain == Grain::Hour => Some(query_seq),
                _ => None,
            }
        }).expect("changing grain should fetch only the trend");
        assert!(window.try_find("hist-trend-loading").is_none());
        assert!(window.try_find("hist-trend-bars").is_some());
        drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
            query_seq: seq,
            for_overview: false,
            part: HistoryPartKind::Trend,
            result: Ok(mk_trend("q-hour-1", Grain::Hour, "2026-12-10 08:00 +08:00")),
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, _window, cx| {
        app.update(cx, |this, cx| {
            this.trigger_live_history_export_to_path(PathBuf::from("out1.csv"), cx);
        });
        let cmds = drivers.borrow()[0].drain_commands();
        let (qid, cols) = cmds
            .iter()
            .find_map(|c| match c {
                PipeCommand::StartHistoryExport { query_id, columns } => {
                    Some((query_id.clone(), columns.clone()))
                }
                _ => None,
            })
            .expect("fresh export must emit StartHistoryExport immediately");
        assert_eq!(qid, "q-hour-1");
        assert!(cols.iter().any(|c| c == "local_label"));
        assert!(cols.iter().any(|c| c == "start_ms"));
        assert!(cols.iter().any(|c| c == "end_ms"));
        assert!(cols.iter().any(|c| c == "utc_offset_minutes"));
        assert!(!cols.iter().any(|c| c == "label"));

        // Service accepts export -> consumes q-hour-1 (60s queue lease on backend).
        drivers.borrow()[0].push_event(PipeEvent::JobAccepted {
            purpose: JobPurpose::HistoryExport,
            result: Ok(JobAccepted {
                job_id: 901,
                kind: JobKind::HistoryExport,
            }),
        });
    })
    .unwrap();
    cx.run_until_parked();

    // refreshes view ONCE and exports new query_id.
    cx.update_window(handle.into(), |_, _window, cx| {
        let _ = drivers.borrow()[0].drain_commands();
        app.update(cx, |this, cx| {
            this.trigger_live_history_export_to_path(PathBuf::from("out2.csv"), cx);
        });
        let cmds = drivers.borrow()[0].drain_commands();
        assert!(
            cmds.iter()
                .any(|c| matches!(c, PipeCommand::FetchHistoryBundle { for_overview: false, .. })),
            "repeat export on consumed query_id must refresh current history view first"
        );
        assert!(
            !cmds
                .iter()
                .any(|c| matches!(c, PipeCommand::StartHistoryExport { .. })),
            "must NOT submit consumed query_id"
        );

        // Deliver refreshed history bundle -> automatically dispatches StartHistoryExport with q-hour-2.
        let seq = app.read(cx).vm.data.history_query_seq;
        drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
            query_seq: seq,
            for_overview: false,
            part: HistoryPartKind::Trend,
            result: Ok(mk_trend("q-hour-2", Grain::Hour, "2026-12-10 09:00 +08:00")),
        });
        drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
            query_seq: seq,
            for_overview: false,
            part: HistoryPartKind::Composition,
            result: Ok(mk_comp_with_other("q-comp-2")),
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, _window, _cx| {
        let cmds = drivers.borrow()[0].drain_commands();
        assert!(cmds.iter().any(|c| matches!(
            c,
            PipeCommand::StartHistoryExport { query_id, .. } if query_id == "q-hour-2"
        )));

        // If refreshed export ALSO receives QueryExpired, frontend MUST HARD STOP (no infinite loop!).
        drivers.borrow()[0].push_event(PipeEvent::JobAccepted {
            purpose: JobPurpose::HistoryExport,
            result: Err(ApiError {
                code: ErrorCode::QueryExpired,
                message: "expired again".into(),
                native_code: None,
                related_job_id: None,
            }),
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, _window, cx| {
        let cmds = drivers.borrow()[0].drain_commands();
        assert!(
            cmds.is_empty(),
            "repeated QueryExpired after single refresh MUST stop retrying (no infinite retry)"
        );
        let toast = app.read(cx).vm.view.status_toast.clone().unwrap_or_default();
        assert!(toast.contains("停止重试"), "unexpected toast: {toast}");

        // Slow-dialog expiry (TTL=0) triggers a single refresh on demand.
        app.update(cx, |this, cx| {
            this.set_history_export_ttl_for_test(Duration::ZERO);
            this.trigger_live_history_export_to_path(PathBuf::from("out3.csv"), cx);
        });
        let cmds = drivers.borrow()[0].drain_commands();
        assert!(cmds
            .iter()
            .any(|c| matches!(c, PipeCommand::FetchHistoryBundle { for_overview: false, .. })));
    })
    .unwrap();
}

#[gpui_kit::test]
#[cfg(windows)]
fn full_history_snapshot_notification_kind_requery_and_custom_hours(
    cx: &mut TestAppContext,
) {
    use netfacet_app::{
        pipe_client::{PipeCommand, PipeEvent},
    };
    use netfacet_protocol::{
        DailyHours, DataSource, Direction, GroupBy, Hello, NetworkSelection, NotificationKind,
        PROTOCOL_VERSION, Permissions, Scope, SortField,
    };
    use netfacet_view_logic::history_nav::{Granularity, HistoryView};

    let (handle, app, drivers) = open_live(cx);

    drivers.borrow()[0].push_event(PipeEvent::Connected(Hello {
        protocol_version: PROTOCOL_VERSION,
        service_version: "0.1.0".into(),
        service_epoch: "epoch-151718".into(),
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

    cx.update_window(handle.into(), |_, window, cx| {
        // Full 18-field snapshot capture & restore round-trip.
        let snap = app.update(cx, |this, _| {
            this.vm.query.history_from_day = 20261209;
            this.vm.query.history_to_day = 20261210;
            this.vm.query.history_exact_hours = Some((9, 17));
            this.vm.query.history_daily_hours = Some((22, 6));
            this.vm.query.history_direction = Direction::Upload;
            this.vm.query.history_scope = Scope::Proxy;
            this.vm.query.history_source = DataSource::CapturedWithSrumBeforeInstall;
            this.vm.query.history_nets_by_scope.insert(
                Scope::Proxy,
                NetworkSelection::Selected {
                    ids: vec![11],
                    include_unknown: true,
                },
            );
            this.vm.query.history_granularity = Granularity::Hour;
            this.vm.query.history_view = HistoryView::Table;
            this.vm.query.history_trend_line = true;
            this.vm.query.history_breakdown_limit = Some(10);
            this.vm.query.history_breakdown_sort = Direction::Download;
            this.vm.query.history_table_group_by = GroupBy::Host;
            this.vm.query.history_table_sort_field = SortField::RxBytes;
            this.vm.query.history_table_sort_desc = false;
            this.vm.query.history_drill_app_id = Some(42);
            this.capture_history_snapshot()
        });

        app.update(cx, |this, cx| {
            // Mutate every single field away from snapshot.
            this.vm.query.history_from_day = 20261101;
            this.vm.query.history_to_day = 20261130;
            this.vm.query.history_exact_hours = None;
            this.vm.query.history_daily_hours = None;
            this.vm.query.history_direction = Direction::Total;
            this.vm.query.history_scope = Scope::App;
            this.vm.query.history_source = DataSource::Captured;
            this.vm.query.history_granularity = Granularity::Day;
            this.vm.query.history_view = HistoryView::Trend;
            this.vm.query.history_trend_line = false;
            this.vm.query.history_breakdown_limit = None;
            this.vm.query.history_breakdown_sort = Direction::Total;
            this.vm.query.history_table_group_by = GroupBy::App;
            this.vm.query.history_table_sort_field = SortField::TotalBytes;
            this.vm.query.history_table_sort_desc = true;
            this.vm.query.history_drill_app_id = None;

            this.restore_history_snapshot(snap.clone(), window, cx);
        });
        assert_eq!(app.read(cx).capture_history_snapshot(), snap);
        assert_eq!(
            app.read(cx).hist_exact_from_input.read(cx).value().as_str(),
            "09"
        );
        assert_eq!(
            app.read(cx).hist_exact_to_input.read(cx).value().as_str(),
            "17"
        );
        assert_eq!(
            app.read(cx).hist_daily_from_input.read(cx).value().as_str(),
            "22"
        );
        assert_eq!(
            app.read(cx).hist_daily_to_input.read(cx).value().as_str(),
            "06"
        );

        // Notification kind filter triggers a real service re-query with `kinds`.
        window.click(("nav-tab", NavTab::Notifications as usize), cx);
        window.render_frame(cx);
        let _ = drivers.borrow()[0].drain_commands();

        window.click("nk-dev", cx);
        window.render_frame(cx);
        let cmds = drivers.borrow()[0].drain_commands();
        assert!(
            cmds.iter().any(|c| matches!(
                c,
                PipeCommand::FetchNotifications { query, .. }
                    if query.kinds == vec![NotificationKind::DeviceSeen]
            )),
            "clicking notification kind filter must emit real FetchNotifications with kinds=[DeviceSeen]"
        );

        window.click("nk-all", cx);
        window.render_frame(cx);
        let cmds = drivers.borrow()[0].drain_commands();
        assert!(cmds.iter().any(|c| matches!(
            c,
            PipeCommand::FetchNotifications { query, .. } if query.kinds.is_empty()
        )));

        // Custom exact continuous hours & cross-midnight daily hours inputs + validation.
        app.update(cx, |this, _| {
            this.vm.query.history_from_day = 20261210;
            this.vm.query.history_to_day = 20261210;
            this.vm.query.history_exact_hours = None;
            this.vm.query.history_daily_hours = None;
            this.vm.query.history_scope = Scope::App;
            this.vm.query.history_source = DataSource::Captured;
            this.vm.query.history_view = HistoryView::Trend;
        });
        window.click(("nav-tab", NavTab::History as usize), cx);
        window.render_frame(cx);
        let _ = drivers.borrow()[0].drain_commands();

        // Single-day inverted exact hours (18..09) must fail validation.
        let ef_inp = app.read(cx).hist_exact_from_input.clone();
        let et_inp = app.read(cx).hist_exact_to_input.clone();
        ef_inp.update(cx, |i, cx| i.set_value("18", window, cx));
        et_inp.update(cx, |i, cx| i.set_value("09", window, cx));
        window.click("hist-exact-hours-btn", cx);
        window.render_frame(cx);
        window.click("hist-exact-apply", cx);
        window.render_frame(cx);
        assert!(
            window.try_find("hist-exact-error").is_some(),
            "single-day inverted exact hours must show validation error"
        );
        assert!(drivers.borrow()[0].drain_commands().is_empty());

        // Multi-day continuous exact hours (20261209 22:00 ~ 20261210 06:00 = 8h span) succeeds!
        app.update(cx, |this, _| {
            this.vm.query.history_from_day = 20261209;
            this.vm.query.history_to_day = 20261210;
        });
        ef_inp.update(cx, |i, cx| i.set_value("22", window, cx));
        et_inp.update(cx, |i, cx| i.set_value("06", window, cx));
        window.render_frame(cx);
        window.click("hist-exact-apply", cx);
        window.render_frame(cx);
        assert!(window.try_find("hist-exact-error").is_none());
        assert_eq!(app.read(cx).vm.query.history_exact_hours, Some((22, 6)));
        let cmds = drivers.borrow()[0].drain_commands();
        let trend_q = cmds
            .iter()
            .find_map(|c| match c {
                PipeCommand::FetchHistoryBundle {
                    for_overview: false,
                    trend,
                    ..
                } => Some(trend.clone()),
                _ => None,
            })
            .expect("valid multi-day exact hours must re-query history");
        assert_eq!(
            trend_q.range.end_ms - trend_q.range.start_ms,
            8 * 3_600_000,
            "2026-12-09 22:00 to 2026-12-10 06:00 CST must be exactly 8 hours"
        );

        // Cross-midnight daily window input: identical 14..14 rejected; 22..6 accepted.
        let df_inp = app.read(cx).hist_daily_from_input.clone();
        let dt_inp = app.read(cx).hist_daily_to_input.clone();
        df_inp.update(cx, |i, cx| i.set_value("14", window, cx));
        dt_inp.update(cx, |i, cx| i.set_value("14", window, cx));
        window.click("hist-daily-hours-btn", cx);
        window.render_frame(cx);
        window.click("hist-daily-apply", cx);
        window.render_frame(cx);
        assert!(window.try_find("hist-daily-error").is_some());
        assert!(drivers.borrow()[0].drain_commands().is_empty());

        df_inp.update(cx, |i, cx| i.set_value("22", window, cx));
        dt_inp.update(cx, |i, cx| i.set_value("06", window, cx));
        window.render_frame(cx);
        window.click("hist-daily-apply", cx);
        window.render_frame(cx);
        assert!(window.try_find("hist-daily-error").is_none());
        assert_eq!(app.read(cx).vm.query.history_daily_hours, Some((22, 6)));
        let cmds = drivers.borrow()[0].drain_commands();
        assert!(cmds.iter().any(|c| matches!(
            c,
            PipeCommand::FetchHistoryBundle {
                for_overview: false,
                trend,
                ..
            } if trend.daily_hours == Some(DailyHours { from_hour: 22, to_hour: 6 })
        )));
    })
    .unwrap();
}

#[gpui_kit::test]
fn history_vertical_sections_anchor_nav_and_trend_axes(cx: &mut TestAppContext) {
    use netfacet_view_logic::history_nav::HistoryView;

    let (handle, app) = open_netfacet(cx);

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("nav-tab", NavTab::History as usize), cx);
        window.render_frame(cx);

        assert!(window.try_find("hist-vertical-nav").is_some());
        assert!(window.try_find("hist-sections-scroll").is_some());
        for sec in [
            "hist-sec-trend",
            "hist-sec-breakdown",
            "hist-sec-calendar",
            "hist-sec-treemap",
            "hist-sec-table",
        ] {
            assert!(
                window.try_find(sec).is_some(),
                "History vertical section {sec} must be mounted for continuous scroll + anchor nav"
            );
        }

        // Bar mode has Y-axis ticks & unit
        assert!(window.try_find("hist-trend-y-axis").is_some());
        assert!(window.try_find("hist-trend-bars").is_some());

        // Switch to Line mode -> has Y-axis, line plot canvas, and X-axis time ticks
        window.click("hist-trend-mode-line", cx);
        window.render_frame(cx);
        assert!(window.try_find("hist-trend-y-axis").is_some());
        assert!(window.try_find("hist-trend-line-canvas").is_some());
        assert!(window.try_find("hist-trend-x-axis").is_some());

        // Vertical anchor nav clicks update active section cleanly
        for (btn, expected) in [
            ("hv-comp", HistoryView::Breakdown),
            ("hv-cal", HistoryView::Calendar),
            ("hv-tree", HistoryView::Treemap),
            ("hv-table", HistoryView::Table),
            ("hv-trend", HistoryView::Trend),
        ] {
            window.click(btn, cx);
            window.render_frame(cx);
            assert_eq!(app.read(cx).vm.query.history_view, expected);
        }
    })
    .unwrap();
}

#[gpui_kit::test]
#[cfg(windows)]
fn history_five_sections_isolation_export_calendar_grain_and_tile_layout(
    cx: &mut TestAppContext,
) {
    use netfacet_app::{
        pipe_client::{HistoryPartKind, PipeCommand, PipeEvent},
    };
    use netfacet_protocol::*;

    let make_res = |id: &str, grain: Grain, rows: Vec<HistoryRow>| {
        let zero = Amount {
            bytes: Bytes::default(),
            availability: Availability::Complete,
            quality_flags: 0,
        };
        HistoryResult {
            query_id: id.to_string(),
            rule_revision: 1,
            time_zone: "China Standard Time".into(),
            effective_windows: vec![],
            resolved_grain: grain,
            summary: HistorySummary {
                net: Amount {
                    bytes: Bytes {
                        rx: 4_000_000_000,
                        tx: 1_500_000_000,
                    },
                    availability: Availability::Complete,
                    quality_flags: 0,
                },
                captured: zero,
                srum: zero,
                excluded_bytes: Bytes::default(),
                hidden_bytes: Bytes::default(),
                covered_ms: 86_400_000,
                requested_ms: 86_400_000,
            },
            page: Page {
                rows,
                next_cursor: None,
                snapshot_id: id.to_string(),
                as_of_ms: 0,
            },
        }
    };

    let (handle, app, drivers) = open_live(cx);
    let now_cst = jiff::tz::TimeZone::UTC
        .to_timestamp(jiff::civil::date(2026, 12, 10).at(4, 0, 0, 0))
        .unwrap()
        .as_millisecond();
    drivers.borrow()[0].push_event(PipeEvent::Connected(Hello {
        protocol_version: PROTOCOL_VERSION,
        service_version: "0.1.0".into(),
        service_epoch: "hist-5sec".into(),
        now_ms: now_cst,
        history_time_zone: "China Standard Time".into(),
        permissions: Permissions {
            read: true,
            manage_machine: false,
        },
        max_frame_bytes: MAX_FRAME_BYTES,
        components: vec![],
    }));
    cx.run_until_parked();

    // Open History with 7-day range (2026-12-04..2026-12-10) -> Wave 1 fetches Trend + Breakdown (App)
    cx.update_window(handle.into(), |_, window, cx| {
        app.update(cx, |this, _| {
            this.vm.query.history_from_day = 20261204;
            this.vm.query.history_to_day = 20261210;
        });
        drivers.borrow()[0].drain_commands();
        window.click(("nav-tab", NavTab::History as usize), cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    let wave1_seq = cx.update(|cx| app.read(cx).vm.data.history_query_seq);
    let day_interval = |y: i16, m: i8, d: i8| {
        let start = jiff::tz::TimeZone::UTC
            .to_timestamp(jiff::civil::date(y, m, d).at(0, 0, 0, 0))
            .unwrap()
            .as_millisecond()
            - 8 * 3_600_000;
        TimeRange {
            start_ms: start,
            end_ms: start + 86_400_000,
        }
    };
    let app_rows = vec![HistoryRow {
        interval: TimeRange {
            start_ms: day_interval(2026, 12, 4).start_ms,
            end_ms: day_interval(2026, 12, 10).end_ms,
        },
        local_label: "2026-12-04..2026-12-10".into(),
        utc_offset_minutes: 480,
        key: Some(GroupKey::App(1)),
        label: Some("Google Chrome".into()),
        amount: Amount {
            bytes: Bytes {
                rx: 4_000_000_000,
                tx: 1_500_000_000,
            },
            availability: Availability::Complete,
            quality_flags: 0,
        },
    }];
    let daily_rows = vec![
        HistoryRow {
            interval: day_interval(2026, 12, 8),
            local_label: "2026-12-08".into(),
            utc_offset_minutes: 480,
            key: None,
            label: Some("2026-12-08".into()),
            amount: Amount {
                bytes: Bytes::default(),
                availability: Availability::NoData,
                quality_flags: 0,
            },
        },
        HistoryRow {
            interval: day_interval(2026, 12, 9),
            local_label: "2026-12-09".into(),
            utc_offset_minutes: 480,
            key: None,
            label: Some("2026-12-09".into()),
            amount: Amount {
                bytes: Bytes::default(),
                availability: Availability::Complete,
                quality_flags: 0,
            },
        },
        HistoryRow {
            interval: day_interval(2026, 12, 10),
            local_label: "2026-12-10".into(),
            utc_offset_minutes: 480,
            key: None,
            label: Some("2026-12-10".into()),
            amount: Amount {
                bytes: Bytes {
                    rx: 4_500_000_000,
                    tx: 1_070_000_000,
                },
                availability: Availability::Complete,
                quality_flags: 0,
            },
        },
    ];

    // Complete Wave 1 (Trend + Breakdown App) -> Breakdown owns "wave1-breakdown-q"
    drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
        query_seq: wave1_seq,
        for_overview: false,
        part: HistoryPartKind::Trend,
        result: Ok(make_res("wave1-trend-q", Grain::Day, daily_rows.clone())),
    });
    drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
        query_seq: wave1_seq,
        for_overview: false,
        part: HistoryPartKind::Composition,
        result: Ok(make_res("wave1-breakdown-q", Grain::Day, app_rows.clone())),
    });
    cx.run_until_parked();

    // Switch to Table and select GroupBy::Host -> Table fetches its OWN Composition/Host query_id
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("hv-table", cx);
        window.render_frame(cx);
        drivers.borrow()[0].drain_commands();
        window.click("ht-gb-host", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    let table_cmds = drivers.borrow()[0].drain_commands();
    let table_host_seq = table_cmds
        .iter()
        .find_map(|c| match c {
            PipeCommand::FetchHistoryBundle {
                query_seq,
                for_overview: false,
                trend: comp, composition: None,
                ..
            } if comp.group_by == GroupBy::Host => Some(*query_seq),
            _ => None,
        })
        .expect("Table Host grouping must dispatch Composition(GroupBy::Host)");

    let host_rows = vec![HistoryRow {
        interval: TimeRange {
            start_ms: day_interval(2026, 12, 4).start_ms,
            end_ms: day_interval(2026, 12, 10).end_ms,
        },
        local_label: "2026-12-04..2026-12-10".into(),
        utc_offset_minutes: 480,
        key: Some(GroupKey::Host("cdn.example.com".into())),
        label: Some("cdn.example.com".into()),
        amount: Amount {
            bytes: Bytes {
                rx: 2_000_000_000,
                tx: 500_000_000,
            },
            availability: Availability::Complete,
            quality_flags: 0,
        },
    }];
    drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
        query_seq: table_host_seq,
        for_overview: false,
        part: HistoryPartKind::Trend,
        result: Ok(make_res("table-host-q", Grain::Day, host_rows)),
    });
    cx.run_until_parked();

    // Breakdown snapshot MUST STILL own "wave1-breakdown-q", NEVER overwritten by "table-host-q"!
    cx.update_window(handle.into(), |_, window, cx| {
        let secs = &app.read(cx).vm.data.history_sections;
        assert_eq!(
            secs.breakdown.as_ref().map(|s| s.result.query_id.as_str()),
            Some("wave1-breakdown-q"),
            "Table Host refresh must NEVER clobber Breakdown snapshot"
        );
        assert_eq!(
            secs.table.as_ref().map(|s| s.result.query_id.as_str()),
            Some("table-host-q")
        );

        window.render_frame(cx);
        let header_y = window.find("ht-sort-tx").bounds().origin.y;
        window.click("ht-sort-tx", cx);
        window.render_frame(cx);
        assert_eq!(window.find("ht-sort-tx").bounds().origin.y, header_y);
        assert!(window.try_find("hist-table-status").is_none());
        assert_eq!(app.read(cx).vm.data.history_sections.table.as_ref().unwrap().result.query_id,
            "table-host-q", "keep rows while replacement sort is pending");

        // Navigate back to Breakdown and export CSV -> MUST bind Breakdown's query_id, NOT Table's Host query_id!
        window.click("hv-comp", cx);
        window.render_frame(cx);
        drivers.borrow()[0].drain_commands();
        app.update(cx, |this, cx| {
            this.trigger_live_history_export_to_path(PathBuf::from("breakdown_only.csv"), cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let export_cmds = drivers.borrow()[0].drain_commands();
    let exported_qid = export_cmds
        .iter()
        .find_map(|c| match c {
            PipeCommand::StartHistoryExport { query_id, .. } => Some(query_id.clone()),
            _ => None,
        })
        .expect("Breakdown CSV export must dispatch StartHistoryExport");
    assert_eq!(
        exported_qid, "wave1-breakdown-q",
        "Breakdown export MUST use Breakdown query_id, NEVER Table Host query_id"
    );

    // Calendar grain honesty: single-day range with ONLY Grain::Hour Trend (NO Calendar Grain::Day)
    // must NEVER render fabricated 0 B calendar day tiles!
    cx.update_window(handle.into(), |_, window, cx| {
        app.update(cx, |this, cx| {
            this.vm.query.history_from_day = 20261210;
            this.vm.query.history_to_day = 20261210;
            this.vm.query.history_granularity = Granularity::Hour;
            this.vm.data.history_sections.clear_all();
            let range = this.history_day_range_utc(20261210, 20261210).unwrap();
            let trend_fp = netfacet_app::state::build_history_section_query(
                &this.vm.query,
                this.vm.prefs.week_start,
                range,
                netfacet_view_logic::history_nav::HistoryView::Trend,
            );
            this.vm.data.history_sections.set(
                netfacet_view_logic::history_nav::HistoryView::Trend,
                netfacet_app::state::HistorySectionSnapshot {
                    fingerprint: trend_fp,
                    result: make_res("hourly-trend-only", Grain::Hour, vec![]),
                    fetched_at: std::time::Instant::now(),
                },
            );
            cx.notify();
        });
        window.render_frame(cx);
        assert!(
            window.try_find(("hist-cal-day", 20261210_usize)).is_none(),
            "Calendar must NEVER draw fabricated 0 B day cells when only Grain::Hour Trend exists"
        );
        assert!(
            window.try_find("hist-cal-unavailable").is_some()
                || window.try_find("hist-cal-loading").is_some(),
            "Calendar must show explicit loading/unavailable state when daily snapshot is absent"
        );

        // Now deliver a genuine Grain::Day Calendar snapshot -> day tiles render, hover updates
        // readout (not crammed inside tile), and click drills into that exact day!
        app.update(cx, |this, cx| {
            this.vm.query.history_from_day = 20261204;
            this.vm.query.history_to_day = 20261210;
            this.vm.query.history_granularity = Granularity::Auto;
            let range = this.history_day_range_utc(20261204, 20261210).unwrap();
            let cal_fp = netfacet_app::state::build_history_section_query(
                &this.vm.query,
                this.vm.prefs.week_start,
                range,
                netfacet_view_logic::history_nav::HistoryView::Calendar,
            );
            this.vm.data.history_sections.set(
                netfacet_view_logic::history_nav::HistoryView::Calendar,
                netfacet_app::state::HistorySectionSnapshot {
                    fingerprint: cal_fp,
                    result: make_res("cal-day-real", Grain::Day, daily_rows.clone()),
                    fetched_at: std::time::Instant::now(),
                },
            );
            cx.notify();
        });
        window.render_frame(cx);
        let tile = window.find(("hist-cal-day", 20261210_usize)).bounds();
        assert!(
            f32::from(tile.size.width) >= 34.0 && f32::from(tile.size.height) >= 30.0,
            "Calendar day tile must keep clean compact dimensions"
        );
        assert!(window.try_find("hist-cal-hover-readout").is_none(), "Calendar guidance must not occupy a persistent extra row");
        window.hover(("hist-cal-day", 20261210_usize), cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.view.history_calendar_hovered, Some(20261210));
        window.click(("hist-cal-day", 20261210_usize), cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.view.history_calendar_selected, Some(20261210));
        window.click("hist-cal-hours", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.query.history_from_day, 20261210);
        assert_eq!(app.read(cx).vm.query.history_to_day, 20261210);
    })
    .unwrap();
}
