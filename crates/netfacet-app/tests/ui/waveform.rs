use super::*;

#[gpui_kit::test]
fn waveform_drag_enters_browse_and_snaps_back_to_follow(cx: &mut TestAppContext) {
    let (handle, app) = open_netfacet(cx);

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let bounds = window.find("ov-live-canvas").bounds();
        assert!(bounds.size.width > px(200.));
        assert_eq!(app.read(cx).vm.view.live_chart.mode, LiveMode::Follow);

        // Switch to Pan interaction mode (default drag is Precision Brush) and drag rightward to pan backward into history
        // Pan is the default; dragging must work without choosing a mode first.
        window.render_frame(cx);

        let start = point(bounds.origin.x + px(120.), bounds.center().y);
        let dragged = point(bounds.origin.x + px(360.), bounds.center().y);
        window.drag(start, dragged, cx);
        window.render_frame(cx);

        assert_eq!(app.read(cx).vm.view.live_chart.mode, LiveMode::Browse);
        assert!(app.read(cx).vm.view.live_chart.pan_offset_secs > 10.0);

        // Drag back leftward to the right edge -> auto-snap to LiveMode::Follow
        window.drag(dragged, start, cx);
        window.render_frame(cx);

        assert_eq!(app.read(cx).vm.view.live_chart.mode, LiveMode::Follow);
        assert_eq!(app.read(cx).vm.view.live_chart.pan_offset_secs, 0.0);
    })
    .unwrap();
}

