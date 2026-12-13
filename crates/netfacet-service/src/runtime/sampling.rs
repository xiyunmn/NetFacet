//! The sampler and aggregator keep the same queues across restore pauses.
mod worker;

pub(super) use worker::run;
#[cfg(test)]
pub(super) use worker::sample_network_identity;

use crate::{interfaces, proxy};
use netfacet_core::identity::ProcessIdentity;
use netfacet_protocol::AppIdentity;
use std::{
    collections::HashSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    time::{Duration, Instant},
};

const MAX_PENDING_PIDS: usize = 4096;

pub(super) struct Evidence {
    pub(super) at_ms: i64,
    pub(super) process_refresh_started: Option<Instant>,
    pub(super) interfaces: Option<interfaces::Snapshot>,
    pub(super) endpoints: proxy::EndpointSnapshot,
    pub(super) endpoint_table: Option<crate::connections::EndpointTable>,
    pub(super) processes: Vec<ProcessIdentity>,
    pub(super) apps: Vec<AppIdentity>,
}

struct ProcessRefreshQueue {
    wake: SyncSender<()>,
    pending: Mutex<HashSet<u32>>,
}

pub(super) struct SamplerQueues {
    changes: Arc<ProcessRefreshQueue>,
    wake: Receiver<()>,
    evidence: SyncSender<Evidence>,
}

pub(super) struct AggregateQueues {
    changes: Arc<ProcessRefreshQueue>,
    evidence: Receiver<Evidence>,
}

pub(super) fn queues() -> (SamplerQueues, AggregateQueues) {
    let (wake_tx, wake_rx) = mpsc::sync_channel(1);
    let (evidence_tx, evidence_rx) = mpsc::sync_channel(2);
    let changes = Arc::new(ProcessRefreshQueue {
        wake: wake_tx,
        pending: Mutex::new(HashSet::new()),
    });
    (
        SamplerQueues {
            changes: changes.clone(),
            wake: wake_rx,
            evidence: evidence_tx,
        },
        AggregateQueues {
            changes,
            evidence: evidence_rx,
        },
    )
}

impl AggregateQueues {
    pub(super) fn request_refresh(&self, pid: u32) -> Result<(), TrySendError<u32>> {
        let mut pending = self.changes.pending.lock().unwrap();
        if pending.contains(&pid) {
            return Ok(());
        }
        if pending.len() >= MAX_PENDING_PIDS {
            return Err(TrySendError::Full(pid));
        }
        // A single wakeup covers all changes until the sampler takes the batch.
        if pending.is_empty() && self.changes.wake.try_send(()).is_err() {
            return Err(TrySendError::Disconnected(pid));
        }
        pending.insert(pid);
        Ok(())
    }

    pub(super) fn try_recv(&self) -> Result<Evidence, mpsc::TryRecvError> {
        self.evidence.try_recv()
    }
}

impl SamplerQueues {
    pub(super) fn take_changes(&self) -> HashSet<u32> {
        let mut pending = self.changes.pending.lock().unwrap();
        // A periodic tick can win the race with the wakeup. Drain both under one lock.
        let _ = self.wake.try_recv();
        std::mem::take(&mut *pending)
    }

    pub(super) fn wait_until(
        &self,
        next_tick: Instant,
        stop: &AtomicBool,
    ) -> Result<(), mpsc::RecvError> {
        while Instant::now() < next_tick && !stop.load(Ordering::Acquire) {
            let wait = next_tick.saturating_duration_since(Instant::now());
            match self.wake.recv_timeout(wait.min(Duration::from_millis(50))) {
                Ok(()) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(mpsc::RecvError),
            }
        }
        Ok(())
    }

    pub(super) fn publish(&self, sample: Evidence, stop: &AtomicBool) -> Result<(), ()> {
        // Only shutdown may wait for the aggregator to drain a full queue.
        match self.evidence.try_send(sample) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(sample)) if stop.load(Ordering::Acquire) => {
                self.evidence.send(sample).map_err(|_| ())
            }
            Err(_) => Err(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn evidence(at_ms: i64) -> Evidence {
        Evidence {
            at_ms,
            process_refresh_started: None,
            interfaces: None,
            endpoints: Default::default(),
            endpoint_table: None,
            processes: vec![],
            apps: vec![],
        }
    }

    #[test]
    fn full_evidence_queue_retains_the_shutdown_tail() {
        let (sampler, aggregate) = queues();
        let stop = AtomicBool::new(false);
        sampler.publish(evidence(1), &stop).unwrap();
        sampler.publish(evidence(2), &stop).unwrap();
        assert!(sampler.publish(evidence(3), &stop).is_err());
        stop.store(true, Ordering::Release);
        let join = std::thread::spawn(move || sampler.publish(evidence(4), &stop).unwrap());
        for at in [1, 2, 4] {
            assert_eq!(aggregate.evidence.recv().unwrap().at_ms, at);
        }
        join.join().unwrap();
        assert!(matches!(
            aggregate.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn process_refresh_queue_coalesces_pids_and_keeps_distinct_pressure_visible() {
        let (sampler, aggregate) = queues();
        for pid in 1..=MAX_PENDING_PIDS as u32 {
            aggregate.request_refresh(pid).unwrap();
        }
        for _ in 0..64 {
            aggregate.request_refresh(10).unwrap();
        }
        assert_eq!(
            aggregate.request_refresh(u32::MAX),
            Err(TrySendError::Full(u32::MAX))
        );

        sampler.wake.try_recv().unwrap();
        aggregate.request_refresh(10).unwrap();
        assert_eq!(
            sampler.take_changes(),
            (1..=MAX_PENDING_PIDS as u32).collect()
        );
        aggregate.request_refresh(10).unwrap();
        assert_eq!(sampler.take_changes(), HashSet::from([10]));

        drop(sampler);
        assert_eq!(
            aggregate.request_refresh(30),
            Err(TrySendError::Disconnected(30))
        );
    }

    #[test]
    fn process_burst_during_sampler_wakeup_is_drained_once() {
        let (sampler, aggregate) = queues();
        aggregate.request_refresh(1).unwrap();
        sampler
            .wait_until(
                Instant::now() + Duration::from_secs(1),
                &AtomicBool::new(false),
            )
            .unwrap();
        for pid in 1..=512 {
            aggregate.request_refresh(pid).unwrap();
        }
        assert!(sampler.wake.try_recv().is_err());
        assert_eq!(sampler.take_changes(), (1..=512).collect());
        aggregate.request_refresh(42).unwrap();
        sampler.wake.try_recv().unwrap();
        assert_eq!(sampler.take_changes(), HashSet::from([42]));
    }
}
