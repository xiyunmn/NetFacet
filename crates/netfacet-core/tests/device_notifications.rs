use netfacet_core::{management::DeviceObservation, store::Store};
use netfacet_protocol::*;

fn settings() -> SettingsSnapshot {
    SettingsSnapshot {
        revision: 0,
        history_time_zone: "UTC".into(),
        collection: CollectionSettings::default(),
        storage: StorageSettings::default(),
        limits: LimitsSettings::default(),
        discovery: DiscoverySettings {
            enabled: true,
            missing_after_minutes: 1,
            ..Default::default()
        },
        notifications: NotificationSettings {
            device_changes: true,
            watched_devices_only: false,
            ..Default::default()
        },
    }
}
fn network(store: &mut Store) -> Id {
    store
        .upsert_network(
            &NetworkRow {
                id: 0,
                name: "test".into(),
                identity: NetworkIdentity::Profile {
                    profile_guid: "11111111-1111-1111-1111-111111111111".into(),
                    ssid_bytes: None,
                },
                connected: true,
                removed: false,
                linked_ids: vec![],
            },
            0,
        )
        .unwrap()
}
fn observation(last: u8) -> DeviceObservation {
    DeviceObservation {
        mac: format!("02:00:00:00:00:{last:02x}"),
        ip: format!("192.0.2.{last}"),
        label: None,
    }
}

#[test]
fn device_evidence_and_notification_rollback_and_reopen_together() {
    let path = std::env::temp_dir().join(format!(
        "netfacet-device-atomic-{}-{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut store = Store::open_file(&path, "UTC").unwrap();
    let net = network(&mut store);
    let settings = settings();
    store
        .device_record_scan_with_notifications(net, true, true, &[observation(1)], 1_000, &settings)
        .unwrap();
    let before = serde_json::to_string(&store.load_notifications()).unwrap();
    store.connection().execute_batch("CREATE TEMP TRIGGER fail_notification BEFORE INSERT ON notifications BEGIN SELECT RAISE(ABORT,'injected notification failure'); END;").unwrap();
    assert!(
        store
            .device_record_scan_with_notifications(
                net,
                true,
                true,
                &[observation(2)],
                2_000,
                &settings
            )
            .is_err()
    );
    assert_eq!(store.device_rows(2_000, 60_000).unwrap().len(), 1);
    assert_eq!(
        serde_json::to_string(&store.load_notifications()).unwrap(),
        before
    );
    let last: i64 = store
        .connection()
        .query_row(
            "SELECT last_success_ms FROM device_network_scans WHERE network_id=?1",
            [net],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(last, 1_000);
    store
        .connection()
        .execute_batch("DROP TRIGGER fail_notification;")
        .unwrap();
    store
        .device_record_scan_with_notifications(net, true, true, &[observation(2)], 2_000, &settings)
        .unwrap();
    drop(store);
    let store = Store::open_file(&path, "UTC").unwrap();
    assert_eq!(store.device_rows(2_000, 60_000).unwrap().len(), 2);
    assert_eq!(store.load_notifications().rows().len(), 2);
    drop(store);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn reconnect_without_evidence_is_quiet_and_a_new_seen_cycle_survives_dismiss() {
    let mut store = Store::open_in_memory("UTC").unwrap();
    let net = network(&mut store);
    let settings = settings();
    store
        .device_record_scan_with_notifications(net, true, true, &[observation(1)], 1_000, &settings)
        .unwrap();
    let mut notifications = store.load_notifications();
    let first = notifications.rows()[0].id;
    notifications.dismiss(&NotificationSelection::Ids { ids: vec![first] }, 1_100);
    store.save_notifications(&notifications).unwrap();
    store
        .device_record_scan_with_notifications(net, false, false, &[], 2_000, &settings)
        .unwrap();
    store
        .device_record_scan_with_notifications(net, true, false, &[], 3_000, &settings)
        .unwrap();
    assert!(store.load_notifications().rows().is_empty());
    store
        .device_record_scan_with_notifications(net, true, true, &[], 62_000, &settings)
        .unwrap();
    store
        .device_record_scan_with_notifications(
            net,
            true,
            true,
            &[observation(1)],
            63_000,
            &settings,
        )
        .unwrap();
    let rows = store.load_notifications().rows();
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .any(|r| r.kind == NotificationKind::DeviceMissing)
    );
    assert!(
        rows.iter()
            .any(|r| r.kind == NotificationKind::DeviceSeen && r.id > first)
    );
}

#[test]
fn batch_device_mutations_are_atomic_and_partial_sightings_do_not_mark_others_missing() {
    let mut store = Store::open_in_memory("UTC").unwrap();
    let net = network(&mut store);
    let settings = settings();
    store
        .device_record_scan_with_notifications(
            net,
            true,
            true,
            &[observation(1), observation(2)],
            1_000,
            &settings,
        )
        .unwrap();
    let rows = store.device_rows(1_000, 60_000).unwrap();
    let (first, second) = (rows[0].id, rows[1].id);
    assert!(store.device_remove_many(&[first, 99999]).is_err());
    assert_eq!(store.device_rows(1_000, 60_000).unwrap().len(), 2);
    assert!(store.device_merge_many(first, &[second, 99999]).is_err());
    assert_eq!(store.device_rows(1_000, 60_000).unwrap().len(), 2);
    // A partial CIDR scan contributes sightings but cannot advance network-wide coverage.
    store
        .device_record_scan_with_notifications(
            net,
            true,
            false,
            &[observation(1)],
            100_000,
            &settings,
        )
        .unwrap();
    assert!(
        store
            .device_rows(100_000, 60_000)
            .unwrap()
            .iter()
            .all(|row| row.presence == DevicePresence::Seen)
    );
    assert!(
        !store
            .load_notifications()
            .rows()
            .iter()
            .any(|row| row.kind == NotificationKind::DeviceMissing)
    );
    store.device_merge_many(first, &[second]).unwrap();
    let rows = store.device_rows(100_000, 60_000).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].addresses.len(), 2);
    store.device_remove_many(&[first]).unwrap();
    assert!(store.device_rows(100_000, 60_000).unwrap().is_empty());
}
