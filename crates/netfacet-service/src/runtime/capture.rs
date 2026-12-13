//! One capture run owns its ETW session, counter baselines and time-bounded evidence.
//! Nothing carrying PID or socket identity survives a restore pause.
mod health;

use super::{
    Shared,
    persistence::Persistence,
    publication::Publication,
    sampling::{AggregateQueues, Evidence},
};
use crate::{
    connections::local_tcp::LocalTcp,
    etw, interfaces, proxy,
    timezone::Zone,
    win::{now_ms, unix_ms},
};
use health::{Counters, EtwHealth};
use netfacet_core::{
    aggregate::{Aggregator, CounterSample, LocalLeg, TrafficEvent},
    history::HistoryHour,
    identity::ProcessIdentity,
    store::{Coverage, CoverageSource, CoverageState},
};
use netfacet_protocol::*;
use std::{
    collections::{HashMap, HashSet},
    net::IpAddr,
    sync::{atomic::Ordering, mpsc},
    time::{Duration, Instant},
};

pub(super) fn apply_process_snapshot(
    index: &mut HashMap<u32, Vec<ProcessIdentity>>,
    agg: &mut Aggregator,
    processes: &mut [ProcessIdentity],
) {
    for process in processes.iter_mut() {
        // The sampler can publish a snapshot taken before an exit already seen by ETW.
        if process.end_ms.is_none() {
            process.end_ms = index
                .get(&process.key.pid)
                .and_then(|rows| rows.iter().find(|old| old.key == process.key))
                .and_then(|old| old.end_ms);
        }
        agg.processes.insert(process.clone());
    }
    index.clear();
    for process in processes {
        index
            .entry(process.key.pid)
            .or_default()
            .push(process.clone());
    }
}

pub(super) struct InterfaceCapture {
    enabled: bool,
    boundary: i64,
    coverage_at: i64,
    last_sample: Option<i64>,
    pub(super) ready: bool,
    adapters: HashSet<Id>,
}
impl InterfaceCapture {
    pub(super) fn new(enabled: bool, at: i64) -> Self {
        Self {
            enabled,
            boundary: at,
            coverage_at: at,
            last_sample: None,
            ready: false,
            adapters: HashSet::new(),
        }
    }
    pub(super) fn unavailable(
        &mut self,
        at: i64,
        state: CoverageState,
        coverage: &mut Vec<Coverage>,
    ) {
        if at > self.coverage_at {
            for id in &self.adapters {
                coverage.push(Coverage {
                    source: CoverageSource::Interface,
                    adapter_id: Some(*id),
                    range: TimeRange {
                        start_ms: self.coverage_at,
                        end_ms: at,
                    },
                    state,
                    quality_flags: if state == CoverageState::Disabled {
                        0
                    } else {
                        quality_flags::SOURCE_GAP
                    },
                    continue_previous: self.coverage_at > self.boundary,
                });
            }
            self.coverage_at = at;
        }
    }
    pub(super) fn transition(
        &mut self,
        enabled: bool,
        at: i64,
        agg: &mut Aggregator,
        coverage: &mut Vec<Coverage>,
    ) {
        if enabled == self.enabled {
            return;
        }
        self.unavailable(
            at,
            if self.enabled {
                CoverageState::Failed
            } else {
                CoverageState::Disabled
            },
            coverage,
        );
        agg.reset_counters();
        self.enabled = enabled;
        self.boundary = at;
        self.last_sample = None;
        self.ready = false;
    }
    pub(super) fn sample(
        &mut self,
        snapshot: &interfaces::Snapshot,
        hours: &[HistoryHour],
        now: i64,
        agg: &mut Aggregator,
        coverage: &mut Vec<Coverage>,
    ) {
        self.adapters
            .extend(snapshot.adapters.iter().map(|a| a.network.id));
        if !self.enabled || snapshot.at_ms < self.boundary {
            return;
        }
        let hour = hours.iter().find(|h| h.contains(snapshot.at_ms));
        let gap = self
            .last_sample
            .is_some_and(|at| snapshot.at_ms - at > 2500 || snapshot.at_ms <= at);
        if gap || hour.is_none() || now.saturating_sub(snapshot.at_ms) > 2500 {
            self.unavailable(snapshot.at_ms.max(now), CoverageState::Failed, coverage);
            agg.reset_counters();
            self.ready = false;
            self.last_sample = None;
            if hour.is_none() || now.saturating_sub(snapshot.at_ms) > 2500 {
                return;
            }
        }
        let hour = hour.expect("validated hour");
        let mut complete_sample = false;
        for a in &snapshot.adapters {
            let NetworkIdentity::Adapter { class, .. } = a.network.identity else {
                continue;
            };
            if let Some(c) = agg.counter(
                CounterSample {
                    ts_ms: snapshot.at_ms,
                    adapter_id: a.network.id,
                    profile_id: a.profile.as_ref().map(|p| p.id),
                    luid: a.luid,
                    class,
                    octets: a.octets,
                    discontinuous: false,
                    boundary_uncertain: false,
                },
                hour,
            ) {
                complete_sample = true;
                coverage.push(c);
            }
        }
        self.ready = complete_sample;
        self.last_sample = Some(snapshot.at_ms);
        self.coverage_at = self.coverage_at.max(snapshot.at_ms);
    }
}

