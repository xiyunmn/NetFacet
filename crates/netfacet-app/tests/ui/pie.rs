use super::*;

#[gpui_kit::test]
fn overview_pie_sync_hover_and_strict_scope_honesty(cx: &mut TestAppContext) {
    use std::{cell::RefCell, rc::Rc};
    use netfacet_app::{
        pipe_client::{HistoryPartKind, PipeClientHandle, PipeCommand, PipeEvent},
        state::BackendMode,
        views::other_pages::build_overview_app_breakdown,
    };
    use netfacet_protocol::{
        Amount, Availability, Bytes, Grain, GroupKey, Hello, HistoryResult, HistoryRow,
        HistorySummary, PROTOCOL_VERSION, Page, Permissions, TimeRange,
    };
    use netfacet_view_logic::overview_pie::OverviewPieState;

    // Part A: Demo mode synchronized Ranking + Pie + bidirectional hover + non-app scope guard
    let (handle, app) = open_netfacet(cx);
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("ov-app-pie").is_some(),
            "Overview must render real app pie chart in Scope::App"
        );
        assert!(window.try_find("ov-non-app-scope-card").is_none());

        let bd = build_overview_app_breakdown(&app.read(cx).vm);
        assert_eq!(bd.state, OverviewPieState::Ready);
        assert!(!bd.slices.is_empty());
        let first_app_id = bd.slices[0].app_id.expect("top slice must be an app");

        // Hover ranking row -> highlights synchronized pie slice with ZERO floating hover popup
        // (all slice info is rendered directly on permanent outer callout labels + center readout).
        window.hover(("ov-rank", first_app_id as u64), cx);
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).vm.view.overview_pie_hovered,
            Some(bd.slices[0].slice_key())
        );
        assert!(
            window.try_find("ov-pie-hover-card").is_none(),
            "Pie floating hover popup MUST stay removed; permanent callout labels replace it"
        );

        // Switching to Physical, Virtual, Unattributed must NEVER draw a fake app pie chart!
        for non_app_scope in [Scope::Physical, Scope::Virtual, Scope::Unattributed] {
            app.update(cx, |this, cx| {
                this.vm.query.overview_scope = non_app_scope;
                this.vm.view.overview_pie_hovered = None;
                cx.notify();
            });
            window.render_frame(cx);
            assert!(
                window.try_find("ov-app-pie").is_none(),
                "Scope {non_app_scope:?} must NEVER render a fake app pie chart"
            );
            assert!(
                window.try_find("ov-non-app-scope-card").is_some(),
                "Scope {non_app_scope:?} must render explicit non-app scope card"
            );
        }
    })
    .unwrap();

    // Part B: LiveService mode — NoData / Disabled / 0 B never fabricate slices; full unpaginated Composition renders exact slices
    let drivers = Rc::new(RefCell::new(Vec::new()));
    let drivers_cb = drivers.clone();
    let mut live_app = None;
    let live_handle = cx.open_window(size(px(1280.), px(820.)), |window, cx: &mut Context<Root>| {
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
                drivers_cb.borrow_mut().push(driver);
                pipe
            });
            app.start_live_backend(cx);
            app
        });
        live_app = Some(view.clone());
        Root::new(view, window, cx)
    });
    let live_app = live_app.unwrap();

    drivers.borrow()[0].push_event(PipeEvent::Connected(Hello {
        protocol_version: PROTOCOL_VERSION,
        service_version: "0.1.0".into(),
        service_epoch: "epoch-pie".into(),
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

    // Confirm Overview requests complete unpaginated Composition (`top_n: None`, `limit >= 500`)
    let init_cmds = drivers.borrow()[0].drain_commands();
    let (ov_seq, cq) = init_cmds
        .iter()
        .find_map(|c| match c {
            PipeCommand::FetchHistoryBundle {
                query_seq,
                for_overview: true,
                composition: Some(cq),
                ..
            } => Some((*query_seq, cq.clone())),
            _ => None,
        })
        .expect("Overview in Scope::App must request complete Composition");
    assert_eq!(cq.top_n, None, "Overview composition must NOT truncate via top_n");
    assert!(cq.page.limit >= 500, "Overview composition must fetch complete pages");

    let mk_amt = |rx: u64, tx: u64, av: Availability| Amount {
        bytes: Bytes { rx, tx },
        availability: av,
        quality_flags: 0,
    };
    let mk_res = |av: Availability, total_rx: u64, total_tx: u64, rows: Vec<HistoryRow>| HistoryResult {
        query_id: "q-ov".into(),
        rule_revision: 1,
        time_zone: "China Standard Time".into(),
        effective_windows: vec![cq.range],
        resolved_grain: Grain::Hour,
        summary: HistorySummary {
            net: mk_amt(total_rx, total_tx, av),
            captured: mk_amt(total_rx, total_tx, av),
            srum: mk_amt(0, 0, Availability::NoData),
            excluded_bytes: Bytes::default(),
            hidden_bytes: Bytes::default(),
            covered_ms: 3_600_000,
            requested_ms: 3_600_000,
        },
        page: Page {
            snapshot_id: "snap-1".into(),
            as_of_ms: 1_765_368_000_000,
            rows,
            next_cursor: None,
        },
    };

    // Push NoData / Disabled / 0 B composition -> must show honest empty state, never fake pie
    for av in [Availability::NoData, Availability::Disabled, Availability::Complete] {
        drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
            query_seq: ov_seq,
            for_overview: true,
            part: HistoryPartKind::Composition,
            result: Ok(mk_res(av, 0, 0, vec![])),
        });
        cx.run_until_parked();
        cx.update_window(live_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("ov-app-pie").is_none());
            assert!(
                window.try_find("ov-app-pie-empty").is_some(),
                "Availability::{av:?} with 0 bytes must render honest empty state, never fake pie"
            );
        })
        .unwrap();
    }

    // Push real live Composition rows -> renders pie with exact totals
    let zero_iv = TimeRange {
        start_ms: cq.range.start_ms,
        end_ms: cq.range.end_ms,
    };
    drivers.borrow()[0].push_event(PipeEvent::HistoryPartLoaded {
        query_seq: ov_seq,
        for_overview: true,
        part: HistoryPartKind::Composition,
        result: Ok(mk_res(
            Availability::Complete,
            900,
            100,
            vec![
                HistoryRow {
                    interval: zero_iv,
                    local_label: "2026-12-10".into(),
                    utc_offset_minutes: 480,
                    key: Some(GroupKey::App(42)),
                    label: Some("Firefox".into()),
                    amount: mk_amt(600, 100, Availability::Complete),
                },
                HistoryRow {
                    interval: zero_iv,
                    local_label: "2026-12-10".into(),
                    utc_offset_minutes: 480,
                    key: Some(GroupKey::App(43)),
                    label: Some("Cargo".into()),
                    amount: mk_amt(300, 0, Availability::Complete),
                },
            ],
        )),
    });
    cx.run_until_parked();
    cx.update_window(live_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("ov-app-pie").is_some());
        let bd = build_overview_app_breakdown(&live_app.read(cx).vm);
        assert_eq!(bd.state, OverviewPieState::Ready);
        assert_eq!(bd.total_bytes, 1000);
        assert_eq!(bd.slices.len(), 2);
        assert_eq!(bd.slices[0].name, "Firefox");
        assert!((bd.slices[0].share - 0.7).abs() < 1e-6);
    })
    .unwrap();
}

