//! Live frame timing, connection counts and fan-out are local to one capture run.
//! Slow or failed ring publication must not prevent the frame from reaching storage.
use super::{Shared, capture::Capture};
use crate::{live, proxy, win::now_ms};
use netfacet_core::{
    ring::AppNetworkAmount,
    rules::{RuleSet, excludes_from_app_net},
    store::{UsageBatch, UsageRow},
};
use netfacet_protocol::*;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, atomic::Ordering},
    time::{Duration, Instant},
};

pub(crate) struct SubscriptionStart {
    pub accepted: LiveAccepted,
    pub subscriber: Arc<Mutex<live::Subscription>>,
    pub rules: RuleSet,
    pub snapshot: Vec<(Arc<LiveSample>, Arc<[AppNetworkAmount]>)>,
}

impl Shared {
    pub(crate) fn subscribe_live(
        &self,
        owner: u64,
        query: &LiveSubscribe,
    ) -> Result<SubscriptionStart, ApiError> {
        // The restore writer replaces the epoch, ring and rules under the exclusive gate.
        // Hold the matching read guard through subscriber registration, never through pipe I/O.
        let _gate = self.maintenance.read();
        self.validate_networks(&query.traffic)?;
        let epoch = self.epoch();
        let sample_interval_ms = self.settings.read().unwrap().collection.sample_interval_ms;
        let rules = self.rules.read().unwrap();
        let id = self.next_subscription.fetch_add(1, Ordering::Relaxed);
        let ring = self.ring.lock().unwrap();
        let now = now_ms();
        let snapshot =
            ring.snapshot_detailed_between(now - i64::from(query.window_seconds) * 1000, now);
        let next_seq = ring.latest().map_or(1, |s| s.seq + 1);
        let mut sub = live::Subscription::new(id, query.clone(), rules.revision(), epoch.clone());
        sub.after_bootstrap(next_seq);
        let subscriber = Arc::new(Mutex::new(sub));
        self.subscribers
            .lock()
            .unwrap()
            .insert(owner, subscriber.clone());
        let accepted = LiveAccepted {
            subscription_id: id,
            stream_epoch: epoch,
            next_seq,
            sample_interval_ms,
            retained_from_ms: ring.retained_from_ms().unwrap_or(now),
            rule_revision: rules.revision(),
        };
        drop(ring);
        Ok(SubscriptionStart {
            accepted,
            subscriber,
            rules: rules.clone(),
            snapshot,
        })
    }
}

pub(super) struct Publication {
    seq: u64,
    frame_start: i64,
    last_frame: Instant,
    last_connection_snapshot: Instant,
    interval_flags: u32,
    activity: HashMap<Id, i64>,
    udp_flows: HashMap<(ProcessKey, proxy::Socket, proxy::Socket), i64>,
    udp_overflow: bool,
}

impl Publication {
    pub(super) fn new(shared: &Shared, frame_start: i64) -> Self {
        // A failed or cancelled restore resumes the current stream. Only a completed
        // replacement installs a fresh ring and invalidates the old subscribers.
        let seq = shared
            .ring
            .lock()
            .unwrap()
            .latest()
            .map_or(0, |sample| sample.seq);
        Self {
            seq,
            frame_start,
            last_frame: Instant::now(),
            last_connection_snapshot: Instant::now() - Duration::from_secs(1),
            interval_flags: 0,
            activity: HashMap::new(),
            udp_flows: HashMap::new(),
            udp_overflow: false,
        }
    }

    pub(super) fn observe(
        &mut self,
        packet: &proxy::Packet,
        key: Option<ProcessKey>,
        app: Option<Id>,
        at: i64,
    ) {
        if packet.transport == proxy::Transport::Udp {
            if let Some(key) = key {
                let flow = (key, packet.local, packet.remote);
                if self.udp_flows.len() < 65_536 || self.udp_flows.contains_key(&flow) {
                    self.udp_flows.insert(flow, at);
                } else {
                    self.udp_overflow = true;
                }
            }
        }
        if let Some(app) = app {
            self.activity.insert(app, at);
        }
    }