pub(super) fn refresh_hours(
    hours: &mut Vec<HistoryHour>,
    at: i64,
    load: impl FnOnce() -> windows::core::Result<Vec<HistoryHour>>,
) -> windows::core::Result<&HistoryHour> {
    let locate = |rows: &[HistoryHour]| {
        let index = rows.partition_point(|hour| hour.range.end_ms <= at);
        rows.get(index)
            .filter(|hour| hour.contains(at))
            .map(|_| index)
    };
    if let Some(index) = locate(hours) {
        return Ok(&hours[index]);
    }
    let fresh = load()?;
    let index = locate(&fresh).ok_or_else(crate::security::denied)?;
    *hours = fresh;
    Ok(&hours[index])
}

fn packet_process(
    index: &HashMap<u32, Vec<ProcessIdentity>>,
    snapshot_at: i64,
    pid: u32,
    ticks: i64,
) -> Option<ProcessKey> {
    let at = unix_ms(ticks);
    if at > snapshot_at + 1500 {
        return None;
    }
    let mut candidates = index
        .get(&pid)?
        .iter()
        .filter(|p| ticks >= p.key.start_time_utc && p.end_ms.is_none_or(|end| at < end));
    let process = candidates.next()?.key;
    candidates.next().is_none().then_some(process)
}

struct EtwCapture {
    session: Option<etw::Session>,
    session_os_base: etw::OsMetrics,
    event_tx: mpsc::SyncSender<etw::Event>,
    event_rx: mpsc::Receiver<etw::Event>,
    attempted: bool,
    health: EtwHealth,
    restart_gap: Option<Coverage>,
    local_tcp: LocalTcp,
    last_process_event_failure: Option<Instant>,
    baseline: Counters,
    last_poll: Instant,
}

impl EtwCapture {
    fn new(shared: &Shared, start: i64) -> Self {
        let (event_tx, event_rx) = mpsc::sync_channel(etw::QUEUE_CAPACITY);
        Self {
            session: None,
            session_os_base: Default::default(),
            event_tx,
            event_rx,
            attempted: false,
            health: EtwHealth::new(start),
            restart_gap: None,
            local_tcp: LocalTcp::default(),
            last_process_event_failure: None,
            baseline: Counters::read(&shared.os_metrics.lock().unwrap(), &shared.metrics),
            last_poll: Instant::now(),
        }
    }

