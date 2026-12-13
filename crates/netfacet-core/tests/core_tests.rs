use std::{
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

use netfacet_core::{
    CoreError, aggregate::*, history::*, identity::*, notifications::*, ring::*, rules::RuleSet,
    store::*,
};
use netfacet_protocol::*;

const H: i64 = 3_600_000;
fn range(start: i64, end: i64) -> TimeRange {
    TimeRange {
        start_ms: start,
        end_ms: end,
    }
}
fn app(id: i64, name: &str) -> AppIdentity {
    AppIdentity {
        id,
        display_name: name.into(),
        exe_path: Some(format!("C:\\Apps\\{name}.exe")),
        msix_key: None,
        kind: AppKind::Desktop,
    }
}
fn hours(start: i64, end: i64) -> Vec<HistoryHour> {
    generate_hours(&[OffsetSegment {
        range: range(start, end),
        utc_offset_minutes: 0,
    }])
    .unwrap()
}
fn setup(count: i64) -> Store {
    let mut s = Store::open_in_memory("UTC").unwrap();
    s.add_hours(&hours(0, count * H)).unwrap();
    s
}
fn query(scope: Scope, end: i64) -> HistoryQuery {
    HistoryQuery {
        traffic: TrafficFilter {
            scope,
            networks: NetworkSelection::AllEligible {},
            app_ids: vec![],
            direction: Direction::Total,
        },
        range: range(0, end),
        daily_hours: None,
        source: DataSource::Captured,
        view: HistoryView::Trend,
        grain: Grain::Hour,
        group_by: GroupBy::App,
        week_start: WeekStart::Monday,
        top_n: None,
        sort: vec![],
        page: PageRequest {
            limit: 500,
            cursor: None,
        },
    }
}
fn coverage(start: i64, end: i64, state: CoverageState, flags: u32) -> Coverage {
    Coverage {
        source: CoverageSource::Etw,
        adapter_id: None,
        range: range(start, end),
        state,
        quality_flags: flags,
        continue_previous: true,
    }
}
fn fact(hour: i64, scope: Scope, app_id: Option<Id>, bytes: u64) -> UsageRow {
    UsageRow {
        key: UsageKey {
            hour_ms: hour,
            source: DataSource::Captured,
            scope,
            app_id,
            adapter_id: None,
            profile_id: None,
            reason: if scope == Scope::Unattributed {
                UnattributedReason::ProcessUnknown
            } else {
                UnattributedReason::None
            },
        },
        bytes: Bytes { rx: bytes, tx: 0 },
        quality_flags: 0,
    }
}
fn total(s: &mut Store, q: &HistoryQuery) -> HistoryResult {
    s.release_queries(1);
    s.history_query(1, q, 0).unwrap()
}
fn install_rule(rules: &mut RuleSet, matcher: RuleMatch, flags: RuleFlags) -> Id {
    rules
        .upsert(None, RuleDraft { matcher, flags }, rules.revision(), 0)
        .unwrap()
        .affected_ids[0]
}
fn process(pid: u32, tick: i64, app: Id, start: i64, end: Option<i64>) -> ProcessIdentity {
    ProcessIdentity {
        key: ProcessKey {
            pid,
            start_time_utc: tick,
        },
        app_id: Some(app),
        start_ms: start,
        end_ms: end,
    }
}
fn traffic(ts: i64, key: Option<ProcessKey>, bytes: u64, leg: LocalLeg) -> TrafficEvent {
    TrafficEvent {
        ts_ms: ts,
        process: key,
        adapter_id: None,
        profile_id: None,
        bytes: Bytes { rx: bytes, tx: 0 },
        local_leg: leg,
        on_link: false,
        host: None,
    }
}

#[test]
fn c01_rules_single_winner_patch_and_conflict() {
    let mut store = setup(1);
    let stored = store.upsert_app(&app(0, "durable"), None, 0).unwrap();
    let mut persisted = store.load_rules().unwrap();
    store
        .update_rules(&mut persisted, |r| {
            r.upsert(
                None,
                RuleDraft {
                    matcher: RuleMatch::Exe("DURABLE.EXE".into()),
                    flags: RuleFlags {
                        hide_from_ranking: true,
                        ..RuleFlags::default()
                    },
                },
                0,
                0,
            )
        })
        .unwrap();
    assert!(store.load_rules().unwrap().flags(stored).hide_from_ranking);
    assert_eq!(
        store.load_rules().unwrap().snapshot().rows[0].draft.matcher,
        RuleMatch::Exe("DURABLE.EXE".into())
    );
    store.connection().execute_batch("CREATE TEMP TRIGGER fail_rule BEFORE DELETE ON app_rules BEGIN SELECT RAISE(ABORT,'rule write failed'); END;").unwrap();
    assert!(
        store
            .update_rules(&mut persisted, |r| r.delete(&[1], 1))
            .is_err()
    );
    assert_eq!(persisted.revision(), 1);
    assert!(persisted.flags(stored).hide_from_ranking);
    assert_eq!(store.load_rules().unwrap().revision(), 1);
    let mut a = app(1, "Demo");
    a.msix_key = Some("Acme.Demo_8wekyb3d8bbwe".into());
    let mut r = RuleSet::new([a.clone()]);
    let exe = RuleFlags {
        hide_from_ranking: true,
        ..RuleFlags::default()
    };
    let msix = RuleFlags {
        exclude_from_app_total: true,
        is_proxy_core: true,
        ..RuleFlags::default()
    };
    install_rule(&mut r, RuleMatch::Exe("DEMO.EXE".into()), exe);
    install_rule(&mut r, msix_match(&a).unwrap(), msix);
    let id = install_rule(
        &mut r,
        RuleMatch::Path(a.exe_path.clone().unwrap()),
        RuleFlags::default(),
    );
    assert_eq!(r.effective(&a).flags, RuleFlags::default());
    r.delete(&[id], r.revision()).unwrap();
    assert_eq!(r.flags(1), msix);
    let rev = r.revision();
    r.patch_apps(
        &[1],
        &RulePatch {
            hide_from_ranking: Some(true),
            ..RulePatch::default()
        },
        rev,
        1,
    )
    .unwrap();
    assert_eq!(
        r.flags(1),
        RuleFlags {
            hide_from_ranking: true,
            ..msix
        }
    );
    assert!(matches!(r.delete(&[], rev), Err(CoreError::Conflict)));
    let preview = r
        .preview(
            None,
            RuleDraft {
                matcher: RuleMatch::Exe("Demo.exe".into()),
                flags: exe,
            },
        )
        .unwrap();
    assert!(preview.duplicate_rule_id.is_some());
    assert_eq!(preview.total_matches, 1);
    assert!(normalize_exe("*.exe").is_err());
    assert!(normalize_exe("C:\\a.exe").is_err());
    assert!(normalize_msix("Acme.Demo_1.0.0.0_x64__8wekyb3d8bbwe").is_err());
    assert_eq!(
        normalize_path("\\\\?\\C:\\Apps\\Demo.EXE").unwrap(),
        "c:\\apps\\demo.exe"
    );
    assert_eq!(
        msix_match(&app(2, "plain")).unwrap_err().code(),
        ErrorCode::NoMsixIdentity
    );
    assert_eq!(
        app_key(&a, Some("Bin\\Demo.exe")).unwrap(),
        app_key(
            &AppIdentity {
                exe_path: Some("C:\\Version2\\Demo.exe".into()),
                ..a
            },
            Some("bin\\demo.exe")
        )
        .unwrap()
    );
}

#[test]
fn builtin_proxy_is_the_fallback_after_every_user_matcher() {
    let mut core = app(1, "MIHOMO");
    core.msix_key = Some("Acme.Demo_8wekyb3d8bbwe".into());
    let unresolved = AppIdentity {
        id: 2,
        exe_path: None,
        display_name: "mihomo.exe".into(),
        ..core.clone()
    };
    let temporary = AppIdentity {
        id: 3,
        exe_path: Some(r"C:\Apps\mihomo.exe.tmp".into()),
        ..core.clone()
    };
    let mut rules = RuleSet::new([core.clone(), unresolved, temporary]);
    let builtin = RuleFlags {
        is_proxy_core: true,
        ..RuleFlags::default()
    };
    assert_eq!(rules.flags(1), builtin);
    assert_eq!(rules.effective(&core).rule_id, None);
    assert_eq!(rules.flags(2), RuleFlags::default());
    assert_eq!(rules.flags(3), RuleFlags::default());
    assert!(rules.snapshot().rows.is_empty());

    let register = app(4, "Xray");
    rules.register_app(register.clone());
    assert_eq!(rules.flags(4), builtin);
    rules.register_app(AppIdentity {
        exe_path: None,
        ..register
    });
    assert_eq!(rules.flags(4), RuleFlags::default());

    let hide = RuleFlags {
        hide_from_ranking: true,
        ..RuleFlags::default()
    };
    let exclude = RuleFlags {
        exclude_from_app_total: true,
        ..RuleFlags::default()
    };
    let exe = install_rule(&mut rules, RuleMatch::Exe("mihomo.exe".into()), hide);
    assert_eq!(rules.flags(1), hide);
    let msix = install_rule(&mut rules, msix_match(&core).unwrap(), exclude);
    assert_eq!(rules.flags(1), exclude);
    let path = install_rule(
        &mut rules,
        RuleMatch::Path(core.exe_path.clone().unwrap()),
        RuleFlags::default(),
    );
    assert_eq!(rules.effective(&core).rule_id, Some(path));
    assert_eq!(rules.flags(1), RuleFlags::default());
    for (id, expected) in [(path, exclude), (msix, hide), (exe, builtin)] {
        rules.delete(&[id], rules.revision()).unwrap();
        assert_eq!(rules.flags(1), expected);
    }

    rules
        .patch_apps(
            &[1],
            &RulePatch {
                hide_from_ranking: Some(true),
                ..RulePatch::default()
            },
            rules.revision(),
            1,
        )
        .unwrap();
    assert_eq!(
        rules.flags(1),
        RuleFlags {
            hide_from_ranking: true,
            ..builtin
        }
    );
}

#[test]
fn c02_pid_reuse_and_late_event_keep_filetime_identity() {
    let mut agg = Aggregator::default();
    let r = RuleSet::new([app(1, "old"), app(2, "new")]);
    let old = process(10, 134_150_208_001_234_567, 1, 0, Some(100));
    let new = process(10, 134_150_208_001_234_568, 2, 100, None);
    agg.processes.insert(old.clone());
    agg.processes.insert(new.clone());
    agg.traffic(
        &traffic(150, Some(new.key), 20, LocalLeg::Remote),
        &hours(0, H)[0],
        &r,
    );
    agg.traffic(
        &traffic(50, Some(old.key), 10, LocalLeg::Remote),
        &hours(0, H)[0],
        &r,
    );
    agg.traffic(
        &traffic(50, Some(new.key), 7, LocalLeg::Remote),
        &hours(0, H)[0],
        &r,
    );
    agg.traffic(
        &traffic(150, None, 3, LocalLeg::Remote),
        &hours(0, H)[0],
        &r,
    );
    let bytes = |id| {
        agg.usage()
            .find(|r| r.key.app_id == Some(id))
            .unwrap()
            .bytes
            .rx
    };
    assert_eq!(bytes(1), 10);
    assert_eq!(bytes(2), 20);
    assert_eq!(agg.total(Scope::Unattributed, &r).rx, 10);
    agg.processes.expire(30_101);
    assert!(agg.processes.resolve(Some(old.key), 50).is_none());
}

#[test]
fn c03_independent_six_scopes_proxy_and_exclusion() {
    const M: u64 = 1024 * 1024;
    let mut rules = RuleSet::new([app(1, "browser"), app(2, "mihomo")]);
    let p = process(1, 1, 1, 0, None);
    let core = process(2, 2, 2, 0, None);
    let mut agg = Aggregator::default();
    agg.processes.insert(p.clone());
    agg.processes.insert(core.clone());
    let h = &hours(0, H)[0];
    agg.traffic(
        &traffic(1000, Some(p.key), 100 * M, LocalLeg::ConfirmedApplication),
        h,
        &rules,
    );
    agg.traffic(
        &traffic(1000, Some(core.key), 100 * M, LocalLeg::ProxyServer),
        h,
        &rules,
    );
    agg.traffic(
        &traffic(1000, Some(core.key), 105 * M, LocalLeg::Remote),
        h,
        &rules,
    );
    for (id, class, delta) in [
        (1, AdapterClass::Physical, 108 * M),
        (2, AdapterClass::Virtual, 110 * M),
    ] {
        let sample = CounterSample {
            ts_ms: 0,
            adapter_id: id,
            profile_id: None,
            luid: id as u64,
            class,
            octets: Bytes::default(),
            discontinuous: false,
            boundary_uncertain: false,
        };
        assert!(agg.counter(sample.clone(), h).is_none());
        agg.counter(
            CounterSample {
                ts_ms: 1000,
                octets: Bytes { rx: delta, tx: 0 },
                ..sample
            },
            h,
        )
        .unwrap();
    }
    assert_eq!(agg.total(Scope::App, &rules).rx, 100 * M);
    assert_eq!(agg.total(Scope::Proxy, &rules).rx, 105 * M);
    assert_eq!(agg.total(Scope::Unattributed, &rules).rx, 105 * M);
    assert_eq!(agg.total(Scope::Physical, &rules).rx, 108 * M);
    rules
        .patch_apps(
            &[1],
            &RulePatch {
                exclude_from_app_total: Some(true),
                ..RulePatch::default()
            },
            rules.revision(),
            1000,
        )
        .unwrap();
    assert_eq!(agg.total(Scope::App, &rules).rx, 0);
    assert_eq!(agg.total(Scope::Physical, &rules).rx, 108 * M);
    assert_eq!(agg.total(Scope::Virtual, &rules).rx, 110 * M);
    // LAN overlaps App and Unattributed, and disable cannot leave application/host detail rows.
    let mut lan = traffic(2000, Some(p.key), 4, LocalLeg::Remote);
    lan.on_link = true;
    agg.traffic(&lan, h, &rules);
    assert_eq!(agg.total(Scope::Lan, &rules).rx, 4);
    rules
        .patch_apps(
            &[1],
            &RulePatch {
                disable_app_capture: Some(true),
                ..RulePatch::default()
            },
            rules.revision(),
            2001,
        )
        .unwrap();
    lan.ts_ms = 2002;
    lan.host = Some((
        "secret.test".into(),
        "192.168.1.2".into(),
        NameEvidence::Dns,
    ));
    agg.traffic(&lan, h, &rules);
    assert!(agg.batch(1).hosts.is_empty());
    assert!(
        agg.usage()
            .any(|r| r.key.reason == UnattributedReason::CaptureDisabled && r.key.app_id.is_none())
    );

    install_rule(
        &mut rules,
        RuleMatch::Exe("mihomo.exe".into()),
        RuleFlags::default(),
    );
    agg.traffic(
        &traffic(3000, Some(core.key), 3, LocalLeg::Remote),
        h,
        &rules,
    );
    assert_eq!(agg.total(Scope::App, &rules).rx, 3);
    assert_eq!(agg.total(Scope::Proxy, &rules).rx, 105 * M);
}

fn network(s: &mut Store, class: Option<AdapterClass>, number: u8, removed: bool) -> Id {
    let guid = format!("00000000-0000-0000-0000-{number:012}");
    let identity = if let Some(class) = class {
        NetworkIdentity::Adapter {
            interface_guid: guid,
            class,
        }
    } else {
        NetworkIdentity::Profile {
            profile_guid: guid,
            ssid_bytes: Some(vec![0xff, 0]),
        }
    };
    s.upsert_network(
        &NetworkRow {
            id: 0,
            name: format!("net{number}"),
            identity,
            connected: false,
            removed,
            linked_ids: vec![],
        },
        0,
    )
    .unwrap()
}
#[test]
fn c04_network_union_virtual_validation_and_retained_identity() {
    let mut s = setup(1);
    let adapter = network(&mut s, Some(AdapterClass::Physical), 1, false);
    let profile = network(&mut s, None, 2, false);
    let virtual_id = network(&mut s, Some(AdapterClass::Virtual), 3, false);
    s.bind_network(adapter, profile, 0, Some(H)).unwrap();
    let mut row = fact(0, Scope::Physical, None, 108);
    row.key.adapter_id = Some(adapter);
    row.key.profile_id = Some(profile);
    s.commit_usage_batch(&UsageBatch {
        sequence: 1,
        usage: vec![row],
        coverage: vec![Coverage {
            source: CoverageSource::Interface,
            adapter_id: Some(adapter),
            ..coverage(0, H, CoverageState::Complete, 0)
        }],
        ..UsageBatch::default()
    })
    .unwrap();
    let mut q = query(Scope::Physical, H);
    q.traffic.networks = NetworkSelection::Selected {
        ids: vec![adapter, profile],
        include_unknown: false,
    };
    assert_eq!(total(&mut s, &q).summary.net.bytes.rx, 108);
    q.traffic.networks = NetworkSelection::Selected {
        ids: vec![virtual_id],
        include_unknown: false,
    };
    assert!(matches!(
        s.history_query(2, &q, 0),
        Err(CoreError::InvalidNetworkForScope)
    ));
    // Removal retains identity and historical selection.
    s.connection()
        .execute(
            "UPDATE networks SET removed_ms=?1 WHERE id=?2",
            rusqlite::params![H, adapter],
        )
        .unwrap();
    q.traffic.networks = NetworkSelection::Selected {
        ids: vec![adapter],
        include_unknown: false,
    };
    assert_eq!(total(&mut s, &q).summary.net.bytes.rx, 108);
    q.traffic.networks = NetworkSelection::Selected {
        ids: vec![],
        include_unknown: false,
    };
    assert_eq!(total(&mut s, &q).summary.net.bytes.total(), 0);
}

#[test]
fn c05_coverage_zero_missing_loss_disabled_and_srum_not_gap_fill() {
    for (coverage_rows, expected) in [
        (
            vec![coverage(0, H, CoverageState::Complete, 0)],
            Availability::Complete,
        ),
        (vec![], Availability::NoData),
        (
            vec![coverage(
                0,
                H,
                CoverageState::Partial,
                quality_flags::ETW_LOSS,
            )],
            Availability::Partial,
        ),
        (
            vec![coverage(0, H, CoverageState::Disabled, 0)],
            Availability::Disabled,
        ),
    ] {
        let mut s = setup(1);
        s.commit_usage_batch(&UsageBatch {
            sequence: 1,
            coverage: coverage_rows,
            ..UsageBatch::default()
        })
        .unwrap();
        let result = total(&mut s, &query(Scope::App, H));
        assert_eq!(result.summary.net.availability, expected);
        assert_eq!(result.summary.net.bytes.total(), 0);
        assert_eq!(result.page.rows[0].amount.availability, expected);
    }
    let mut s = setup(2);
    let id = s.upsert_app(&app(0, "srum"), None, 0).unwrap();
    s.set_capture_cutoff(H).unwrap();
    let r = SrumRecord {
        generation_key: "ese-signature".into(),
        auto_id: 1,
        record_ms: 0,
        interval: range(0, H),
        hour_ms: 0,
        app_id: Some(id),
        adapter_id: None,
        profile_id: None,
        bytes: Bytes { rx: 10, tx: 0 },
    };
    s.import_srum(&[r]).unwrap();
    let mut q = query(Scope::App, 2 * H);
    q.source = DataSource::CapturedWithSrumBeforeInstall;
    let result = total(&mut s, &q);
    assert_eq!(result.summary.net.bytes.rx, 10);
    assert_eq!(result.summary.net.availability, Availability::Partial);
    assert_eq!(result.summary.covered_ms, 0);
    q.source = DataSource::Captured;
    assert_eq!(
        total(&mut s, &q).summary.net.availability,
        Availability::NoData
    );
    q.source = DataSource::Srum;
    q.traffic.scope = Scope::Physical;
    assert!(matches!(
        s.history_query(2, &q, 0),
        Err(CoreError::UnsupportedSourceForScope)
    ));
}

#[test]
fn overlapping_coverage_is_clipped_to_each_history_bucket() {
    let mut store = setup(3);
    // Insert out of time order and keep a long complete interval active across
    // the nested loss interval and the next hour boundary.
    for (start, end, state, flags) in [
        (H / 2, H, "partial", quality_flags::ETW_LOSS),
        (0, 2 * H, "complete", 0),
    ] {
        store
            .connection()
            .execute(
                "INSERT INTO capture_coverage(source,start_ms,end_ms,state,quality_flags)
                 VALUES('etw',?1,?2,?3,?4)",
                rusqlite::params![start, end, state, flags],
            )
            .unwrap();
    }
    let result = total(&mut store, &query(Scope::App, 3 * H));
    assert_eq!(result.summary.covered_ms, (2 * H) as u64);
    assert_eq!(result.summary.net.availability, Availability::Partial);
    assert_eq!(
        result.summary.net.quality_flags,
        quality_flags::ETW_LOSS | quality_flags::SOURCE_GAP,
    );
    let rows = result.page.rows;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].amount.availability, Availability::Partial);
    assert_eq!(rows[0].amount.quality_flags, quality_flags::ETW_LOSS);
    assert_eq!(rows[1].amount.availability, Availability::Complete);
    assert_eq!(rows[2].amount.availability, Availability::NoData);
}

