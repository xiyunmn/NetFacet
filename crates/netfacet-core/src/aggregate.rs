use std::{
    collections::{HashMap, hash_map::RandomState},
    hash::BuildHasher,
};

use netfacet_protocol::*;

use crate::detail::{ProcessUsageKey, ProcessUsageRow};
use crate::{
    history::HistoryHour,
    identity::ProcessIndex,
    rules::{RuleSet, excludes_from_app_net},
    store::*,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalLeg {
    Remote,
    ConfirmedApplication,
    ProxyServer,
    Unresolved,
    OtherLoopback,
}

/// Already-decoded Windows evidence. No endpoint heuristics or PID-only guesses live in core.
#[derive(Debug, Clone)]
pub struct TrafficEvent {
    pub ts_ms: TimestampMs,
    pub process: Option<ProcessKey>,
    pub adapter_id: Option<Id>,
    pub profile_id: Option<Id>,
    pub bytes: Bytes,
    pub local_leg: LocalLeg,
    pub on_link: bool,
    pub host: Option<(String, String, NameEvidence)>,
}

#[derive(Debug, Clone)]
pub struct CounterSample {
    pub ts_ms: TimestampMs,
    pub adapter_id: Id,
    pub profile_id: Option<Id>,
    pub luid: u64,
    pub class: AdapterClass,
    pub octets: Bytes,
    pub discontinuous: bool,
    /// Set by the boundary sampler if a profile/hour transition was not sampled exactly.
    pub boundary_uncertain: bool,
}

#[derive(Default)]
pub struct Aggregator {
    usage: HashMap<UsageKey, UsageRow>,
    hosts: Vec<HostUsage>,
    host_index: HashMap<u64, Vec<usize>>,
    host_hasher: RandomState,
    process_usage: HashMap<ProcessUsageKey, ProcessUsageRow>,
    counters: HashMap<Id, CounterSample>,
    pub processes: ProcessIndex,
}

impl Aggregator {
    /// Seed the active hours with durable absolute values before accepting events after restart.
    pub fn new(initial: Vec<UsageRow>) -> Self {
        Self {
            usage: initial.into_iter().map(|r| (r.key.clone(), r)).collect(),
            ..Self::default()
        }
    }
    pub fn seed_hosts(&mut self, hosts: Vec<HostUsage>) {
        self.hosts = hosts;
        self.rebuild_host_index();
    }
    pub fn seed_process_usage(&mut self, rows: Vec<ProcessUsageRow>) {
        self.process_usage = rows.into_iter().map(|r| (r.key.clone(), r)).collect();
    }
    pub fn process_usage(&self) -> impl Iterator<Item = &ProcessUsageRow> {
        self.process_usage.values()
    }
    pub fn usage(&self) -> impl Iterator<Item = &UsageRow> {
        self.usage.values()
    }
    pub fn batch(&self, sequence: u64) -> UsageBatch {
        UsageBatch {
            sequence,
            usage: self.usage.values().cloned().collect(),
            hosts: self.hosts.clone(),
            process_usage: self.process_usage.values().cloned().collect(),
            ..UsageBatch::default()
        }
    }
    pub fn evict_before(&mut self, hour_ms: i64) {
        self.usage.retain(|k, _| k.hour_ms >= hour_ms);
        self.hosts.retain(|h| h.hour_ms >= hour_ms);
        self.rebuild_host_index();
        self.process_usage.retain(|k, _| k.usage.hour_ms >= hour_ms);
    }
    /// Discard interface baselines at capture lifecycle boundaries without erasing totals.
    /// The first sample after capture resumes establishes a new baseline only.
    pub fn reset_counters(&mut self) {
        self.counters.clear();
    }
    fn rebuild_host_index(&mut self) {
        self.host_index.clear();
        for (i, h) in self.hosts.iter().enumerate() {
            let hash = self.host_hasher.hash_one((
                h.hour_ms,
                h.scope,
                h.app_id,
                h.adapter_id,
                h.profile_id,
                h.host.as_str(),
                h.remote_ip.as_str(),
                h.evidence as u8,
            ));
            self.host_index.entry(hash).or_default().push(i);
        }
    }
    fn add(
        &mut self,
        hour: i64,
        scope: Scope,
        app: Option<Id>,
        event: &TrafficEvent,
        reason: UnattributedReason,
    ) {
        let key = UsageKey {
            hour_ms: hour,
            source: DataSource::Captured,
            scope,
            app_id: app,
            adapter_id: event.adapter_id,
            profile_id: event.profile_id,
            reason,
        };
        let row = self.usage.entry(key.clone()).or_insert(UsageRow {
            key,
            bytes: Bytes::default(),
            quality_flags: 0,
        });
        row.bytes.rx += event.bytes.rx;
        row.bytes.tx += event.bytes.tx;
        // The event identity was validated against its lifetime by traffic(). Disabled
        // details never enter this map, even in anonymous LAN / proxy scopes.
        if let Some(process) = event.process.filter(|_| {
            reason != UnattributedReason::CaptureDisabled
                && self.processes.resolve(event.process, event.ts_ms).is_some()
        }) {
            let key = ProcessUsageKey {
                process,
                usage: row.key.clone(),
            };
            let detail = self
                .process_usage
                .entry(key.clone())
                .or_insert(ProcessUsageRow {
                    key,
                    bytes: Bytes::default(),
                    quality_flags: 0,
                });
            detail.bytes.rx += event.bytes.rx;
            detail.bytes.tx += event.bytes.tx;
        }
        if let Some((host, ip, evidence)) = &event.host {
            if reason == UnattributedReason::CaptureDisabled {
                return;
            }
            let hash = self.host_hasher.hash_one((
                hour,
                scope,
                app,
                event.adapter_id,
                event.profile_id,
                host.as_str(),
                ip.as_str(),
                *evidence as u8,
            ));
            // Only a new host fact allocates. Hash collisions are checked against the
            // full borrowed identity; existing flows do not scan every host per packet.
            let index = self.host_index.get(&hash).and_then(|indices| {
                indices.iter().copied().find(|i| {
                    let h = &self.hosts[*i];
                    h.hour_ms == hour
                        && h.scope == scope
                        && h.app_id == app
                        && h.adapter_id == event.adapter_id
                        && h.profile_id == event.profile_id
                        && h.host == *host
                        && h.remote_ip == *ip
                        && h.evidence == *evidence
                })
            });
            if let Some(index) = index {
                let h = &mut self.hosts[index];
                h.bytes.rx += event.bytes.rx;
                h.bytes.tx += event.bytes.tx;
                h.first_ms = h.first_ms.min(event.ts_ms);
                h.last_ms = h.last_ms.max(event.ts_ms);
            } else {
                self.host_index
                    .entry(hash)
                    .or_default()
                    .push(self.hosts.len());
                self.hosts.push(HostUsage {
                    hour_ms: hour,
                    app_id: app,
                    adapter_id: event.adapter_id,
                    profile_id: event.profile_id,
                    scope,
                    host: host.clone(),
                    remote_ip: ip.clone(),
                    evidence: *evidence,
                    bytes: event.bytes,
                    first_ms: event.ts_ms,
                    last_ms: event.ts_ms,
                    quality_flags: 0,
                });
            }
        }
    }
    pub fn traffic(&mut self, event: &TrafficEvent, hour: &HistoryHour, rules: &RuleSet) {
        assert!(
            hour.contains(event.ts_ms),
            "boundary must resolve event to its actual history hour"
        );
        if matches!(
            event.local_leg,
            LocalLeg::ProxyServer | LocalLeg::OtherLoopback
        ) {
            return;
        }
        let process = self.processes.resolve(event.process, event.ts_ms);
        let app = process.and_then(|p| p.app_id);
        let flags = app.map(|id| rules.flags(id)).unwrap_or_default();
        let disabled = flags.disable_app_capture;
        let mut anonymous;
        let event = if disabled {
            anonymous = event.clone();
            anonymous.host = None;
            anonymous.process = None;
            &anonymous
        } else {
            event
        };
        let proxy = flags.is_proxy_core && event.local_leg == LocalLeg::Remote;
        let reason = if disabled {
            Some(UnattributedReason::CaptureDisabled)
        } else if process.is_none() {
            Some(UnattributedReason::ProcessUnknown)
        } else if app.is_none() {
            Some(UnattributedReason::IdentityUnknown)
        } else if proxy {
            Some(UnattributedReason::ProxyEgressUnmapped)
        } else if event.local_leg == LocalLeg::Unresolved {
            Some(UnattributedReason::LocalEndpointUnresolved)
        } else {
            None
        };
        if proxy {
            self.add(
                hour.range.start_ms,
                Scope::Proxy,
                if disabled { None } else { app },
                event,
                UnattributedReason::None,
            );
        } else if reason.is_none() {
            self.add(
                hour.range.start_ms,
                Scope::App,
                app,
                event,
                UnattributedReason::None,
            );
        }
        if let Some(reason) = reason {
            self.add(
                hour.range.start_ms,
                Scope::Unattributed,
                None,
                event,
                reason,
            );
        }
        if event.on_link && event.local_leg == LocalLeg::Remote {
            self.add(
                hour.range.start_ms,
                Scope::Lan,
                if disabled { None } else { app },
                event,
                UnattributedReason::None,
            );
        }
    }
    pub fn counter(&mut self, sample: CounterSample, hour: &HistoryHour) -> Option<Coverage> {
        assert!(
            hour.contains(sample.ts_ms),
            "counter belongs to right endpoint hour"
        );
        let old = self.counters.insert(sample.adapter_id, sample.clone())?;
        let scope = match sample.class {
            AdapterClass::Physical => Scope::Physical,
            AdapterClass::Virtual => Scope::Virtual,
            _ => return None,
        };
        if old.ts_ms >= sample.ts_ms {
            return None;
        }
        let reset = sample.luid != old.luid
            || sample.class != old.class
            || sample.octets.rx < old.octets.rx
            || sample.octets.tx < old.octets.tx;
        let mut quality = 0;
        if reset {
            quality |= quality_flags::COUNTER_RESET;
        }
        if sample.discontinuous {
            quality |= quality_flags::SOURCE_GAP;
        }
        if sample.boundary_uncertain
            || old.profile_id != sample.profile_id
            || old.ts_ms < hour.range.start_ms
        {
            quality |= quality_flags::BOUNDARY_UNCERTAIN;
        }
        if !reset {
            let key = UsageKey {
                hour_ms: hour.range.start_ms,
                source: DataSource::Captured,
                scope,
                app_id: None,
                adapter_id: Some(sample.adapter_id),
                profile_id: sample.profile_id,
                reason: UnattributedReason::None,
            };
            let row = self.usage.entry(key.clone()).or_insert(UsageRow {
                key,
                bytes: Bytes::default(),
                quality_flags: 0,
            });
            row.bytes.rx += sample.octets.rx - old.octets.rx;
            row.bytes.tx += sample.octets.tx - old.octets.tx;
            row.quality_flags |= quality;
        }
        Some(Coverage {
            source: CoverageSource::Interface,
            adapter_id: Some(sample.adapter_id),
            range: TimeRange {
                start_ms: old.ts_ms,
                end_ms: sample.ts_ms,
            },
            state: if quality == 0 {
                CoverageState::Complete
            } else {
                CoverageState::Partial
            },
            quality_flags: quality,
            continue_previous: true,
        })
    }
    /// Loss counts are diagnostic event units, never fabricated byte counts.
    pub fn mark_etw_quality(
        &mut self,
        range: TimeRange,
        flags: u32,
        hours: &[HistoryHour],
    ) -> Coverage {
        for row in self
            .usage
            .values_mut()
            .filter(|r| !matches!(r.key.scope, Scope::Physical | Scope::Virtual))
        {
            if hours.iter().any(|h| {
                h.range.start_ms == row.key.hour_ms
                    && h.range.start_ms < range.end_ms
                    && h.range.end_ms > range.start_ms
            }) {
                row.quality_flags |= flags;
            }
        }
        for h in &mut self.hosts {
            if hours.iter().any(|hour| {
                hour.range.start_ms == h.hour_ms
                    && hour.range.start_ms < range.end_ms
                    && hour.range.end_ms > range.start_ms
            }) {
                h.quality_flags |= flags;
            }
        }
        for row in self.process_usage.values_mut() {
            if hours.iter().any(|h| {
                h.range.start_ms == row.key.usage.hour_ms
                    && h.range.start_ms < range.end_ms
                    && h.range.end_ms > range.start_ms
            }) {
                row.quality_flags |= flags;
            }
        }
        Coverage {
            source: CoverageSource::Etw,
            adapter_id: None,
            range,
            state: CoverageState::Partial,
            quality_flags: flags,
            continue_previous: true,
        }
    }
    pub fn total(&self, scope: Scope, rules: &RuleSet) -> Bytes {
        let mut bytes = Bytes::default();
        for r in self.usage.values().filter(|r| r.key.scope == scope) {
            if scope == Scope::App
                && r.key
                    .app_id
                    .is_some_and(|id| excludes_from_app_net(rules.flags(id)))
            {
                continue;
            }
            bytes.rx += r.bytes.rx;
            bytes.tx += r.bytes.tx;
        }
        bytes
    }
}
