//! Only this thread owns process handles and the registration cache.
use super::{Evidence, SamplerQueues};
use crate::{
    framing::error,
    interfaces,
    processes::{Process, ProcessTable},
    proxy,
    runtime::Shared,
    storage::{Command, Register},
    win::{now_ms, unix_ms},
};
use netfacet_core::identity::ProcessIdentity;
use netfacet_protocol::*;
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

pub(in crate::runtime) fn sample_network_identity(
    shared: &Shared,
    counters_enabled: bool,
    sample: impl FnOnce() -> windows::core::Result<interfaces::Snapshot>,
) -> interfaces::Snapshot {
    match sample() {
        Ok(v) => {
            shared.component(
                "interfaces",
                if counters_enabled {
                    ComponentState::Running
                } else {
                    ComponentState::Disabled
                },
                None,
            );
            shared.component("network_identity", ComponentState::Running, None);
            v
        }
        Err(e) => {
            let detail = Some(format!("Interface snapshot failed: {}", e.code().0));
            shared.component("network_identity", ComponentState::Failed, detail.clone());
            shared.component(
                "interfaces",
                if counters_enabled {
                    ComponentState::Failed
                } else {
                    ComponentState::Disabled
                },
                detail,
            );
            interfaces::Snapshot::default()
        }
    }
}

#[derive(Default)]
struct Identities {
    table: ProcessTable,
    persisted: HashMap<ProcessKey, Option<i64>>,
    pending_apps: HashMap<Id, AppIdentity>,
}

fn identity(p: &Process) -> ProcessIdentity {
    ProcessIdentity {
        key: p.key,
        app_id: p.app.as_ref().filter(|a| a.id > 0).map(|a| a.id),
        start_ms: unix_ms(p.key.start_time_utc),
        end_ms: p.exit_ticks.map(unix_ms),
    }
}

impl Identities {
    fn apps_for_sample(&mut self, registered: Vec<AppIdentity>) -> Vec<AppIdentity> {
        // A dropped sample must not keep identities past the process retention window.
        if !self.pending_apps.is_empty() {
            let current: HashSet<_> = self
                .table
                .processes
                .values()
                .filter_map(|p| p.app.as_ref().map(|app| app.id))
                .collect();
            self.pending_apps.retain(|id, _| current.contains(id));
        }
        self.pending_apps
            .extend(registered.into_iter().map(|app| (app.id, app)));
        self.pending_apps.values().cloned().collect()
    }

    fn publish(
        &mut self,
        queues: &SamplerQueues,
        evidence: Evidence,
        stop: &AtomicBool,
    ) -> Result<(), ()> {
        // Storage acknowledgement alone does not update the aggregator's rules.
        queues.publish(evidence, stop)?;
        self.pending_apps.clear();
        Ok(())
    }

    fn register(
        &mut self,
        shared: &Shared,
        periodic: bool,
        interfaces: interfaces::Snapshot,
    ) -> Result<(Vec<AppIdentity>, interfaces::Snapshot), ApiError> {
        let registrations: Vec<_> = self
            .table
            .processes
            .values()
            .filter(|p| {
                self.persisted
                    .get(&p.key)
                    .is_none_or(|end| *end != p.exit_ticks)
            })
            .map(|p| Register {
                app: p.app.clone(),
                relative: p.relative_exe.clone(),
                process: identity(p),
            })
            .collect();
        if !periodic && registrations.is_empty() {
            return Ok((Vec::new(), interfaces));
        }
        let (tx, rx) = mpsc::sync_channel(1);
        shared
            .storage
            .commands
            .try_send(Command::Register {
                processes: registrations,
                networks: interfaces,
                reply: tx,
            })
            .map_err(|e| match e {
                mpsc::TrySendError::Full(_) => {
                    error(ErrorCode::Busy, "Identity registration queue full")
                }
                mpsc::TrySendError::Disconnected(_) => error(
                    ErrorCode::StorageUnavailable,
                    "Identity storage disconnected",
                ),
            })?;
        let (registrations, interfaces) =
            rx.recv_timeout(Duration::from_secs(5))
                .map_err(|e| match e {
                    mpsc::RecvTimeoutError::Timeout => {
                        error(ErrorCode::Busy, "Identity registration deadline exceeded")
                    }
                    mpsc::RecvTimeoutError::Disconnected => error(
                        ErrorCode::StorageUnavailable,
                        "Identity storage disconnected",
                    ),
                })??;
        shared.component("identity_storage", ComponentState::Running, None);
        let mut apps = Vec::new();
        for registered in registrations {
            if let Some(process) = self.table.processes.get_mut(&registered.process.key) {
                self.persisted
                    .insert(registered.process.key, process.exit_ticks);
                process.app = registered.app.clone();
                process.relative_exe = registered.relative;
            }
            if let Some(app) = registered.app {
                apps.push(app);
            }
        }
        self.persisted
            .retain(|key, _| self.table.processes.contains_key(key));

        Ok((apps, interfaces))
    }

