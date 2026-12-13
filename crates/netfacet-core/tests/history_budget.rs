use netfacet_core::{CoreError, history::*, store::*};
use netfacet_protocol::*;
use rusqlite::params;

const H: i64 = 3_600_000;
const SMALL: usize = 64 * 1024;

fn range(start_ms: i64, end_ms: i64) -> TimeRange { TimeRange { start_ms, end_ms } }
fn setup(hours: i64) -> Store {
    let mut store = Store::open_in_memory("UTC").unwrap();
    store.add_hours(&generate_hours(&[OffsetSegment {
        range: range(0, hours * H), utc_offset_minutes: 0,
    }]).unwrap()).unwrap();
    store
}
fn app(store: &mut Store, name: &str) -> Id {
    store.upsert_app(&AppIdentity {
        id: 0, display_name: name.into(), exe_path: Some(format!("C:\\Apps\\{name}.exe")),
        msix_key: None, kind: AppKind::Desktop,
    }, None, 0).unwrap()
}
fn network(store: &mut Store, number: usize, class: Option<AdapterClass>) -> Id {
    let guid = format!("00000000-0000-0000-0000-{number:012}");
    store.upsert_network(&NetworkRow {
        id: 0, name: format!("net{number}"),
        identity: match class {
            Some(class) => NetworkIdentity::Adapter { interface_guid: guid, class },
            None => NetworkIdentity::Profile { profile_guid: guid, ssid_bytes: None },
        }, connected: false, removed: false, linked_ids: vec![],
    }, 0).unwrap()
}
fn query(hours: i64) -> HistoryQuery {
    HistoryQuery {
        traffic: TrafficFilter { scope: Scope::App, networks: NetworkSelection::AllEligible {},
            app_ids: vec![], direction: Direction::Total },
        range: range(0, hours * H), daily_hours: None, source: DataSource::Captured,
        view: HistoryView::Composition, grain: Grain::Hour, group_by: GroupBy::App,
        week_start: WeekStart::Monday, top_n: None, sort: vec![],
        page: PageRequest { limit: 1, cursor: None },
    }
}
fn fact(hour: i64, app_id: Id, rx: u64) -> UsageRow {
    UsageRow { key: UsageKey { hour_ms: hour, source: DataSource::Captured, scope: Scope::App,
        app_id: Some(app_id), adapter_id: None, profile_id: None, reason: UnattributedReason::None },
        bytes: Bytes { rx, tx: rx * 2 }, quality_flags: 0 }
}
fn assert_budget_error(store: &mut Store, q: &HistoryQuery, budget: usize) {
    let error = store.history_query_with_budget(1, q, 0, budget).unwrap_err();
    assert!(matches!(error, CoreError::RangeTooLarge), "{error:?}");
    assert_eq!(error.api_error().code, ErrorCode::RangeTooLarge);
}

