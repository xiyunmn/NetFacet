//! A restore pauses both collectors before taking the database gate exclusively.
//! Epoch readers also cover late publications that outlive a request or job.
use super::{Data, Shared, persistence::AggregateSeed};
use crate::{framing::error, jobs::JobContext, win::now_ms};
use netfacet_core::{ring::LiveRing, rules::RuleSet, store::Store};
use netfacet_protocol::*;
use std::{
    sync::{
        RwLock, RwLockReadGuard,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

pub(super) struct Maintenance {
    gate: RwLock<()>,
    epoch: RwLock<String>,
    // Only idle (zero) can start a new pause. ACKs from a previous pause
    // must be withdrawn before another restore can claim either producer.
    pause: AtomicU8,
}

const REQUESTED: u8 = 1;
const SAMPLER_PAUSED: u8 = 2;
const DRAINING: u8 = 4;
const AGGREGATE_PAUSED: u8 = 8;

struct Resume<'a>(&'a Maintenance);

impl Drop for Resume<'_> {
    fn drop(&mut self) {
        self.0.pause.fetch_and(!REQUESTED, Ordering::AcqRel);
    }
}

impl Maintenance {
    pub(super) fn new(epoch: String) -> Self {
        Self {
            gate: RwLock::new(()),
            epoch: RwLock::new(epoch),
            pause: AtomicU8::new(0),
        }
    }

    pub(super) fn read(&self) -> RwLockReadGuard<'_, ()> {
        self.gate.read().unwrap()
    }

    fn active(&self) -> bool {
        self.pause.load(Ordering::Acquire) & (REQUESTED | DRAINING) != 0
    }

    // Once the aggregator observes a parked sampler it owns the pause until the
    // final write is acknowledged. Cancellation may withdraw REQUESTED meanwhile.
    pub(super) fn hold_sampler_for_drain(&self) -> bool {
        let state = self.pause.load(Ordering::Acquire);
        if state & DRAINING != 0 {
            return true;
        }
        if state != (REQUESTED | SAMPLER_PAUSED) {
            return false;
        }
        self.pause
            .compare_exchange(state, state | DRAINING, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    fn wait_for_resume(&self, bit: u8, stop: &AtomicBool) {
        self.pause.fetch_or(bit, Ordering::AcqRel);
        if bit == AGGREGATE_PAUSED {
            self.pause.fetch_and(!DRAINING, Ordering::AcqRel);
        }
        while self.active() && !stop.load(Ordering::Acquire) {
            std::thread::park_timeout(Duration::from_millis(10));
        }
        self.pause.fetch_and(!bit, Ordering::AcqRel);
    }

    pub(super) fn pause_sampler(&self, stop: &AtomicBool) {
        self.wait_for_resume(SAMPLER_PAUSED, stop);
    }

    fn request_pause(&self) -> Result<Resume<'_>, ApiError> {
        self.pause
            .compare_exchange(0, REQUESTED, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| error(ErrorCode::Busy, "Another restore is active"))?;
        Ok(Resume(self))
    }

    fn quiesce(&self, stop: &AtomicBool, context: &JobContext) -> Result<Resume<'_>, ApiError> {
        let resume = self.request_pause()?;
        let deadline = Instant::now() + Duration::from_secs(15);
        while self.pause.load(Ordering::Acquire) != (REQUESTED | SAMPLER_PAUSED | AGGREGATE_PAUSED)
        {
            context.check_cancelled()?;
            if stop.load(Ordering::Acquire) || Instant::now() >= deadline {
                return Err(error(
                    ErrorCode::Busy,
                    "Collectors could not quiesce for restore",
                ));
            }
            std::thread::park_timeout(Duration::from_millis(10));
        }

        Ok(resume)
    }
}

impl Shared {
    pub(crate) fn restoring(&self) -> bool {
        self.maintenance.active()
    }

    pub fn epoch(&self) -> String {
        self.maintenance.epoch.read().unwrap().clone()
    }

    pub(super) fn resume_aggregation(
        &self,
        previous_epoch: &str,
        previous: AggregateSeed,
    ) -> Option<AggregateSeed> {
        self.maintenance
            .wait_for_resume(AGGREGATE_PAUSED, &self.stop);
        if self.stop.load(Ordering::Acquire) {
            return None;
        }
        // A retry on the original database is merged by recover_storage. It
        // must never replace newer in-memory totals after a cancelled restore.
        if self.epoch() == previous_epoch {
            return Some(previous);
        }
        let recovered = self.storage.recovered.lock().unwrap().take();
        Some(match recovered {
            Some(seed) => AggregateSeed {
                usage: seed.usage,
                hosts: seed.hosts,
                process_usage: seed.process_usage,
                sequence: seed.sequence,
                initialized: true,
            },
            None => {
                // Continuing with prior database IDs would misattribute every later batch.
                crate::service::log("Missing replacement seed after database epoch change");
                return None;
            }
        })
    }