    fn endpoints(
        &self,
        shared: &Shared,
        apps: &[AppIdentity],
    ) -> Option<crate::connections::EndpointTable> {
        let endpoint_at = now_ms();
        let endpoint_ticks = (endpoint_at + 11_644_473_600_000) * 10_000;
        let rules = shared.rules.read().unwrap();
        let changed_flags: HashMap<_, _> = apps
            .iter()
            .map(|app| (app.id, rules.effective(app).flags))
            .collect();
        let owners: HashMap<_, _> = self
            .table
            .processes
            .values()
            .filter(|process| {
                process.key.start_time_utc <= endpoint_ticks && process.exit_ticks.is_none()
            })
            .map(|process| {
                let app_id = process
                    .app
                    .as_ref()
                    .filter(|app| app.id > 0)
                    .map(|app| app.id);
                let flags = app_id
                    .map(|id| {
                        changed_flags
                            .get(&id)
                            .copied()
                            .unwrap_or_else(|| rules.flags(id))
                    })
                    .unwrap_or_default();
                (process.key.pid, (process, app_id, flags))
            })
            .collect();
        drop(rules);
        let mut endpoint_owners = HashMap::new();
        match crate::connections::enumerate(
            |pid| {
                endpoint_owners
                    .entry(pid)
                    .or_insert_with(|| {
                        let Some(&(p, app_id, flags)) = owners.get(&pid) else {
                            return Default::default();
                        };
                        // The process census can precede endpoint enumeration.
                        // If that handle exited, the PID alone cannot bind this row.
                        if crate::security::process_times(p.handle.0).ok()
                            != Some((p.key.start_time_utc, None))
                        {
                            return Default::default();
                        }
                        crate::connections::EndpointOwner {
                            process: Some(p.key),
                            app_id,
                            proxy_core: flags.is_proxy_core,
                            capture_disabled: flags.disable_app_capture,
                        }
                    })
                    .clone()
            },
            endpoint_at,
        ) {
            Ok(table) => {
                shared.component("endpoints", ComponentState::Running, None);
                Some(table)
            }
            Err(e) => {
                shared.component("endpoints", ComponentState::Failed, Some(e.to_string()));
                None
            }
        }
    }

    fn sample(
        &mut self,
        shared: &Shared,
        periodic: bool,
        now: i64,
        process_refresh_started: Option<Instant>,
        interfaces: interfaces::Snapshot,
    ) -> (Evidence, bool) {
        let result = self.register(shared, periodic, interfaces);
        let lifecycle_only = result.is_err();
        let (apps, interfaces, endpoint_table, endpoints) = match result {
            Ok((apps, interfaces)) => {
                let apps = self.apps_for_sample(apps);
                let endpoint_table = self.endpoints(shared, &apps);
                let addresses = interfaces.addresses();
                let endpoints = match &endpoint_table {
                    Some(table) => table.proxy_snapshot(addresses),
                    None => proxy::EndpointSnapshot {
                        local_addresses: addresses,
                        ..Default::default()
                    },
                };

                (
                    apps,
                    periodic.then_some(interfaces),
                    endpoint_table,
                    endpoints,
                )
            }
            Err(e) => {
                shared.component("identity_storage", ComponentState::Failed, Some(e.message));
                // Storage failures must never freeze old live PID lifecycles. Identities without a durable
                // AppId remain anonymous; network/proxy evidence is withheld rather than reused stale.
                (
                    self.apps_for_sample(Vec::new()),
                    Some(interfaces::Snapshot::default()),
                    None,
                    proxy::EndpointSnapshot::default(),
                )
            }
        };
        (
            Evidence {
                at_ms: now,
                process_refresh_started,
                interfaces,
                endpoints,
                endpoint_table,
                processes: self.table.processes.values().map(identity).collect(),
                apps,
            },
            lifecycle_only,
        )
    }
}

fn probe_dns(shared: &Shared, enabled: bool) {
    if enabled {
        match crate::dns::probe_dns_client() {
            Ok(report) => shared.component(
                "dns",
                if report.has_process_answers && report.has_ttl {
                    ComponentState::Running
                } else {
                    ComponentState::Unavailable
                },
                Some(report.detail),
            ),
            Err(e) => shared.component("dns", ComponentState::Unavailable, Some(e.to_string())),
        }
    } else {
        shared.component("dns", ComponentState::Disabled, None);
    }
}