fn sample(seq: u64, ts: i64, elapsed: u64) -> LiveSample {
    LiveSample {
        seq,
        start_ms: ts - elapsed as i64,
        ts_ms: ts,
        elapsed_ms: elapsed,
        scope_rates: vec![ScopeRate {
            scope: Scope::App,
            amount: Amount {
                bytes: Bytes { rx: 100, tx: 0 },
                availability: Availability::Complete,
                quality_flags: 0,
            },
            rate: None,
        }],
        per_app_rates: vec![],
        per_network_rates: vec![],
    }
}
#[test]
fn c06_detailed_snapshot_survives_ring_eviction_without_copying() {
    use netfacet_core::ring::AppNetworkAmount;
    use std::sync::Arc;

    let point = sample(1, 1000, 1000);
    let dimension = AppNetworkAmount {
        app_id: Some(7),
        adapter_id: Some(9),
        profile_id: None,
        scope: Scope::App,
        amount: point.scope_rates[0].amount,
    };
    let budget = LiveRing::estimated_bytes(&point) + std::mem::size_of::<AppNetworkAmount>();
    let mut ring = LiveRing::with_budget(1000, budget).unwrap();
    ring.push_detailed(point, 1000, vec![dimension]).unwrap();
    let snapshot = ring.snapshot_detailed();
    let second_snapshot = ring.snapshot_detailed();
    assert!(Arc::ptr_eq(&snapshot[0].0, &second_snapshot[0].0));
    assert!(Arc::ptr_eq(&snapshot[0].1, &second_snapshot[0].1));
    assert_eq!(ring.dimensions(1).unwrap()[0].app_id, Some(7));

    ring.push(sample(2, 2000, 1000), 2000).unwrap();
    assert!(ring.dimensions(1).is_none());
    assert!(ring.bytes() <= budget);
    drop(ring);
    assert_eq!(snapshot[0].0.seq, 1);
    assert_eq!(snapshot[0].1[0].app_id, Some(7));
    assert_eq!(snapshot[0].1[0].amount.bytes.rx, 100);
}

