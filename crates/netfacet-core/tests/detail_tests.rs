use netfacet_core::{
    CoreError,
    aggregate::{Aggregator, LocalLeg, TrafficEvent},
    history::{OffsetSegment, generate_hours},
    identity::ProcessIdentity,
    store::*,
};
use netfacet_protocol::*;
use std::{
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::{Duration, Instant},
};

const H: i64 = 3_600_000;
fn range(end: i64) -> TimeRange {
    TimeRange {
        start_ms: 0,
        end_ms: end,
    }
}
fn filter() -> TrafficFilter {
    TrafficFilter {
        scope: Scope::App,
        networks: NetworkSelection::AllEligible {},
        app_ids: vec![],
        direction: Direction::Total,
    }
}
fn app(name: &str) -> AppIdentity {
    AppIdentity {
        id: 0,
        display_name: name.into(),
        exe_path: Some(format!("C:\\Apps\\{name}.exe")),
        msix_key: None,
        kind: AppKind::Desktop,
    }
}
fn setup() -> (Store, Id) {
    let mut store = Store::open_in_memory("UTC").unwrap();
    store
        .add_hours(
            &generate_hours(&[OffsetSegment {
                range: range(25 * H),
                utc_offset_minutes: 0,
            }])
            .unwrap(),
        )
        .unwrap();
    let id = store.upsert_app(&app("detail"), None, 0).unwrap();
    (store, id)
}
fn coverage() -> Coverage {
    Coverage {
        source: CoverageSource::Etw,
        adapter_id: None,
        range: range(25 * H),
        state: CoverageState::Complete,
        quality_flags: 0,
        continue_previous: false,
    }
}

#[test]
fn raw_process_bytes_survive_pid_reuse_restart_and_idempotent_batches() {
    let (mut store, id) = setup();
    let hours = generate_hours(&[OffsetSegment {
        range: range(H),
        utc_offset_minutes: 0,
    }])
    .unwrap();
    let old = ProcessKey {
        pid: 9,
        start_time_utc: 116444736000000001,
    };
    let new = ProcessKey {
        pid: 9,
        start_time_utc: 116444736000000002,
    };
    let mut agg = Aggregator::default();
    for (key, start, end) in [(old, 0, Some(1500)), (new, 1500, None)] {
        let p = ProcessIdentity {
            key,
            app_id: Some(id),
            start_ms: start,
            end_ms: end,
        };
        agg.processes.insert(p.clone());
        store.save_process(&p).unwrap();
    }
    let rules = store.load_rules().unwrap();
    for (process, ts_ms, rx) in [(old, 1000, 13), (new, 2000, 37)] {
        agg.traffic(
            &TrafficEvent {
                ts_ms,
                process: Some(process),
                adapter_id: None,
                profile_id: None,
                bytes: Bytes { rx, tx: 2 },
                local_leg: LocalLeg::Remote,
                on_link: false,
                host: Some(("8.8.8.8".into(), "8.8.8.8".into(), NameEvidence::Ip)),
            },
            &hours[0],
            &rules,
        );
    }
    // Old FILETIME arriving after that lifetime ended cannot be charged to the new PID.
    agg.traffic(
        &TrafficEvent {
            ts_ms: 2000,
            process: Some(old),
            adapter_id: None,
            profile_id: None,
            bytes: Bytes { rx: 99, tx: 0 },
            local_leg: LocalLeg::Remote,
            on_link: false,
            host: None,
        },
        &hours[0],
        &rules,
    );
    let mut batch = agg.batch(1);
    batch.coverage.push(coverage());
    assert!(store.commit_usage_batch(&batch).unwrap());
    assert!(!store.commit_usage_batch(&batch).unwrap());
    let totals = store.process_totals(&filter(), range(H), None).unwrap();
    assert_eq!(totals.len(), 2);
    assert_eq!(totals[0].process, old);
    assert_eq!(totals[0].total.bytes.rx, 13);
    assert_eq!(totals[1].process, new);
    assert_eq!(totals[1].total.bytes.rx, 37);
    assert_eq!(
        store.app_totals(&filter(), range(H)).unwrap()[0].1.bytes.rx,
        50
    );
    let mut restarted = Aggregator::new(store.load_usage().unwrap());
    restarted.seed_process_usage(store.load_process_usage_since(0).unwrap());
    restarted.seed_hosts(store.load_hosts_since(0).unwrap());
    let p = ProcessIdentity {
        key: new,
        app_id: Some(id),
        start_ms: 1500,
        end_ms: None,
    };
    restarted.processes.insert(p);
    restarted.traffic(
        &TrafficEvent {
            ts_ms: 3000,
            process: Some(new),
            adapter_id: None,
            profile_id: None,
            bytes: Bytes { rx: 3, tx: 0 },
            local_leg: LocalLeg::Remote,
            on_link: false,
            host: None,
        },
        &hours[0],
        &rules,
    );
    store.commit_usage_batch(&restarted.batch(2)).unwrap();
    assert_eq!(
        store.process_totals(&filter(), range(H), None).unwrap()[1]
            .total
            .bytes
            .rx,
        40
    );
    assert_eq!(
        store.app_totals(&filter(), range(H)).unwrap()[0].1.bytes.rx,
        53
    );
}

