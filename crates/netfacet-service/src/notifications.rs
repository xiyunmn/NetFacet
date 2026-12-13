//! Notification decisions use durable observations and the database's calendar, never wall-clock
//! byte estimates. The writer attaches the resulting state to the same absolute usage batch.
use netfacet_core::{
    notifications::{LimitSample, NotificationState},
    rules::{RuleSet, excludes_from_app_net},
    store::*,
};
use netfacet_protocol::*;
use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, OnceLock},
};

pub fn validate_settings(section: &SettingsSection) -> Result<(), ApiError> {
    let valid = match section {
        SettingsSection::Collection(v) => [250, 500, 1000, 2000].contains(&v.sample_interval_ms),
        SettingsSection::Storage(v) => v.retention_days.is_none_or(|d| d > 0),
        SettingsSection::Limits(v) => {
            crate::framing::validate_filter(&v.traffic)?;
            (1..=31).contains(&v.month_reset_day)
                && (1..=100).contains(&v.warning_percent)
                && v.daily_bytes.is_none_or(|n| n > 0 && n <= i64::MAX as u64)
                && v.monthly_bytes
                    .is_none_or(|n| n > 0 && n <= i64::MAX as u64)
        }
        SettingsSection::Discovery(v) => v.scan_interval_minutes > 0 && v.missing_after_minutes > 0,
        SettingsSection::Notifications(_) => true,
    };
    if valid {
        Ok(())
    } else {
        Err(crate::framing::error(
            ErrorCode::InvalidArgument,
            "Invalid settings value",
        ))
    }
}

pub fn default_sections(domain: SettingsDomain) -> Vec<SettingsSection> {
    let mut sections = Vec::new();
    if matches!(domain, SettingsDomain::Collection | SettingsDomain::All) {
        sections.push(SettingsSection::Collection(CollectionSettings::default()));
    }
    if matches!(domain, SettingsDomain::Storage | SettingsDomain::All) {
        sections.push(SettingsSection::Storage(StorageSettings::default()));
    }
    if matches!(domain, SettingsDomain::Limits | SettingsDomain::All) {
        sections.push(SettingsSection::Limits(LimitsSettings::default()));
    }
    if matches!(domain, SettingsDomain::Discovery | SettingsDomain::All) {
        sections.push(SettingsSection::Discovery(DiscoverySettings::default()));
    }
    if matches!(domain, SettingsDomain::Notifications | SettingsDomain::All) {
        sections.push(SettingsSection::Notifications(
            NotificationSettings::default(),
        ));
    }
    sections
}

pub fn app_seen(
    state: &mut NotificationState,
    settings: &SettingsSnapshot,
    app: Id,
    process: ProcessKey,
    now: i64,
) {
    if !settings.notifications.new_app {
        return;
    }
    let key = if settings.notifications.merge_processes {
        format!("app:{app}")
    } else {
        format!("app:{app}:{}:{}", process.pid, process.start_time_utc)
    };
    if !state.contains_key(&key) {
        state.record(
            key,
            NotificationKind::NewApp,
            Level::Info,
            NotificationPayload::App {
                app_id: app,
                process: (!settings.notifications.merge_processes).then_some(process),
            },
            now,
        );
    }
}