#[test]
fn c06_live_window_uses_sample_timestamps_and_preserves_short_history_and_gaps() {
    const END: i64 = 600_000;
    for interval in [250_u32, 500, 1000, 2000] {
        let mut ring = LiveRing::new(interval).unwrap();
        for seq in 1..=END as u64 / u64::from(interval) {
            let ts = seq * u64::from(interval);
            ring.push(sample(seq, ts as i64, u64::from(interval)), ts)
                .unwrap();
        }
        // A client can widen, narrow and widen again without changing service retention.
        for window_ms in [60_000_i64, 300_000, 120_000, 300_000] {
            let start = END - window_ms;
            let window = ring.snapshot_detailed_between(start, END);
            assert_eq!(window.len(), (window_ms / i64::from(interval) + 1) as usize);
            assert_eq!(window.first().unwrap().0.ts_ms, start);
            assert_eq!(window.last().unwrap().0.ts_ms, END);
            assert!(
                window
                    .windows(2)
                    .all(|pair| pair[1].0.seq == pair[0].0.seq + 1)
            );
        }
    }

    let mut short = LiveRing::new(250).unwrap();
    short.push(sample(1, END - 10_000, 250), 250).unwrap();
    short.push(sample(2, END - 250, 9_750), 10_000).unwrap();
    short.push(sample(3, END + 10, 260), 10_260).unwrap();
    let history = short.snapshot_detailed_between(END - 300_000, END + 10);
    assert_eq!(
        history.iter().map(|(s, _)| s.ts_ms).collect::<Vec<_>>(),
        [END - 10_000, END - 250, END + 10]
    );
    assert!(history[1].0.scope_rates[0].rate.is_none());
    let rate = history[2].0.scope_rates[0].rate.unwrap().rx_bytes_per_sec;
    assert!((rate - 100_000.0 / 260.0).abs() < 1e-9);
    assert_eq!(short.snapshot_detailed_between(END - 300_000, END).len(), 2);
    assert_eq!(short.latest().unwrap().seq, 3);
}