#[gpui_kit::test]
fn overview_pie_outer_callouts_selection_and_non_replaying_appear(
    cx: &mut TestAppContext,
) {
    use netfacet_view_logic::overview_pie::OverviewSliceKey;

    let (handle, app) = open_netfacet(cx);

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);

        // 1. One-shot first-entry appear sweep starts on initial Ready render, settles cleanly
        //    after 700ms, and NEVER replays on subsequent live telemetry data refreshes!
        assert!(
            app.read(cx).overview_pie_panel.read(cx).has_started_appear(),
            "first-entry pie appear animation must start once Ready slices render"
        );
    })
    .unwrap();

    // Advance headless clock outside `update_window` so animation wake timers don't re-enter App.
    cx.background_executor
        .advance_clock(Duration::from_millis(700));
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            app.read(cx).overview_pie_panel.read(cx).is_appear_finished(),
            "pie appear sweep must settle cleanly after 700ms"
        );

        // Simulate a 1Hz live data tick changing app bytes -> appear sweep MUST NOT replay!
        app.update(cx, |this, cx| {
            this.vm.data.apps[0].total.bytes.rx += 512_000;
            cx.notify();
        });
        window.render_frame(cx);
        assert!(
            app.read(cx).overview_pie_panel.read(cx).is_appear_finished(),
            "live 1Hz sampling updates must NEVER replay the first-entry pie appear animation"
        );

        // 2. Permanent outer callout labels render in Standard/Wide desktop cards with bounds
        //    strictly contained inside `ov-app-pie` (zero clipping!).
        let pie_bounds = window.find("ov-app-pie").bounds();
        let c0 = window
            .try_find(("ov-pie-callout", 0_usize))
            .expect("major top slice must render a permanent outer callout label");
        let cb = c0.bounds();
        assert!(
            cb.origin.x >= pie_bounds.origin.x - px(1.)
                && cb.origin.x + cb.size.width <= pie_bounds.origin.x + pie_bounds.size.width + px(1.),
            "outer callout label must stay strictly inside pie card horizontally: {cb:?} vs {pie_bounds:?}"
        );
        assert!(
            cb.origin.y >= pie_bounds.origin.y - px(1.)
                && cb.origin.y + cb.size.height <= pie_bounds.origin.y + pie_bounds.size.height + px(1.),
            "outer callout label must stay strictly inside pie card vertically: {cb:?} vs {pie_bounds:?}"
        );

        // 3. Clicking outer callout label selects the slice; clicking again toggles off.
        assert_eq!(app.read(cx).vm.view.overview_pie_selected, None);
        window.click(("ov-pie-callout", 0_usize), cx);
        window.render_frame(cx);
        let first_selected = app.read(cx).vm.view.overview_pie_selected;
        assert!(
            matches!(first_selected, Some(OverviewSliceKey::App(_))),
            "clicking an outer callout label must select its slice, got {first_selected:?}"
        );
        window.click(("ov-pie-callout", 0_usize), cx);
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).vm.view.overview_pie_selected,
            None,
            "clicking the selected callout again must toggle selection off"
        );

        // 4. Clicking a left ranking row synchronizes `overview_pie_selected` bidirectionally.
        let top_app_id = app.read(cx).vm.data.apps[0].app.id;
        window.click(("ov-rank", top_app_id as u64), cx);
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).vm.view.overview_pie_selected,
            Some(OverviewSliceKey::App(top_app_id))
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn pie_shared_hit_stable_hover_and_wave_zoom_hover_recompute(
    cx: &mut TestAppContext,
) {
    use netfacet_app::views::other_pages::build_overview_app_breakdown;
    use std::time::Duration;

    let (handle, app) = open_netfacet(cx);
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();

    // Advance to ~20% appear progress (45ms / 620ms) outside `update_window`.
    cx.background_executor
        .advance_clock(Duration::from_millis(45));
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        {
            let pie = app.read(cx).overview_pie_panel.read(cx);
            assert!(
                pie.last_appear_value() > 0.05 && pie.last_appear_value() < 0.45,
                "expected partial appear sweep, got {}",
                pie.last_appear_value()
            );
            assert_eq!(pie.last_label_opacity(), 0.0);
        }
        assert!(
            window.try_find(("ov-pie-callout", 0usize)).is_none(),
            "hidden callout labels at appear=20% must not render or capture hits"
        );
        let pie_bounds = window.find("ov-app-pie").bounds();
        let unswept_offset = point(
            pie_bounds.size.width * 0.5 - px(52.),
            pie_bounds.size.height * 0.5,
        );
        window.click_at("ov-app-pie", unswept_offset, cx);
        window.render_frame(cx);
        assert!(
            app.read(cx).vm.view.overview_pie_selected.is_none(),
            "clicking unswept blank arc during appear animation must NOT select a slice"
        );
    })
    .unwrap();

    // Settle appear animation to 1.0 outside `update_window`.
    cx.background_executor
        .advance_clock(Duration::from_millis(700));
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(app.read(cx).overview_pie_panel.read(cx).is_appear_finished());
        let pie_bounds = window.find("ov-app-pie").bounds();

        // Stable OverviewSliceKey hover survives ranking reorder when hovering ranking list.
        let bd_before = build_overview_app_breakdown(&app.read(cx).vm);
        let key0 = bd_before.slices[0].slice_key();
        let app0_id = bd_before.slices[0].app_id.unwrap();
        let app1_id = bd_before.slices[1].app_id.unwrap();
        app.update(cx, |this, cx| {
            this.vm.view.overview_pie_hovered = Some(key0);
            this.vm.view.overview_pie_hover_pos = None;
            // Swap bytes so app1 overtakes app0 (app0 moves from index 0 -> index 1).
            for a in &mut this.vm.data.apps {
                if a.app.id == app0_id {
                    a.total.bytes.rx = 1_000_000;
                    a.total.bytes.tx = 0;
                } else if a.app.id == app1_id {
                    a.total.bytes.rx = 999_000_000;
                    a.total.bytes.tx = 0;
                }
            }
            cx.notify();
        });
        window.render_frame(cx);
        let bd_after = build_overview_app_breakdown(&app.read(cx).vm);
        assert_eq!(bd_after.slices[0].app_id, Some(app1_id));
        assert_eq!(
            app.read(cx).vm.view.overview_pie_hovered,
            Some(key0),
            "ranking hover must follow stable OverviewSliceKey across slice reorder"
        );

        // Stationary cursor on pie canvas re-hits the new slice occupying that angle after reorder.
        let rendered_now = app.read(cx).overview_pie_panel.read(cx).last_rendered_slices();
        let top_rs = &rendered_now[0];
        let mid_r = (top_rs.inner_r + top_rs.outer_r) * 0.5;
        let canvas_pt = point(
            pie_bounds.origin.x + px(top_rs.center_x + (top_rs.mid_angle_rad.sin() as f32) * mid_r),
            pie_bounds.origin.y + px(top_rs.center_y - (top_rs.mid_angle_rad.cos() as f32) * mid_r),
        );
        window.simulate_mouse_move(canvas_pt, cx);
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).vm.view.overview_pie_hovered,
            Some(top_rs.slice_key),
            "moving cursor over top slice must hover top slice key"
        );
        // Swap bytes back WITHOUT moving cursor -> app0 takes top_rs's angular slot and must be re-hit!
        app.update(cx, |this, cx| {
            for a in &mut this.vm.data.apps {
                if a.app.id == app0_id {
                    a.total.bytes.rx = 2_000_000_000;
                    a.total.bytes.tx = 0;
                } else if a.app.id == app1_id {
                    a.total.bytes.rx = 1_000_000;
                    a.total.bytes.tx = 0;
                }
            }
            cx.notify();
        });
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).vm.view.overview_pie_hovered,
            Some(key0),
            "stationary canvas cursor must re-hit the new slice now under the pointer after reorder"
        );

        // Wave window change with stationary pointer ratio recomputes hover timestamp to the new viewport.
        let wave_bounds = window.find("ov-live-canvas").bounds();
        let hover_pt = point(
            wave_bounds.origin.x + wave_bounds.size.width * 0.25,
            wave_bounds.origin.y + wave_bounds.size.height * 0.5,
        );
        window.simulate_mouse_move(hover_pt, cx);
        window.render_frame(cx);
        let (win_before, ts_before) = {
            let wave_ent = app.read(cx).live_waveform_panel.clone();
            let panel = wave_ent.read(cx);
            (
                panel.view_state().temp_window_secs,
                panel.hovered_timestamp_ms().expect("hover must set ts"),
            )
        };
        // Expand time window via state sync while pointer remains stationary at 25%
        app.update(cx, |this, cx| {
            this.vm.view.live_chart.set_window_secs(300);
            this.sync_live_waveform_panels(cx);
            cx.notify();
        });
        window.render_frame(cx);
        let (win_after, ts_after) = {
            let wave_ent = app.read(cx).live_waveform_panel.clone();
            let panel = wave_ent.read(cx);
            (
                panel.view_state().temp_window_secs,
                panel.hovered_timestamp_ms().expect("window expansion must recompute hover ts"),
            )
        };
        assert!(win_after > win_before, "expanding window must increase temp_window_secs");
        assert!(
            ts_after < ts_before,
            "expanding window with stationary pointer at 25% must shift hover timestamp earlier (before={ts_before}, after={ts_after})"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn pie_no_hover_popup_no_dblclick_detail_permanent_callouts_and_selection(
    cx: &mut TestAppContext,
) {
    let (handle, app) = open_netfacet(cx);

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.background_executor
        .advance_clock(Duration::from_millis(750));
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("ov-app-pie").is_some());
        assert!(
            window.try_find(("ov-pie-callout", 0usize)).is_some(),
            "permanent outer callout label must be rendered directly on pie"
        );
        // Hover callout -> visual emphasis updates hovered key, ZERO floating hover card!
        window.hover(("ov-pie-callout", 0usize), cx);
        window.render_frame(cx);
        assert!(app.read(cx).vm.view.overview_pie_hovered.is_some());
        assert!(
            window.try_find("ov-pie-hover-card").is_none(),
            "hovering pie callout must NEVER render floating hover popup"
        );

        // Single-click callout selects slice without opening Detail panel
        window.click(("ov-pie-callout", 0usize), cx);
        window.render_frame(cx);
        let sel_key = app.read(cx).vm.view.overview_pie_selected;
        assert!(sel_key.is_some(), "single-click must select pie slice");
        assert!(
            !app.read(cx).vm.view.detail.open && window.try_find("detail-panel").is_none(),
            "clicking pie slice must NOT open Detail panel"
        );

        // Double-clicking pie slice canvas & callout MUST NEVER open Detail panel!
        window.double_click(("ov-pie-callout", 0usize), cx);
        window.render_frame(cx);
        assert!(
            !app.read(cx).vm.view.detail.open && window.try_find("detail-panel").is_none(),
            "double-clicking pie callout must NEVER open Detail panel"
        );
        let rendered = app.read(cx).overview_pie_panel.read(cx).last_rendered_slices();
        let pie_bounds = window.find("ov-app-pie").bounds();
        let rs = &rendered[0];
        let mid_r = (rs.inner_r + rs.outer_r) * 0.5;
        let slice_pt = point(
            pie_bounds.origin.x + px(rs.center_x + (rs.mid_angle_rad.sin() as f32) * mid_r),
            pie_bounds.origin.y + px(rs.center_y - (rs.mid_angle_rad.cos() as f32) * mid_r),
        );
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseDown(gpui_kit::MouseDownEvent {
                button: gpui_kit::MouseButton::Left,
                position: slice_pt,
                modifiers: Modifiers::none(),
                click_count: 2,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseUp(gpui_kit::MouseUpEvent {
                button: gpui_kit::MouseButton::Left,
                position: slice_pt,
                modifiers: Modifiers::none(),
                click_count: 2,
            }),
            cx,
        );
        window.render_frame(cx);
        assert!(
            !app.read(cx).vm.view.detail.open && window.try_find("detail-panel").is_none(),
            "double-clicking pie wedge must NEVER open Detail panel"
        );
    })
    .unwrap();
}