pub fn evaluate_limits(
    store: &Store,
    batch: &UsageBatch,
    settings: &SettingsSnapshot,
    rules: &RuleSet,
    now: i64,
) -> netfacet_core::Result<NotificationState> {
    let mut state = store.load_notifications();
    if settings.limits.daily_bytes.is_none() && settings.limits.monthly_bytes.is_none() {
        return Ok(state);
    }
    let current = store.connection().query_row(
        "SELECT local_date FROM history_hours WHERE start_ms<=?1 AND end_ms>?1",
        [now],
        |r| r.get::<_, String>(0),
    )?;
    let monthly =
        netfacet_core::history::monthly_period_dates(&current, settings.limits.month_reset_day)?;
    let tomorrow: String =
        store
            .connection()
            .query_row("SELECT date(?1,'+1 day')", [&current], |r| r.get(0))?;
    let overwritten: HashSet<_> = batch.usage.iter().map(|r| r.key.clone()).collect();
    for (kind, limit, start_date, end_date) in [
        (
            "day",
            settings.limits.daily_bytes,
            current.clone(),
            tomorrow,
        ),
        ("month", settings.limits.monthly_bytes, monthly.0, monthly.1),
    ] {
        let Some(limit) = limit else {
            continue;
        };
        let start = calendar_boundary(store, &start_date)?;
        let end = calendar_boundary(store, &end_date)?;
        let f = &settings.limits.traffic;
        let mut statement = store.connection().prepare("SELECT hour_ms,app_id,adapter_id,profile_id,rx_bytes,tx_bytes,quality_flags,reason FROM usage_hourly WHERE source='captured' AND scope=?1 AND hour_ms>=?2 AND hour_ms<?3")?;
        let scope = serde_json::to_value(f.scope)?.as_str().unwrap().to_owned();
        let mut recorded = 0u64;
        let mut flags = 0;
        flags |= limit_coverage_flags(
            store,
            &batch.coverage,
            f,
            TimeRange {
                start_ms: start,
                end_ms: now.min(end),
            },
        )?;
        let accepts = |app: Option<Id>, adapter, profile| {
            (f.app_ids.is_empty() || app.is_some_and(|id| f.app_ids.contains(&id)))
                && netfacet_core::detail::matches_network(&f.networks, adapter, profile)
                && !(f.scope == Scope::App
                    && app.is_some_and(|id| {
                        let flags = rules.flags(id);
                        if f.app_ids.is_empty() {
                            excludes_from_app_net(flags)
                        } else {
                            flags.exclude_from_app_total
                        }
                    }))
        };
        let amount = |b: Bytes| match f.direction {
            Direction::Total => b.total(),
            Direction::Download => b.rx,
            Direction::Upload => b.tx,
        };
        let mut rows = statement.query(rusqlite::params![scope, start, end])?;
        while let Some(r) = rows.next()? {
            let hour: i64 = r.get(0)?;
            let app = r.get(1)?;
            let adapter = r.get(2)?;
            let profile = r.get(3)?;
            let reason: String = r.get(7)?;
            let key = UsageKey {
                hour_ms: hour,
                source: DataSource::Captured,
                scope: f.scope,
                app_id: app,
                adapter_id: adapter,
                profile_id: profile,
                reason: serde_json::from_value(serde_json::Value::String(reason))?,
            };
            if overwritten.contains(&key) {
                continue;
            }
            if accepts(app, adapter, profile) {
                recorded = recorded.saturating_add(amount(Bytes {
                    rx: r.get::<_, i64>(4)? as u64,
                    tx: r.get::<_, i64>(5)? as u64,
                }));
                flags |= r.get::<_, u32>(6)?;
            }
        }
        for row in batch.usage.iter().filter(|r| {
            r.key.source == DataSource::Captured
                && r.key.scope == f.scope
                && r.key.hour_ms >= start
                && r.key.hour_ms < end
                && accepts(r.key.app_id, r.key.adapter_id, r.key.profile_id)
        }) {
            recorded = recorded.saturating_add(amount(row.bytes));
            flags |= row.quality_flags;
        }
        state.evaluate_limit(LimitSample {
            limit_kind: kind,
            settings_revision: settings.revision,
            scope: f.scope,
            period: TimeRange {
                start_ms: start,
                end_ms: end,
            },
            recorded_bytes: recorded,
            threshold_bytes: limit,
            warning_percent: settings.limits.warning_percent,
            quality_flags: flags,
            now_ms: now,
        });
    }
    Ok(state)
}