pub(in crate::runtime) fn run(shared: Arc<Shared>, queues: SamplerQueues) {
    let mut identities = Identities::default();
    let mut dns_setting = None;
    let mut last_sampler_tick = Instant::now();
    let mut next_tick = last_sampler_tick;
    while !shared.stop.load(Ordering::Acquire) {
        if shared.restoring() {
            shared.maintenance.pause_sampler(&shared.stop);
            identities = Identities::default();
            next_tick = Instant::now();
            continue;
        }
        let started = Instant::now();
        let changed = queues.take_changes();
        let periodic = started >= next_tick;
        let settings = shared.settings.read().unwrap().collection.clone();
        if periodic {
            next_tick =
                started + Duration::from_millis(settings.sample_interval_ms.min(1000) as u64);
            for pid in changed {
                identities.table.observe(pid);
            }
        } else {
            identities.table.refresh_changed(now_ms(), &changed);
        }
        let now = now_ms();
        if dns_setting != Some(settings.dns_enabled) {
            dns_setting = Some(settings.dns_enabled);
            probe_dns(&shared, settings.dns_enabled);
        }
        if last_sampler_tick.elapsed() > Duration::from_secs(10) {
            if shared
                .storage
                .commands
                .try_send(crate::storage::Command::DeviceResume)
                .is_err()
            {
                shared.component(
                    "devices",
                    ComponentState::Failed,
                    Some("Device resume barrier queue full".into()),
                );
            }
        }
        last_sampler_tick = Instant::now();
        let process_refresh_started = if !periodic {
            None
        } else if let Err(e) = identities.table.refresh(now) {
            shared.component(
                "processes",
                ComponentState::Failed,
                Some(format!("Process snapshot failed: {}", e.code().0)),
            );
            None
        } else {
            shared.component("processes", ComponentState::Running, None);
            Some(started)
        };
        let interfaces = if periodic {
            sample_network_identity(&shared, settings.interfaces_enabled, interfaces::sample)
        } else {
            interfaces::Snapshot::default()
        };
        if let Some(e) = &interfaces.profile_error {
            shared.component(
                "network_profiles",
                ComponentState::Unavailable,
                Some(e.clone()),
            );
        } else if interfaces.at_ms > 0 {
            shared.component("network_profiles", ComponentState::Running, None);
        }

        let (evidence, lifecycle_only) =
            identities.sample(&shared, periodic, now, process_refresh_started, interfaces);
        if identities.publish(&queues, evidence, &shared.stop).is_err() {
            let detail = if lifecycle_only {
                "Lifecycle evidence queue full; event attribution requires a fresh snapshot"
            } else {
                "Sampler evidence queue full; stale associations become unknown"
            };
            shared.component("sampler_queue", ComponentState::Failed, Some(detail.into()));
        } else if !lifecycle_only && process_refresh_started.is_some() {
            shared.component("sampler_queue", ComponentState::Running, None);
        }
        if queues.wait_until(next_tick, &shared.stop).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{queues, tests::evidence};
    use super::*;

    fn registered(ids: &mut Identities, id: Id) -> AppIdentity {
        let key = ProcessKey {
            pid: id as u32,
            start_time_utc: 1,
        };
        let app = AppIdentity {
            id,
            display_name: format!("app-{id}"),
            exe_path: Some(format!(r"C:\app-{id}.exe")),
            msix_key: None,
            kind: AppKind::Desktop,
        };
        ids.table.processes.insert(
            key,
            Process {
                handle: crate::win::Handle(Default::default()),
                key,
                app: Some(app.clone()),
                relative_exe: None,
                exit_ticks: None,
            },
        );
        ids.persisted.insert(key, None);
        app
    }

    #[test]
    fn dropped_apps_retry_once_without_another_registration() {
        let (sampler, aggregate) = queues();
        let stop = AtomicBool::new(false);
        sampler.publish(evidence(1), &stop).unwrap();
        sampler.publish(evidence(2), &stop).unwrap();
        let mut ids = Identities::default();
        let app = registered(&mut ids, 7);
        let mut first = evidence(3);
        first.apps = ids.apps_for_sample(vec![app.clone()]);
        assert!(ids.publish(&sampler, first, &stop).is_err());
        assert_eq!(aggregate.try_recv().unwrap().at_ms, 1);

        let mut retry = evidence(4);
        retry.apps = ids.apps_for_sample(vec![]);
        retry.processes = ids.table.processes.values().map(identity).collect();
        ids.publish(&sampler, retry, &stop).unwrap();
        assert_eq!(aggregate.try_recv().unwrap().at_ms, 2);
        let delivered = aggregate.try_recv().unwrap();
        assert_eq!(delivered.processes[0].app_id, Some(app.id));
        assert_eq!(delivered.apps, vec![app]);
        assert!(ids.apps_for_sample(vec![]).is_empty());
    }

    #[test]
    fn dropped_apps_follow_process_retention_and_reset_with_the_epoch() {
        let (sampler, _aggregate) = queues();
        let stop = AtomicBool::new(false);
        sampler.publish(evidence(1), &stop).unwrap();
        sampler.publish(evidence(2), &stop).unwrap();
        let mut ids = Identities::default();
        for id in 3..20 {
            ids.table.processes.clear();
            let app = registered(&mut ids, id);
            let mut sample = evidence(id);
            sample.apps = ids.apps_for_sample(vec![app.clone(), app.clone()]);
            assert_eq!(sample.apps, vec![app]);
            assert!(ids.publish(&sampler, sample, &stop).is_err());
        }
        assert_eq!(ids.pending_apps.len(), 1);
        ids = Identities::default();
        registered(&mut ids, 19);
        assert!(ids.apps_for_sample(vec![]).is_empty());
    }
}