#[test]
fn c06_ring_capacity_interval_clock_sleep_and_memory() {
    for (interval, capacity) in [(250, 14400), (500, 7200), (1000, 3600), (2000, 1800)] {
        let mut ring = LiveRing::new(interval).unwrap();
        assert_eq!(ring.nominal_capacity(), capacity);
        for seq in 1..=capacity + 1 {
            ring.push(
                sample(
                    seq as u64,
                    (seq * interval as usize) as i64,
                    interval.into(),
                ),
                (seq * interval as usize) as u64,
            )
            .unwrap();
        }
        assert_eq!(ring.len(), capacity);
    }
    let mut ring = LiveRing::new(250).unwrap();
    ring.push(sample(1, 250, 250), 250).unwrap();
    ring.set_interval(2000).unwrap();
    ring.push(sample(2, 2250, 2000), 2250).unwrap();
    assert_eq!(ring.len(), 2);
    assert_eq!(ring.transition_capacity(), 14400);
    assert_eq!(
        ring.samples()[1].scope_rates[0]
            .rate
            .unwrap()
            .rx_bytes_per_sec,
        50.0
    );
    let gaps = ring.push(sample(3, -5000, 2000), 4250).unwrap();
    assert!(gaps.iter().any(|g| matches!(
        g,
        LiveEvent::Gap {
            reason: GapReason::ClockChanged,
            ..
        }
    )));
    let gaps = ring.push(sample(4, 15000, 20000), 24250).unwrap();
    assert!(gaps.iter().any(|g| matches!(
        g,
        LiveEvent::Gap {
            reason: GapReason::Sleep,
            ..
        }
    )));
    assert!(ring.samples()[3].scope_rates[0].rate.is_none());
    let point = sample(1, 1000, 1000);
    let budget = LiveRing::estimated_bytes(&point);
    let mut small = LiveRing::with_budget(1000, budget).unwrap();
    small.push(point, 1000).unwrap();
    let gaps = small.push(sample(2, 2000, 1000), 2000).unwrap();
    assert_eq!(small.len(), 1);
    assert_eq!(small.evictions(), 1);
    assert_eq!(small.retained_from_ms(), Some(1000));
    assert!(matches!(
        gaps[0],
        LiveEvent::Gap {
            reason: GapReason::MemoryLimit,
            first_missing_seq: 1,
            last_missing_seq: 1
        }
    ));
}