    // Writer recovery within an epoch merges identities without discarding live data.
    pub(super) fn recover_storage(&self) -> Option<AggregateSeed> {
        let seed = self.storage.recovered.lock().unwrap().take()?;
        let epoch = self.epoch();
        self.publish_rules(&epoch, seed.rules);
        self.publish_settings(&epoch, seed.settings);
        let mut data = self.data.write().unwrap();
        for app in seed.apps {
            data.apps.insert(app.id, app);
        }
        for network in seed.networks {
            data.networks.entry(network.id).or_insert(network);
        }
        Some(AggregateSeed {
            usage: seed.usage,
            hosts: seed.hosts,
            process_usage: seed.process_usage,
            sequence: seed.sequence,
            initialized: true,
        })
    }

    pub(crate) fn enter_request(
        &self,
        expected: &str,
    ) -> Result<RwLockReadGuard<'_, ()>, ApiError> {
        let gate = self.maintenance.read();
        self.check_epoch(expected)?;
        Ok(gate)
    }
    fn check_epoch(&self, expected: &str) -> Result<(), ApiError> {
        if *self.maintenance.epoch.read().unwrap() != expected {
            return Err(error(ErrorCode::Cancelled, "Database epoch changed"));
        }
        Ok(())
    }
    pub fn enter_job<'a>(
        &'a self,
        expected: &str,
        context: &crate::jobs::JobContext,
    ) -> Result<RwLockReadGuard<'a, ()>, ApiError> {
        let gate = self.maintenance.read();
        context.check_cancelled()?;
        self.check_epoch(expected)?;
        if self.restoring() {
            return Err(error(
                ErrorCode::Cancelled,
                "Job superseded by database restore",
            ));
        }
        Ok(gate)
    }

    pub(crate) fn finish_srum(
        &self,
        expected: &str,
        result: &crate::jobs::JobResult<Option<String>>,
    ) {
        let epoch = self.maintenance.epoch.read().unwrap();
        if *epoch != expected {
            return;
        }
        let mut status = self.srum_status.lock().unwrap();
        status.last_run_ms = Some(now_ms());
        status.state = match result {
            Ok(_) => JobState::Succeeded,
            Err(e) if e.code == ErrorCode::Cancelled => JobState::Cancelled,
            Err(_) => JobState::Failed,
        };
        if let Err(e) = result {
            status.error = Some(e.clone());
        }
    }

    pub fn publish_settings(&self, expected: &str, snapshot: SettingsSnapshot) {
        let epoch = self.maintenance.epoch.read().unwrap();
        let mut settings = self.settings.write().unwrap();
        if *epoch == expected && snapshot.revision >= settings.revision {
            *settings = snapshot;
        }
    }
    pub fn publish_rules(&self, expected: &str, mut snapshot: RuleSet) {
        let epoch = self.maintenance.epoch.read().unwrap();
        // Same lock order as registration. Reapply identities captured while the DB replied.
        let data = self.data.read().unwrap();
        let mut rules = self.rules.write().unwrap();
        if *epoch != expected || snapshot.revision() < rules.revision() {
            return;
        }
        snapshot.register_apps(data.apps.values().cloned());
        let revision = snapshot.revision();
        *rules = snapshot;
        drop(rules);
        drop(data);
        for subscriber in self.subscribers.lock().unwrap().values() {
            subscriber.lock().unwrap().invalidate(revision);
        }
    }
    pub fn update_rules(&self, expected: &str) -> Result<(), ApiError> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.storage
            .commands
            .try_send(crate::storage::Command::Rules(tx))
            .map_err(|_| error(ErrorCode::Busy, "Rules queue full"))?;
        let rules = rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| error(ErrorCode::Busy, "Rule snapshot deadline"))??;
        self.publish_rules(expected, rules);
        Ok(())
    }
    pub fn restore(
        &self,
        prepared: crate::artifacts::PreparedRestore,
        context: &crate::jobs::JobContext,
    ) -> Result<(), ApiError> {
        {
            let checked = Store::open_query_file_with_budget(
                prepared.path(),
                Instant::now() + Duration::from_secs(10),
                context.cancellation_flag(),
            )
            .map_err(|e| e.api_error())?;
            let settings = crate::storage::settings(&checked).map_err(|e| e.api_error())?;
            for section in [
                SettingsSection::Collection(settings.collection),
                SettingsSection::Storage(settings.storage),
                SettingsSection::Limits(settings.limits),
                SettingsSection::Discovery(settings.discovery),
                SettingsSection::Notifications(settings.notifications),
            ] {
                crate::notifications::validate_settings(&section)?;
            }
            crate::timezone::Zone::named(checked.history_time_zone()).map_err(|_| {
                error(
                    ErrorCode::InvalidArgument,
                    "Restore history time zone is not installed on this machine",
                )
            })?;
        }

        let _resume = self.maintenance.quiesce(&self.stop, context)?;
        let _gate = self.maintenance.gate.write().unwrap();
        context.seal_commit()?;
        let (reply, rx) = mpsc::sync_channel(1);
        self.storage
            .commands
            .try_send(crate::storage::Command::Restore { prepared, reply })
            .map_err(|_| error(ErrorCode::Busy, "Restore writer queue full"))?;
        // Once the replacement is accepted, keep capture quiesced until the writer confirms
        // its real outcome. A reply timeout must never resume the old pipeline during a swap.
        rx.recv().map_err(|_| {
            error(
                ErrorCode::StorageUnavailable,
                "Restore writer disconnected during replacement",
            )
        })??;

        self.replace_epoch();
        Ok(())
    }

    fn replace_epoch(&self) {
        let mut epoch = self.maintenance.epoch.write().unwrap();
        let old_epoch = epoch.clone();
        *epoch = format!("{}-{}-restore", old_epoch, now_ms());
        self.jobs.lock().unwrap().cancel_epoch(&old_epoch);
        if let Some(seed) = self.storage.recovered.lock().unwrap().as_ref() {
            *self.rules.write().unwrap() = seed.rules.clone();
            *self.settings.write().unwrap() = seed.settings.clone();
            *self.data.write().unwrap() = Data {
                apps: seed.apps.iter().cloned().map(|a| (a.id, a)).collect(),
                networks: seed.networks.iter().cloned().map(|n| (n.id, n)).collect(),
                ..Data::default()
            };
        }
        drop(epoch);
        self.pages.lock().unwrap().clear();
        *self.connection_tracker.lock().unwrap() = Default::default();
        let interval = self.settings.read().unwrap().collection.sample_interval_ms;
        *self.ring.lock().unwrap() = LiveRing::new(interval).expect("validated interval");
        let revision = self.rules.read().unwrap().revision();
        for sub in self.subscribers.lock().unwrap().values() {
            sub.lock().unwrap().invalidate(revision);
        }
    }
}