#[test]
fn disabled_capture_never_leaves_process_or_host_detail_in_overlapping_scopes() {
    let (mut store, id) = setup();
    let p = ProcessIdentity {
        key: ProcessKey {
            pid: 2,
            start_time_utc: 3,
        },
        app_id: Some(id),
        start_ms: 0,
        end_ms: None,
    };
    let mut rules = store.load_rules().unwrap();
    rules
        .upsert(
            None,
            RuleDraft {
                matcher: RuleMatch::Exe("detail.exe".into()),
                flags: RuleFlags {
                    disable_app_capture: true,
                    is_proxy_core: true,
                    ..Default::default()
                },
            },
            0,
            0,
        )
        .unwrap();
    let mut agg = Aggregator::default();
    agg.processes.insert(p.clone());
    let hours = generate_hours(&[OffsetSegment {
        range: range(H),
        utc_offset_minutes: 0,
    }])
    .unwrap();
    agg.traffic(
        &TrafficEvent {
            ts_ms: 10,
            process: Some(p.key),
            adapter_id: None,
            profile_id: None,
            bytes: Bytes { rx: 12, tx: 3 },
            local_leg: LocalLeg::Remote,
            on_link: true,
            host: Some(("private.test".into(), "10.0.0.1".into(), NameEvidence::Dns)),
        },
        &hours[0],
        &rules,
    );
    let batch = agg.batch(1);
    assert!(batch.process_usage.is_empty());
    assert!(batch.hosts.is_empty());
    assert!(batch.usage.iter().all(|r| r.key.app_id.is_none()));
    assert_eq!(agg.total(Scope::Proxy, &rules).rx, 12);
    store.commit_usage_batch(&batch).unwrap();
    assert!(store.load_process_usage().unwrap().is_empty());
}

#[test]
fn host_filter_unions_networks_and_preserves_daily_hours_scope_direction_and_evidence() {
    let (mut store, id) = setup();
    let adapter = store
        .upsert_network(
            &NetworkRow {
                id: 0,
                name: "adapter".into(),
                identity: NetworkIdentity::Adapter {
                    interface_guid: "11111111-1111-1111-1111-111111111111".into(),
                    class: AdapterClass::Physical,
                },
                connected: true,
                removed: false,
                linked_ids: vec![],
            },
            0,
        )
        .unwrap();
    let profile = store
        .upsert_network(
            &NetworkRow {
                id: 0,
                name: "profile".into(),
                identity: NetworkIdentity::Profile {
                    profile_guid: "22222222-2222-2222-2222-222222222222".into(),
                    ssid_bytes: None,
                },
                connected: true,
                removed: false,
                linked_ids: vec![],
            },
            0,
        )
        .unwrap();
    let mut batch = UsageBatch {
        sequence: 1,
        coverage: vec![coverage()],
        ..Default::default()
    };
    for (hour, scope, rx, tx) in [
        (0, Scope::App, 7, 2),
        (H, Scope::App, 19, 5),
        (24 * H, Scope::App, 11, 3),
        (0, Scope::Lan, 100, 100),
    ] {
        batch.hosts.push(HostUsage {
            hour_ms: hour,
            app_id: Some(id),
            adapter_id: Some(adapter),
            profile_id: Some(profile),
            scope,
            host: "example.test".into(),
            remote_ip: "192.0.2.1".into(),
            evidence: NameEvidence::Dns,
            bytes: Bytes { rx, tx },
            first_ms: hour + 10,
            last_ms: hour + 20,
            quality_flags: 0,
        });
    }
    store.commit_usage_batch(&batch).unwrap();
    let mut q = HostsQuery {
        traffic: TrafficFilter {
            networks: NetworkSelection::Selected {
                ids: vec![adapter, profile],
                include_unknown: false,
            },
            direction: Direction::Download,
            ..filter()
        },
        range: range(25 * H),
        daily_hours: Some(DailyHours {
            from_hour: 23,
            to_hour: 1,
        }),
        grouping: HostGrouping::App,
        search: "EXAMPLE".into(),
        sort: vec![Sort {
            field: SortField::TotalBytes,
            descending: true,
        }],
        page: PageRequest {
            limit: 1,
            cursor: None,
        },
    };
    let rows = store.hosts_query_rows(&q).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].total.bytes, Bytes { rx: 18, tx: 0 });
    assert_eq!(rows[0].evidence, NameEvidence::Dns);
    assert_eq!(rows[0].first_seen_ms, 10);
    assert_eq!(rows[0].last_seen_ms, 24 * H + 20);
    let daily: i64 = store
        .connection()
        .query_row(
            "SELECT SUM(rx_bytes) FROM hosts_daily WHERE scope='app'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(daily, 37);
    q.traffic.networks = NetworkSelection::Selected {
        ids: vec![],
        include_unknown: false,
    };
    assert!(store.hosts_query_rows(&q).unwrap().is_empty());
}

static SERIAL: AtomicU64 = AtomicU64::new(1);
fn file(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "netfacet-detail-{name}-{}-{}.db",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ))
}