#[test]
fn c07_history_views_csv_midnight_dst_week_and_reset() {
    let mut s = setup(48);
    let id = s.upsert_app(&app(0, "=formula"), None, 0).unwrap();
    s.commit_usage_batch(&UsageBatch {
        sequence: 1,
        usage: (0..48)
            .map(|h| fact(h * H, Scope::App, Some(id), h as u64 + 1))
            .collect(),
        coverage: vec![coverage(0, 48 * H, CoverageState::Complete, 0)],
        ..UsageBatch::default()
    })
    .unwrap();
    let mut q = query(Scope::App, 48 * H);
    q.daily_hours = Some(DailyHours {
        from_hour: 22,
        to_hour: 6,
    });
    let expected = (0..48)
        .filter(|h| h % 24 >= 22 || h % 24 < 6)
        .map(|h| h as u64 + 1)
        .sum::<u64>();
    let mut summary = None;
    for view in [
        HistoryView::Trend,
        HistoryView::Calendar,
        HistoryView::Composition,
        HistoryView::Details,
    ] {
        q.view = view;
        let r = total(&mut s, &q);
        assert_eq!(r.summary.net.bytes.rx, expected);
        if let Some(previous) = &summary {
            assert_eq!(previous, &r.summary);
        }
        summary = Some(r.summary.clone());
        assert_eq!(
            r.page.rows.iter().map(|r| r.amount.bytes.rx).sum::<u64>(),
            expected
        );
        let mut csv = Vec::new();
        s.export_history_csv(
            1,
            &r.query_id,
            &["label".into(), "rx_bytes".into()],
            0,
            &mut csv,
        )
        .unwrap();
        let csv = String::from_utf8(csv).unwrap();
        let sum = csv
            .lines()
            .skip(1)
            .map(|line| {
                line.rsplit(',')
                    .next()
                    .unwrap()
                    .trim_matches('"')
                    .parse::<u64>()
                    .unwrap()
            })
            .sum::<u64>();
        assert_eq!(sum, expected);
        if view == HistoryView::Composition {
            assert!(csv.contains("'=formula"));
        }
    }
    q.daily_hours = None;
    q.grain = Grain::Week;
    q.view = HistoryView::Trend;
    q.week_start = WeekStart::Monday;
    assert_eq!(total(&mut s, &q).page.rows[0].local_label, "1969-12-29");
    q.week_start = WeekStart::Sunday;
    assert_eq!(total(&mut s, &q).page.rows[0].local_label, "1969-12-28");
    assert_eq!(
        monthly_period_dates("2024-02-29", 31).unwrap(),
        ("2024-02-29".into(), "2024-03-31".into())
    );
    assert_eq!(
        monthly_period_dates("2024-03-01", 31).unwrap().0,
        "2024-02-29"
    );
    assert_eq!(
        monthly_period_dates("2023-02-28", 31).unwrap().1,
        "2023-03-31"
    );
    // US fall-back: two 01:00 hours have distinct UTC starts and offsets.
    let base = days_from_civil(2024, 11, 3) * 24 * H;
    let dst = generate_hours(&[
        OffsetSegment {
            range: range(base + 4 * H, base + 6 * H),
            utc_offset_minutes: -240,
        },
        OffsetSegment {
            range: range(base + 6 * H, base + 9 * H),
            utc_offset_minutes: -300,
        },
    ])
    .unwrap();
    assert_eq!(dst.iter().filter(|h| h.local_hour == 1).count(), 2);
    let mut ds = Store::open_in_memory("Eastern Standard Time").unwrap();
    ds.add_hours(&dst).unwrap();
    let a = ds.upsert_app(&app(0, "dst"), None, 0).unwrap();
    ds.commit_usage_batch(&UsageBatch {
        sequence: 1,
        usage: dst
            .iter()
            .map(|h| fact(h.range.start_ms, Scope::App, Some(a), 1))
            .collect(),
        coverage: vec![coverage(
            base + 4 * H,
            base + 9 * H,
            CoverageState::Complete,
            0,
        )],
        ..UsageBatch::default()
    })
    .unwrap();
    let mut dq = query(Scope::App, base + 9 * H);
    dq.range.start_ms = base + 4 * H;
    dq.daily_hours = Some(DailyHours {
        from_hour: 1,
        to_hour: 2,
    });
    let result = total(&mut ds, &dq);
    assert_eq!(result.summary.net.bytes.rx, 2);
    assert_eq!(result.page.rows.len(), 2);
    assert_ne!(
        result.page.rows[0].utc_offset_minutes,
        result.page.rows[1].utc_offset_minutes
    );
    let short = generate_hours(&[OffsetSegment {
        range: range(0, H + 30 * 60_000),
        utc_offset_minutes: 345,
    }])
    .unwrap();
    assert_eq!(short[0].range.end_ms, 15 * 60_000);
    assert_eq!(csv_cell(" \t@SUM(A1)"), "\"' \t@SUM(A1)\"");
}

