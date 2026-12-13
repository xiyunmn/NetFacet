use super::{Coverage, CoverageSource, CoverageState, Ordering, TimeRange, etw, quality_flags};

pub(super) struct Counters {
    loss: u64,
    decode: u64,
    events: u64,
}

impl Counters {
    pub(super) fn read(os: &etw::OsMetrics, metrics: &etw::Metrics) -> Self {
        Self {
            loss: os.events_lost
                + os.realtime_buffers_lost
                + os.log_buffers_lost
                + metrics.queue_dropped.load(Ordering::Relaxed),
            decode: metrics.decode_errors.load(Ordering::Relaxed),
            events: metrics.events.load(Ordering::Relaxed),
        }
    }

    pub(super) fn advance(&mut self, next: Self) -> (u64, u32) {
        let mut flags = 0;
        if next.loss > self.loss {
            flags |= quality_flags::ETW_LOSS;
        }
        if next.decode > self.decode {
            flags |= quality_flags::DECODE_LOSS;
        }
        let events = next.events - self.events;
        *self = next;
        (events, flags)
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Offline,
    Running,
    Draining { until: i64, healthy: bool },
    Interrupted,
}

pub(super) struct EtwHealth {
    phase: Phase,
    at: i64,
    first: bool,
}

impl EtwHealth {
    pub(super) fn new(at: i64) -> Self {
        Self {
            phase: Phase::Offline,
            at,
            first: true,
        }
    }

    pub(super) fn ready(&self) -> bool {
        matches!(
            self.phase,
            Phase::Running | Phase::Draining { healthy: true, .. }
        )
    }

    pub(super) fn set_running(&mut self, running: bool) {
        self.phase = if running {
            Phase::Running
        } else {
            Phase::Offline
        };
    }

    pub(super) fn stop(&mut self, until: i64, success: bool) {
        self.phase = Phase::Draining {
            until,
            healthy: success && self.ready(),
        };
    }

    pub(super) fn tail_due(&self) -> bool {
        matches!(self.phase, Phase::Draining { until, .. } if self.at < until)
    }

    pub(super) fn cancel_drain(&mut self) {
        if matches!(self.phase, Phase::Draining { .. }) {
            self.phase = Phase::Interrupted;
        }
    }

    pub(super) fn started(&mut self, at: i64, success: bool) -> Option<Coverage> {
        // Close the interruption before a successful start can make it look healthy.
        let gap = if matches!(self.phase, Phase::Interrupted) {
            self.interval(at, true, 0)
        } else {
            None
        };
        self.set_running(success);
        gap
    }

    pub(super) fn interval(&mut self, now: i64, enabled: bool, mut flags: u32) -> Option<Coverage> {
        let end_ms = match self.phase {
            Phase::Draining { until, .. } => until,
            _ => now,
        };
        if end_ms <= self.at {
            return None;
        }
        let state = if !enabled {
            CoverageState::Disabled
        } else if !self.ready() {
            flags |= quality_flags::SOURCE_GAP;
            CoverageState::Failed
        } else if flags != 0 {
            CoverageState::Partial
        } else {
            CoverageState::Complete
        };
        let start_ms = self.at;
        let continue_previous = !self.first;
        self.at = end_ms;
        self.first = false;
        Some(Coverage {
            source: CoverageSource::Etw,
            adapter_id: None,
            range: TimeRange { start_ms, end_ms },
            state,
            quality_flags: flags,
            continue_previous,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stopped() -> EtwHealth {
        let mut health = EtwHealth::new(100);
        assert!(health.started(100, true).is_none());
        health.stop(150, true);
        assert!(health.tail_due());
        let tail = health.interval(170, true, 0).unwrap();
        assert_eq!((tail.range.start_ms, tail.range.end_ms), (100, 150));
        assert_eq!(tail.state, CoverageState::Complete);
        assert!(!tail.continue_previous);
        assert!(health.ready());
        assert!(!health.tail_due());
        assert!(health.interval(180, true, 0).is_none());
        health
    }

    fn assert_gap(row: Coverage, start: i64, end: i64) {
        assert_eq!((row.range.start_ms, row.range.end_ms), (start, end));
        assert_eq!(row.state, CoverageState::Failed);
        assert_eq!(row.quality_flags, quality_flags::SOURCE_GAP);
    }

    #[test]
    fn failed_restart_cannot_inherit_tail_health() {
        let mut health = stopped();
        health.cancel_drain();
        assert_gap(health.started(200, false).unwrap(), 150, 200);
        assert!(!health.ready());
        assert_gap(health.interval(300, true, 0).unwrap(), 200, 300);
    }

    #[test]
    fn successful_restart_between_polls_preserves_gap() {
        let mut health = stopped();
        health.cancel_drain();
        assert_gap(health.started(200, true).unwrap(), 150, 200);
        assert!(health.ready());
        let next = health.interval(250, true, 0).unwrap();
        assert_eq!((next.range.start_ms, next.range.end_ms), (200, 250));
        assert_eq!(next.state, CoverageState::Complete);
    }

    #[test]
    fn cancellation_while_tcp_is_draining_has_no_healthy_session() {
        let mut health = stopped();
        health.cancel_drain();
        assert!(!health.ready());
        assert_gap(health.interval(200, true, 0).unwrap(), 150, 200);
        health.cancel_drain();
        assert_gap(health.started(220, true).unwrap(), 200, 220);
    }

    #[test]
    fn new_run_counts_only_increments_of_shared_metrics() {
        let mut os = etw::OsMetrics {
            events_lost: 3,
            realtime_buffers_lost: 4,
            log_buffers_lost: 5,
            ..Default::default()
        };
        let metrics = etw::Metrics::default();
        metrics.queue_dropped.store(6, Ordering::Relaxed);
        metrics.decode_errors.store(7, Ordering::Relaxed);
        metrics.events.store(800, Ordering::Relaxed);
        let mut baseline = Counters::read(&os, &metrics);
        assert_eq!(baseline.loss, 18);
        assert_eq!(baseline.advance(Counters::read(&os, &metrics)), (0, 0));
        metrics.events.fetch_add(12, Ordering::Relaxed);
        os.realtime_buffers_lost += 1;
        assert_eq!(
            baseline.advance(Counters::read(&os, &metrics)),
            (12, quality_flags::ETW_LOSS)
        );
        metrics.decode_errors.fetch_add(1, Ordering::Relaxed);
        assert_eq!(
            baseline.advance(Counters::read(&os, &metrics)),
            (0, quality_flags::DECODE_LOSS)
        );
        assert_eq!(baseline.advance(Counters::read(&os, &metrics)), (0, 0));
    }
}