    pub(super) fn snapshot_connections(&mut self, shared: &Shared) {
        if self.last_connection_snapshot.elapsed() >= Duration::from_secs(1) {
            let snapshot = Arc::new(shared.connection_tracker.lock().unwrap().snapshot());
            let previous = shared
                .data
                .write()
                .unwrap()
                .connection_snapshot
                .replace(snapshot);
            drop(previous);
            self.last_connection_snapshot = Instant::now();
        }
    }

    fn publish_counts(
        &mut self,
        shared: &Shared,
        capture: &Capture,
        details: &UsageBatch,
        now: i64,
    ) {
        let endpoints = &capture.endpoints;
        let agg = &capture.agg;
        self.udp_flows
            .retain(|_, at| now.saturating_sub(*at) <= 30_000);
        if self.udp_flows.is_empty() {
            self.udp_overflow = false;
        }
        {
            let mut data = shared.data.write().unwrap();
            data.connections.clear();
            data.process_connections.clear();
            data.process_rates = details.process_usage.clone();
            for detail in &details.process_usage {
                if detail.bytes.total() > 0 {
                    data.process_last_active.insert(detail.key.process, now);
                }
            }
            data.process_last_active.retain(|_, at| now - *at < 5000);
            for endpoint in endpoints.endpoints.iter().filter(|e| {
                e.transport == proxy::Transport::Tcp && !e.listening && e.remote.is_some()
            }) {
                if let Some(app) = agg
                    .processes
                    .resolve(endpoint.process, now)
                    .and_then(|p| p.app_id)
                {
                    *data.connections.entry(app).or_default() += 1;
                    if let Some(key) = endpoint.process {
                        *data.process_connections.entry(key).or_default() += 1;
                    }
                }
            }
            for ((key, _, _), at) in &self.udp_flows {
                *data.process_connections.entry(*key).or_default() += 1;
                if let Some(app) = agg
                    .processes
                    .resolve(Some(*key), *at)
                    .and_then(|p| p.app_id)
                {
                    *data.connections.entry(app).or_default() += 1;
                }
            }
            data.connection_counts_at =
                (!self.udp_overflow && endpoints.at_ms > 0).then_some(endpoints.at_ms);
        }
    }

    pub(super) fn mark_quality(&mut self, flags: u32) {
        self.interval_flags |= flags;
    }

    pub(super) fn due(&self, frame_end: Instant, settings: &CollectionSettings) -> bool {
        frame_end.duration_since(self.last_frame)
            >= Duration::from_millis(settings.sample_interval_ms as u64)
    }

    pub(super) fn publish(
        &mut self,
        shared: &Shared,
        settings: &CollectionSettings,
        capture: &Capture,
        details: &UsageBatch,
        frame_end: Instant,
        now: i64,
    ) -> i64 {
        let elapsed = frame_end.duration_since(self.last_frame).as_millis() as u64;
        self.seq += 1;
        let dimensions = dimensions(&details.usage);
        let rules = shared.rules.read().unwrap().clone();
        self.publish_counts(shared, capture, details, now);
        let scope_rates = self.scope_rates(settings, capture, now, &dimensions, &rules);
        let mut per_app_rates = Vec::new();
        let mut per_network_rates = Vec::new();
        for d in &dimensions {
            if let Some(id) = d.app_id {
                per_app_rates.push(AppRate {
                    app_id: id,
                    scope: d.scope,
                    amount: d.amount,
                    rate: None,
                });
            }
            per_network_rates.push(NetworkRate {
                adapter_id: d.adapter_id,
                profile_id: d.profile_id,
                scope: d.scope,
                amount: d.amount,
                rate: None,
            });
        }
        let sample = LiveSample {
            seq: self.seq,
            start_ms: self.frame_start,
            ts_ms: now,
            elapsed_ms: elapsed,
            scope_rates,
            per_app_rates,
            per_network_rates,
        };
        let published = {
            let mut ring = shared.ring.lock().unwrap();
            if let Err(e) = ring.set_interval(settings.sample_interval_ms) {
                shared.component("ring", ComponentState::Failed, Some(e.to_string()));
            }
            let monotonic_ms = frame_end.duration_since(shared.started).as_millis() as u64;
            match ring.push_detailed(sample, monotonic_ms, dimensions.clone()) {
                Ok(gaps) => ring.latest().map(|sample| (sample, gaps)),
                Err(e) => {
                    shared.component("ring", ComponentState::Failed, Some(e.to_string()));
                    None
                }
            }
        };
        if let Some((sample, gaps)) = published {
            {
                let mut data = shared.data.write().unwrap();
                data.current = Some(sample.clone());
                data.last_active.extend(self.activity.drain());
            }
            let subscribers: Vec<_> = shared
                .subscribers
                .lock()
                .unwrap()
                .values()
                .cloned()
                .collect();
            for sub in subscribers {
                let dropped = sub
                    .lock()
                    .unwrap()
                    .publish(&sample, &dimensions, &gaps, &rules);
                shared.ipc_dropped.fetch_add(dropped, Ordering::Relaxed);
            }
        }

        self.interval_flags = 0;
        self.last_frame = frame_end;
        std::mem::replace(&mut self.frame_start, now)
    }