#[test]
fn builtin_proxy_reprojects_app_net_after_opening_existing_usage() {
    let path = temp_db();
    let mut store = Store::open_file(&path, "UTC").unwrap();
    store.add_hours(&hours(0, H)).unwrap();
    let mihomo = store.upsert_app(&app(0, "Mihomo"), None, 0).unwrap();
    let browser = store.upsert_app(&app(0, "Browser"), None, 0).unwrap();
    let uu = store
        .upsert_app(
            &AppIdentity {
                exe_path: Some(r"C:\Program Files\Netease\UU\uu.exe".into()),
                ..app(0, "uu")
            },
            None,
            0,
        )
        .unwrap();
    let continuum = store
        .upsert_app(
            &AppIdentity {
                exe_path: Some(r"C:\Apps\Continuum\uu.exe".into()),
                ..app(0, "uu")
            },
            None,
            0,
        )
        .unwrap();
    store
        .commit_usage_batch(&UsageBatch {
            sequence: 1,
            usage: vec![
                fact(0, Scope::App, Some(mihomo), 70),
                fact(0, Scope::App, Some(browser), 10),
                fact(0, Scope::App, Some(uu), 20),
                fact(0, Scope::App, Some(continuum), 5),
                fact(0, Scope::Proxy, Some(mihomo), 30),
            ],
            coverage: vec![coverage(0, H, CoverageState::Complete, 0)],
            ..UsageBatch::default()
        })
        .unwrap();
    drop(store);

    let mut store = Store::open_file(&path, "UTC").unwrap();
    let mut rules = store.load_rules().unwrap();
    assert!(rules.flags(mihomo).is_proxy_core);
    assert!(!rules.flags(browser).is_proxy_core);
    assert!(rules.flags(uu).is_proxy_core);
    assert!(!rules.flags(continuum).is_proxy_core);
    assert_eq!(rules.revision(), 0);
    assert!(rules.snapshot().rows.is_empty());

    let app = query(Scope::App, H);
    let net = total(&mut store, &app).summary;
    assert_eq!(net.net.bytes.rx, 15);
    assert_eq!(net.captured.bytes.rx, 105);
    assert_eq!(net.excluded_bytes.rx, 90);
    let mut drilldown = app.clone();
    drilldown.traffic.app_ids = vec![mihomo];
    assert_eq!(total(&mut store, &drilldown).summary.net.bytes.rx, 70);
    let proxy = query(Scope::Proxy, H);
    assert_eq!(total(&mut store, &proxy).summary.net.bytes.rx, 30);

    store
        .update_rules(&mut rules, |r| {
            r.patch_apps(
                &[mihomo],
                &RulePatch {
                    is_proxy_core: Some(false),
                    ..RulePatch::default()
                },
                r.revision(),
                H,
            )
        })
        .unwrap();
    let override_id = rules.snapshot().rows[0].id;
    drop(store);

    let mut store = Store::open_file(&path, "UTC").unwrap();
    let mut rules = store.load_rules().unwrap();
    assert!(!rules.flags(mihomo).is_proxy_core);
    assert_eq!(total(&mut store, &app).summary.net.bytes.rx, 85);
    store
        .update_rules(&mut rules, |r| r.delete(&[override_id], r.revision()))
        .unwrap();
    assert!(store.load_rules().unwrap().snapshot().rows.is_empty());
    assert!(rules.flags(mihomo).is_proxy_core);
    assert_eq!(total(&mut store, &app).summary.net.bytes.rx, 15);
    assert_eq!(total(&mut store, &drilldown).summary.net.bytes.rx, 70);
    assert_eq!(total(&mut store, &proxy).summary.net.bytes.rx, 30);
    drop(store);
    cleanup(&path);
}

#[test]
fn history_proxy_mark_reprojects_app_net_and_keeps_original_facts() {
    let mut store = setup(2);
    let proxy = store.upsert_app(&app(0, "proxy"), None, 0).unwrap();
    let browser = store.upsert_app(&app(0, "browser"), None, 0).unwrap();
    let hidden = store.upsert_app(&app(0, "hidden"), None, 0).unwrap();
    let mut rules = store.load_rules().unwrap();
    store
        .update_rules(&mut rules, |r| {
            r.patch_apps(
                &[hidden],
                &RulePatch {
                    hide_from_ranking: Some(true),
                    ..RulePatch::default()
                },
                r.revision(),
                0,
            )
        })
        .unwrap();
    let usage = vec![
        fact(0, Scope::App, Some(proxy), 70),
        fact(0, Scope::App, Some(browser), 10),
        fact(0, Scope::App, Some(hidden), 20),
        fact(0, Scope::App, None, 7),
        fact(H, Scope::Proxy, Some(proxy), 80),
        fact(H, Scope::Lan, Some(proxy), 30),
        fact(H, Scope::Unattributed, None, 9),
    ];
    let hosts = usage
        .iter()
        .filter(|row| row.key.scope == Scope::App)
        .enumerate()
        .map(|(index, row)| HostUsage {
            hour_ms: row.key.hour_ms,
            app_id: row.key.app_id,
            adapter_id: None,
            profile_id: None,
            scope: row.key.scope,
            host: format!("host-{index}.example"),
            remote_ip: "192.0.2.10".into(),
            evidence: NameEvidence::Dns,
            bytes: row.bytes,
            first_ms: 1,
            last_ms: 1,
            quality_flags: 0,
        })
        .collect();
    store
        .commit_usage_batch(&UsageBatch {
            sequence: 1,
            usage,
            hosts,
            coverage: vec![coverage(0, 2 * H, CoverageState::Complete, 0)],
            ..UsageBatch::default()
        })
        .unwrap();

    let mut q = query(Scope::App, 2 * H);
    q.view = HistoryView::Composition;
    q.sort = vec![Sort {
        field: SortField::TotalBytes,
        descending: true,
    }];
    q.page.limit = 1;
    let before = store.history_query(2, &q, 0).unwrap();
    assert_eq!(before.summary.net.bytes.rx, 107);
    assert_eq!(before.page.rows[0].key, Some(GroupKey::App(proxy)));

    store
        .update_rules(&mut rules, |r| {
            r.patch_apps(
                &[proxy],
                &RulePatch {
                    is_proxy_core: Some(true),
                    ..RulePatch::default()
                },
                r.revision(),
                H,
            )
        })
        .unwrap();
    assert!(!rules.flags(proxy).exclude_from_app_total);
    let mut old_page = q.clone();
    old_page.page.cursor = before.page.next_cursor;
    let old_page = store.history_query(2, &old_page, 1).unwrap();
    assert_eq!(old_page.summary.net.bytes.rx, 107);
    assert_eq!(old_page.rule_revision, before.rule_revision);

    q.page.limit = 500;
    for (view, group) in [
        (HistoryView::Composition, GroupBy::App),
        (HistoryView::Details, GroupBy::Host),
        (HistoryView::Trend, GroupBy::App),
        (HistoryView::Calendar, GroupBy::App),
    ] {
        q.view = view;
        q.group_by = group;
        let marked = total(&mut store, &q);
        assert_eq!(marked.rule_revision, rules.revision());
        assert_eq!(marked.summary.net.bytes.rx, 37);
        assert_eq!(marked.summary.captured.bytes.rx, 107);
        assert_eq!(marked.summary.excluded_bytes.rx, 70);
        assert_eq!(marked.summary.hidden_bytes.rx, 20);
        assert_eq!(
            marked
                .page
                .rows
                .iter()
                .map(|r| r.amount.bytes.rx)
                .sum::<u64>(),
            37
        );
        if view == HistoryView::Composition {
            assert_eq!(
                marked
                    .page
                    .rows
                    .iter()
                    .map(|r| r.key.clone())
                    .collect::<Vec<_>>(),
                vec![
                    Some(GroupKey::Other),
                    Some(GroupKey::App(browser)),
                    Some(GroupKey::Unknown),
                ]
            );
            let mut csv = Vec::new();
            store
                .export_history_csv(1, &marked.query_id, &["rx_bytes".into()], 0, &mut csv)
                .unwrap();
            let csv = String::from_utf8(csv).unwrap();
            assert_eq!(
                csv.lines()
                    .skip(1)
                    .map(|line| line.trim_matches('"').parse::<u64>().unwrap())
                    .sum::<u64>(),
                37
            );
        }
    }

    assert_eq!(
        store
            .app_totals(&q.traffic, q.range)
            .unwrap()
            .iter()
            .find(|(id, _)| *id == proxy)
            .unwrap()
            .1
            .bytes
            .rx,
        70
    );
    q.traffic.app_ids = vec![proxy];
    assert_eq!(total(&mut store, &q).summary.net.bytes.rx, 70);
    q.traffic.app_ids.clear();
    for (scope, bytes) in [
        (Scope::Proxy, 80),
        (Scope::Lan, 30),
        (Scope::Unattributed, 9),
    ] {
        q.traffic.scope = scope;
        assert_eq!(total(&mut store, &q).summary.net.bytes.rx, bytes);
    }
    q.traffic.scope = Scope::App;

    for (patch, expected) in [
        (
            RulePatch {
                is_proxy_core: Some(false),
                ..RulePatch::default()
            },
            107,
        ),
        (
            RulePatch {
                exclude_from_app_total: Some(true),
                ..RulePatch::default()
            },
            37,
        ),
    ] {
        store
            .update_rules(&mut rules, |r| {
                r.patch_apps(&[proxy], &patch, r.revision(), H)
            })
            .unwrap();
        assert!(!rules.flags(proxy).is_proxy_core);
        assert_eq!(total(&mut store, &q).summary.net.bytes.rx, expected);
    }
}

