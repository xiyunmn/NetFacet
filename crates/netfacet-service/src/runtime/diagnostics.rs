//! Component status and low-contention snapshots for diagnostics and hello.
use super::Shared;
use crate::win::now_ms;
use netfacet_protocol::{ApiError, ComponentState, ComponentStatus, Diagnostics};
use std::sync::atomic::Ordering;

impl Shared {
    pub fn component(&self, name: &str, state: ComponentState, detail: Option<String>) {
        let mut items = self.component_status.lock().unwrap();
        if let Some(old) = items.get(name) {
            if old.state == state && old.last_error == detail {
                return;
            }
        }
        items.insert(
            name.into(),
            ComponentStatus {
                name: name.into(),
                state,
                last_error: detail.clone(),
            },
        );
        drop(items);
        if let Some(e) = detail {
            crate::service::log(&format!("{name}: {e}"));
        }
    }

    pub fn components(&self) -> Vec<ComponentStatus> {
        let failed = self.storage.status.lock().unwrap().failed.clone();
        self.component_snapshot(failed.as_ref())
    }

    fn component_snapshot(&self, failure: Option<&ApiError>) -> Vec<ComponentStatus> {
        let mut values: Vec<_> = self
            .component_status
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect();
        values.push(ComponentStatus {
            name: "storage".into(),
            state: if failure.is_some() {
                ComponentState::Failed
            } else {
                ComponentState::Running
            },
            last_error: failure.map(|e| e.message.clone()),
        });
        values.sort_by(|a, b| a.name.cmp(&b.name));
        values
    }

    pub fn diagnostics(&self) -> Diagnostics {
        // Keep each guard local to its own snapshot. In particular, neither the
        // collector nor the publisher should wait for filesystem metadata.
        let (ring_points, nominal_ring_capacity, retained_from_ms, ring_bytes, ring_evictions) = {
            let ring = self.ring.lock().unwrap();
            (
                ring.len() as u32,
                ring.nominal_capacity() as u32,
                ring.retained_from_ms(),
                ring.bytes() as u64,
                ring.evictions(),
            )
        };
        let os = self.os_metrics.lock().unwrap().clone();
        let etw_events_per_sec = *self.events_per_second.lock().unwrap();
        let sample_interval_ms = self.settings.read().unwrap().collection.sample_interval_ms;
        let subscriber_count = self.subscribers.lock().unwrap().len() as u32;
        let store = self.storage.status.lock().unwrap().clone();
        let dropped = self.metrics.queue_dropped.load(Ordering::Relaxed);
        Diagnostics {
            now_ms: now_ms(),
            service_epoch: self.epoch(),
            uptime_ms: self.uptime(),
            components: self.component_snapshot(store.failed.as_ref()),
            etw_events_per_sec,
            etw_events_lost: os.events_lost,
            etw_realtime_buffers_lost: os.realtime_buffers_lost,
            etw_log_buffers_lost: os.log_buffers_lost,
            user_queue_dropped_events: dropped,
            dropped_events: os.events_lost + dropped,
            decode_errors: self.metrics.decode_errors.load(Ordering::Relaxed),
            queue_depth: self.metrics.depth.load(Ordering::Relaxed) as u32,
            queue_high_water: self.metrics.high_water.load(Ordering::Relaxed) as u32,
            max_consumer_lag_ms: self.lag.load(Ordering::Relaxed),
            etw_buffer_count: os.buffers,
            etw_free_buffers: os.free,
            sample_interval_ms,
            ring_points,
            nominal_ring_capacity,
            retained_from_ms,
            ring_bytes,
            ring_evictions,
            subscriber_count,
            ipc_dropped_frames: self.ipc_dropped.load(Ordering::Relaxed),
            storage_pending_bytes: store.pending_bytes,
            last_commit_ms: store.last_commit,
            wal_bytes: std::fs::metadata("C:\\ProgramData\\NetFacet\\data.db-wal")
                .map(|m| m.len())
                .unwrap_or(0),
            storage_gaps: store.gaps,
        }
    }
}