#[test]
fn schema1_upgrade_preserves_totals_and_readonly_schema2_is_accepted() {
    let path = file("migration");
    let (fixture, id) = setup();
    fixture.backup_to(&path).unwrap();
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("DROP TABLE process_usage_hourly; DROP TABLE detail_meta; DROP TABLE device_network_scans; PRAGMA user_version=1;").unwrap();
        // Rebuild the exact legacy CHECK as well as its eight-column payload. Merely
        // changing user_version on a v2 table would not exercise the migration.
        db.execute_batch("DROP TABLE firewall_rules;
            CREATE TABLE firewall_rules (
                id INTEGER PRIMARY KEY,os_name TEXT NOT NULL UNIQUE,spec_json TEXT NOT NULL,
                desired_enabled INTEGER NOT NULL CHECK(desired_enabled IN (0,1)),
                operation TEXT NOT NULL CHECK(operation IN ('upsert','delete')),
                sync_state TEXT NOT NULL CHECK(sync_state IN ('pending','applied','failed','drifted')),
                last_error TEXT,updated_ms INTEGER NOT NULL
            ) STRICT;
            INSERT INTO firewall_rules VALUES(41,'NetFacet.stable.41','{}',1,'upsert','failed','old native error',55);
            INSERT INTO devices(id,label,is_watched,first_seen_ms,last_seen_ms) VALUES(5,'kept device',1,1,2);").unwrap();
        assert!(
            db.execute("UPDATE firewall_rules SET operation='set_enabled'", [])
                .is_err()
        );
        db.execute("INSERT INTO usage_hourly(hour_ms,source,scope,app_id,reason,rx_bytes,tx_bytes) VALUES(0,'captured','app',?1,'none',701,29)",[id]).unwrap();
    }
    let migrated = Store::open_file(&path, "ignored timezone").unwrap();
    assert_eq!(migrated.history_time_zone(), "UTC");
    assert_eq!(
        migrated.load_usage().unwrap()[0].bytes,
        Bytes { rx: 701, tx: 29 }
    );
    assert!(migrated.load_process_usage().unwrap().is_empty());
    let old_firewall: (
        i64,
        String,
        String,
        bool,
        String,
        String,
        Option<String>,
        i64,
    ) = migrated
        .connection()
        .query_row("SELECT * FROM firewall_rules WHERE id=41", [], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            ))
        })
        .unwrap();
    assert_eq!(
        old_firewall,
        (
            41,
            "NetFacet.stable.41".into(),
            "{}".into(),
            true,
            "upsert".into(),
            "failed".into(),
            Some("old native error".into()),
            55
        )
    );
    migrated
        .connection()
        .execute(
            "UPDATE firewall_rules SET operation='set_enabled' WHERE id=41",
            [],
        )
        .unwrap();
    assert_eq!(
        migrated
            .connection()
            .query_row::<String, _, _>("SELECT label FROM devices WHERE id=5", [], |r| r.get(0))
            .unwrap(),
        "kept device"
    );
    assert_eq!(
        migrated.app_totals(&filter(), range(H)).unwrap()[0]
            .1
            .bytes
            .rx,
        701
    );
    let reader = Store::open_query_file(&path).unwrap();
    assert_eq!(
        reader
            .connection()
            .pragma_query_value::<i64, _>(None, "user_version", |r| r.get(0))
            .unwrap(),
        2
    );
    assert_eq!(
        reader
            .connection()
            .query_row::<i64, _, _>("SELECT COUNT(*) FROM device_network_scans", [], |r| r
                .get(0))
            .unwrap(),
        0
    );
    reader.integrity_check().unwrap();
    drop(reader);
    drop(migrated);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn settings_patch_is_one_revision_and_backup_checks_limits_before_creating_a_file() {
    let (mut store, _) = setup();
    let sections = vec![
        SettingsSection::Collection(CollectionSettings::default()),
        SettingsSection::Storage(StorageSettings {
            retention_days: Some(30),
        }),
    ];
    assert_eq!(store.save_settings_sections(&sections, 0, 42).unwrap(), 1);
    let revisions: Vec<i64> = store
        .connection()
        .prepare("SELECT revision FROM settings WHERE domain<>'_meta'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(revisions, vec![1, 1]);
    assert!(matches!(
        store.save_settings_sections(&sections, 0, 43),
        Err(CoreError::Conflict)
    ));
    assert!(
        store
            .save_settings_sections(&[sections[0].clone(), sections[0].clone()], 1, 43)
            .is_err()
    );
    let small = file("small");
    assert!(matches!(
        store.backup_to_with_control(
            &small,
            &AtomicBool::new(false),
            Instant::now() + Duration::from_secs(5),
            1
        ),
        Err(CoreError::RangeTooLarge)
    ));
    assert!(!small.exists());
    let cancelled = file("cancelled");
    assert!(
        store
            .backup_to_with_control(
                &cancelled,
                &AtomicBool::new(true),
                Instant::now() + Duration::from_secs(5),
                u64::MAX
            )
            .is_err()
    );
    assert!(!cancelled.exists());
}