#[gpui_kit::test]
fn manual_pause_keeps_ring_recording_and_max_window_stays_frozen(cx: &mut TestAppContext) {
    let (handle, app) = open_netfacet(cx);

    // Part A: Short buffer (360s) + maximum 3600s window via explicit Focus Observation window button
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("live-focus-btn", cx);
        window.render_frame(cx);
        window.click("focus-live-win-3600", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.view.live_chart.temp_window_secs, 3600);
        // Click pause while buffer_span (360s) < temp_window_secs (3600s)
        window.click("focus-live-pause-btn", cx);
        window.render_frame(cx);
    })
    .unwrap();

    let (pause_ts, initial_len) = cx.update(|cx| {
        let vm = &app.read(cx).vm;
        assert_eq!(vm.view.live_chart.mode, LiveMode::ManualPaused);
        (vm.data.latest_live_ts_ms(), vm.data.live_ring.len())
    });

    for _ in 0..5 {
        cx.update(|cx| app.update(cx, |this, cx| this.tick_live_sample(cx)));
    }
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();

    cx.update(|cx| {
        let vm = &app.read(cx).vm;
        let pal = netfacet_app::theme::Palette::resolve(vm.prefs.theme, vm.prefs.accent);
        let input = WaveformRenderInput::build_from(vm, pal);
        assert_eq!(vm.view.live_chart.mode, LiveMode::ManualPaused);
        assert_eq!(vm.data.live_ring.len(), initial_len + 5);
        assert_eq!(
            input.end_ms, pause_ts,
            "paused 3600s viewport MUST stay frozen at pause_ts even when buffer < window"
        );
        assert!(
            input.raw_slice.last().unwrap().ts_ms <= pause_ts,
            "new ticks must NOT leak into paused viewport"
        );
        assert!((vm.view.live_chart.pan_offset_secs - 5.0).abs() < 0.01);
        // Zero timestamp gaps across background writes
        let ring = &vm.data.live_ring;
        for w in ring.iter().skip(initial_len - 1).collect::<Vec<_>>().windows(2) {
            assert_eq!(w[1].ts_ms - w[0].ts_ms, 1000);
        }
        assert_eq!(ring.back().unwrap().ts_ms, pause_ts + 5_000);
    });

    // Resume live follow -> right edge jumps to newest sample with zero gap
    cx.update_window(handle.into(), |_, window, cx| {
        window.click("focus-live-follow-btn", cx);
        window.render_frame(cx);
    })
    .unwrap();

    cx.update(|cx| {
        let vm = &app.read(cx).vm;
        assert_eq!(vm.view.live_chart.mode, LiveMode::Follow);
        assert_eq!(vm.view.live_chart.pan_offset_secs, 0.0);
        assert_eq!(vm.view.live_chart.anchor_end_ms, None);
    });

    // Part B: Full 3600s ring buffer + 3600s window -> pause -> background ticks cause eviction
    // while viewport remains frozen at pause_ts_full and eviction notice is explicitly shown.
    cx.update(|cx| {
        app.update(cx, |this, cx| {
            let now = this.vm.data.now_ms;
            this.vm.data.live_ring.clear();
            for i in (0..=3600_i64).rev() {
                this.vm.data.live_ring.push_back(LiveSample::complete(
                    now - i * 1000,
                    4_000_000.0,
                    500_000.0,
                    2_500_000.0,
                ));
            }
            this.vm.data.live_series_version = this.vm.data.live_series_version.wrapping_add(1);
            this.vm.data.ring_has_evicted = false;
            this.vm.data.ring_evictions = 0;
            this.sync_live_waveform_panels(cx);
        });
    });

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("focus-live-pause-btn", cx);
        window.render_frame(cx);
    })
    .unwrap();

    let pause_ts_full = cx.update(|cx| app.read(cx).vm.data.latest_live_ts_ms());
    for _ in 0..6 {
        cx.update(|cx| app.update(cx, |this, cx| this.tick_live_sample(cx)));
    }

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let vm = &app.read(cx).vm;
        let pal = netfacet_app::theme::Palette::resolve(vm.prefs.theme, vm.prefs.accent);
        let input = WaveformRenderInput::build_from(vm, pal);
        assert_eq!(
            input.end_ms, pause_ts_full,
            "full-buffer 3600s pause must NOT scroll forward when eviction begins"
        );
        assert!(vm.data.ring_has_evicted);
        assert!(input.evicted_left_secs >= 5.0);
        assert!(
            window.try_find("focus-live-eviction-notice").is_some(),
            "eviction notice must be visibly rendered when paused window loses left-edge samples"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn wheel_zoom_only_changes_temp_window_not_preferences(cx: &mut TestAppContext) {
    let (handle, app) = open_netfacet(cx);

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.prefs.default_wave_window_secs, 120);
        assert_eq!(app.read(cx).vm.view.live_chart.temp_window_secs, 120);

        // Mouse wheel over live waveform MUST NOT change time range!
        window.scroll("ov-live-canvas", ScrollDelta::Lines(point(0.0, -3.0)), cx);
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).vm.view.live_chart.temp_window_secs,
            120,
            "wheel over live waveform must NOT alter time window"
        );
        assert_eq!(app.read(cx).vm.prefs.default_wave_window_secs, 120);

        // Explicit time-window buttons mutate temporary window only, never preferences
        window.click("ov-live-win-300", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.view.live_chart.temp_window_secs, 300);
        assert_eq!(app.read(cx).vm.prefs.default_wave_window_secs, 120);

        window.click("ov-live-win-120", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.view.live_chart.temp_window_secs, 120);
        assert_eq!(app.read(cx).vm.prefs.default_wave_window_secs, 120);
    })
    .unwrap();
}

