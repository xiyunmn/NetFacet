use std::{collections::VecDeque, mem::size_of, sync::Arc};

use netfacet_protocol::*;

use crate::{Result, invalid};

pub const DEFAULT_RING_BUDGET: usize = 128 * 1024 * 1024;

/// Sparse joint dimensions are retained internally; the frozen wire sample has separate
/// app and network projections and cannot reconstruct their intersection on its own.
#[derive(Debug, Clone)]
pub struct AppNetworkAmount {
    pub app_id: Option<Id>,
    pub adapter_id: Option<Id>,
    pub profile_id: Option<Id>,
    pub scope: Scope,
    pub amount: Amount,
}

struct Point {
    sample: Arc<LiveSample>,
    monotonic_ms: u64,
    interval_ms: u32,
    bytes: usize,
    dimensions: Arc<[AppNetworkAmount]>,
}

pub struct LiveRing {
    points: VecDeque<Point>,
    interval_ms: u32,
    budget: usize,
    bytes: usize,
    evictions: u64,
}

impl LiveRing {
    pub fn new(sample_interval_ms: u32) -> Result<Self> {
        Self::with_budget(sample_interval_ms, DEFAULT_RING_BUDGET)
    }
    pub fn with_budget(sample_interval_ms: u32, budget: usize) -> Result<Self> {
        validate_interval(sample_interval_ms)?;
        Ok(Self {
            points: VecDeque::new(),
            interval_ms: sample_interval_ms,
            budget,
            bytes: 0,
            evictions: 0,
        })
    }
    pub fn set_interval(&mut self, interval_ms: u32) -> Result<()> {
        validate_interval(interval_ms)?;
        self.interval_ms = interval_ms;
        Ok(())
    }
    pub fn nominal_capacity(&self) -> usize {
        3_600_000usize.div_ceil(self.interval_ms as usize)
    }
    pub fn transition_capacity(&self) -> usize {
        let min = self
            .points
            .iter()
            .map(|p| p.interval_ms)
            .min()
            .unwrap_or(self.interval_ms)
            .min(self.interval_ms);
        3_600_000usize.div_ceil(min as usize)
    }
    pub fn len(&self) -> usize {
        self.points.len()
    }
    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }
    pub fn bytes(&self) -> usize {
        self.bytes + (self.points.capacity() - self.points.len()) * size_of::<Point>()
    }
    pub fn evictions(&self) -> u64 {
        self.evictions
    }
    pub fn retained_from_ms(&self) -> Option<i64> {
        self.points.front().map(|p| p.sample.start_ms)
    }
    pub fn samples(&self) -> Vec<Arc<LiveSample>> {
        self.points.iter().map(|p| p.sample.clone()).collect()
    }
    pub fn latest(&self) -> Option<Arc<LiveSample>> {
        self.points.back().map(|p| p.sample.clone())
    }
    /// Clone shared references while locked, then project and send the data outside the lock.
    pub fn snapshot_detailed(&self) -> Vec<(Arc<LiveSample>, Arc<[AppNetworkAmount]>)> {
        self.snapshot_detailed_between(i64::MIN, i64::MAX)
    }
    pub fn snapshot_detailed_between(
        &self,
        start_ms: i64,
        end_ms: i64,
    ) -> Vec<(Arc<LiveSample>, Arc<[AppNetworkAmount]>)> {
        let window = start_ms..=end_ms;
        self.points
            .iter()
            .filter(|p| window.contains(&p.sample.ts_ms))
            .map(|p| (p.sample.clone(), p.dimensions.clone()))
            .collect()
    }
    pub fn dimensions(&self, seq: u64) -> Option<&[AppNetworkAmount]> {
        self.points
            .iter()
            .find(|p| p.sample.seq == seq)
            .map(|p| p.dimensions.as_ref())
    }
    pub fn estimated_bytes(sample: &LiveSample) -> usize {
        size_of::<Point>()
            + size_of::<LiveSample>()
            + 4 * size_of::<usize>() // Reference counts for sample and dimensions allocations.
            + sample.scope_rates.capacity() * size_of::<ScopeRate>()
            + sample.per_app_rates.capacity() * size_of::<AppRate>()
            + sample.per_network_rates.capacity() * size_of::<NetworkRate>()
    }
    /// monotonic_ms and elapsed_ms come from the same monotonic clock, never UTC subtraction.
    pub fn push(&mut self, sample: LiveSample, monotonic_ms: u64) -> Result<Vec<LiveEvent>> {
        self.push_detailed(sample,monotonic_ms,Vec::new())
    }
    pub fn push_detailed(&mut self, mut sample: LiveSample, monotonic_ms: u64, dimensions: Vec<AppNetworkAmount>) -> Result<Vec<LiveEvent>> {
        if let Some(last) = self.points.back() {
            if sample.seq <= last.sample.seq || monotonic_ms < last.monotonic_ms {
                return Err(invalid("non-monotonic sequence or elapsed clock"));
            }
        }
        let mut gaps = Vec::new();
        let reason = if let Some(last) = self.points.back() {
            let mono = monotonic_ms - last.monotonic_ms;
            let utc = i128::from(sample.ts_ms) - i128::from(last.sample.ts_ms);
            if (utc - i128::from(mono)).abs() > i128::from(self.interval_ms) {
                Some(GapReason::ClockChanged)
            } else if sample.elapsed_ms > u64::from(self.interval_ms) * 3
                || mono > u64::from(self.interval_ms) * 3
            {
                Some(GapReason::Sleep)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(reason) = reason {
            gaps.push(LiveEvent::Gap {
                first_missing_seq: sample.seq,
                last_missing_seq: sample.seq,
                reason,
            });
        }
        let continuous = reason.is_none();
        for row in &mut sample.scope_rates {
            row.rate = rate(row.amount, sample.elapsed_ms, continuous);
        }
        for row in &mut sample.per_app_rates {
            row.rate = rate(row.amount, sample.elapsed_ms, continuous);
        }
        for row in &mut sample.per_network_rates {
            row.rate = rate(row.amount, sample.elapsed_ms, continuous);
        }
        // UTC or elapsed aging can expire a point; elapsed prevents time rollback retaining it forever.
        while self.points.front().is_some_and(|p| {
            monotonic_ms.saturating_sub(p.monotonic_ms) >= 3_600_000
                || sample.ts_ms.saturating_sub(p.sample.ts_ms) >= 3_600_000
        }) {
            self.pop();
        }
        let dimensions: Arc<[AppNetworkAmount]> = dimensions.into();
        let bytes = Self::estimated_bytes(&sample)
            + dimensions.len() * size_of::<AppNetworkAmount>();
        self.points.push_back(Point {
            sample: Arc::new(sample),
            monotonic_ms,
            interval_ms: self.interval_ms,
            bytes,
            dimensions,
        });
        self.bytes += bytes;
        let mut evicted = None;
        if self.bytes() > self.budget {
            self.points.shrink_to_fit();
        }
        while self.bytes() > self.budget {
            if let Some(p) = self.points.front() {
                let seq = p.sample.seq;
                evicted = Some(evicted.map_or((seq, seq), |(first, _)| (first, seq)));
            }
            self.pop();
            self.points.shrink_to_fit();
            self.evictions += 1;
        }
        if let Some((first, last)) = evicted {
            gaps.push(LiveEvent::Gap {
                first_missing_seq: first,
                last_missing_seq: last,
                reason: GapReason::MemoryLimit,
            });
        }
        Ok(gaps)
    }
    fn pop(&mut self) {
        if let Some(p) = self.points.pop_front() {
            self.bytes -= p.bytes;
        }
    }
}

fn validate_interval(interval: u32) -> Result<()> {
    if [250, 500, 1000, 2000].contains(&interval) {
        Ok(())
    } else {
        Err(invalid("unsupported sample interval"))
    }
}
fn rate(amount: Amount, elapsed: u64, continuous: bool) -> Option<Rates> {
    if !continuous
        || elapsed == 0
        || !matches!(
            amount.availability,
            Availability::Complete | Availability::Partial
        )
    {
        return None;
    }
    Some(Rates {
        rx_bytes_per_sec: amount.bytes.rx as f64 * 1000.0 / elapsed as f64,
        tx_bytes_per_sec: amount.bytes.tx as f64 * 1000.0 / elapsed as f64,
    })
}