// Account for every disjoint segment in the elapsed billing period. A healthy latest sample
// cannot erase disabled/partial persisted periods or holes between observations.
fn limit_coverage_flags(
    store: &Store,
    batch: &[Coverage],
    filter: &TrafficFilter,
    range: TimeRange,
) -> netfacet_core::Result<u32> {
    if range.end_ms <= range.start_ms {
        return Ok(0);
    }
    let interfaces = matches!(filter.scope, Scope::Physical | Scope::Virtual);
    let source = if interfaces {
        CoverageSource::Interface
    } else {
        CoverageSource::Etw
    };
    let mut query = store.connection().prepare("SELECT adapter_id,start_ms,end_ms,state,quality_flags FROM capture_coverage WHERE source=?1 AND start_ms<?3 AND end_ms>?2")?;
    let mut coverage = query
        .query_map(
            rusqlite::params![
                if interfaces { "interface" } else { "etw" },
                range.start_ms,
                range.end_ms
            ],
            |r| {
                Ok((
                    r.get::<_, Option<Id>>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, u32>(4)?,
                ))
            },
        )?
        .map(|row| {
            let (adapter_id, start_ms, end_ms, state, quality_flags) = row?;
            Ok(Coverage {
                source,
                adapter_id,
                range: TimeRange { start_ms, end_ms },
                state: serde_json::from_value(serde_json::Value::String(state))?,
                quality_flags,
                continue_previous: false,
            })
        })
        .collect::<netfacet_core::Result<Vec<_>>>()?;
    coverage.extend(
        batch
            .iter()
            .filter(|c| {
                c.source == source
                    && c.range.start_ms < range.end_ms
                    && c.range.end_ms > range.start_ms
            })
            .cloned(),
    );
    let mut networks = Vec::new();
    let mut bindings = Vec::new();
    if interfaces {
        let class = if filter.scope == Scope::Physical {
            "physical"
        } else {
            "virtual"
        };
        networks = store
            .connection()
            .prepare("SELECT id,first_seen_ms,removed_ms FROM networks WHERE adapter_class=?1")?
            .query_map([class], |r| {
                Ok((
                    r.get::<_, Id>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        bindings = store.connection().prepare("SELECT adapter_id,profile_id,start_ms,end_ms FROM network_bindings WHERE start_ms<?2 AND (end_ms IS NULL OR end_ms>?1)")?
            .query_map([range.start_ms,range.end_ms], |r| Ok((r.get::<_,Id>(0)?, r.get::<_,Id>(1)?, r.get::<_,i64>(2)?, r.get::<_,Option<i64>>(3)?)))?
            .collect::<Result<Vec<_>,_>>()?;
    }
    let mut edges = vec![range.start_ms, range.end_ms];
    for c in &coverage {
        edges.extend([
            c.range.start_ms.max(range.start_ms),
            c.range.end_ms.min(range.end_ms),
        ]);
    }
    for (_, start, end) in &networks {
        edges.extend([
            (*start).clamp(range.start_ms, range.end_ms),
            end.unwrap_or(range.end_ms)
                .clamp(range.start_ms, range.end_ms),
        ]);
    }
    for (_, _, start, end) in &bindings {
        edges.extend([
            (*start).clamp(range.start_ms, range.end_ms),
            end.unwrap_or(range.end_ms)
                .clamp(range.start_ms, range.end_ms),
        ]);
    }
    edges.sort_unstable();
    edges.dedup();
    let mut flags = 0;
    for pair in edges.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        let expected: Vec<Option<Id>> = if !interfaces {
            vec![None]
        } else {
            networks
                .iter()
                .filter(|(id, first, removed)| {
                    *first < end
                        && removed.is_none_or(|r| r > start)
                        && match &filter.networks {
                            NetworkSelection::AllEligible {} => true,
                            NetworkSelection::Selected { ids, .. } => {
                                ids.contains(id)
                                    || bindings.iter().any(|(a, p, s, e)| {
                                        a == id
                                            && ids.contains(p)
                                            && *s < end
                                            && e.is_none_or(|e| e > start)
                                    })
                            }
                        }
                })
                .map(|(id, _, _)| Some(*id))
                .collect()
        };
        if expected.is_empty() {
            flags |= quality_flags::SOURCE_GAP;
        }
        for adapter in expected {
            let mut complete = false;
            for c in coverage.iter().filter(|c| {
                (!interfaces || c.adapter_id == adapter)
                    && c.range.start_ms <= start
                    && c.range.end_ms >= end
            }) {
                flags |= c.quality_flags;
                if c.state != CoverageState::Complete {
                    flags |= quality_flags::SOURCE_GAP;
                }
                complete |= c.state == CoverageState::Complete;
            }
            if !complete {
                flags |= quality_flags::SOURCE_GAP;
            }
        }
    }
    Ok(flags)
}
fn calendar_boundary(store: &Store, date: &str) -> netfacet_core::Result<i64> {
    static BOUNDARIES: OnceLock<Mutex<HashMap<(String, String), i64>>> = OnceLock::new();
    let key = (store.history_time_zone().to_owned(), date.to_owned());
    if let Some(at) = BOUNDARIES
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .get(&key)
    {
        return Ok(*at);
    }
    let persisted: Option<i64> = store.connection().query_row(
        "SELECT MIN(start_ms) FROM history_hours WHERE local_date=?1 AND local_hour=0",
        [date],
        |r| r.get(0),
    )?;
    let at = if let Some(at) = persisted {
        at
    } else {
        let parts: Vec<i64> = date
            .split('-')
            .map(|p| {
                p.parse()
                    .map_err(|_| netfacet_core::CoreError::PrecisionUnavailable)
            })
            .collect::<Result<_, _>>()?;
        if parts.len() != 3 {
            return Err(netfacet_core::CoreError::PrecisionUnavailable);
        }
        let around = netfacet_core::history::days_from_civil(parts[0], parts[1], parts[2])
            * 86_400_000
            + 43_200_000;
        let zone = crate::timezone::Zone::named(store.history_time_zone())
            .map_err(|_| netfacet_core::CoreError::PrecisionUnavailable)?;
        zone.hours(around)
            .map_err(|_| netfacet_core::CoreError::PrecisionUnavailable)?
            .into_iter()
            .filter(|h| h.local_date == date)
            .map(|h| h.range.start_ms)
            .min()
            .ok_or(netfacet_core::CoreError::PrecisionUnavailable)?
    };
    let mut boundaries = BOUNDARIES.get().unwrap().lock().unwrap();
    if boundaries.len() >= 128 {
        boundaries.clear();
    }
    boundaries.insert(key, at);
    Ok(at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use netfacet_core::history::{OffsetSegment, generate_hours};
    fn settings() -> SettingsSnapshot {
        SettingsSnapshot {
            revision: 1,
            history_time_zone: "UTC".into(),
            collection: Default::default(),
            storage: Default::default(),
            limits: Default::default(),
            discovery: Default::default(),
            notifications: Default::default(),
        }
    }
    #[test]
    fn limit_for_all_apps_uses_app_net_and_proxy_scope_keeps_its_bytes() {
        let mut store = Store::open_in_memory("UTC").unwrap();
        store
            .add_hours(
                &generate_hours(&[OffsetSegment {
                    range: TimeRange {
                        start_ms: 0,
                        end_ms: 2 * 86_400_000,
                    },
                    utc_offset_minutes: 0,
                }])
                .unwrap(),
            )
            .unwrap();
        let id = store
            .upsert_app(
                &AppIdentity {
                    id: 0,
                    display_name: "proxy".into(),
                    exe_path: Some("C:\\Apps\\proxy.exe".into()),
                    msix_key: None,
                    kind: AppKind::Desktop,
                },
                None,
                0,
            )
            .unwrap();
        let mut rules = store.load_rules().unwrap();
        rules
            .patch_apps(
                &[id],
                &RulePatch {
                    is_proxy_core: Some(true),
                    ..RulePatch::default()
                },
                0,
                0,
            )
            .unwrap();
        let fact = |scope, app_id, rx| UsageRow {
            key: UsageKey {
                hour_ms: 0,
                source: DataSource::Captured,
                scope,
                app_id,
                adapter_id: None,
                profile_id: None,
                reason: UnattributedReason::None,
            },
            bytes: Bytes { rx, tx: 0 },
            quality_flags: 0,
        };
        store
            .commit_usage_batch(&UsageBatch {
                sequence: 1,
                usage: vec![fact(Scope::App, Some(id), 70)],
                ..Default::default()
            })
            .unwrap();
        let batch = UsageBatch {
            sequence: 2,
            usage: vec![fact(Scope::App, None, 25), fact(Scope::Proxy, Some(id), 80)],
            ..Default::default()
        };
        let mut settings = settings();
        settings.limits.daily_bytes = Some(1);
        for (scope, app_ids, expected) in [
            (Scope::App, vec![], 25),
            (Scope::App, vec![id], 70),
            (Scope::Proxy, vec![], 80),
        ] {
            settings.limits.traffic.scope = scope;
            settings.limits.traffic.app_ids = app_ids;
            let state = evaluate_limits(&store, &batch, &settings, &rules, 1000).unwrap();
            assert!(
                matches!(state.rows()[0].payload, NotificationPayload::Limit { recorded_bytes, .. } if recorded_bytes == expected)
            );
        }
    }

    #[test]
    fn limit_payload_keeps_persisted_disabled_partial_and_holes_after_healthy_batch() {
        for scenario in ["disabled", "partial", "hole"] {
            let path = std::env::temp_dir().join(format!(
                "netfacet-limit-quality-{scenario}-{}-{}.db",
                std::process::id(),
                crate::win::now_ms()
            ));
            let mut store = Store::open_file(&path, "UTC").unwrap();
            store
                .add_hours(
                    &generate_hours(&[OffsetSegment {
                        range: TimeRange {
                            start_ms: 0,
                            end_ms: 2 * 86_400_000,
                        },
                        utc_offset_minutes: 0,
                    }])
                    .unwrap(),
                )
                .unwrap();
            let c = |start_ms, end_ms, state, quality_flags| Coverage {
                source: CoverageSource::Etw,
                adapter_id: None,
                range: TimeRange { start_ms, end_ms },
                state,
                quality_flags,
                continue_previous: false,
            };
            let mut persisted = vec![
                c(0, 10_000, CoverageState::Complete, 0),
                c(20_000, 30_000, CoverageState::Complete, 0),
            ];
            if scenario != "hole" {
                persisted.push(c(
                    10_000,
                    20_000,
                    if scenario == "disabled" {
                        CoverageState::Disabled
                    } else {
                        CoverageState::Partial
                    },
                    if scenario == "partial" {
                        quality_flags::ETW_LOSS
                    } else {
                        0
                    },
                ));
            }
            store
                .commit_usage_batch(&UsageBatch {
                    sequence: 1,
                    coverage: persisted,
                    ..Default::default()
                })
                .unwrap();
            let mut settings = settings();
            settings.limits.traffic.scope = Scope::App;
            settings.limits.daily_bytes = Some(100);
            settings.limits.monthly_bytes = Some(100);
            let batch = UsageBatch {
                sequence: 2,
                coverage: vec![c(30_000, 60_000, CoverageState::Complete, 0)],
                usage: vec![UsageRow {
                    key: UsageKey {
                        hour_ms: 0,
                        source: DataSource::Captured,
                        scope: Scope::App,
                        app_id: None,
                        adapter_id: None,
                        profile_id: None,
                        reason: UnattributedReason::None,
                    },
                    bytes: Bytes { rx: 120, tx: 0 },
                    quality_flags: 0,
                }],
                ..Default::default()
            };
            let notifications =
                evaluate_limits(&store, &batch, &settings, &RuleSet::default(), 60_000).unwrap();
            assert_eq!(notifications.rows().len(), 2);
            for row in notifications.rows() {
                let NotificationPayload::Limit {
                    recorded_bytes,
                    quality_flags: flags,
                    ..
                } = row.payload
                else {
                    panic!()
                };
                assert_eq!(recorded_bytes, 120);
                assert_ne!(flags & quality_flags::SOURCE_GAP, 0, "{scenario}");
                if scenario == "partial" {
                    assert_ne!(flags & quality_flags::ETW_LOSS, 0);
                }
            }
            drop(store);
            std::fs::remove_file(path).unwrap();
        }
    }
    #[test]
    fn limit_coverage_uses_selected_adapter_class_and_historical_profile_binding() {
        let path = std::env::temp_dir().join(format!(
            "netfacet-limit-network-{}-{}.db",
            std::process::id(),
            crate::win::now_ms()
        ));
        let mut store = Store::open_file(&path, "UTC").unwrap();
        let mut adapter = NetworkRow {
            id: 0,
            name: "physical".into(),
            identity: NetworkIdentity::Adapter {
                interface_guid: "00112233-4455-6677-8899-aabbccddeeff".into(),
                class: AdapterClass::Physical,
            },
            connected: true,
            removed: false,
            linked_ids: vec![],
        };
        let physical = store.upsert_network(&adapter, 0).unwrap();
        adapter.identity = NetworkIdentity::Adapter {
            interface_guid: "00112233-4455-6677-8899-aabbccddeef0".into(),
            class: AdapterClass::Virtual,
        };
        let virtual_id = store.upsert_network(&adapter, 0).unwrap();
        let profile = store
            .upsert_network(
                &NetworkRow {
                    id: 0,
                    name: "profile".into(),
                    identity: NetworkIdentity::Profile {
                        profile_guid: "10112233-4455-6677-8899-aabbccddeeff".into(),
                        ssid_bytes: None,
                    },
                    connected: true,
                    removed: false,
                    linked_ids: vec![],
                },
                0,
            )
            .unwrap();
        store
            .bind_network(physical, profile, 0, Some(60_000))
            .unwrap();
        let c = |adapter_id, state, flags| Coverage {
            source: CoverageSource::Interface,
            adapter_id: Some(adapter_id),
            range: TimeRange {
                start_ms: 0,
                end_ms: 60_000,
            },
            state,
            quality_flags: flags,
            continue_previous: false,
        };
        store
            .commit_usage_batch(&UsageBatch {
                sequence: 1,
                coverage: vec![
                    c(physical, CoverageState::Complete, 0),
                    c(virtual_id, CoverageState::Partial, quality_flags::ETW_LOSS),
                ],
                ..Default::default()
            })
            .unwrap();
        let mut filter = settings().limits.traffic;
        for selected in [
            NetworkSelection::AllEligible {},
            NetworkSelection::Selected {
                ids: vec![profile],
                include_unknown: false,
            },
            NetworkSelection::Selected {
                ids: vec![physical],
                include_unknown: false,
            },
        ] {
            filter.networks = selected;
            assert_eq!(
                limit_coverage_flags(
                    &store,
                    &[],
                    &filter,
                    TimeRange {
                        start_ms: 0,
                        end_ms: 60_000
                    }
                )
                .unwrap(),
                0
            );
        }
        filter.scope = Scope::Virtual;
        filter.networks = NetworkSelection::AllEligible {};
        let flags = limit_coverage_flags(
            &store,
            &[],
            &filter,
            TimeRange {
                start_ms: 0,
                end_ms: 60_000,
            },
        )
        .unwrap();
        assert_ne!(flags & quality_flags::SOURCE_GAP, 0);
        assert_ne!(flags & quality_flags::ETW_LOSS, 0);
        drop(store);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn thresholds_use_absolute_totals_and_commit_state_atomically() {
        let path = std::env::temp_dir().join(format!(
            "netfacet-notification-{}-{}.db",
            std::process::id(),
            crate::win::now_ms()
        ));
        let mut s = Store::open_file(&path, "UTC").unwrap();
        s.add_hours(
            &generate_hours(&[OffsetSegment {
                range: TimeRange {
                    start_ms: 0,
                    end_ms: 3 * 86_400_000,
                },
                utc_offset_minutes: 0,
            }])
            .unwrap(),
        )
        .unwrap();
        let mut settings = settings();
        settings.limits.daily_bytes = Some(100);
        let mut batch = UsageBatch {
            sequence: 1,
            usage: vec![UsageRow {
                key: UsageKey {
                    hour_ms: 0,
                    source: DataSource::Captured,
                    scope: Scope::Physical,
                    app_id: None,
                    adapter_id: None,
                    profile_id: None,
                    reason: UnattributedReason::None,
                },
                bytes: Bytes { rx: 80, tx: 0 },
                quality_flags: 0,
            }],
            coverage: vec![Coverage {
                source: CoverageSource::Interface,
                adapter_id: None,
                range: TimeRange {
                    start_ms: 0,
                    end_ms: 60_000,
                },
                state: CoverageState::Complete,
                quality_flags: 0,
                continue_previous: false,
            }],
            ..Default::default()
        };
        let notifications =
            evaluate_limits(&s, &batch, &settings, &RuleSet::default(), 60_000).unwrap();
        assert_eq!(notifications.rows()[0].kind, NotificationKind::LimitWarning);
        assert!(matches!(
            notifications.rows()[0].payload,
            NotificationPayload::Limit {
                period: TimeRange {
                    start_ms: 0,
                    end_ms: 86_400_000
                },
                recorded_bytes: 80,
                ..
            }
        ));
        batch.notifications = Some(notifications);
        s.commit_usage_batch(&batch).unwrap();
        batch.sequence += 1;
        batch.notifications =
            Some(evaluate_limits(&s, &batch, &settings, &RuleSet::default(), 60_000).unwrap());
        s.commit_usage_batch(&batch).unwrap();
        assert_eq!(s.load_notifications().rows().len(), 1);
        batch.sequence += 1;
        batch.usage[0].bytes.rx = 120;
        let exceeded = evaluate_limits(&s, &batch, &settings, &RuleSet::default(), 60_000).unwrap();
        assert_eq!(exceeded.rows().len(), 2);
        batch.notifications = Some(exceeded);
        batch.usage[0].key.app_id = Some(999);
        assert!(s.commit_usage_batch(&batch).is_err());
        assert_eq!(s.load_notifications().rows().len(), 1);
        assert_eq!(s.last_sequence(), 2);
        batch.usage[0].key.app_id = None;
        s.commit_usage_batch(&batch).unwrap();
        drop(s);
        let s = Store::open_file(&path, "UTC").unwrap();
        assert_eq!(s.load_notifications().rows().len(), 2);
        assert_eq!(
            evaluate_limits(&s, &batch, &settings, &RuleSet::default(), 60_000)
                .unwrap()
                .rows()
                .len(),
            2
        );
        drop(s);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn new_app_notification_defaults_off_and_uses_full_process_identity() {
        let mut settings = settings();
        let mut state = NotificationState::default();
        let process = ProcessKey {
            pid: 42,
            start_time_utc: 1,
        };
        app_seen(&mut state, &settings, 1, process, 0);
        assert!(state.rows().is_empty());
        settings.notifications.new_app = true;
        app_seen(&mut state, &settings, 1, process, 1);
        app_seen(
            &mut state,
            &settings,
            1,
            ProcessKey { pid: 43, ..process },
            2,
        );
        assert_eq!(state.rows().len(), 1);
        settings.notifications.merge_processes = false;
        app_seen(&mut state, &settings, 2, process, 3);
        app_seen(
            &mut state,
            &settings,
            2,
            ProcessKey {
                start_time_utc: 2,
                ..process
            },
            4,
        );
        assert_eq!(state.rows().len(), 3);
    }
}