#[cfg(test)]
impl Maintenance {
    pub(super) fn test_gate(&self) -> &RwLock<()> {
        &self.gate
    }
    pub(super) fn set_test_epoch(&self, epoch: &str) {
        *self.epoch.write().unwrap() = epoch.into();
    }
    pub(super) fn request_test_pause(&self) {
        self.pause.store(REQUESTED, Ordering::Release);
    }
    pub(super) fn cancel_test_pause(&self) {
        self.pause
            .fetch_and(!(REQUESTED | SAMPLER_PAUSED), Ordering::AcqRel);
    }
    pub(super) fn acknowledge_test_pause(&self) {
        self.pause.fetch_or(SAMPLER_PAUSED, Ordering::AcqRel);
    }
    pub(super) fn acknowledge_test_restore(&self) {
        self.pause
            .fetch_or(SAMPLER_PAUSED | AGGREGATE_PAUSED, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_cannot_restart_sampling_while_the_last_batch_is_in_flight() {
        let maintenance = Maintenance::new("test".into());
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let request = maintenance.request_pause().unwrap();
            let sampler = scope.spawn(|| maintenance.pause_sampler(&stop));
            let deadline = Instant::now() + Duration::from_secs(2);
            while !maintenance.hold_sampler_for_drain() {
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            }
            drop(request);
            let held = maintenance.active() && !sampler.is_finished();
            let busy = maintenance.request_pause().is_err();
            maintenance.wait_for_resume(AGGREGATE_PAUSED, &stop);
            sampler.join().unwrap();
            assert!(held && busy);
        });
        let _next = maintenance.request_pause().unwrap();
        assert!(!maintenance.hold_sampler_for_drain());
    }
}