    fn transition(&mut self, shared: &Shared, settings: &CollectionSettings, stopping: bool) {
        if !stopping {
            self.health.cancel_drain();
        }
        if settings.etw_enabled && !self.attempted && !stopping && self.local_tcp.is_drained() {
            self.attempted = true;
            self.session_os_base = shared.os_metrics.lock().unwrap().clone();
            let result = etw::Session::start(self.event_tx.clone(), shared.metrics.clone());
            self.restart_gap = self.health.started(now_ms(), result.is_ok());
            match result {
                Ok(s) => {
                    self.local_tcp.clear();
                    self.session = Some(s);
                    shared.component("etw", ComponentState::Running, None);
                }
                Err(e) => {
                    shared.component(
                        "etw",
                        ComponentState::Unavailable,
                        Some(format!("StartTrace failed: {}", e.code().0)),
                    );
                    shared.component("process_events", ComponentState::Unavailable, None);
                }
            }
        }
        if !settings.etw_enabled || stopping {
            if let Some(mut session) = self.session.take() {
                let final_poll = session.poll();
                let queried = final_poll.is_ok();
                if let Ok(os) = final_poll {
                    *shared.os_metrics.lock().unwrap() = os.including(&self.session_os_base);
                }
                let until = now_ms();
                let result = session.stop();
                self.health.stop(until, queried && result.is_ok());
                if let Err(e) = result {
                    shared.component("etw", ComponentState::Failed, Some(e.to_string()));
                }
                // Cancellation before the drain completes resumes this same run.
                self.attempted = false;
            }
        }
        if !settings.etw_enabled {
            self.health.set_running(false);
            self.attempted = false;
            shared.component("etw", ComponentState::Disabled, None);
            self.last_process_event_failure = None;
            shared.component("process_events", ComponentState::Disabled, None);
        }
    }

    fn poll(
        &mut self,
        shared: &Shared,
        settings: &CollectionSettings,
        now: i64,
    ) -> Option<Coverage> {
        let elapsed = self.last_poll.elapsed().as_secs_f64();
        if let Some(s) = self.session.as_mut() {
            match s.poll() {
                Ok(os) => {
                    *shared.os_metrics.lock().unwrap() = os.including(&self.session_os_base);
                    self.health.set_running(true);
                }
                Err(e) => {
                    self.health.set_running(false);
                    shared.component(
                        "etw",
                        ComponentState::Failed,
                        Some(format!("ETW health query failed: {}", e.code().0)),
                    );
                }
            }
        }
        let counters = Counters::read(&shared.os_metrics.lock().unwrap(), &shared.metrics);
        let (events, flags) = self.baseline.advance(counters);
        *shared.events_per_second.lock().unwrap() = events as f64 / elapsed.max(0.001);
        if flags != 0 {
            self.local_tcp.clear();
        }
        self.local_tcp.expire(now);
        self.health.interval(now, settings.etw_enabled, flags)
    }
}

pub(super) struct Capture {
    etw: EtwCapture,
    counters: InterfaceCapture,
    pub(super) agg: Aggregator,
    pub(super) interfaces: interfaces::Snapshot,
    address_index: HashMap<IpAddr, Option<usize>>,
    pub(super) endpoints: proxy::EndpointSnapshot,
    process_index: HashMap<u32, Vec<ProcessIdentity>>,
    process_snapshot_at: i64,
    zone: Zone,
    pub(super) hours: Vec<HistoryHour>,
    clock_healthy: bool,
    name_cache: crate::dns::NameCache,
    ptr: Option<crate::dns::PtrResolver>,
    ptr_attempted: bool,
}

impl Capture {
    pub(super) fn new(
        shared: &Shared,
        zone: Zone,
        hours: Vec<HistoryHour>,
        frame_start: i64,
    ) -> Self {
        let mut counters = InterfaceCapture::new(
            shared
                .settings
                .read()
                .unwrap()
                .collection
                .interfaces_enabled,
            frame_start,
        );
        counters.adapters.extend(
            shared
                .data
                .read()
                .unwrap()
                .networks
                .values()
                .filter_map(|n| {
                    matches!(n.identity, NetworkIdentity::Adapter { .. }).then_some(n.id)
                }),
        );

        let interfaces = interfaces::Snapshot::default();
        Self {
            etw: EtwCapture::new(shared, frame_start),
            counters,
            agg: Aggregator::default(),
            address_index: interfaces.address_index(),
            interfaces,
            endpoints: Default::default(),
            process_index: HashMap::new(),
            process_snapshot_at: 0,
            zone,
            hours,
            clock_healthy: true,
            name_cache: Default::default(),
            ptr: None,
            ptr_attempted: false,
        }
    }

