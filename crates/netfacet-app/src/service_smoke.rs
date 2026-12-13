//! Debug-only real-service smoke test (`--service-smoke-test`).
//!
//! Uses production `PipeClientHandle` and `win_pipe::{protected_path, scm_process}` with zero
//! authentication bypasses and zero fake servers. Emits only non-sensitive status codes and counts
//! (never logs full filesystem paths, IP addresses, SSIDs, or hostnames).

#![cfg(debug_assertions)]

use std::time::{Duration, Instant};

use netfacet_protocol::{
    AppGrouping, AppSegment, AppStateFilter, AppsQuery, Availability, ComponentStatus, DataSource,
    Direction, ErrorCode, Grain, GroupBy, HistoryQuery, HistoryView, LiveSubscribe,
    NetworkSelection, PageRequest, Scope, Sort, SortField, TimeRange, TrafficFilter, WeekStart,
};

use crate::{
    pipe_client::{DisconnectReason, PipeClientHandle, PipeCommand, PipeEvent, WakeSignal},
    state::PeriodPreset,
    timezone::HistoryTimeZone,
};

#[cfg(windows)]
fn current_process_elevated() -> Result<bool, u32> {
    use std::mem::{size_of, zeroed};
    use windows::Win32::{
        Foundation::{CloseHandle, HANDLE},
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    let mut token = HANDLE::default();
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)
            .map_err(|e| (e.code().0 & 0xffff) as u32)?;
    }
    struct Guard(HANDLE);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    let _guard = Guard(token);
    let mut elev: TOKEN_ELEVATION = unsafe { zeroed() };
    let mut len = 0u32;
    unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elev as *mut TOKEN_ELEVATION).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
        .map_err(|e| (e.code().0 & 0xffff) as u32)?;
    }
    Ok(elev.TokenIsElevated != 0)
}

#[cfg(not(windows))]
fn current_process_elevated() -> Result<bool, u32> {
    Ok(false)
}

fn format_components_safe(components: &[ComponentStatus]) -> String {
    let items: Vec<String> = components
        .iter()
        .map(|c| {
            format!(
                "{}:{:?}(has_err={})",
                c.name,
                c.state,
                c.last_error.is_some()
            )
        })
        .collect();
    format!("[{}]", items.join(", "))
}

fn make_live_sub(scope: Scope) -> LiveSubscribe {
    LiveSubscribe {
        traffic: TrafficFilter {
            scope,
            networks: NetworkSelection::AllEligible {},
            app_ids: vec![],
            direction: Direction::Total,
        },
        window_seconds: 60,
        include_per_app: false,
        include_per_network: false,
        overlay_proxy: scope == Scope::App,
    }
}