#[gpui_kit::test]
fn waveform_wheel_drag_hover_cards_and_modal_scroll_boundaries(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let mut content = None;
    let handle = cx.open_window(size(px(1280.), px(640.)), |window, cx: &mut Context<Root>| {
        let view = cx.new(|cx| NetFacetApp::with_preferences(Preferences::default(), window, cx));
        content = Some(view.clone());
        Root::new(view, window, cx)
    });
    let app = content.expect("NetFacetApp mounted");

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(app.read(cx).overview_scroll.max_offset().y > px(20.));

        // 1a. Vertical wheel over `ov-live-canvas`: NEVER changes time window (wheel zoom removed),
        //     and naturally scrolls parent `overview-scroll-root`.
        let orig_secs = app.read(cx).vm.view.live_chart.temp_window_secs;
        let ov_y_before = app.read(cx).overview_scroll.offset().y;
        window.scroll("ov-live-canvas", ScrollDelta::Pixels(point(px(0.), px(-48.))), cx);
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).vm.view.live_chart.temp_window_secs,
            orig_secs,
            "vertical wheel over live waveform must NOT change temporary time window"
        );
        assert!(
            app.read(cx).overview_scroll.offset().y < ov_y_before,
            "vertical wheel over live waveform must naturally scroll parent Overview page"
        );

        // 1b. Pure horizontal wheel over `ov-live-canvas` also never alters window.
        window.scroll("ov-live-canvas", ScrollDelta::Lines(point(-3.0, 0.0)), cx);
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).vm.view.live_chart.temp_window_secs,
            orig_secs,
            "pure horizontal wheel must NOT trigger waveform window changes"
        );

        // 2a. Pie floating hover card is removed (permanent callout labels instead); scrolling over
        //     `ov-app-pie` passes straight through to `overview-scroll-root` (no dead zone).
        app.read(cx)
            .overview_scroll
            .set_offset(point(px(0.), px(0.)));
        app.update(cx, |this, cx| {
            let first_key =
                netfacet_app::views::other_pages::build_overview_app_breakdown(&this.vm)
                    .slices[0]
                    .slice_key();
            this.vm.view.overview_pie_hovered = Some(first_key);
            this.vm.view.overview_pie_hover_pos = None;
            cx.notify();
        });
        window.render_frame(cx);
        assert!(
            window.try_find("ov-pie-hover-card").is_none(),
            "pie floating hover popup must NOT exist"
        );
        // The scrolling helper targets the element center, which may start below the fold.
        let center = window.find("ov-app-pie").bounds().center();
        let bottom = window.viewport_size().height - px(60.);
        if center.y > bottom {
            app.read(cx).overview_scroll.set_offset(point(px(0.), bottom - center.y));
            window.render_frame(cx);
        }
        let ov_y_before_pie = app.read(cx).overview_scroll.offset().y;
        window.scroll(
            "ov-app-pie",
            ScrollDelta::Pixels(point(px(0.), px(-40.))),
            cx,
        );
        window.render_frame(cx);
        assert!(
            app.read(cx).overview_scroll.offset().y < ov_y_before_pie,
            "scrolling over ov-app-pie must pass through cleanly to overview-scroll-root"
        );

        // 2b. Passive hover card `hist-trend-hover-card` also passes scroll through to History page.
        window.click(("nav-tab", NavTab::History as usize), cx);
        app.update(cx, |this, cx| {
            this.vm.view.history_trend_hovered = Some(0);
            cx.notify();
        });
        window.render_frame(cx);
        window.render_frame(cx);
        assert!(
            window.try_find("hist-trend-hover-card").is_some(),
            "history trend hover card must be visible when a bucket is hovered"
        );
        let hist_y_before_card = app.read(cx).history_scroll.offset().y;
        window.scroll(
            "hist-trend-hover-card",
            ScrollDelta::Pixels(point(px(0.), px(-40.))),
            cx,
        );
        window.render_frame(cx);
        assert!(
            app.read(cx).history_scroll.offset().y < hist_y_before_card,
            "scrolling over passive hist-trend-hover-card must pass through to hist-sections-scroll"
        );

        // 3. Modal dialog scroll containment: open App Rule Dialog on Settings ->
        //    scrolling over dialog body must NOT scroll `settings-scroll-container` underneath.
        window.click(("nav-tab", NavTab::Settings as usize), cx);
        window.render_frame(cx);
        window.click(("set-anchor", 3_usize), cx);
        window.render_frame(cx);
        window.click("rules-add-btn", cx);
        window.render_frame(cx);
        assert!(window.try_find("app-rule-dialog-body").is_some());
        let set_y_before_modal = app.read(cx).settings_scroll.offset().y;
        window.scroll(
            "app-rule-dialog-body",
            ScrollDelta::Pixels(point(px(0.), px(-80.))),
            cx,
        );
        window.render_frame(cx);
        assert_eq!(
            app.read(cx).settings_scroll.offset().y,
            set_y_before_modal,
            "scrolling over open modal dialog must NOT move Settings page underneath"
        );
        window.click("rule-dialog-cancel", cx);
        window.render_frame(cx);
    })
    .unwrap();
}