#[test]
fn irrelevant_scope_source_app_network_and_hours_do_not_consume_fact_memory() {
    let mut store = setup(48);
    let selected = app(&mut store, "selected");
    let other = app(&mut store, "other");
    let adapter = network(&mut store, 1, Some(AdapterClass::Physical));
    let profile = network(&mut store, 2, None);
    let foreign = network(&mut store, 3, Some(AdapterClass::Physical));
    let mut q = query(48);
    q.traffic.app_ids = vec![selected];
    q.traffic.networks = NetworkSelection::Selected { ids: vec![adapter, profile], include_unknown: false };
    q.daily_hours = Some(DailyHours { from_hour: 0, to_hour: 1 });
    let mut selected_fact = fact(0, selected, 7);
    selected_fact.key.adapter_id = Some(adapter);
    selected_fact.key.profile_id = Some(profile);
    store.commit_usage_batch(&UsageBatch { sequence: 1, usage: vec![selected_fact], ..Default::default() }).unwrap();
    let before = store.history_query_with_budget(1, &q, 0, SMALL).unwrap();
    store.release_queries(1);

    // Thousands of raw facts, but only the original one satisfies all SQL predicates.
    let conn = store.connection();
    conn.execute_batch("BEGIN").unwrap();
    for hour in 0..48 {
        for (scope, source, app_id, net) in [
            ("proxy", "captured", selected, adapter),
            ("app", "srum", selected, adapter),
            ("app", "captured", other, adapter),
            ("app", "captured", selected, foreign),
        ] {
            conn.execute("INSERT INTO usage_hourly(hour_ms,source,scope,app_id,adapter_id,reason,rx_bytes,tx_bytes) VALUES(?1,?2,?3,?4,?5,'none',900,900)", params![hour * H, source, scope, app_id, net]).unwrap();
        }
    }
    // More adapter/profile combinations in a different scope do not enter the Rust reader.
    for number in 4..36 {
        conn.execute("INSERT INTO networks(kind,stable_key,name,adapter_class,first_seen_ms,last_seen_ms) VALUES('adapter',?1,'foreign','physical',0,0)", [format!("foreign{number}")]).unwrap();
        let net = conn.last_insert_rowid();
        for hour in 0..48 {
            conn.execute("INSERT INTO usage_hourly(hour_ms,source,scope,app_id,adapter_id,reason,rx_bytes,tx_bytes) VALUES(?1,'captured','proxy',?2,?3,'none',900,900)", params![hour * H, selected, net]).unwrap();
        }
    }
    conn.execute_batch("COMMIT").unwrap();
    let after = store.history_query_with_budget(1, &q, 0, SMALL).unwrap();
    assert_eq!(before.summary, after.summary);
    assert_eq!(before.page.rows, after.page.rows);
    assert_eq!(after.summary.net.bytes, Bytes { rx: 7, tx: 14 });
}

#[test]
fn matching_groups_exceed_budget_even_with_one_row_page_and_top_n() {
    let mut store = setup(1);
    let id = app(&mut store, "hosts");
    let hosts = (0..120).map(|i| HostUsage {
        hour_ms: 0, app_id: Some(id), adapter_id: None, profile_id: None, scope: Scope::App,
        host: format!("host-{i:04}.example"), remote_ip: "192.0.2.1".into(), evidence: NameEvidence::Dns,
        bytes: Bytes { rx: 1, tx: 2 }, first_ms: 0, last_ms: 1, quality_flags: 0,
    }).collect();
    store.commit_usage_batch(&UsageBatch { sequence: 1, hosts, usage: vec![fact(0, id, 120)], ..Default::default() }).unwrap();
    let mut q = query(1);
    q.group_by = GroupBy::Host;
    q.top_n = Some(1);
    assert_budget_error(&mut store, &q, SMALL);
    // Failure does not retain a snapshot or return a silently truncated success.
    let result = store.history_query(1, &q, 0).unwrap();
    assert_eq!(result.summary.net.bytes.rx, 120);
    assert_eq!(result.page.rows.len(), 1);
    assert!(result.page.next_cursor.is_some());
}

#[test]
fn metadata_vectors_have_budgets_before_usage_or_output_exists() {
    let mut hours = setup(160);
    assert_budget_error(&mut hours, &query(160), SMALL);

    let mut coverage = setup(1);
    for i in 0..400 {
        coverage.connection().execute("INSERT INTO capture_coverage(source,start_ms,end_ms,state) VALUES('etw',?1,?2,'complete')", params![i, i + 1]).unwrap();
    }
    // Contiguous samples require one interval, but real gaps still count towards the budget.
    coverage.history_query_with_budget(1, &query(1), 0, SMALL).unwrap();
    coverage.release_queries(1);
    coverage.connection().execute_batch(
        "UPDATE capture_coverage SET start_ms=start_ms*2,end_ms=end_ms*2-1"
    ).unwrap();
    assert_budget_error(&mut coverage, &query(1), SMALL);

    let mut networks = setup(1);
    let adapter = network(&mut networks, 1, Some(AdapterClass::Physical));
    let profile = network(&mut networks, 2, None);
    let mut q = query(1);
    q.traffic.scope = Scope::Physical;
    q.group_by = GroupBy::Interface;
    q.traffic.networks = NetworkSelection::Selected { ids: vec![profile], include_unknown: false };
    for i in 0..400 { networks.bind_network(adapter, profile, i, Some(i + 1)).unwrap(); }
    assert_budget_error(&mut networks, &q, SMALL);

    let mut networks = setup(1);
    for i in 0..400 { network(&mut networks, i, Some(AdapterClass::Physical)); }
    q.traffic.networks = NetworkSelection::AllEligible {};
    assert_budget_error(&mut networks, &q, SMALL);
}

