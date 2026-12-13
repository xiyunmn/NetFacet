//! Absolute hourly totals and the single outstanding SQLite batch.
//! The writer acknowledges a snapshot while the next frame can still accumulate.
use super::Shared;
use crate::{
    framing::error,
    interfaces,
    storage::{Batch, Status},
};
use netfacet_core::{
    detail::{ProcessUsageKey, ProcessUsageRow},
    history::HistoryHour,
    store::*,
};
use netfacet_protocol::*;
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        mpsc::{self, Receiver},
    },
    time::{Duration, Instant},
};

#[derive(Hash, PartialEq, Eq)]
struct HostFactKey {
    hour: i64,
    app: Option<Id>,
    adapter: Option<Id>,
    profile: Option<Id>,
    scope: Scope,
    host: String,
    ip: String,
    evidence: u8,
}
impl From<&HostUsage> for HostFactKey {
    fn from(h: &HostUsage) -> Self {
        Self {
            hour: h.hour_ms,
            app: h.app_id,
            adapter: h.adapter_id,
            profile: h.profile_id,
            scope: h.scope,
            host: h.host.clone(),
            ip: h.remote_ip.clone(),
            evidence: h.evidence as u8,
        }
    }
}

#[derive(Default)]
pub(super) struct AggregateSeed {
    pub(super) usage: Vec<UsageRow>,
    pub(super) hosts: Vec<HostUsage>,
    pub(super) process_usage: Vec<ProcessUsageRow>,
    pub(super) sequence: u64,
    pub(super) initialized: bool,
}

fn host_bytes(row: &HostUsage) -> usize {
    row.host.len() + row.remote_ip.len()
}

struct Totals {
    usage: HashMap<UsageKey, UsageRow>,
    hosts: HashMap<HostFactKey, HostUsage>,
    processes: HashMap<ProcessUsageKey, ProcessUsageRow>,
    host_text_bytes: usize,
}

impl Totals {
    fn new(seed: AggregateSeed) -> Self {
        let hosts: HashMap<_, _> = seed
            .hosts
            .into_iter()
            .map(|r| (HostFactKey::from(&r), r))
            .collect();
        Self {
            usage: seed.usage.into_iter().map(|r| (r.key.clone(), r)).collect(),
            processes: seed
                .process_usage
                .into_iter()
                .map(|r| (r.key.clone(), r))
                .collect(),
            host_text_bytes: hosts.values().map(host_bytes).sum(),
            hosts,
        }
    }

    fn estimate(&self, frame: &UsageBatch, coverage: &[Coverage]) -> usize {
        (self.usage.capacity() + frame.usage.len())
            * (std::mem::size_of::<UsageRow>() + std::mem::size_of::<UsageKey>() + 32)
            * 4
            + coverage.len() * std::mem::size_of::<Coverage>()
            + (self.processes.capacity() + frame.process_usage.len())
                * (std::mem::size_of::<ProcessUsageRow>() + 64)
                * 4
            + (self.hosts.capacity() + frame.hosts.len())
                * (std::mem::size_of::<HostUsage>() + 64)
                * 4
            + self
                .hosts
                .values()
                .chain(frame.hosts.iter())
                .map(|h| (h.host.capacity() + h.remote_ip.capacity()) * 4)
                .sum::<usize>()
    }

    fn merge(&mut self, frame: UsageBatch, dirty: &mut HashSet<UsageKey>) {
        for r in frame.usage {
            dirty.insert(r.key.clone());
            let value = self.usage.entry(r.key.clone()).or_insert(UsageRow {
                key: r.key,
                bytes: Bytes::default(),
                quality_flags: 0,
            });
            value.bytes.rx += r.bytes.rx;
            value.bytes.tx += r.bytes.tx;
            value.quality_flags |= r.quality_flags;
        }
        for r in frame.process_usage {
            let value = self
                .processes
                .entry(r.key.clone())
                .or_insert(ProcessUsageRow {
                    key: r.key,
                    bytes: Bytes::default(),
                    quality_flags: 0,
                });
            value.bytes.rx = value.bytes.rx.saturating_add(r.bytes.rx);
            value.bytes.tx = value.bytes.tx.saturating_add(r.bytes.tx);
            value.quality_flags |= r.quality_flags;
        }
        for r in frame.hosts {
            let key = HostFactKey::from(&r);
            if let Some(value) = self.hosts.get_mut(&key) {
                value.bytes.rx = value.bytes.rx.saturating_add(r.bytes.rx);
                value.bytes.tx = value.bytes.tx.saturating_add(r.bytes.tx);
                value.quality_flags |= r.quality_flags;
                value.first_ms = value.first_ms.min(r.first_ms);
                value.last_ms = value.last_ms.max(r.last_ms);
            } else {
                self.host_text_bytes += host_bytes(&r);
                self.hosts.insert(key, r);
            }
        }
    }