#[test]
fn history_calendar_preserves_a_persisted_partial_hour_at_a_gap() {
    let mut store = Store::open_in_memory("India Standard Time").unwrap();
    let zone_hours = |range| {
        generate_hours(&[OffsetSegment {
            range,
            utc_offset_minutes: 330,
        }])
    };
    store
        .add_hours(&zone_hours(range(H, H + H / 2)).unwrap())
        .unwrap();
    let mut q = query(Scope::App, H + H / 2);
    q.range.start_ms = H / 2;

    let result = store
        .history_query_with_calendar(1, &q, 0, |_, _| zone_hours(range(H / 2, H + H / 2)))
        .unwrap();
    assert_eq!(result.effective_windows, vec![q.range]);
    assert_eq!(result.page.rows.len(), 2);
    assert_eq!(result.page.rows[0].interval, range(H / 2, H));
    assert_eq!(result.page.rows[1].interval, range(H, H + H / 2));
    assert_eq!(result.summary.net.availability, Availability::NoData);
}

static TEMP: AtomicU64 = AtomicU64::new(0);
fn temp_db() -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/core-tests");
    std::fs::create_dir_all(&root).unwrap();
    root.join(format!(
        "{}-{}.db",
        std::process::id(),
        TEMP.fetch_add(1, Ordering::Relaxed)
    ))
}
fn cleanup(path: &std::path::Path) {
    for suffix in ["", "-wal", "-shm"] {
        let p = PathBuf::from(format!("{}{suffix}", path.display()));
        if p.exists() {
            std::fs::remove_file(p).unwrap();
        }
    }
}
#[test]
fn c08_idle_query_expiry_releases_wal_readers() {
    let path = temp_db();
    let mut store = Store::open_file(&path, "UTC").unwrap();
    store.add_hours(&hours(0, H)).unwrap();
    let id = store.upsert_app(&app(0, "idle-reader"), None, 0).unwrap();
    let q = query(Scope::App, H);
    let first = store.history_query(1, &q, 0).unwrap();
    let second = store.history_query(2, &q, 50).unwrap();
    assert!(matches!(store.history_query(3, &q, 50), Err(CoreError::Busy)));
    store.commit_usage_batch(&UsageBatch {
        sequence: 1,
        usage: vec![fact(0, Scope::App, Some(id), 10)],
        ..UsageBatch::default()
    }).unwrap();
    store.connection().busy_timeout(std::time::Duration::ZERO).unwrap();
    let checkpoint_busy = |store: &Store| -> i64 {
        store.connection().query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0)).unwrap()
    };

    // No new query or disconnect arrives: only periodic expiry can release the readers.
    store.expire_queries(9_999);
    assert_eq!(checkpoint_busy(&store), 1);
    store.expire_queries(10_000);
    assert!(matches!(store.cancel_query(1, &first.query_id), Err(CoreError::QueryExpired)));
    assert_eq!(checkpoint_busy(&store), 1); // The later query still holds its lease.
    store.expire_queries(10_050);
    assert!(matches!(store.cancel_query(2, &second.query_id), Err(CoreError::QueryExpired)));
    assert_eq!(checkpoint_busy(&store), 0);
    store.history_query(3, &q, 10_050).unwrap();
    drop(store);
    cleanup(&path);
}