#[test]
fn bounded_summary_pages_and_csv_share_exclusion_hidden_and_source_semantics() {
    let mut store = setup(6);
    let visible = app(&mut store, "visible");
    let hidden = app(&mut store, "hidden");
    let excluded = app(&mut store, "excluded");
    let mut rules = store.load_rules().unwrap();
    store.update_rules(&mut rules, |rules| rules.patch_apps(&[hidden], &RulePatch { hide_from_ranking: Some(true), ..Default::default() }, rules.revision(), 0)).unwrap();
    store.update_rules(&mut rules, |rules| rules.patch_apps(&[excluded], &RulePatch { exclude_from_app_total: Some(true), ..Default::default() }, rules.revision(), 0)).unwrap();
    store.set_capture_cutoff(2 * H).unwrap();
    store.import_srum(&[SrumRecord { generation_key: "test".into(), auto_id: 1, record_ms: 0,
        interval: range(0, H), hour_ms: 0, app_id: Some(visible), adapter_id: None, profile_id: None,
        bytes: Bytes { rx: 5, tx: 10 } }]).unwrap();
    let mut usage = Vec::new();
    for hour in 2..6 {
        usage.extend([fact(hour * H, visible, 10), fact(hour * H, hidden, 3), fact(hour * H, excluded, 7)]);
    }
    store.commit_usage_batch(&UsageBatch { sequence: store.last_sequence() + 1, usage,
        coverage: vec![Coverage { source: CoverageSource::Etw, adapter_id: None, range: range(2 * H, 6 * H),
            state: CoverageState::Complete, quality_flags: 0, continue_previous: true }], ..Default::default() }).unwrap();
    let mut q = query(6);
    q.source = DataSource::CapturedWithSrumBeforeInstall;
    q.traffic.direction = Direction::Download;
    q.view = HistoryView::Details;
    let first = store.history_query_with_budget(1, &q, 0, SMALL).unwrap();
    assert_eq!(first.summary.net.bytes, Bytes { rx: 57, tx: 0 });
    assert_eq!(first.summary.captured.bytes.rx, 80);
    assert_eq!(first.summary.srum.bytes.rx, 5);
    assert_eq!(first.summary.excluded_bytes.rx, 28);
    assert_eq!(first.summary.hidden_bytes.rx, 12);
    assert_eq!(first.summary.covered_ms, 4 * H as u64);
    assert_eq!(first.summary.net.availability, Availability::Partial);
    let mut rows = first.page.rows.clone();
    let mut cursor = first.page.next_cursor.clone();
    while let Some(next) = cursor {
        q.page.cursor = Some(next);
        let page = store.history_query_with_budget(1, &q, 1, SMALL).unwrap();
        assert_eq!(page.summary, first.summary);
        rows.extend(page.page.rows);
        cursor = page.page.next_cursor;
    }
    assert_eq!(rows.iter().map(|r| r.amount.bytes.rx).sum::<u64>(), 57);
    let mut csv = Vec::new();
    store.export_history_csv(1, &first.query_id, &["rx_bytes".into(), "tx_bytes".into()], 2, &mut csv).unwrap();
    let text = String::from_utf8(csv).unwrap();
    assert_eq!(text.lines().count() - 1, rows.len());
    assert_eq!(text.lines().skip(1).map(|line| line.split(',').next().unwrap().trim_matches('"').parse::<u64>().unwrap()).sum::<u64>(), 57);
    assert!(text.lines().skip(1).all(|line| line.ends_with(",\"0\"")));
}
