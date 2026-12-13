//! The aggregator thread keeps the sampler queues across pauses. Each run drains
//! both producers and finishes its final commit before the restore can proceed.
use super::{
    Shared,
    capture::Capture,
    persistence::{AggregateSeed, Persistence},
    publication::Publication,
    sampling::AggregateQueues,
};
use crate::{timezone::Zone, win::now_ms};
use netfacet_protocol::ComponentState;
use std::{
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

pub(super) struct ProducerDrain {
    pub(super) sampler_done: bool,
    pub(super) etw_done: bool,
    pub(super) events_empty: bool,
}
impl ProducerDrain {
    pub(super) fn complete(&self) -> bool {
        self.sampler_done && self.etw_done && self.events_empty
    }
}

pub(super) fn run(shared: Arc<Shared>, queues: AggregateQueues, mut initial: AggregateSeed) {
    loop {
        let timezone = shared.settings.read().unwrap().history_time_zone.clone();
        let zone = match Zone::named(&timezone) {
            Ok(zone) => zone,
            Err(e) => {
                shared.component("timezone", ComponentState::Failed, Some(e.to_string()));
                break;
            }
        };
        let epoch = shared.epoch();
        let previous = aggregate_loop(&shared, &queues, initial, zone);
        let Some(next) = shared.resume_aggregation(&epoch, previous) else {
            break;
        };
        initial = next;
    }
}

pub(super) fn aggregate_loop(
    shared: &Shared,
    queues: &AggregateQueues,
    initial: AggregateSeed,
    zone: Zone,
) -> AggregateSeed {
    let hours = match zone.hours(now_ms()) {
        Ok(hours) => hours,
        Err(e) => {
            shared.component("timezone", ComponentState::Failed, Some(e.to_string()));
            return initial;
        }
    };
    let start = now_ms();
    let mut publication = Publication::new(shared, start);
    let mut persistence = Persistence::new(initial);
    let mut capture = Capture::new(shared, zone, hours, start);
    let mut drained = false;
    loop {
        if let Some(seed) = shared.recover_storage() {
            persistence.recover(seed);
        }
        let settings = shared.settings.read().unwrap().collection.clone();
        let clock_now = now_ms();
        capture.update_dns(shared, &settings, clock_now);
        // A cancelled restore can withdraw its request before the sampler parks.
        // Only a completed drain is irreversible for this run.
        let stopping = drained || shared.stop.load(Ordering::Acquire) || shared.restoring();
        capture.prepare(shared, &settings, clock_now, stopping, &mut persistence);

        let stopping = stopping || shared.stop.load(Ordering::Acquire);
        // After the sampler is parked it cannot produce again until commit completes.
        let sampler_done =
            drained || capture.drain_samples(shared, queues, clock_now, stopping, &mut persistence);
        let (consumed, empty) = capture.drain_events(
            shared,
            queues,
            clock_now,
            stopping,
            &mut persistence,
            &mut publication,
        );
        drained = ProducerDrain {
            sampler_done,
            etw_done: stopping && capture.etw_stopped(),
            events_empty: empty,
        }
        .complete();
        publication.snapshot_connections(shared);

        let frame_end = Instant::now();
        let now = now_ms();
        if !persistence.final_submitted() {
            let flags = capture.poll_health(shared, &settings, now, drained, &mut persistence);
            publication.mark_quality(flags);
            if drained || publication.due(frame_end, &settings) {
                let frame = capture.agg.batch(0);
                let from = publication.publish(shared, &settings, &capture, &frame, frame_end, now);
                persistence.accumulate(frame, from);
                capture.agg.evict_before(i64::MAX);
            }
        }
        if persistence.commit(
            shared,
            now,
            &capture.hours,
            capture.cutoff(now),
            &capture.interfaces,
            stopping,
            drained,
        ) {
            publication.stopped(shared);
            return persistence.into_seed();
        }
        if consumed == 0 {
            std::thread::park_timeout(Duration::from_millis(5));
        }
    }
}