    pub(super) fn interfaces_ready(&self, now: i64) -> bool {
        self.counters.ready
            && self.interfaces.at_ms > 0
            && now - self.interfaces.at_ms < 2500
            && self.clock_healthy
    }

    pub(super) fn etw_ready(&self) -> bool {
        self.etw.health.ready() && self.clock_healthy
    }

    pub(super) fn etw_stopped(&self) -> bool {
        self.etw.session.is_none()
    }

    pub(super) fn cutoff(&self, now: i64) -> Option<i64> {
        self.etw.session.as_ref()?;
        self.hours
            .iter()
            .find(|h| h.contains(now))
            .map(|h| h.range.start_ms)
    }

    pub(super) fn update_dns(
        &mut self,
        shared: &Shared,
        settings: &CollectionSettings,
        clock_now: i64,
    ) {
        if settings.dns_enabled && !self.ptr_attempted {
            self.ptr_attempted = true;
            match crate::dns::PtrResolver::start() {
                Ok(worker) => {
                    self.ptr = Some(worker);
                    shared.component("dns_ptr", ComponentState::Running, None);
                }
                Err(e) => shared.component("dns_ptr", ComponentState::Failed, Some(e.to_string())),
            }
        } else if !settings.dns_enabled {
            self.ptr = None;
            self.ptr_attempted = false;
            self.name_cache.clear();
            shared.component("dns_ptr", ComponentState::Disabled, None);
        }
        if let Some(worker) = &mut self.ptr {
            worker.drain(&mut self.name_cache);
        }
        // Lookup checks both TTL clocks. Reclaim expired entries on the health tick.
        if self.etw.last_poll.elapsed() >= Duration::from_secs(1) {
            self.name_cache.expire(clock_now);
        }
    }

    pub(super) fn prepare(
        &mut self,
        shared: &Shared,
        settings: &CollectionSettings,
        clock_now: i64,
        stopping: bool,
        persistence: &mut Persistence,
    ) {
        self.counters.transition(
            settings.interfaces_enabled,
            clock_now,
            &mut self.agg,
            &mut persistence.coverage,
        );
        self.clock_healthy =
            match refresh_hours(&mut self.hours, clock_now, || self.zone.hours(clock_now)) {
                Ok(_) => {
                    shared.component("timezone", ComponentState::Running, None);
                    true
                }
                Err(e) => {
                    shared.component("timezone", ComponentState::Failed, Some(e.to_string()));
                    self.counters.ready = false;
                    self.agg.reset_counters();
                    persistence.gap(clock_now);
                    false
                }
            };

        self.etw.transition(shared, settings, stopping);
    }

    pub(super) fn drain_samples(
        &mut self,
        shared: &Shared,
        queues: &AggregateQueues,
        clock_now: i64,
        stopping: bool,
        persistence: &mut Persistence,
    ) -> bool {
        loop {
            // Observe the pause before probing the queue so the sampler's last
            // publication cannot race an earlier Empty result.
            let paused = stopping && shared.maintenance.hold_sampler_for_drain();
            match queues.try_recv() {
                Ok(e) => self.apply_evidence(shared, e, clock_now, stopping, persistence),
                Err(mpsc::TryRecvError::Empty) => return paused,
                Err(mpsc::TryRecvError::Disconnected) => {
                    if !stopping
                        && self.etw.session.is_some()
                        && !shared.stop.load(Ordering::Acquire)
                    {
                        self.etw.last_process_event_failure = Some(Instant::now());
                        shared.component(
                            "process_events",
                            ComponentState::Failed,
                            Some("Process refresh sampler disconnected".into()),
                        );
                    }

                    return true;
                }
            }
        }
    }