    fn evict_committed(&mut self, now: i64) {
        self.usage.retain(|k, _| k.hour_ms >= now - 7_200_000);
        self.processes
            .retain(|k, _| k.usage.hour_ms >= now - 7_200_000);
        self.hosts.retain(|_, row| {
            let keep = row.hour_ms >= now - 7_200_000;
            if !keep {
                self.host_text_bytes -= host_bytes(row);
            }
            keep
        });
    }
}

struct InFlight {
    batch: Arc<UsageBatch>,
    ack: Receiver<Result<i64, ApiError>>,
    final_batch: bool,
}

pub(super) struct Persistence {
    totals: Totals,
    sequence: u64,
    initialized: bool,
    dirty: HashSet<UsageKey>,
    pub(super) coverage: Vec<Coverage>,
    pending_gap: Option<i64>,
    last_commit: Instant,
    inflight: Option<InFlight>,
}

impl Persistence {
    pub(super) fn new(seed: AggregateSeed) -> Self {
        Self {
            sequence: seed.sequence,
            initialized: seed.initialized,
            totals: Totals::new(seed),
            dirty: HashSet::new(),
            coverage: Vec::new(),
            pending_gap: None,
            last_commit: Instant::now(),
            inflight: None,
        }
    }

    pub(super) fn into_seed(self) -> AggregateSeed {
        AggregateSeed {
            usage: self.totals.usage.into_values().collect(),
            hosts: self.totals.hosts.into_values().collect(),
            process_usage: self.totals.processes.into_values().collect(),
            sequence: self.sequence,
            initialized: self.initialized,
        }
    }

    pub(super) fn recover(&mut self, seed: AggregateSeed) {
        self.sequence = self.sequence.max(seed.sequence);
        // Only a failed initial open lacks a baseline. Later recoveries must not
        // overwrite absolute values accumulated while the writer was unavailable.
        if !self.initialized {
            self.totals = Totals::new(seed);
            self.initialized = true;
        }
    }

    pub(super) fn mark_quality(
        &mut self,
        flags: u32,
        hours: &[HistoryHour],
        health_at: i64,
        now: i64,
    ) {
        for row in self.totals.processes.values_mut().filter(|r| {
            hours
                .iter()
                .any(|h| h.range.start_ms == r.key.usage.hour_ms && h.range.end_ms > health_at)
        }) {
            row.quality_flags |= flags;
        }
        for row in self.totals.hosts.values_mut().filter(|r| {
            hours
                .iter()
                .any(|h| h.range.start_ms == r.hour_ms && h.range.end_ms > health_at)
        }) {
            row.quality_flags |= flags;
        }
        for row in self.totals.usage.values_mut().filter(|r| {
            hours.iter().any(|h| {
                h.range.start_ms == r.key.hour_ms
                    && h.range.start_ms < now
                    && h.range.end_ms > health_at
            })
        }) {
            row.quality_flags |= flags;
            self.dirty.insert(row.key.clone());
        }
    }

    pub(super) fn gap(&mut self, at: i64) {
        self.pending_gap.get_or_insert(at);
    }

    pub(super) fn accumulate(&mut self, frame: UsageBatch, frame_start: i64) {
        if self.pending_gap.is_some()
            || self.totals.estimate(&frame, &self.coverage) >= crate::storage::PENDING_BUDGET
        {
            self.gap(frame_start);
            return;
        }
        self.totals.merge(frame, &mut self.dirty);
    }

    pub(super) fn final_submitted(&self) -> bool {
        self.inflight
            .as_ref()
            .is_some_and(|flight| flight.final_batch)
    }

    // Only a successful acknowledgement of the drained batch finishes a run.
    fn acknowledge(&mut self, shared: &Shared, now: i64) -> bool {
        let Some(flight) = self.inflight.as_ref() else {
            return false;
        };
        let result = match flight.ack.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => {
                let failure = error(
                    ErrorCode::StorageUnavailable,
                    "Storage writer disconnected before acknowledging COMMIT",
                );
                shared.storage.status.lock().unwrap().failed = Some(failure.clone());
                Err(failure)
            }
        };