#[gpui_kit::test]
fn live_waveform_decoupled_high_freq_brush_focus_hide_suspend_and_live_ring_merge(
    cx: &mut TestAppContext,
) {
    use netfacet_app::{
        pipe_client::{PipeCommand, PipeEvent},
        state::{FocusChartKind},
    };
    use netfacet_protocol::{
        Amount, Availability, Bytes, Hello, LiveAccepted, PROTOCOL_VERSION, Permissions, Rates,
        ScopeRate,
    };

    // Part A: LiveService 300s default subscribe + 900s expansion merge + None gap + epoch reset
    let (live_handle, live_app, drivers) = open_live(cx);

    let init_sub = cx.update(|cx| live_app.read(cx).build_live_subscribe());
    assert!(
        init_sub.window_seconds >= 300,
        "initial live subscribe must cover >= 300s (got {}s)",
        init_sub.window_seconds
    );

    drivers.borrow()[0].push_event(PipeEvent::Connected(Hello {
        protocol_version: PROTOCOL_VERSION,
        service_version: "0.1.3".into(),
        service_epoch: "epoch-A".into(),
        now_ms: 1_765_368_300_000,
        history_time_zone: "China Standard Time".into(),
        permissions: Permissions {
            read: true,
            manage_machine: true,
        },
        components: vec![],
        max_frame_bytes: 4 * 1024 * 1024,
    }));
    drivers.borrow()[0].push_event(PipeEvent::LiveAccepted {
        accepted: LiveAccepted {
            subscription_id: 1,
            stream_epoch: "epoch-A".into(),
            next_seq: 100,
            sample_interval_ms: 1000,
            retained_from_ms: 1_765_367_400_000,
            rule_revision: 1,
        },
        query: init_sub.clone(),
        scope: Scope::App,
        overlay_proxy: false,
    });
    let mk_proto = |seq: u64, ts_ms: i64, rate: Option<(f64, f64)>, av: Availability| {
        netfacet_protocol::LiveSample {
            seq,
            start_ms: ts_ms - 1000,
            ts_ms,
            elapsed_ms: 1000,
            scope_rates: vec![ScopeRate {
                scope: Scope::App,
                amount: Amount {
                    bytes: Bytes::default(),
                    availability: av,
                    quality_flags: 0,
                },
                rate: rate.map(|(rx, tx)| Rates {
                    rx_bytes_per_sec: rx,
                    tx_bytes_per_sec: tx,
                }),
            }],
            per_app_rates: Vec::new(),
            per_network_rates: Vec::new(),
        }
    };
    drivers.borrow()[0].push_event(PipeEvent::LiveBootstrap {
        subscription_id: 1,
        stream_epoch: "epoch-A".into(),
        samples: vec![
            mk_proto(97, 1_765_368_298_000, Some((2_000_000.0, 200_000.0)), Availability::Complete),
            mk_proto(98, 1_765_368_299_000, None, Availability::NoData),
            mk_proto(99, 1_765_368_300_000, Some((3_000_000.0, 300_000.0)), Availability::Complete),
        ],
        complete: true,
        scope: Scope::App,
        overlay_proxy: false,
    });
    cx.run_until_parked();
    let _ = drivers.borrow()[0].drain_commands();

    // Open Focus -> expand to 15m (900s) -> must send SubscribeLive { window_seconds: 900 }
    cx.update_window(live_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("live-focus-btn", cx);
        window.render_frame(cx);
        assert_eq!(
            live_app.read(cx).vm.view.focus_chart,
            Some(FocusChartKind::LiveWaveform)
        );
        window.click("focus-live-win-900", cx);
        window.render_frame(cx);
    })
    .unwrap();

    let cmds = drivers.borrow()[0].drain_commands();
    let expanded_sub = cmds
        .iter()
        .find_map(|c| match c {
            PipeCommand::SubscribeLive(sub) => Some(sub.clone()),
            _ => None,
        })
        .expect("expanding to 900s must re-subscribe for real historical backfill");
    assert_eq!(expanded_sub.window_seconds, 900);

    // Same epoch LiveAccepted + older backfill -> preserves existing 3 samples + merges older sample + preserves None gap!
    drivers.borrow()[0].push_event(PipeEvent::LiveAccepted {
        accepted: LiveAccepted {
            subscription_id: 2,
            stream_epoch: "epoch-A".into(),
            next_seq: 101,
            sample_interval_ms: 1000,
            retained_from_ms: 1_765_367_400_000,
            rule_revision: 1,
        },
        query: expanded_sub.clone(),
        scope: Scope::App,
        overlay_proxy: false,
    });
    drivers.borrow()[0].push_event(PipeEvent::LiveBootstrap {
        subscription_id: 2,
        stream_epoch: "epoch-A".into(),
        samples: vec![mk_proto(
            50,
            1_765_367_500_000,
            Some((1_500_000.0, 150_000.0)),
            Availability::Complete,
        )],
        complete: true,
        scope: Scope::App,
        overlay_proxy: false,
    });
    cx.run_until_parked();

    cx.update(|cx| {
        let ring = &live_app.read(cx).vm.data.live_ring;
        assert_eq!(ring.len(), 4, "same-epoch backfill must merge without wiping ring");
        assert_eq!(ring[0].ts_ms, 1_765_367_500_000);
        assert!(!ring[2].available, "rate=None sample must remain unavailable gap");
    });

    // Service restart (new stream_epoch "epoch-B") MUST clear stale ring
    drivers.borrow()[0].push_event(PipeEvent::LiveAccepted {
        accepted: LiveAccepted {
            subscription_id: 3,
            stream_epoch: "epoch-B".into(),
            next_seq: 1,
            sample_interval_ms: 1000,
            retained_from_ms: 1_765_368_400_000,
            rule_revision: 1,
        },
        query: expanded_sub,
        scope: Scope::App,
        overlay_proxy: false,
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(
            live_app.read(cx).vm.data.live_ring.is_empty(),
            "new stream_epoch must clear previous epoch samples"
        );
    });

    // Part B: Demo mode — Precision brush + Path Cache Hit on Hover + Animation-frame hide suspension
    let (handle, app) = open_netfacet(cx);
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let wave_ent = app.read(cx).live_waveform_panel.clone();
        let initial_anim = wave_ent.read(cx).perf_stats().animation_frames_scheduled;
        assert!(
            initial_anim >= 1,
            "visible Follow mode must schedule smooth animation frames"
        );

        // Pause -> pure hover moves must hit Layer 1B path cache with ZERO extra path rebuilds
        window.click("ov-live-pause-btn", cx);
        window.render_frame(cx);
        let b = window.find("ov-live-canvas").bounds();
        window.simulate_mouse_move(point(b.origin.x + b.size.width * 0.30, b.center().y), cx);
        window.render_frame(cx);
        let st_before_hover = wave_ent.read(cx).perf_stats();
        for frac in [0.40_f32, 0.55, 0.70] {
            window.simulate_mouse_move(point(b.origin.x + b.size.width * frac, b.center().y), cx);
            window.render_frame(cx);
        }
        let st_after_hover = wave_ent.read(cx).perf_stats();
        assert!(
            st_after_hover.path_cache_hits > st_before_hover.path_cache_hits,
            "hover moves over steady waveform must hit Layer 1B path cache"
        );
        assert_eq!(
            st_after_hover.path_rebuilds, st_before_hover.path_rebuilds,
            "pure hover crosshair movement must perform ZERO path rebuilds"
        );

        // Precision brush drag -> shows brush readout bar -> zoom to brush -> reset
        window.click("ov-live-mode-brush", cx);
        window.render_frame(cx);
        let drag_start = point(b.origin.x + b.size.width * 0.25, b.center().y);
        let drag_end = point(b.origin.x + b.size.width * 0.65, b.center().y);
        window.drag(drag_start, drag_end, cx);
        window.render_frame(cx);
        assert!(app.read(cx).vm.view.live_chart.brush.is_some());
        assert!(window.try_find("ov-live-brush-bar").is_some());

        window.click("ov-live-brush-zoom", cx);
        window.render_frame(cx);
        assert!(app.read(cx).vm.view.live_chart.custom_span_ms.is_some());
        window.click("ov-live-reset-btn", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).vm.view.live_chart.mode, LiveMode::Follow);
        assert!(app.read(cx).vm.view.live_chart.custom_span_ms.is_none());

        // Hide to tray -> immediately suspends animation frame scheduling!
        app.update(cx, |this, cx| this.on_window_hidden_to_tray(cx));
        window.render_frame(cx);
        let anim_hidden_1 = wave_ent.read(cx).perf_stats().animation_frames_scheduled;
        assert!(!wave_ent.read(cx).active_visible());
        window.render_frame(cx);
        let anim_hidden_2 = wave_ent.read(cx).perf_stats().animation_frames_scheduled;
        assert_eq!(
            anim_hidden_2, anim_hidden_1,
            "hidden window MUST suspend all live chart animation frames"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn smooth_follow_pointer_down_freezes_viewport_without_jump(cx: &mut TestAppContext) {
    let mut prefs = Preferences::default();
    prefs.default_wave_window_secs = 30;
    prefs.sample_interval_ms = 1000;
    prefs.smooth_scroll = true;
    let (handle, app) = open_netfacet_with_prefs(prefs, cx);

    let wave_ent = cx.update(|cx| app.read(cx).live_waveform_panel.clone());
    let latest_ts = cx.update(|cx| app.read(cx).vm.data.latest_live_ts_ms());

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();

    // Advance virtual display clock across smooth animation frames (outside window borrow)
    // so visual_end glides ~960ms ahead of latest_ts.
    for _ in 0..16 {
        cx.executor().advance_clock(Duration::from_millis(60));
        cx.update_window(handle.into(), |_, window, cx| {
            wave_ent.update(cx, |_, cx| cx.notify());
            window.render_frame(cx);
        })
        .unwrap();
    }

    cx.update_window(handle.into(), |_, window, cx| {
        let vp_before_press = wave_ent.read(cx).rendered_viewport_ms();
        assert!(
            vp_before_press.1 > latest_ts + 500,
            "smooth Follow must glide well ahead of latest_ts before press (vp_end={}, latest={latest_ts})",
            vp_before_press.1
        );

        let b = window.find("ov-live-canvas").bounds();
        let press_pt = point(b.origin.x + b.size.width * 0.45, b.center().y);

        // 1. Stationary pointer MouseDown -> next frame MUST NOT jump backward to latest_ts!
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseDown(gpui_kit::MouseDownEvent {
                button: gpui_kit::MouseButton::Left,
                position: press_pt,
                modifiers: Modifiers::none(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.render_frame(cx);
        let vp_after_press = wave_ent.read(cx).rendered_viewport_ms();
        assert_eq!(
            vp_after_press, vp_before_press,
            "stationary MouseDown in smooth Follow MUST freeze rendered viewport with ZERO jump"
        );

        // 2. Stationary MouseUp (no drag) -> stays in Follow without snapping backward!
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseUp(gpui_kit::MouseUpEvent {
                button: gpui_kit::MouseButton::Left,
                position: press_pt,
                modifiers: Modifiers::none(),
                click_count: 1,
            }),
            cx,
        );
        window.render_frame(cx);
        let vp_after_click_release = wave_ent.read(cx).rendered_viewport_ms();
        assert_eq!(
            vp_after_click_release, vp_before_press,
            "releasing a stationary click in smooth Follow must NOT snap backward"
        );
        assert_eq!(wave_ent.read(cx).view_state().mode, LiveMode::Follow);

        // 3. Shift+MouseDown temporarily engages brush without moving the viewport.
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseDown(gpui_kit::MouseDownEvent {
                button: gpui_kit::MouseButton::Left,
                position: press_pt,
                modifiers: Modifiers::shift(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.render_frame(cx);
        assert_eq!(
            wave_ent.read(cx).rendered_viewport_ms(),
            vp_before_press,
            "stationary Shift+MouseDown in smooth Follow must freeze viewport without jump"
        );
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseUp(gpui_kit::MouseUpEvent {
                button: gpui_kit::MouseButton::Left,
                position: press_pt,
                modifiers: Modifiers::shift(),
                click_count: 1,
            }),
            cx,
        );
        window.render_frame(cx);
        assert_eq!(wave_ent.read(cx).rendered_viewport_ms(), vp_before_press);
        assert_eq!(wave_ent.read(cx).view_state().mode, LiveMode::Follow);

        // 4. Brush drag starting from smooth Follow -> entire drag & release use the exact frozen viewport!
        let drag_end_pt = point(b.origin.x + b.size.width * 0.70, b.center().y);
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseDown(gpui_kit::MouseDownEvent {
                button: gpui_kit::MouseButton::Left,
                position: press_pt,
                modifiers: Modifiers::shift(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.render_frame(cx);
        assert_eq!(wave_ent.read(cx).rendered_viewport_ms(), vp_before_press);

        window.simulate_mouse_move(drag_end_pt, cx);
        window.render_frame(cx);
        assert_eq!(
            wave_ent.read(cx).rendered_viewport_ms(),
            vp_before_press,
            "viewport must remain strictly frozen at mouse-down coordinates during brush drag"
        );

        window.dispatch_event(
            gpui_kit::PlatformInput::MouseUp(gpui_kit::MouseUpEvent {
                button: gpui_kit::MouseButton::Left,
                position: drag_end_pt,
                modifiers: Modifiers::none(),
                click_count: 1,
            }),
            cx,
        );
        window.render_frame(cx);
        assert_eq!(
            wave_ent.read(cx).rendered_viewport_ms(),
            vp_before_press,
            "viewport must remain pinned at exact frozen frame after brush release"
        );
        let vs = app.read(cx).vm.view.live_chart.clone();
        assert_eq!(vs.mode, LiveMode::ManualPaused);
        assert_eq!(vs.anchor_end_ms, Some(vp_before_press.1));
        let brush = vs.brush.expect("brush selection must be preserved on release");
        let vp_span = (vp_before_press.1 - vp_before_press.0) as f64;
        let expected_start = vp_before_press.0 + (0.45 * vp_span).round() as i64;
        let expected_end = vp_before_press.0 + (0.70 * vp_span).round() as i64;
        assert!(
            (brush.start_ms - expected_start).abs() <= 150,
            "brush start {} must align with frozen viewport press ts {expected_start}",
            brush.start_ms
        );
        assert!(
            (brush.end_ms - expected_end).abs() <= 150,
            "brush end {} must align with frozen viewport release ts {expected_end}",
            brush.end_ms
        );
    })
    .unwrap();
}
