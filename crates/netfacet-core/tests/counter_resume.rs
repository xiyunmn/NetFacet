use netfacet_core::{
    aggregate::{Aggregator, CounterSample},
    history::{OffsetSegment, generate_hours},
};
use netfacet_protocol::{AdapterClass, Bytes, Scope, TimeRange};

fn counter(ts_ms: i64, rx: u64) -> CounterSample {
    CounterSample {
        ts_ms,
        adapter_id: 1,
        profile_id: Some(2),
        luid: 3,
        class: AdapterClass::Physical,
        octets: Bytes { rx, tx: 0 },
        discontinuous: false,
        boundary_uncertain: false,
    }
}

#[test]
fn resuming_interface_capture_excludes_disabled_period() {
    let hours = generate_hours(&[OffsetSegment {
        range: TimeRange { start_ms: 0, end_ms: 7_200_000 },
        utc_offset_minutes: 0,
    }]).unwrap();
    let mut aggregator = Aggregator::default();
    assert!(aggregator.counter(counter(1_000, 100), &hours[0]).is_none());
    aggregator.counter(counter(2_000, 150), &hours[0]).unwrap();

    aggregator.reset_counters();
    // Traffic accumulated while disabled must not be charged to the next hour.
    assert!(aggregator.counter(counter(3_601_000, 1_000), &hours[1]).is_none());
    let coverage = aggregator.counter(counter(3_602_000, 1_010), &hours[1]).unwrap();
    assert_eq!(coverage.range.start_ms, 3_601_000);
    assert_eq!(coverage.range.end_ms, 3_602_000);
    let rows: Vec<_> = aggregator.usage().collect();
    assert_eq!(rows.iter().map(|row| row.bytes.rx).sum::<u64>(), 60);
    assert!(rows.iter().all(|row| row.key.scope == Scope::Physical));
    assert_eq!(rows.iter().find(|row| row.key.hour_ms == 0).unwrap().bytes.rx, 50);
    assert_eq!(rows.iter().find(|row| row.key.hour_ms == 3_600_000).unwrap().bytes.rx, 10);
}