        let flight = self.inflight.take().unwrap();
        match result {
            Ok(_) => {
                self.totals.evict_committed(now);
                flight.final_batch
            }
            Err(e) => {
                self.coverage.extend(flight.batch.coverage.iter().cloned());
                self.dirty.extend(self.totals.usage.keys().cloned());
                shared.component("storage_writer", ComponentState::Failed, Some(e.message));
                false
            }
        }
    }

    fn close_gap(&mut self, shared: &Shared, interfaces: &interfaces::Snapshot, now: i64) {
        let Some(start) = self.pending_gap.take() else {
            return;
        };
        let range = record_gap(&mut shared.storage.status.lock().unwrap(), start, now);
        self.coverage.push(Coverage {
            source: CoverageSource::Etw,
            adapter_id: None,
            range,
            state: CoverageState::Failed,
            quality_flags: quality_flags::SOURCE_GAP,
            continue_previous: false,
        });
        for adapter in &interfaces.adapters {
            self.coverage.push(Coverage {
                source: CoverageSource::Interface,
                adapter_id: Some(adapter.network.id),
                range,
                state: CoverageState::Failed,
                quality_flags: quality_flags::SOURCE_GAP,
                continue_previous: false,
            });
        }
    }

    fn submit(
        &mut self,
        shared: &Shared,
        hours: &[HistoryHour],
        cutoff: Option<i64>,
        drained: bool,
    ) {
        let batch = Arc::new(UsageBatch {
            sequence: self.sequence + 1,
            usage: self.totals.usage.values().cloned().collect(),
            hosts: self.totals.hosts.values().cloned().collect(),
            process_usage: self.totals.processes.values().cloned().collect(),
            coverage: std::mem::take(&mut self.coverage),
            notifications: None,
        });
        let (tx, rx) = mpsc::sync_channel(1);

        match shared.storage.batches.try_send(Batch {
            batch: batch.clone(),
            hours: hours.to_vec(),
            ack: tx,
            cutoff,
        }) {
            Ok(()) => {
                self.sequence = batch.sequence;
                self.inflight = Some(InFlight {
                    batch,
                    ack: rx,
                    final_batch: drained,
                });
                self.dirty.clear();
                self.last_commit = Instant::now();
            }
            Err(e) => {
                self.coverage.extend(batch.coverage.iter().cloned());
                if matches!(e, mpsc::TrySendError::Disconnected(_)) {
                    shared.storage.status.lock().unwrap().failed = Some(error(
                        ErrorCode::StorageUnavailable,
                        "Storage writer is unavailable",
                    ));
                }
            }
        }
    }

    fn pending_bytes(&self) -> u64 {
        let inflight = self.inflight.as_ref().map(|flight| &flight.batch);
        ((self.totals.usage.len() + inflight.map_or(0, |b| b.usage.len()))
            * std::mem::size_of::<UsageRow>()
            + (self.totals.processes.len() + inflight.map_or(0, |b| b.process_usage.len()))
                * std::mem::size_of::<ProcessUsageRow>()
            + (self.totals.hosts.len() + inflight.map_or(0, |b| b.hosts.len()))
                * std::mem::size_of::<HostUsage>()
            + self.totals.host_text_bytes
            + self.coverage.len() * std::mem::size_of::<Coverage>()) as u64
    }

    pub(super) fn commit(
        &mut self,
        shared: &Shared,
        now: i64,
        hours: &[HistoryHour],
        cutoff: Option<i64>,
        interfaces: &interfaces::Snapshot,
        stopping: bool,
        drained: bool,
    ) -> bool {
        let final_acked = self.acknowledge(shared, now);
        let blocked = shared.storage.status.lock().unwrap().failed.is_some();
        if !blocked
            && !final_acked
            && self.inflight.is_none()
            && (!stopping || drained)
            && (self.last_commit.elapsed() >= Duration::from_secs(5)
                || stopping
                || self.dirty.len() >= 4096)
        {
            self.close_gap(shared, interfaces, now);
            self.submit(shared, hours, cutoff, drained);
        }
        let mut status = shared.storage.status.lock().unwrap();
        status.pending_bytes = self.pending_bytes();
        if blocked {
            self.gap(now);
            self.coverage.truncate(512);
        }
        if let Some(start) = self.pending_gap {
            record_gap(&mut status, start, now);
        }
        drop(status);
        if drained && blocked {
            crate::service::log(
                "Service stopping with unavailable storage; uncommitted traffic and storage gaps remain incomplete",
            );
        }
        drained && (final_acked || blocked)
    }
}

fn record_gap(status: &mut Status, start: i64, now: i64) -> TimeRange {
    let range = TimeRange {
        start_ms: start,
        end_ms: now.max(start + 1),
    };
    if let Some(last) = status.gaps.last_mut().filter(|g| g.start_ms == start) {
        last.end_ms = range.end_ms;
    } else {
        status.gaps.push(range);
    }
    if status.gaps.len() > 256 {
        let first = status.gaps.remove(0);
        status.gaps[0].start_ms = first.start_ms;
    }
    range
}

#[cfg(test)]
mod tests {
    use super::*;

    fn baseline(rx: u64) -> AggregateSeed {
        AggregateSeed {
            initialized: true,
            usage: vec![UsageRow {
                key: UsageKey {
                    hour_ms: 0,
                    source: DataSource::Captured,
                    scope: Scope::App,
                    app_id: Some(1),
                    adapter_id: None,
                    profile_id: None,
                    reason: UnattributedReason::None,
                },
                bytes: Bytes { rx, tx: 0 },
                quality_flags: 0,
            }],
            ..Default::default()
        }
    }

    #[test]
    fn writer_retry_does_not_roll_back_totals_after_a_cancelled_restore() {
        let paused = Persistence::new(baseline(120)).into_seed();
        let mut resumed = Persistence::new(paused);
        resumed.recover(baseline(100));
        assert_eq!(resumed.into_seed().usage[0].bytes.rx, 120);

        let mut failed_open = Persistence::new(AggregateSeed::default());
        failed_open.recover(baseline(100));
        assert_eq!(failed_open.into_seed().usage[0].bytes.rx, 100);
    }
}