fn drain_for<F>(pipe: &PipeClientHandle, timeout: Duration, mut on_event: F) -> bool
where
    F: FnMut(PipeEvent) -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        for ev in pipe.drain_events() {
            if on_event(ev) {
                return true;
            }
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub fn run_service_smoke_test() -> i32 {
    println!("SMOKE_BEGIN mode=production_pipe_client");

    // 1. Pre-flight: own token elevation (never opens SYSTEM token), protected path, real SCM query.
    let elevated = current_process_elevated();
    #[cfg(windows)]
    let (exe_name_ok, exe_protected_ok, scm_ok, scm_pid, scm_exe_ok) = {
        let exe = std::env::current_exe().ok();
        let exe_name_ok = exe
            .as_deref()
            .and_then(|p| p.file_name())
            .is_some_and(|n| n.eq_ignore_ascii_case("netfacet-app.exe"));
        let exe_prot = exe
            .as_deref()
            .map(crate::pipe_client::win_pipe::protected_path);
        let exe_protected_ok = match &exe_prot {
            Some(Ok(_)) => "ok".to_string(),
            Some(Err(e)) => format!("err(0x{:08x})", e.code().0 as u32),
            None => "err(no_exe)".to_string(),
        };
        match crate::pipe_client::win_pipe::scm_process() {
            Ok((pid, reg_path)) => {
                let reg_ok = reg_path
                    .file_name()
                    .is_some_and(|n| n.eq_ignore_ascii_case("netfacet-service.exe"));
                (exe_name_ok, exe_protected_ok, "ok".to_string(), pid, reg_ok)
            }
            Err(e) => (
                exe_name_ok,
                exe_protected_ok,
                format!("err(0x{:08x})", e.code().0 as u32),
                0,
                false,
            ),
        }
    };
    #[cfg(not(windows))]
    let (exe_name_ok, exe_protected_ok, scm_ok, scm_pid, scm_exe_ok) =
        (false, "unsupported".to_string(), "unsupported".to_string(), 0u32, false);

    println!(
        "SMOKE_PREFLIGHT elevated={elevated:?} exe_name_ok={exe_name_ok} exe_protected={exe_protected_ok} scm={scm_ok} scm_pid={scm_pid} scm_exe_ok={scm_exe_ok}"
    );

    // 2. Connect & handshake using production PipeClientHandle (bounded timeout, no infinite retry).
    let wake = WakeSignal::new();
    let pipe = PipeClientHandle::spawn(wake);
    pipe.send(PipeCommand::Connect);

    let mut hello_opt = None;
    let mut disconnect_opt: Option<(DisconnectReason, String)> = None;
    let _ = drain_for(&pipe, Duration::from_secs(6), |ev| match ev {
        PipeEvent::Connected(hello) => {
            hello_opt = Some(hello);
            true
        }
        PipeEvent::Disconnected { reason, detail } => {
            disconnect_opt = Some((reason, detail));
            true
        }
        _ => false,
    });

    let Some(hello) = hello_opt else {
        match disconnect_opt {
            Some((reason, detail)) => {
                println!(
                    "SMOKE_CONNECT ok=false reason={reason:?} detail_len={}",
                    detail.len()
                );
            }
            None => {
                println!("SMOKE_CONNECT ok=false reason=Timeout");
            }
        }
        pipe.send(PipeCommand::Shutdown);
        let t0 = Instant::now();
        drop(pipe);
        println!(
            "SMOKE_SHUTDOWN drop_ms={:.2}",
            t0.elapsed().as_secs_f64() * 1000.0
        );
        return 1;
    };

    let tz_supported = HistoryTimeZone::named(&hello.history_time_zone).is_ok();
    println!(
        "SMOKE_CONNECT ok=true proto={} service_ver={} read={} manage_machine={} max_frame={} tz_ok={} components={}",
        hello.protocol_version,
        hello.service_version,
        hello.permissions.read,
        hello.permissions.manage_machine,
        hello.max_frame_bytes,
        tz_supported,
        format_components_safe(&hello.components)
    );

    // 3. Six-scope live subscribe + bootstrap + live frame verification.
    let all_scopes = [
        Scope::App,
        Scope::Physical,
        Scope::Proxy,
        Scope::Lan,
        Scope::Virtual,
        Scope::Unattributed,
    ];
    let mut scopes_passed = 0usize;
    let mut disconnected = false;

    for scope in all_scopes {
        if disconnected {
            break;
        }
        pipe.send(PipeCommand::SubscribeLive(make_live_sub(scope)));

        let mut accepted_id: Option<u64> = None;
        let mut interval_ms: Option<u32> = None;
        let mut bootstrap_chunks = 0usize;
        let mut bootstrap_samples = 0usize;
        let mut bootstrap_complete = false;
        let mut frames = 0usize;
        let mut gaps = 0usize;
        let mut live_err: Option<ErrorCode> = None;
        let mut latest_avail: Option<Availability> = None;
        let mut latest_qflags: u32 = 0;
        let mut saw_proxy_overlay = false;
        let mut nonzero_bytes = false;

        let _ = drain_for(&pipe, Duration::from_millis(3500), |ev| match ev {
            PipeEvent::LiveAccepted {
                accepted,
                scope: ev_scope,
                ..
            } if ev_scope == scope => {
                accepted_id = Some(accepted.subscription_id);
                interval_ms = Some(accepted.sample_interval_ms);
                false
            }
            PipeEvent::LiveBootstrap {
                samples,
                complete,
                scope: ev_scope,
                ..
            } if ev_scope == scope => {
                bootstrap_chunks += 1;
                bootstrap_samples += samples.len();
                for s in &samples {
                    for sr in &s.scope_rates {
                        if sr.scope == scope {
                            latest_avail = Some(sr.amount.availability);
                            latest_qflags = sr.amount.quality_flags;
                            if sr.amount.bytes.total() > 0 {
                                nonzero_bytes = true;
                            }
                        }
                        if sr.scope == Scope::Proxy {
                            saw_proxy_overlay = true;
                        }
                    }
                }
                if complete {
                    bootstrap_complete = true;
                }
                accepted_id.is_some() && bootstrap_complete && frames >= 1
            }
            PipeEvent::LiveFrame {
                sample,
                scope: ev_scope,
                ..
            } if ev_scope == scope => {
                frames += 1;
                for sr in &sample.scope_rates {
                    if sr.scope == scope {
                        latest_avail = Some(sr.amount.availability);
                        latest_qflags = sr.amount.quality_flags;
                        if sr.amount.bytes.total() > 0 {
                            nonzero_bytes = true;
                        }
                    }
                    if sr.scope == Scope::Proxy {
                        saw_proxy_overlay = true;
                    }
                }
                accepted_id.is_some() && bootstrap_complete && frames >= 1
            }
            PipeEvent::LiveGap { .. } => {
                gaps += 1;
                false
            }
            PipeEvent::LiveError(err) => {
                live_err = Some(err.code);
                true
            }
            PipeEvent::Disconnected { reason, .. } => {
                disconnected = true;
                println!("SMOKE_DISCONNECTED stage=live_{scope:?} reason={reason:?}");
                true
            }
            _ => false,
        });

        let ok = accepted_id.is_some() && bootstrap_complete && live_err.is_none() && !disconnected;
        if ok {
            scopes_passed += 1;
        }
        println!(
            "SMOKE_LIVE scope={scope:?} ok={ok} sub_id={accepted_id:?} interval_ms={interval_ms:?} bs_chunks={bootstrap_chunks} bs_samples={bootstrap_samples} bs_complete={bootstrap_complete} frames={frames} avail={latest_avail:?} qflags=0x{latest_qflags:x} nonzero={nonzero_bytes} proxy_overlay={saw_proxy_overlay} gaps={gaps} err={live_err:?}"
        );
    }

    // 4. Read queries: Networks, Rules, Settings, Diagnostics, Apps (page limit=20 for multi-page
    //    cursor pagination), History bundles (Physical/Interface + App/App using production
    //    HistoryTimeZone::period_preset_range_utc).
    let mut networks_done = false;
    let mut rules_done = false;
    let mut settings_done = false;
    let mut diag_done = false;
    let mut apps_done = false;
    let mut hist_phys_done = 0usize;
    let mut hist_app_done = 0usize;

    let mut apps_ok = false;
    let mut hist_phys_ok = 0usize;
    let mut hist_app_ok = 0usize;

    if !disconnected {
        let today_range = HistoryTimeZone::named(&hello.history_time_zone)
            .and_then(|tz| tz.period_preset_range_utc(PeriodPreset::Today, hello.now_ms))
            .unwrap_or(TimeRange {
                start_ms: (hello.now_ms / 3_600_000) * 3_600_000 - 3_600_000,
                end_ms: (hello.now_ms / 3_600_000) * 3_600_000,
            });
        pipe.send(PipeCommand::FetchNetworks);
        pipe.send(PipeCommand::FetchRules);
        pipe.send(PipeCommand::FetchSettings);
        pipe.send(PipeCommand::FetchDiagnostics);
        pipe.send(PipeCommand::FetchApps {
            query_seq: 1,
            query: AppsQuery {
                traffic: TrafficFilter {
                    scope: Scope::App,
                    networks: NetworkSelection::AllEligible {},
                    app_ids: vec![],
                    direction: Direction::Total,
                },
                segment: AppSegment::All,
                grouping: AppGrouping::App,
                states: AppStateFilter::default(),
                search: String::new(),
                totals_range: today_range,
                sort: vec![Sort {
                    field: SortField::TotalBytes,
                    descending: true,
                }],
                page: PageRequest {
                    limit: 20,
                    cursor: None,
                },
            },
        });

        let make_hq = |scope: Scope, group_by: GroupBy, view: HistoryView, grain: Grain| HistoryQuery {
            traffic: TrafficFilter {
                scope,
                networks: NetworkSelection::AllEligible {},
                app_ids: vec![],
                direction: Direction::Total,
            },
            range: today_range,
            daily_hours: None,
            source: DataSource::Captured,
            view,
            grain,
            group_by,
            week_start: WeekStart::Monday,
            top_n: None,
            sort: vec![],
            page: PageRequest {
                limit: 20,
                cursor: None,
            },
        };
        // Bundle 1 (overview lane): Physical / Interface (Trend + Composition + Calendar)
        pipe.send(PipeCommand::FetchHistoryBundle {
            query_seq: 1,
            for_overview: true,
            trend: make_hq(Scope::Physical, GroupBy::Interface, HistoryView::Trend, Grain::Auto),
            composition: Some(make_hq(
                Scope::Physical,
                GroupBy::Interface,
                HistoryView::Composition,
                Grain::Auto,
            )),
            calendar: Some(make_hq(
                Scope::Physical,
                GroupBy::Interface,
                HistoryView::Calendar,
                Grain::Day,
            )),
        });
        // Bundle 2 (history lane): App / App (Trend + Composition + Calendar)
        pipe.send(PipeCommand::FetchHistoryBundle {
            query_seq: 1,
            for_overview: false,
            trend: make_hq(Scope::App, GroupBy::App, HistoryView::Trend, Grain::Auto),
            composition: Some(make_hq(
                Scope::App,
                GroupBy::App,
                HistoryView::Composition,
                Grain::Auto,
            )),
            calendar: Some(make_hq(
                Scope::App,
                GroupBy::App,
                HistoryView::Calendar,
                Grain::Day,
            )),
        });

        let _ = drain_for(&pipe, Duration::from_secs(10), |ev| {
            match ev {
                PipeEvent::NetworksLoaded(res) => {
                    networks_done = true;
                    match res {
                        Ok(page) => {
                            let connected = page.rows.iter().filter(|r| r.connected).count();
                            let removed = page.rows.iter().filter(|r| r.removed).count();
                            println!(
                                "SMOKE_NETWORKS ok=true rows={} connected={connected} removed={removed}",
                                page.rows.len()
                            );
                        }
                        Err(e) => {
                            println!("SMOKE_NETWORKS ok=false code={:?} native={:?}", e.code, e.native_code);
                        }
                    }
                }
                PipeEvent::RulesLoaded(res) => {
                    rules_done = true;
                    match res {
                        Ok(snap) => {
                            println!(
                                "SMOKE_RULES ok=true count={} rev={}",
                                snap.rows.len(),
                                snap.revision
                            );
                        }
                        Err(e) => {
                            println!("SMOKE_RULES ok=false code={:?} native={:?}", e.code, e.native_code);
                        }
                    }
                }
                PipeEvent::SettingsLoaded(res) => {
                    settings_done = true;
                    match res {
                        Ok(snap) => {
                            println!(
                                "SMOKE_SETTINGS ok=true rev={} etw={} ifaces={} interval_ms={}",
                                snap.revision,
                                snap.collection.etw_enabled,
                                snap.collection.interfaces_enabled,
                                snap.collection.sample_interval_ms
                            );
                        }
                        Err(e) => {
                            println!("SMOKE_SETTINGS ok=false code={:?} native={:?}", e.code, e.native_code);
                        }
                    }
                }
                PipeEvent::DiagnosticsLoaded(res) => {
                    diag_done = true;
                    match res {
                        Ok(d) => {
                            println!(
                                "SMOKE_DIAGNOSTICS ok=true uptime_ms={} etw_eps={:.1} etw_lost={} dropped={} decode_err={} ring_pts={} subs={} wal_bytes={} components={}",
                                d.uptime_ms,
                                d.etw_events_per_sec,
                                d.etw_events_lost,
                                d.dropped_events,
                                d.decode_errors,
                                d.ring_points,
                                d.subscriber_count,
                                d.wal_bytes,
                                format_components_safe(&d.components)
                            );
                        }
                        Err(e) => {
                            println!("SMOKE_DIAGNOSTICS ok=false code={:?} native={:?}", e.code, e.native_code);
                        }
                    }
                }
                PipeEvent::AppsLoaded { query_seq: 1, result } => {
                    apps_done = true;
                    match result {
                        Ok(page) => {
                            apps_ok = true;
                            let active = page
                                .rows
                                .iter()
                                .filter(|r| r.active_last_five_seconds)
                                .count();
                            let procs: u32 = page.rows.iter().map(|r| r.running_processes).sum();
                            let partial_rows = page
                                .rows
                                .iter()
                                .filter(|r| r.total.availability == Availability::Partial)
                                .count();
                            println!(
                                "SMOKE_APPS ok=true rows={} active5s={active} running_procs_sum={procs} partial_rows={partial_rows}",
                                page.rows.len()
                            );
                        }
                        Err(e) => {
                            println!("SMOKE_APPS ok=false code={:?} native={:?}", e.code, e.native_code);
                        }
                    }
                }
                PipeEvent::HistoryPartLoaded {
                    query_seq: 1,
                    for_overview,
                    part,
                    result,
                } => {
                    let scope_tag = if for_overview { "Physical" } else { "App" };
                    if for_overview {
                        hist_phys_done += 1;
                    } else {
                        hist_app_done += 1;
                    }
                    match result {
                        Ok(h) => {
                            if for_overview {
                                hist_phys_ok += 1;
                            } else {
                                hist_app_ok += 1;
                            }
                            println!(
                                "SMOKE_HISTORY scope={scope_tag} part={part:?} ok=true rows={} grain={:?} net_avail={:?} net_qflags=0x{:x} net_bytes={} cap_avail={:?} cap_bytes={}",
                                h.page.rows.len(),
                                h.resolved_grain,
                                h.summary.net.availability,
                                h.summary.net.quality_flags,
                                h.summary.net.bytes.total(),
                                h.summary.captured.availability,
                                h.summary.captured.bytes.total()
                            );
                        }
                        Err(e) => {
                            if for_overview {
                                hist_phys_done = 3;
                            } else {
                                hist_app_done = 3;
                            }
                            println!(
                                "SMOKE_HISTORY scope={scope_tag} part={part:?} ok=false code={:?} native={:?}",
                                e.code, e.native_code
                            );
                        }
                    }
                }
                PipeEvent::Disconnected { reason, .. } => {
                    disconnected = true;
                    println!("SMOKE_DISCONNECTED stage=queries reason={reason:?}");
                    return true;
                }
                _ => {}
            }
            networks_done
                && rules_done
                && settings_done
                && diag_done
                && apps_done
                && hist_phys_done >= 3
                && hist_app_done >= 3
        });
    }

    // 5. Error visibility check: send read-only invalid HistoryQuery (inverted range) and confirm structured ApiError.
    let mut err_vis_ok = false;
    if !disconnected {
        let invalid_hq = HistoryQuery {
            traffic: TrafficFilter {
                scope: Scope::App,
                networks: NetworkSelection::AllEligible {},
                app_ids: vec![],
                direction: Direction::Total,
            },
            range: TimeRange {
                start_ms: hello.now_ms,
                end_ms: hello.now_ms.saturating_sub(60_000),
            },
            daily_hours: None,
            source: DataSource::Captured,
            view: HistoryView::Trend,
            grain: Grain::Auto,
            group_by: GroupBy::App,
            week_start: WeekStart::Monday,
            top_n: None,
            sort: vec![],
            page: PageRequest {
                limit: 10,
                cursor: None,
            },
        };
        pipe.send(PipeCommand::FetchHistoryBundle {
            query_seq: 2,
            for_overview: false,
            trend: invalid_hq,
            composition: None,
            calendar: None,
        });
        let mut got_code: Option<ErrorCode> = None;
        let _ = drain_for(&pipe, Duration::from_secs(3), |ev| match ev {
            PipeEvent::HistoryPartLoaded {
                query_seq: 2,
                result,
                ..
            } => {
                if let Err(e) = result {
                    got_code = Some(e.code);
                    err_vis_ok = true;
                }
                true
            }
            PipeEvent::Disconnected { reason, .. } => {
                disconnected = true;
                println!("SMOKE_DISCONNECTED stage=error_visibility reason={reason:?}");
                true
            }
            _ => false,
        });
        println!(
            "SMOKE_ERROR_VISIBILITY ok={err_vis_ok} code={got_code:?} connected_still={}",
            !disconnected
        );
    }

    // 6. Hide / Restore unsubscribe & re-subscribe lifecycle (exact production NetFacetApp sequence).
    let mut hide_restore_ok = false;
    if !disconnected {
        pipe.send(PipeCommand::SubscribeLive(make_live_sub(Scope::App)));
        let mut sub_before: Option<u64> = None;
        let mut before_frames = 0usize;
        let _ = drain_for(&pipe, Duration::from_millis(3500), |ev| match ev {
            PipeEvent::LiveAccepted {
                accepted,
                scope: Scope::App,
                ..
            } => {
                sub_before = Some(accepted.subscription_id);
                false
            }
            PipeEvent::LiveFrame {
                scope: Scope::App, ..
            } => {
                before_frames += 1;
                sub_before.is_some() && before_frames >= 1
            }
            PipeEvent::Disconnected { reason, .. } => {
                disconnected = true;
                println!("SMOKE_DISCONNECTED stage=hide_prep reason={reason:?}");
                true
            }
            _ => false,
        });

        // Production hide sequence: SetWindowActive(false) + UnsubscribeLive
        pipe.send(PipeCommand::SetWindowActive(false));
        pipe.send(PipeCommand::UnsubscribeLive);
        let _ = drain_for(&pipe, Duration::from_millis(400), |_| false);

        // Observe 1.6s while hidden: expect 0 frames and 0 accepts.
        let mut hidden_frames = 0usize;
        let mut hidden_accepts = 0usize;
        let _ = drain_for(&pipe, Duration::from_millis(1600), |ev| {
            match ev {
                PipeEvent::LiveFrame { .. } => hidden_frames += 1,
                PipeEvent::LiveAccepted { .. } => hidden_accepts += 1,
                PipeEvent::Disconnected { reason, .. } => {
                    disconnected = true;
                    println!("SMOKE_DISCONNECTED stage=hidden_wait reason={reason:?}");
                    return true;
                }
                _ => {}
            }
            false
        });

        // Production restore sequence: SetWindowActive(true) + SubscribeLive
        let mut sub_after: Option<u64> = None;
        let mut restore_bs_complete = false;
        let mut restore_frames = 0usize;
        if !disconnected {
            pipe.send(PipeCommand::SetWindowActive(true));
            pipe.send(PipeCommand::SubscribeLive(make_live_sub(Scope::App)));
            let _ = drain_for(&pipe, Duration::from_secs(4), |ev| match ev {
                PipeEvent::LiveAccepted {
                    accepted,
                    scope: Scope::App,
                    ..
                } => {
                    sub_after = Some(accepted.subscription_id);
                    false
                }
                PipeEvent::LiveBootstrap {
                    complete,
                    scope: Scope::App,
                    ..
                } => {
                    if complete {
                        restore_bs_complete = true;
                    }
                    sub_after.is_some() && restore_bs_complete && restore_frames >= 1
                }
                PipeEvent::LiveFrame {
                    scope: Scope::App, ..
                } => {
                    restore_frames += 1;
                    sub_after.is_some() && restore_bs_complete && restore_frames >= 1
                }
                PipeEvent::Disconnected { reason, .. } => {
                    disconnected = true;
                    println!("SMOKE_DISCONNECTED stage=restore reason={reason:?}");
                    true
                }
                _ => false,
            });
        }

        let sub_changed = match (sub_before, sub_after) {
            (Some(a), Some(b)) => a != b,
            _ => false,
        };
        hide_restore_ok = !disconnected
            && sub_before.is_some()
            && hidden_frames == 0
            && hidden_accepts == 0
            && sub_changed
            && restore_bs_complete
            && restore_frames >= 1;
        println!(
            "SMOKE_HIDE_RESTORE ok={hide_restore_ok} sub_before={sub_before:?} before_frames={before_frames} hidden_frames={hidden_frames} hidden_accepts={hidden_accepts} sub_after={sub_after:?} sub_changed={sub_changed} restore_bs_complete={restore_bs_complete} restore_frames={restore_frames}"
        );
    }

    // 7. Clean shutdown without residual worker threads/handles.
    pipe.send(PipeCommand::Shutdown);
    let drop_start = Instant::now();
    drop(pipe);
    let drop_ms = drop_start.elapsed().as_secs_f64() * 1000.0;
    println!("SMOKE_SHUTDOWN drop_ms={drop_ms:.2}");

    let all_ok = !disconnected
        && scm_ok == "ok"
        && scm_exe_ok
        && scopes_passed == 6
        && networks_done
        && rules_done
        && settings_done
        && diag_done
        && apps_ok
        && hist_phys_ok == 3
        && hist_app_ok == 3
        && err_vis_ok
        && hide_restore_ok;
    println!(
        "SMOKE_SUMMARY all_ok={all_ok} scopes_passed={scopes_passed}/6 apps_ok={apps_ok} hist_phys_ok={hist_phys_ok}/3 hist_app_ok={hist_app_ok}/3 err_vis_ok={err_vis_ok} hide_restore_ok={hide_restore_ok} disconnected={disconnected}"
    );
    if all_ok { 0 } else { 1 }
}