    fn apply_evidence(
        &mut self,
        shared: &Shared,
        mut e: Evidence,
        clock_now: i64,
        stopping: bool,
        persistence: &mut Persistence,
    ) {
        if let Some(started) = e.process_refresh_started {
            self.process_snapshot_at = e.at_ms;
            if !stopping
                && self.etw.session.is_some()
                && self
                    .etw
                    .last_process_event_failure
                    .is_none_or(|failure| started > failure)
            {
                shared.component("process_events", ComponentState::Running, None);
                self.etw.last_process_event_failure = None;
            }
        }
        self.endpoints = e.endpoints;
        if e.interfaces.is_none() {
            self.endpoints.local_addresses = self.interfaces.addresses();
        }
        if let Some(table) = e.endpoint_table {
            if let Err(e) = shared.connection_tracker.lock().unwrap().refresh(table) {
                shared.component("connection_detail", ComponentState::Failed, Some(e.message));
            }
        }
        apply_process_snapshot(&mut self.process_index, &mut self.agg, &mut e.processes);
        {
            let mut data = shared.data.write().unwrap();
            data.processes = e.processes;
            if !e.apps.is_empty() {
                shared
                    .rules
                    .write()
                    .unwrap()
                    .register_apps(e.apps.iter().cloned());
                data.apps
                    .extend(e.apps.into_iter().map(|app| (app.id, app)));
            }
        }
        let Some(snapshot) = e.interfaces else { return };
        self.interfaces = snapshot;
        self.address_index = self.interfaces.address_index();
        if self.interfaces.at_ms > 0 {
            if let Err(e) = refresh_hours(&mut self.hours, self.interfaces.at_ms, || {
                self.zone.hours(self.interfaces.at_ms)
            }) {
                shared.component("timezone", ComponentState::Failed, Some(e.to_string()));
                self.clock_healthy = false;
            }
        }
        self.counters.sample(
            &self.interfaces,
            if self.clock_healthy { &self.hours } else { &[] },
            clock_now,
            &mut self.agg,
            &mut persistence.coverage,
        );
        let mut data = shared.data.write().unwrap();
        data.adapters = self.interfaces.adapters.clone();
        for n in data.networks.values_mut() {
            n.connected = false;
            n.linked_ids.clear();
        }
        for a in &self.interfaces.adapters {
            data.networks.insert(a.network.id, a.network.clone());
            if let Some(p) = &a.profile {
                let profile = data.networks.entry(p.id).or_insert_with(|| p.clone());
                profile.connected = p.connected;
                profile.removed = p.removed;
                profile.name = p.name.clone();
                for id in &p.linked_ids {
                    if !profile.linked_ids.contains(id) {
                        profile.linked_ids.push(*id);
                    }
                }
            }
        }
    }

    pub(super) fn drain_events(
        &mut self,
        shared: &Shared,
        queues: &AggregateQueues,
        clock_now: i64,
        stopping: bool,
        persistence: &mut Persistence,
        publication: &mut Publication,
    ) -> (usize, bool) {
        let mut consumed = 0;
        let mut producer_empty = false;
        while consumed < 8192 {
            let ready = if producer_empty || consumed >= 4096 {
                self.etw
                    .local_tcp
                    .ready(clock_now, producer_empty && self.etw.session.is_none())
            } else {
                None
            };
            let (event, deferred) = if let Some(packet) = ready {
                (etw::Event::Traffic(packet), true)
            } else if producer_empty {
                break;
            } else if let Ok(event) = self.etw.event_rx.try_recv() {
                shared.metrics.depth.fetch_sub(1, Ordering::Relaxed);
                (event, false)
            } else {
                producer_empty = true;
                continue;
            };
            consumed += 1;
            match event {
                etw::Event::Process { pid, ticks, exited } => {
                    self.process_event(shared, queues, stopping, pid, ticks, exited)
                }
                etw::Event::TcpOpened(packet, accepted) => {
                    self.tcp_event(shared, packet, Some(accepted))
                }
                etw::Event::TcpClosed(packet) => self.tcp_event(shared, packet, None),
                etw::Event::Traffic(packet) => {
                    self.traffic(shared, packet, deferred, persistence, publication)
                }
            }
        }
        (consumed, producer_empty && self.etw.local_tcp.is_drained())
    }

