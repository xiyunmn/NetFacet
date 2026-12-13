//! Startup firewall reconciliation runs once. Scheduled discovery follows live settings.
use super::Shared;
use crate::framing::error;
use netfacet_protocol::*;
use std::{
    sync::{Arc, atomic::Ordering, mpsc},
    time::{Duration, Instant},
};

impl Shared {
    pub fn firewall(&self) -> Result<&crate::firewall::FirewallWorker, ApiError> {
        self.firewall.as_ref().map_err(Clone::clone)
    }
    pub fn firewall_operation(
        &self,
        _: &std::sync::RwLockReadGuard<'_, ()>,
    ) -> std::sync::MutexGuard<'_, ()> {
        self.firewall_operations.lock().unwrap()
    }
}

pub(crate) fn firewall_observe_apply(
    shared: &Shared,
    intents: Vec<netfacet_core::management::FirewallIntent>,
    apply: bool,
    pending_only: bool,
) -> Result<Vec<crate::firewall::FirewallResult>, ApiError> {
    firewall_observe_apply_with(intents, apply, pending_only, |intents, write| {
        let worker = shared.firewall()?;
        let response = if write {
            worker.submit_apply(intents)?
        } else {
            worker.submit_inspect(intents)?
        };
        // Do not release the operation barrier on timeout while COM may still mutate the OS.
        response.recv().map_err(|_| {
            error(
                ErrorCode::OsError,
                "Firewall worker disconnected; OS outcome unknown",
            )
        })?
    })
}
pub(super) fn firewall_observe_apply_with(
    intents: Vec<netfacet_core::management::FirewallIntent>,
    apply: bool,
    pending_only: bool,
    mut perform: impl FnMut(
        Vec<netfacet_core::management::FirewallIntent>,
        bool,
    ) -> Result<Vec<crate::firewall::FirewallResult>, ApiError>,
) -> Result<Vec<crate::firewall::FirewallResult>, ApiError> {
    let pending: Vec<_> = intents
        .iter()
        .filter(|i| !pending_only || i.state == SyncState::Pending)
        .cloned()
        .collect();
    let mut results = perform(intents, false)?;
    if apply && !pending.is_empty() {
        // Inspect before recovery; never replay applied/drifted/failed intentions automatically.
        let applied = perform(pending, true)?;
        for result in applied {
            if let Some(old) = results.iter_mut().find(|r| r.intent.id == result.intent.id) {
                *old = result;
            }
        }
    }
    Ok(results)
}

fn reconcile_firewall(shared: &Shared) -> Result<(), ApiError> {
    // Reconcile only this database's intents. Restore suspends management and deliberately
    // does not run this startup path again; the user must explicitly enable it afterward.
    let _gate = shared.maintenance.read();
    let _operation = shared.firewall_operation(&_gate);
    let (reply, rx) = mpsc::sync_channel(1);
    shared
        .storage
        .commands
        .try_send(crate::storage::Command::FirewallPrepare {
            request: Request::FirewallList {
                page: PageRequest {
                    limit: 500,
                    cursor: None,
                },
            },
            control: Default::default(),
            reply,
        })
        .map_err(|_| error(ErrorCode::Busy, "Startup firewall preparation queue full"))?;
    let (_, intents, apply) = rx
        .recv_timeout(Duration::from_secs(10))
        .map_err(|_| error(ErrorCode::Busy, "Startup firewall preparation deadline"))??;
    let results = firewall_observe_apply(shared, intents, apply, true)?;
    let detail = results.iter().find_map(|r| r.error.clone());
    let (reply, rx) = mpsc::sync_channel(1);
    shared
        .storage
        .commands
        .try_send(crate::storage::Command::FirewallResults { results, reply })
        .map_err(|_| error(ErrorCode::Busy, "Startup firewall result queue full"))?;
    rx.recv_timeout(Duration::from_secs(10))
        .map_err(|_| error(ErrorCode::Busy, "Startup firewall persistence deadline"))??;
    shared.component(
        "firewall",
        if detail.is_some() {
            ComponentState::Failed
        } else {
            ComponentState::Running
        },
        detail,
    );
    Ok(())
}

pub(super) fn run(shared: Arc<Shared>) {
    if let Err(e) = reconcile_firewall(&shared) {
        shared.component("firewall", ComponentState::Failed, Some(e.message));
    }
    let mut next_scan = Instant::now();
    let mut previous = DiscoverySettings::default();
    while !shared.stop.load(Ordering::Acquire) {
        shared.cleanup_pages();
        shared.jobs.lock().unwrap().cleanup_expired();
        if let Ok(artifacts) = &shared.artifacts {
            artifacts.cleanup_expired();
        }
        let settings = shared.settings.read().unwrap().discovery.clone();
        if settings != previous {
            next_scan = Instant::now();
            previous = settings.clone();
        }
        if !settings.enabled {
            shared.component("devices", ComponentState::Disabled, None);
        } else if Instant::now() >= next_scan && !shared.restoring() {
            let ids: Vec<_> = shared
                .data
                .read()
                .unwrap()
                .adapters
                .iter()
                .filter(|a| a.network.connected)
                .map(|a| a.network.id)
                .collect();
            for adapter_id in ids {
                if let Err(e) = crate::dispatch::execute(
                    &shared,
                    0,
                    Request::DevicesScan(DeviceScan {
                        adapter_id,
                        ipv4_cidr: None,
                    }),
                    &Permissions {
                        read: true,
                        manage_machine: true,
                    },
                    Default::default(),
                ) {
                    if e.code != ErrorCode::Busy {
                        shared.component("devices", ComponentState::Failed, Some(e.message));
                    }
                }
            }
            next_scan = Instant::now()
                + Duration::from_secs(u64::from(settings.scan_interval_minutes) * 60);
        }
        std::thread::park_timeout(Duration::from_millis(200));
    }
}
