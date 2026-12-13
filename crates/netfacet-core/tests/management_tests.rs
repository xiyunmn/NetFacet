use netfacet_core::{CoreError, management::*, store::Store};
use netfacet_protocol::*;

fn spec() -> FirewallSpec {
    FirewallSpec {
        name: "test rule".into(),
        target: FirewallTarget::Path("C:\\Program Files\\Test\\app.exe".into()),
        action: FirewallAction::Block,
        direction: FirewallDirection::Outbound,
        protocol: FirewallProtocol::Tcp,
        local_ports: vec![],
        remote_ports: vec![PortRange {
            first: 443,
            last: 443,
        }],
        remote_cidrs: vec!["192.168.1.9/24".into()],
        profile_mask: 3,
        enabled: true,
    }
}
fn enabled_store() -> Store {
    let mut s = Store::open_in_memory("UTC").unwrap();
    s.firewall_set_management(true, 0).unwrap();
    s
}
fn network(store: &mut Store) -> Id {
    store
        .upsert_network(
            &NetworkRow {
                id: 0,
                name: "isolated test network".into(),
                identity: NetworkIdentity::Profile {
                    profile_guid: "{11111111-1111-1111-1111-111111111111}".into(),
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
fn sighting(mac: &str, ip: &str) -> DeviceObservation {
    DeviceObservation {
        mac: mac.into(),
        ip: ip.into(),
        label: None,
    }
}

#[test]
fn firewall_intents_are_atomic_conflict_checked_and_keep_persisted_os_names() {
    let mut s = enabled_store();
    let id = s
        .firewall_upsert(None, &spec(), 1, 10)
        .unwrap()
        .affected_ids[0];
    let original = s.firewall_intents().unwrap().remove(0);
    assert_eq!(original.state, SyncState::Pending);
    s.firewall_record_result(&original, None, None).unwrap();
    assert_eq!(s.firewall_intents().unwrap()[0].state, SyncState::Pending);
    assert_eq!(original.desired.remote_cidrs, vec!["192.168.1.0/24"]);
    assert!(matches!(
        s.firewall_change(FirewallChange::SetEnabled(vec![id, 99999], false), 2, 11),
        Err(CoreError::NotFound)
    ));
    assert_eq!(s.firewall_revision(), 2);
    assert!(s.firewall_intents().unwrap()[0].desired.enabled);
    assert!(matches!(
        s.firewall_change(FirewallChange::Delete(vec![id]), 1, 12),
        Err(CoreError::Conflict)
    ));
    let mut edited = spec();
    edited.name = "edited".into();
    s.firewall_upsert(Some(id), &edited, 2, 13).unwrap();
    assert_eq!(s.firewall_intents().unwrap()[0].os_name, original.os_name);
    assert!(matches!(
        s.firewall_record_result(&original, Some(&original.desired), None),
        Err(CoreError::Conflict)
    ));
}

#[test]
fn stopped_management_preserves_rules_and_explicit_disable_delete_still_work() {
    let mut s = enabled_store();
    let id = s.firewall_upsert(None, &spec(), 1, 1).unwrap().affected_ids[0];
    let intent = s.firewall_intents().unwrap().remove(0);
    s.firewall_record_result(&intent, Some(&intent.desired), None)
        .unwrap();
    s.firewall_set_management(false, 2).unwrap();
    assert_eq!(s.firewall_intents().unwrap()[0].state, SyncState::Applied);
    assert!(s.firewall_upsert(Some(id), &spec(), 3, 2).is_err());
    s.firewall_change(FirewallChange::DisableAll, 3, 3).unwrap();
    let intent = s.firewall_intents().unwrap().remove(0);
    assert!(!intent.desired.enabled);
    s.firewall_record_result(&intent, None, Some("access denied"))
        .unwrap();
    assert_eq!(s.firewall_intents().unwrap()[0].state, SyncState::Failed);
    s.firewall_change(FirewallChange::DeleteAll, 4, 4).unwrap();
    let intent = s.firewall_intents().unwrap().remove(0);
    assert!(intent.delete);
    s.firewall_record_result(&intent, None, None).unwrap();
    assert!(s.firewall_intents().unwrap().is_empty());
}

#[test]
fn external_firewall_drift_is_recorded_without_changing_desired() {
    let mut s = enabled_store();
    s.firewall_upsert(None, &spec(), 1, 10).unwrap();
    let intent = s.firewall_intents().unwrap().remove(0);
    s.firewall_record_result(&intent, Some(&intent.desired), None)
        .unwrap();
    let mut actual = intent.desired.clone();
    actual.enabled = false;
    s.firewall_record_result(&intent, Some(&actual), None)
        .unwrap();
    let drift = s.firewall_intents().unwrap().remove(0);
    assert_eq!(drift.state, SyncState::Drifted);
    assert!(drift.desired.enabled);
    assert_eq!(s.firewall_revision(), 2);
}

#[test]
fn enable_only_intents_preserve_external_conditions_and_never_become_full_upserts() {
    let mut s = enabled_store();
    let id = s
        .firewall_upsert(None, &spec(), 1, 10)
        .unwrap()
        .affected_ids[0];
    let original = s.firewall_intents().unwrap().remove(0);
    s.firewall_record_result(&original, Some(&original.desired), None)
        .unwrap();
    s.firewall_change(FirewallChange::SetEnabled(vec![id], false), 2, 20)
        .unwrap();
    let toggle = s.firewall_intents().unwrap().remove(0);
    assert!(toggle.enabled_only);
    assert!(!toggle.delete);
    assert!(!toggle.desired.enabled);
    let mut external = toggle.desired.clone();
    external.remote_cidrs = vec!["10.0.0.0/8".into()];
    s.firewall_record_result(&toggle, Some(&external), None)
        .unwrap();
    let after = s.firewall_intents().unwrap().remove(0);
    assert_eq!(after.state, SyncState::Drifted);
    assert_eq!(after.desired.remote_cidrs, original.desired.remote_cidrs);
    assert!(after.enabled_only);
    s.firewall_change(FirewallChange::SetEnabled(vec![id], true), 3, 30)
        .unwrap();
    let missing = s.firewall_intents().unwrap().remove(0);
    s.firewall_record_result(
        &missing,
        None,
        Some("Windows Firewall error: rule not found"),
    )
    .unwrap();
    assert_eq!(s.firewall_intents().unwrap()[0].state, SyncState::Failed);
    s.firewall_upsert(Some(id), &spec(), 4, 40).unwrap();
    assert!(!s.firewall_intents().unwrap()[0].enabled_only);
}

#[test]
fn pending_firewall_intent_and_device_aliases_survive_database_reopen() {
    let path = std::env::temp_dir().join(format!(
        "netfacet-management-{}-{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut s = Store::open_file(&path, "UTC").unwrap();
    s.firewall_set_management(true, 0).unwrap();
    s.firewall_upsert(None, &spec(), 1, 10).unwrap();
    let original = s.firewall_intents().unwrap().remove(0);
    let net = network(&mut s);
    s.device_record_scan(
        net,
        true,
        true,
        &[sighting("02:00:00:00:00:01", "192.168.1.2")],
        10,
        100,
    )
    .unwrap();
    s.device_resume(20, 100).unwrap();
    drop(s);
    let mut s = Store::open_file(&path, "UTC").unwrap();
    let recovered = s.firewall_intents().unwrap().remove(0);
    assert_eq!(recovered.os_name, original.os_name);
    assert_eq!(recovered.state, SyncState::Pending);
    assert_eq!(
        s.device_rows(20, 100).unwrap()[0].addresses[0].mac,
        "02:00:00:00:00:01"
    );
    assert!(
        s.device_record_scan(net, true, true, &[], 10_000, 100)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        s.device_rows(10_000, 100).unwrap()[0].presence,
        DevicePresence::Seen
    );
    assert_eq!(s.device_rows(10_000, 100).unwrap()[0].last_seen_ms, 10);
    drop(s);
    std::fs::remove_file(&path).unwrap();
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

#[test]
fn device_alias_merge_retains_manual_identity_and_remove_allows_rediscovery() {
    let mut s = Store::open_in_memory("UTC").unwrap();
    let net = network(&mut s);
    s.device_record_scan(
        net,
        true,
        true,
        &[
            sighting("02:00:00:00:00:01", "192.168.1.2"),
            sighting("02:00:00:00:00:02", "192.168.1.3"),
        ],
        1,
        100,
    )
    .unwrap();
    let rows = s.device_rows(1, 100).unwrap();
    assert_eq!(rows.len(), 2);
    let (keep, remove) = (rows[0].id, rows[1].id);
    s.device_update(keep, Some("My device"), None).unwrap();
    s.device_update(remove, None, Some(true)).unwrap();
    s.device_merge(keep, remove).unwrap();
    s.device_record_scan(
        net,
        true,
        true,
        &[sighting("02-00-00-00-00-02", "192.168.1.4")],
        2,
        100,
    )
    .unwrap();
    let rows = s.device_rows(2, 100).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].label, "My device");
    assert!(rows[0].watched);
    assert_eq!(rows[0].addresses.len(), 3);
    assert!(rows[0].vendor.is_none());
    s.device_remove(keep).unwrap();
    assert!(s.device_rows(2, 100).unwrap().is_empty());
    s.device_record_scan(
        net,
        true,
        true,
        &[sighting("02:00:00:00:00:02", "192.168.1.4")],
        3,
        100,
    )
    .unwrap();
    assert_eq!(s.device_rows(3, 100).unwrap().len(), 1);
}

#[test]
fn only_connected_successful_scans_produce_missing_and_failures_keep_last_success() {
    let mut s = Store::open_in_memory("UTC").unwrap();
    let net = network(&mut s);
    s.device_record_scan(
        net,
        true,
        true,
        &[sighting("02:00:00:00:00:01", "192.168.1.2")],
        1,
        100,
    )
    .unwrap();
    assert!(
        s.device_record_scan(net, true, false, &[], 1000, 100)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        s.device_rows(1000, 100).unwrap()[0].presence,
        DevicePresence::Seen
    );
    assert!(
        s.device_record_scan(net, false, false, &[], 2000, 100)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        s.device_rows(2000, 100).unwrap()[0].presence,
        DevicePresence::NetworkDisconnected
    );
    let transitions = s
        .device_record_scan(net, true, true, &[], 3000, 100)
        .unwrap();
    assert_eq!(transitions.len(), 1);
    assert_eq!(transitions[0].presence, DevicePresence::Missing);
    assert!(
        s.device_record_scan(net, true, true, &[], 4000, 100)
            .unwrap()
            .is_empty()
    );
    let transitions = s
        .device_record_scan(
            net,
            true,
            false,
            &[sighting("02:00:00:00:00:01", "192.168.1.5")],
            5000,
            100,
        )
        .unwrap();
    assert_eq!(transitions[0].presence, DevicePresence::Seen);
}

#[test]
fn resume_first_success_starts_a_fresh_missing_interval_without_reviving_old_missing_devices() {
    let mut s = Store::open_in_memory("UTC").unwrap();
    let net = network(&mut s);
    s.device_record_scan(
        net,
        true,
        true,
        &[sighting("02:00:00:00:00:01", "192.168.1.2")],
        1,
        100,
    )
    .unwrap();
    s.device_record_scan(
        net,
        true,
        true,
        &[sighting("02:00:00:00:00:02", "192.168.1.3")],
        950,
        100,
    )
    .unwrap();
    let rows = s.device_rows(950, 100).unwrap();
    let (old_missing, seen) = (rows[0].id, rows[1].id);
    assert_eq!(rows[0].presence, DevicePresence::Missing);
    assert_eq!(rows[1].presence, DevicePresence::Seen);
    s.device_resume(5000, 100).unwrap();
    assert!(
        s.device_record_scan(net, true, false, &[], 6000, 100)
            .unwrap()
            .is_empty()
    );
    // Even a very delayed first success only establishes the new awake interval.
    assert!(
        s.device_record_scan(net, true, true, &[], 100_000, 100)
            .unwrap()
            .is_empty()
    );
    let rows = s.device_rows(100_000, 100).unwrap();
    assert_eq!(rows[0].presence, DevicePresence::Missing);
    assert_eq!(rows[1].presence, DevicePresence::Seen);
    assert_eq!(rows[1].last_seen_ms, 950); // No fabricated sighting at resume.
    assert!(
        s.device_record_scan(net, true, true, &[], 100_050, 100)
            .unwrap()
            .is_empty()
    );
    let transitions = s
        .device_record_scan(net, true, true, &[], 100_101, 100)
        .unwrap();
    assert_eq!(transitions.len(), 1);
    assert_eq!(transitions[0].device_id, seen);
    assert_eq!(transitions[0].presence, DevicePresence::Missing);
    let transitions = s
        .device_record_scan(
            net,
            true,
            false,
            &[sighting("02:00:00:00:00:01", "192.168.1.2")],
            100_102,
            100,
        )
        .unwrap();
    assert_eq!(transitions[0].device_id, old_missing);
    assert_eq!(transitions[0].presence, DevicePresence::Seen);
    s.device_resume(200_000, 100).unwrap();
    assert!(
        s.device_record_scan(net, true, true, &[], 300_000, 100)
            .unwrap()
            .is_empty()
    );
    let rows = s.device_rows(300_000, 100).unwrap();
    assert_eq!(rows[0].presence, DevicePresence::Seen);
    assert_eq!(rows[1].presence, DevicePresence::Missing);
}

#[test]
fn malformed_device_batch_is_rejected_without_partial_writes_and_paging_expires_on_change() {
    let mut s = Store::open_in_memory("UTC").unwrap();
    let net = network(&mut s);
    assert!(
        s.device_record_scan(
            net,
            true,
            true,
            &[
                sighting("02:00:00:00:00:01", "192.168.1.2"),
                sighting("ff:ff:ff:ff:ff:ff", "192.168.1.3")
            ],
            1,
            100
        )
        .is_err()
    );
    assert!(s.device_rows(1, 100).unwrap().is_empty());
    s.device_record_scan(
        net,
        true,
        true,
        &[
            sighting("02:00:00:00:00:01", "192.168.1.2"),
            sighting("02:00:00:00:00:02", "192.168.1.3"),
        ],
        1,
        100,
    )
    .unwrap();
    let query = DevicesQuery {
        networks: NetworkSelection::AllEligible {},
        presence: None,
        search: String::new(),
        sort: vec![],
        page: PageRequest {
            limit: 1,
            cursor: None,
        },
    };
    let first = s.devices_list(&query, 1, 100).unwrap();
    let mut next = query.clone();
    next.page.cursor = first.next_cursor;
    let second = s.devices_list(&next, 2, 100).unwrap();
    assert_ne!(first.rows[0].id, second.rows[0].id);
    s.device_update(first.rows[0].id, Some("changed"), None)
        .unwrap();
    assert!(matches!(
        s.devices_list(&next, 3, 100),
        Err(CoreError::QueryExpired)
    ));
}