    fn process_event(
        &mut self,
        shared: &Shared,
        queues: &AggregateQueues,
        stopping: bool,
        pid: u32,
        ticks: i64,
        exited: bool,
    ) {
        if exited {
            if let Some(processes) = self.process_index.get_mut(&pid) {
                for p in processes
                    .iter_mut()
                    .filter(|p| p.key.start_time_utc <= ticks && p.end_ms.is_none())
                {
                    p.end_ms = Some(unix_ms(ticks));
                    self.agg.processes.insert(p.clone());
                }
            }
        }
        if !stopping && self.etw.session.is_some() && !shared.stop.load(Ordering::Acquire) {
            let problem = match queues.request_refresh(pid) {
                Ok(()) => None,
                Err(mpsc::TrySendError::Full(_)) => Some(
                    "Process refresh queue full; periodic handle snapshots remain authoritative",
                ),
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    Some("Process refresh sampler disconnected")
                }
            };
            if let Some(detail) = problem {
                self.etw.last_process_event_failure = Some(Instant::now());
                if !shared.stop.load(Ordering::Acquire) {
                    shared.component(
                        "process_events",
                        ComponentState::Failed,
                        Some(detail.into()),
                    );
                }
            }
        }
    }

    fn tcp_event(&mut self, shared: &Shared, packet: proxy::Packet, accepted: Option<bool>) {
        self.etw
            .local_tcp
            .record(&packet, accepted, &self.endpoints);
        let at = unix_ms(packet.ticks);
        let key = packet_process(
            &self.process_index,
            self.process_snapshot_at,
            packet.pid,
            packet.ticks,
        );
        let app = self.agg.processes.resolve(key, at).and_then(|p| p.app_id);
        let rules = shared.rules.read().unwrap();
        let owner = crate::connections::EndpointOwner {
            process: key,
            app_id: app,
            proxy_core: app.is_some_and(|id| rules.flags(id).is_proxy_core),
            capture_disabled: app.is_some_and(|id| rules.flags(id).disable_app_capture),
        };
        let mut tracker = shared.connection_tracker.lock().unwrap();
        if let Some(accepted) = accepted {
            if let Err(e) = tracker.tcp_open(&packet, &owner, accepted) {
                shared.component("connection_detail", ComponentState::Failed, Some(e.message));
            }
        } else {
            if let Err(e) = tracker.tcp_close(&packet, key) {
                shared.component("connection_detail", ComponentState::Failed, Some(e.message));
            }
        }
    }

    fn traffic(
        &mut self,
        shared: &Shared,
        packet: proxy::Packet,
        deferred: bool,
        persistence: &mut Persistence,
        publication: &mut Publication,
    ) {
        let is_local_tcp = self.endpoints.local_tcp(&packet);
        let at = unix_ms(packet.ticks);
        if !deferred {
            shared
                .lag
                .fetch_max(now_ms().saturating_sub(at).max(0) as u64, Ordering::Relaxed);
        }
        if is_local_tcp && !deferred && self.etw.local_tcp.defer(packet) {
            return;
        }
        let hour = match refresh_hours(&mut self.hours, at, || self.zone.hours(at)) {
            Ok(hour) => hour,
            Err(e) => {
                shared.component("timezone", ComponentState::Failed, Some(e.to_string()));
                self.clock_healthy = false;
                persistence.gap(at);
                return;
            }
        };
        let key = packet_process(
            &self.process_index,
            self.process_snapshot_at,
            packet.pid,
            packet.ticks,
        );
        let rules = shared.rules.read().unwrap();
        let app = self.agg.processes.resolve(key, at).and_then(|p| p.app_id);
        let proxy = app.is_some_and(|id| rules.flags(id).is_proxy_core);
        let local_leg = if is_local_tcp != deferred {
            // An overflowing reorder window or changed local addresses leave the leg unproven.
            LocalLeg::Unresolved
        } else {
            self.etw.local_tcp.classify(
                &packet,
                &self.endpoints,
                key,
                |pid, ticks| {
                    packet_process(&self.process_index, self.process_snapshot_at, pid, ticks)
                },
                |process| {
                    self.agg
                        .processes
                        .resolve(Some(process), at)
                        .and_then(|identity| identity.app_id)
                        .map(|id| rules.flags(id).is_proxy_core)
                },
            )
        };
        let (adapter_id, profile_id, on_link, index) = self.interfaces.association(
            &self.address_index,
            packet.local.address,
            packet.remote.address,
            at,
        );
        let label = self
            .name_cache
            .lookup(key, adapter_id, packet.remote.address, at);
        if label.is_none() {
            if let Some(worker) = &mut self.ptr {
                worker.request(packet.remote.address, adapter_id, index);
            }
        }
        let owner = crate::connections::EndpointOwner {
            process: key,
            app_id: app,
            proxy_core: proxy,
            capture_disabled: app.is_some_and(|id| rules.flags(id).disable_app_capture),
        };
        if let Err(e) = shared.connection_tracker.lock().unwrap().observe(
            &packet,
            &owner,
            adapter_id,
            profile_id,
            label.as_ref().map(|l| l.name.as_str()),
        ) {
            shared.component("connection_detail", ComponentState::Failed, Some(e.message));
        }
        let remote_ip = packet.remote.address.to_string();
        self.agg.traffic(
            &TrafficEvent {
                ts_ms: at,
                process: key,
                adapter_id,
                profile_id,
                bytes: if packet.receive {
                    Bytes {
                        rx: packet.size as u64,
                        tx: 0,
                    }
                } else {
                    Bytes {
                        rx: 0,
                        tx: packet.size as u64,
                    }
                },
                local_leg,
                on_link,
                host: Some((
                    label
                        .as_ref()
                        .map(|l| l.name.clone())
                        .unwrap_or_else(|| remote_ip.clone()),
                    remote_ip,
                    label.map_or(NameEvidence::Ip, |l| l.evidence),
                )),
            },
            hour,
            &rules,
        );

        publication.observe(&packet, key, app, at);
    }

    pub(super) fn poll_health(
        &mut self,
        shared: &Shared,
        settings: &CollectionSettings,
        now: i64,
        drained: bool,
        persistence: &mut Persistence,
    ) -> u32 {
        let mut flags = 0;
        if let Some(gap) = self.etw.restart_gap.take() {
            flags |= self.record_etw(gap, shared, persistence);
        }
        let due = drained || self.etw.last_poll.elapsed() >= Duration::from_secs(1);
        // Seal the old session before another iteration can cancel the drain.
        if due || self.etw.health.tail_due() {
            if let Some(interval) = self.etw.poll(shared, settings, now) {
                flags |= self.record_etw(interval, shared, persistence);
            }
            self.etw.last_poll = Instant::now();
        }
        if !due {
            return flags;
        }
        if !settings.interfaces_enabled {
            self.counters
                .unavailable(now, CoverageState::Disabled, &mut persistence.coverage);
        } else if !self.clock_healthy
            || self
                .counters
                .last_sample
                .is_none_or(|at| now.saturating_sub(at) > 2500)
        {
            self.counters.ready = false;
            self.counters
                .unavailable(now, CoverageState::Failed, &mut persistence.coverage);
            self.agg.reset_counters();
        }

        self.agg.processes.expire(now);
        flags
    }

    fn record_etw(
        &mut self,
        interval: Coverage,
        shared: &Shared,
        persistence: &mut Persistence,
    ) -> u32 {
        let flags = interval.quality_flags;
        if flags != 0 {
            shared
                .connection_tracker
                .lock()
                .unwrap()
                .mark_quality(flags);

            let range = interval.range;
            persistence.mark_quality(flags, &self.hours, range.start_ms, range.end_ms);
            self.agg.mark_etw_quality(range, flags, &self.hours);
        }
        persistence.coverage.push(interval);
        flags
    }
}