    fn scope_rates(
        &self,
        settings: &CollectionSettings,
        capture: &Capture,
        now: i64,
        dimensions: &[AppNetworkAmount],
        rules: &RuleSet,
    ) -> Vec<ScopeRate> {
        let mut scope_rates = Vec::new();
        for scope in [
            Scope::App,
            Scope::Physical,
            Scope::Proxy,
            Scope::Lan,
            Scope::Virtual,
            Scope::Unattributed,
        ] {
            let interface = matches!(scope, Scope::Physical | Scope::Virtual);
            let enabled = if interface {
                settings.interfaces_enabled
            } else {
                settings.etw_enabled
            };
            let running = if interface {
                capture.interfaces_ready(now)
            } else {
                capture.etw_ready()
            };
            let mut amount = Amount {
                bytes: Bytes::default(),
                availability: if !enabled {
                    Availability::Disabled
                } else if !running {
                    Availability::NoData
                } else {
                    Availability::Complete
                },
                quality_flags: if interface { 0 } else { self.interval_flags },
            };
            for d in dimensions.iter().filter(|d| d.scope == scope) {
                if scope == Scope::App
                    && d.app_id
                        .is_some_and(|id| excludes_from_app_net(rules.flags(id)))
                {
                    continue;
                }
                amount.bytes.rx += d.amount.bytes.rx;
                amount.bytes.tx += d.amount.bytes.tx;
                amount.quality_flags |= d.amount.quality_flags;
            }
            if amount.quality_flags != 0 && running {
                amount.availability = Availability::Partial;
            }
            scope_rates.push(ScopeRate {
                scope,
                amount,
                rate: None,
            });
        }

        scope_rates
    }

    pub(super) fn stopped(&self, shared: &Shared) {
        for sub in shared.subscribers.lock().unwrap().values() {
            sub.lock().unwrap().event(LiveEvent::Gap {
                first_missing_seq: self.seq + 1,
                last_missing_seq: self.seq + 1,
                reason: GapReason::CollectorStopped,
            });
        }
    }
}

fn dimensions(rows: &[UsageRow]) -> Vec<AppNetworkAmount> {
    let mut dimensions = Vec::<AppNetworkAmount>::new();
    for r in rows {
        let amount = Amount {
            bytes: r.bytes,
            availability: Availability::Complete,
            quality_flags: r.quality_flags,
        };
        if let Some(d) = dimensions.iter_mut().find(|d| {
            d.scope == r.key.scope
                && d.app_id == r.key.app_id
                && d.adapter_id == r.key.adapter_id
                && d.profile_id == r.key.profile_id
        }) {
            d.amount.bytes.rx += amount.bytes.rx;
            d.amount.bytes.tx += amount.bytes.tx;
            d.amount.quality_flags |= amount.quality_flags;
        } else {
            dimensions.push(AppNetworkAmount {
                scope: r.key.scope,
                app_id: r.key.app_id,
                adapter_id: r.key.adapter_id,
                profile_id: r.key.profile_id,
                amount,
            });
        }
    }

    dimensions
}