#[test]
fn c08_absolute_batch_atomic_rollback_hosts_snapshot_and_backup() {
    let path = temp_db();
    let backup = temp_db();
    let mut s = Store::open_file(&path, "UTC").unwrap();
    s.add_hours(&hours(0, 2 * H)).unwrap();
    let id = s.upsert_app(&app(0, "store"), None, 0).unwrap();
    let host = HostUsage {
        hour_ms: 0,
        app_id: Some(id),
        adapter_id: None,
        profile_id: None,
        scope: Scope::App,
        host: "test".into(),
        remote_ip: "1.2.3.4".into(),
        evidence: NameEvidence::Ip,
        bytes: Bytes { rx: 10, tx: 0 },
        first_ms: 0,
        last_ms: 1,
        quality_flags: quality_flags::ETW_LOSS,
    };
    let batch = UsageBatch {
        sequence: 1,
        usage: vec![fact(0, Scope::App, Some(id), 10)],
        hosts: vec![
            host.clone(),
            HostUsage {
                hour_ms: H,
                bytes: Bytes { rx: 5, tx: 0 },
                quality_flags: quality_flags::DECODE_LOSS,
                ..host
            },
        ],
        coverage: vec![coverage(0, H, CoverageState::Complete, 0)],
        ..UsageBatch::default()
    };
    assert!(s.commit_usage_batch(&batch).unwrap());
    assert!(!s.commit_usage_batch(&batch).unwrap());
    assert_eq!(s.load_usage().unwrap()[0].bytes.rx, 10);
    let day: (i64, u32) = s
        .connection()
        .query_row("SELECT rx_bytes,quality_flags FROM hosts_daily", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(day, (15, 3));
    s.connection().execute_batch("CREATE TEMP TRIGGER fail_usage BEFORE INSERT ON usage_hourly BEGIN SELECT RAISE(ABORT,'injected write failure'); END;").unwrap();
    let failed = UsageBatch {
        sequence: 2,
        usage: vec![fact(0, Scope::App, Some(id), 30)],
        ..UsageBatch::default()
    };
    assert!(s.commit_usage_batch(&failed).is_err());
    assert_eq!(s.last_sequence(), 1);
    assert_eq!(s.load_usage().unwrap()[0].bytes.rx, 10);
    s.connection()
        .execute_batch("DROP TRIGGER fail_usage")
        .unwrap();
    let mut q = query(Scope::App, 2 * H);
    q.page.limit = 1;
    let first = s.history_query(5, &q, 0).unwrap();
    assert!(first.page.next_cursor.is_some());
    s.commit_usage_batch(&failed).unwrap();
    q.page.cursor = first.page.next_cursor.clone();
    let second = s.history_query(5, &q, 1).unwrap();
    assert_eq!(second.summary.net.bytes.rx, 10);
    let mut changed = q.clone();
    changed.traffic.direction = Direction::Upload;
    assert!(matches!(
        s.history_query(5, &changed, 2),
        Err(CoreError::InvalidArgument(_))
    ));
    assert!(s.history_query(6, &q, 2).is_err());
    assert!(matches!(
        s.history_query(5, &q, 10000),
        Err(CoreError::QueryExpired)
    ));
    // Adjacent segments with identical state extend one row, restart segments do not.
    s.commit_usage_batch(&UsageBatch {
        sequence: 3,
        coverage: vec![coverage(H, 2 * H, CoverageState::Complete, 0)],
        ..UsageBatch::default()
    })
    .unwrap();
    assert_eq!(
        s.connection()
            .query_row("SELECT COUNT(*) FROM capture_coverage", [], |r| r
                .get::<_, u32>(0))
            .unwrap(),
        1
    );
    s.integrity_check().unwrap();
    s.backup_to(&backup).unwrap();
    drop(s);
    let restored = Store::open_file(&backup, "different zone ignored").unwrap();
    assert_eq!(restored.history_time_zone(), "UTC");
    assert_eq!(restored.load_usage().unwrap()[0].bytes.rx, 30);
    drop(restored);
    cleanup(&backup);
    cleanup(&path);
}

#[test]
fn c09_srum_generation_absolute_reimport_and_cutoff() {
    let mut s = setup(4);
    let id = s.upsert_app(&app(0, "srum"), None, 0).unwrap();
    s.set_capture_cutoff(2 * H).unwrap();
    let r = SrumRecord {
        generation_key: "database-signature-A".into(),
        auto_id: 7,
        record_ms: H,
        interval: range(0, H),
        hour_ms: 0,
        app_id: Some(id),
        adapter_id: None,
        profile_id: None,
        bytes: Bytes { rx: 10, tx: 0 },
    };
    s.import_srum(std::slice::from_ref(&r)).unwrap();
    s.import_srum(std::slice::from_ref(&r)).unwrap();
    assert_eq!(s.load_usage().unwrap()[0].bytes.rx, 10);
    s.import_srum(&[SrumRecord {
        bytes: Bytes { rx: 12, tx: 0 },
        ..r.clone()
    }])
    .unwrap();
    assert_eq!(s.load_usage().unwrap()[0].bytes.rx, 12);
    s.import_srum(&[SrumRecord {
        generation_key: "database-signature-B".into(),
        ..r.clone()
    }])
    .unwrap();
    assert_eq!(s.load_usage().unwrap()[0].bytes.rx, 22);
    let outcome = s
        .import_srum(&[
            SrumRecord {
                auto_id: 8,
                interval: range(H, 3 * H),
                hour_ms: H,
                ..r.clone()
            },
            SrumRecord {
                auto_id: 9,
                interval: range(2 * H, 3 * H),
                hour_ms: 2 * H,
                ..r
            },
        ])
        .unwrap();
    assert_eq!(outcome, (0, 2));
    s.commit_usage_batch(&UsageBatch {
        sequence: 1,
        usage: vec![fact(2 * H, Scope::App, Some(id), 5)],
        coverage: vec![coverage(2 * H, 4 * H, CoverageState::Complete, 0)],
        ..UsageBatch::default()
    })
    .unwrap();
    let mut q = query(Scope::App, 4 * H);
    q.source = DataSource::CapturedWithSrumBeforeInstall;
    let result = total(&mut s, &q);
    assert_eq!(result.summary.net.bytes.rx, 27);
    assert_eq!(result.summary.captured.bytes.rx, 5);
    assert_eq!(result.summary.srum.bytes.rx, 22);
}

fn limit(bytes: u64) -> LimitSample<'static> {
    LimitSample {
        limit_kind: "daily",
        settings_revision: 1,
        scope: Scope::Physical,
        period: range(0, 24 * H),
        recorded_bytes: bytes,
        threshold_bytes: 100,
        warning_percent: 80,
        quality_flags: 0,
        now_ms: 1000,
    }
}
#[test]
fn c10_threshold_checkpoints_dedupe_read_dismiss_and_device_disconnect() {
    let mut n = NotificationState::default();
    assert!(n.evaluate_limit(limit(79)).is_none());
    assert!(n.evaluate_limit(limit(80)).is_some());
    assert!(n.evaluate_limit(limit(99)).is_none());
    assert!(n.evaluate_limit(limit(100)).is_some());
    assert!(n.evaluate_limit(limit(50)).is_none());
    assert_eq!(n.rows().len(), 2);
    let mut n = NotificationState::default();
    assert!(n.evaluate_limit(limit(150)).is_some());
    assert_eq!(n.rows().len(), 1);
    assert_eq!(n.rows()[0].kind, NotificationKind::LimitExceeded);
    let path = temp_db();
    let mut s = Store::open_file(&path, "UTC").unwrap();
    s.commit_usage_batch(&UsageBatch {
        sequence: 1,
        notifications: Some(n.clone()),
        ..UsageBatch::default()
    })
    .unwrap();
    drop(s);
    let s = Store::open_file(&path, "UTC").unwrap();
    let mut n = s.load_notifications();
    assert!(n.evaluate_limit(limit(151)).is_none());
    assert_eq!(n.rows().len(), 1);
    drop(s);
    cleanup(&path);
    let payload = NotificationPayload::CollectionIssue {
        component: "etw".into(),
        detail: "loss".into(),
    };
    let id = n.record(
        "etw".into(),
        NotificationKind::CollectionIssue,
        Level::Warning,
        payload.clone(),
        2000,
    );
    n.mark_read(&NotificationSelection::Ids { ids: vec![id] }, true, 2001);
    n.record(
        "etw".into(),
        NotificationKind::CollectionIssue,
        Level::Warning,
        payload.clone(),
        2002,
    );
    let row = n.rows().into_iter().find(|r| r.id == id).unwrap();
    assert!(!row.read);
    assert_eq!(row.occurrences, 2);
    n.dismiss(&NotificationSelection::Ids { ids: vec![id] }, 2003);
    n.record(
        "etw".into(),
        NotificationKind::CollectionIssue,
        Level::Warning,
        payload,
        2004,
    );
    assert!(!n.rows().iter().any(|r| r.id == id));
    assert_eq!(
        device_presence(false, true, true, 0, 100000, 1000),
        DevicePresence::NetworkDisconnected
    );
    assert_eq!(
        device_presence(true, false, true, 0, 100000, 1000),
        DevicePresence::Seen
    );
    assert_eq!(
        device_presence(true, true, false, 0, 100000, 1000),
        DevicePresence::Seen
    );
    assert_eq!(
        device_presence(true, true, true, 0, 100000, 1000),
        DevicePresence::Missing
    );
}
