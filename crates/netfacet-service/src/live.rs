use netfacet_core::{
    ring::AppNetworkAmount,
    rules::{RuleSet, excludes_from_app_net},
};
use netfacet_protocol::*;
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
};

pub fn selected(filter: &TrafficFilter, dimension: &AppNetworkAmount) -> bool {
    if !filter.app_ids.is_empty()
        && !dimension
            .app_id
            .is_some_and(|id| filter.app_ids.contains(&id))
    {
        return false;
    }
    match &filter.networks {
        NetworkSelection::AllEligible {} => true,
        NetworkSelection::Selected {
            ids,
            include_unknown,
        } => {
            dimension.adapter_id.is_some_and(|id| ids.contains(&id))
                || dimension.profile_id.is_some_and(|id| ids.contains(&id))
                || (*include_unknown
                    && dimension.adapter_id.is_none()
                    && dimension.profile_id.is_none())
        }
    }
}
fn projected(mut amount: Amount, direction: Direction) -> Amount {
    match direction {
        Direction::Download => amount.bytes.tx = 0,
        Direction::Upload => amount.bytes.rx = 0,
        Direction::Total => {}
    }
    amount
}
pub fn filter_sample(
    sample: &LiveSample,
    dimensions: &[AppNetworkAmount],
    query: &LiveSubscribe,
    rules: &RuleSet,
) -> LiveSample {
    let mut output = LiveSample {
        seq: sample.seq,
        start_ms: sample.start_ms,
        ts_ms: sample.ts_ms,
        elapsed_ms: sample.elapsed_ms,
        scope_rates: Vec::new(),
        per_app_rates: Vec::new(),
        per_network_rates: Vec::new(),
    };
    for scope in [query.traffic.scope]
        .into_iter()
        .chain(query.overlay_proxy.then_some(Scope::Proxy))
    {
        let mut total = sample
            .scope_rates
            .iter()
            .find(|r| r.scope == scope)
            .map(|r| r.amount)
            .unwrap_or(Amount {
                bytes: Bytes::default(),
                availability: Availability::NoData,
                quality_flags: 0,
            });
        total.bytes = Bytes::default();
        if !query.traffic.app_ids.is_empty()
            && query
                .traffic
                .app_ids
                .iter()
                .all(|id| rules.flags(*id).disable_app_capture)
        {
            total.availability = Availability::Disabled;
        }
        for d in dimensions
            .iter()
            .filter(|d| d.scope == scope && selected(&query.traffic, d))
        {
            if scope == Scope::App
                && query.traffic.app_ids.is_empty()
                && d.app_id
                    .is_some_and(|id| excludes_from_app_net(rules.flags(id)))
            {
                continue;
            }
            total.bytes.rx += d.amount.bytes.rx;
            total.bytes.tx += d.amount.bytes.tx;
            total.quality_flags |= d.amount.quality_flags;
            let mut amount = projected(d.amount, query.traffic.direction);
            amount.quality_flags |= total.quality_flags;
            if matches!(
                total.availability,
                Availability::Disabled | Availability::NoData
            ) {
                amount.availability = total.availability;
            } else if amount.quality_flags != 0 {
                amount.availability = Availability::Partial;
            }
            if query.include_per_app {
                if let Some(app_id) = d.app_id {
                    if let Some(row) = output
                        .per_app_rates
                        .iter_mut()
                        .find(|r| r.app_id == app_id && r.scope == scope)
                    {
                        row.amount.bytes.rx += amount.bytes.rx;
                        row.amount.bytes.tx += amount.bytes.tx;
                    } else {
                        output.per_app_rates.push(AppRate {
                            app_id,
                            scope,
                            amount,
                            rate: None,
                        });
                    }
                }
            }
            if query.include_per_network {
                if let Some(row) = output.per_network_rates.iter_mut().find(|r| {
                    r.scope == scope && r.adapter_id == d.adapter_id && r.profile_id == d.profile_id
                }) {
                    row.amount.bytes.rx += amount.bytes.rx;
                    row.amount.bytes.tx += amount.bytes.tx;
                } else {
                    output.per_network_rates.push(NetworkRate {
                        adapter_id: d.adapter_id,
                        profile_id: d.profile_id,
                        scope,
                        amount,
                        rate: None,
                    });
                }
            }
        }
        let amount = projected(total, query.traffic.direction);
        output.scope_rates.push(ScopeRate {
            scope,
            amount,
            rate: sample
                .scope_rates
                .iter()
                .find(|r| r.scope == scope)
                .and_then(|r| r.rate)
                .and_then(|_| rates(amount, sample.elapsed_ms)),
        });
    }
    for r in &mut output.per_app_rates {
        r.rate = sample
            .scope_rates
            .iter()
            .find(|s| s.scope == r.scope)
            .and_then(|s| s.rate)
            .and_then(|_| rates(r.amount, sample.elapsed_ms));
    }
    for r in &mut output.per_network_rates {
        r.rate = sample
            .scope_rates
            .iter()
            .find(|s| s.scope == r.scope)
            .and_then(|s| s.rate)
            .and_then(|_| rates(r.amount, sample.elapsed_ms));
    }
    output
}
fn rates(a: Amount, elapsed: u64) -> Option<Rates> {
    (elapsed > 0
        && matches!(
            a.availability,
            Availability::Complete | Availability::Partial
        ))
    .then(|| Rates {
        rx_bytes_per_sec: a.bytes.rx as f64 * 1000.0 / elapsed as f64,
        tx_bytes_per_sec: a.bytes.tx as f64 * 1000.0 / elapsed as f64,
    })
}
pub struct Subscription {
    pub id: u64,
    pub query: LiveSubscribe,
    pub revision: Revision,
    pub epoch: String,
    pub active: bool,
    next_seq: u64,
    queue: VecDeque<(u64, Vec<u8>)>,
    bytes: usize,
}
pub type Subscribers = Mutex<HashMap<u64, Arc<Mutex<Subscription>>>>;
impl Subscription {
    pub fn new(id: u64, query: LiveSubscribe, revision: Revision, epoch: String) -> Self {
        Self {
            id,
            query,
            revision,
            epoch,
            active: true,
            next_seq: 1,
            queue: VecDeque::with_capacity(8),
            bytes: 0,
        }
    }
    /// Set under the ring lock before publishing this subscription. Bootstrap owns earlier frames.
    pub fn after_bootstrap(&mut self, next_seq: u64) {
        self.next_seq = next_seq;
    }
    fn message(&self, event: LiveEvent) -> ServerMessage {
        ServerMessage::Live {
            protocol_version: PROTOCOL_VERSION,
            subscription_id: self.id,
            stream_epoch: self.epoch.clone(),
            event,
        }
    }
    pub fn publish(
        &mut self,
        sample: &LiveSample,
        dimensions: &[AppNetworkAmount],
        gaps: &[LiveEvent],
        rules: &RuleSet,
    ) -> u64 {
        if !self.active || sample.seq < self.next_seq {
            return 0;
        }
        for gap in gaps {
            self.event(gap.clone());
        }
        self.push(filter_sample(sample, dimensions, &self.query, rules))
    }
    pub fn push(&mut self, sample: LiveSample) -> u64 {
        if !self.active || sample.seq < self.next_seq {
            return 0;
        }
        let sequence = sample.seq;
        self.next_seq = sequence.saturating_add(1);
        let Ok(frame) = crate::framing::encode(&self.message(LiveEvent::Frame { sample })) else {
            return self.gap(sequence);
        };
        if self.queue.len() >= 8 || self.bytes + frame.len() > 8 * 1024 * 1024 {
            return self.gap(sequence);
        }
        self.bytes += frame.len();
        self.queue.push_back((sequence, frame));
        0
    }
    fn gap(&mut self, last: u64) -> u64 {
        let mut queued_sequences = self
            .queue
            .iter()
            .filter_map(|(seq, _)| (*seq != 0).then_some(*seq));
        let queued_first = queued_sequences.next();
        let first = queued_first.unwrap_or(last);
        let dropped = 1 + u64::from(queued_first.is_some()) + queued_sequences.count() as u64;
        self.queue.clear();
        self.bytes = 0;
        self.active = false;
        let frame = crate::framing::encode(&self.message(LiveEvent::Gap {
            first_missing_seq: first,
            last_missing_seq: last,
            reason: GapReason::SlowClient,
        }))
        .expect("small gap frame");
        self.bytes = frame.len();
        self.queue.push_back((0, frame));
        dropped
    }
    pub fn invalidate(&mut self, revision: Revision) {
        self.queue.clear();
        self.bytes = 0;
        self.active = false;
        let frame = crate::framing::encode(&self.message(LiveEvent::Invalidated {
            rule_revision: revision,
        }))
        .expect("small invalidation frame");
        self.bytes = frame.len();
        self.queue.push_back((0, frame));
    }
    pub fn event(&mut self, event: LiveEvent) {
        if let Ok(frame) = crate::framing::encode(&self.message(event)) {
            if self.queue.len() < 8 && self.bytes + frame.len() <= 8 * 1024 * 1024 {
                self.bytes += frame.len();
                self.queue.push_back((0, frame));
            }
        }
    }
    pub fn pop(&mut self) -> Option<Vec<u8>> {
        let (_, bytes) = self.queue.pop_front()?;
        self.bytes -= bytes.len();
        Some(bytes)
    }
}
