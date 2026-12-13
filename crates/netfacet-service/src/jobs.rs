//! Owned asynchronous jobs and cancellation.
//! Bounded service jobs. Callers pass connection IDs assigned by the pipe server, never wire IDs.
use netfacet_protocol::{ApiError, ErrorCode, JobAccepted, JobKind, JobState, JobStatus};
use std::{
    collections::{HashMap, VecDeque},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub type JobResult<T> = Result<T, ApiError>;
pub fn error(code: ErrorCode, message: &str) -> ApiError {
    ApiError {
        code,
        message: message.into(),
        native_code: None,
        related_job_id: None,
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobKey {
    DeviceScan(i64),
    SrumImport,
    Restore,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisconnectPolicy {
    Cancel,
    Continue,
}
struct Entry {
    owner: u64,
    epoch: Option<String>,
    deadline: Option<Instant>,
    key: Option<JobKey>,
    disconnect: DisconnectPolicy,
    status: JobStatus,
    stop: Arc<AtomicBool>,
    cancellable: bool,
    finished: Option<Instant>,
}
type Work = Box<dyn FnOnce(JobContext) -> JobResult<Option<String>> + Send + 'static>;
struct Pending {
    id: u64,
    work: Work,
}
struct State {
    entries: HashMap<u64, Entry>,
    queue: VecDeque<Pending>,
    next: u64,
    shutdown: bool,
}
struct Shared {
    state: Mutex<State>,
    ready: Condvar,
}
pub struct JobManager {
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
    capacity: usize,
}
#[derive(Clone)]
pub struct JobContext {
    shared: Arc<Shared>,
    id: u64,
    stop: Arc<AtomicBool>,
}
impl JobContext {
    pub fn id(&self) -> u64 {
        self.id
    }
    pub fn cancellation_flag(&self) -> Arc<AtomicBool> {
        self.stop.clone()
    }
    pub fn check_cancelled(&self) -> JobResult<()> {
        if self.stop.load(Ordering::Acquire) {
            Err(error(ErrorCode::Cancelled, "Job cancelled"))
        } else {
            Ok(())
        }
    }
    pub fn progress(&self, completed: u64, total: Option<u64>) {
        let mut state = self.shared.state.lock().unwrap();
        if let Some(entry) = state.entries.get_mut(&self.id) {
            entry.status.completed_units = completed;
            entry.status.total_units = total;
        }
    }
    /// Call immediately before an irreversible transaction/swap. A later cancel returns Conflict;
    /// success after a real commit remains success even if the connection goes away.
    pub fn seal_commit(&self) -> JobResult<()> {
        let mut state = self.shared.state.lock().unwrap();
        self.check_cancelled()?;
        if let Some(entry) = state.entries.get_mut(&self.id) {
            entry.cancellable = false;
        }
        Ok(())
    }
}
impl JobManager {
    pub fn new(worker_count: usize, capacity: usize) -> JobResult<Self> {
        if !(1..=4).contains(&worker_count) || !(1..=128).contains(&capacity) {
            return Err(error(
                ErrorCode::InvalidArgument,
                "Invalid worker or queue capacity",
            ));
        }
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                entries: HashMap::new(),
                queue: VecDeque::new(),
                next: 1,
                shutdown: false,
            }),
            ready: Condvar::new(),
        });
        let mut manager = Self {
            shared,
            workers: Vec::new(),
            capacity,
        };
        for index in 0..worker_count {
            let shared = manager.shared.clone();
            let handle = thread::Builder::new()
                .name(format!("netfacet-job-{index}"))
                .spawn(move || worker(shared))
                .map_err(|e| ApiError {
                    native_code: e.raw_os_error().map(i64::from),
                    ..error(ErrorCode::OsError, "Cannot start job worker")
                })?;
            manager.workers.push(handle);
        }
        Ok(manager)
    }
    pub fn submit(
        &self,
        owner: u64,
        administrator: bool,
        kind: JobKind,
        key: Option<JobKey>,
        disconnect: DisconnectPolicy,
        work: impl FnOnce(JobContext) -> JobResult<Option<String>> + Send + 'static,
    ) -> JobResult<JobAccepted> {
        self.submit_bound(
            owner,
            administrator,
            kind,
            key,
            disconnect,
            None,
            None,
            work,
        )
    }
    pub fn submit_bound(
        &self,
        owner: u64,
        administrator: bool,
        kind: JobKind,
        key: Option<JobKey>,
        disconnect: DisconnectPolicy,
        epoch: Option<String>,
        deadline: Option<Instant>,
        work: impl FnOnce(JobContext) -> JobResult<Option<String>> + Send + 'static,
    ) -> JobResult<JobAccepted> {
        if !administrator && !matches!(kind, JobKind::HistoryExport | JobKind::DiagnosticsExport) {
            return Err(error(
                ErrorCode::PermissionDenied,
                "Administrator permission required",
            ));
        }
        let mut state = self.shared.state.lock().unwrap();
        prune(&mut state);
        if state.shutdown {
            return Err(error(ErrorCode::SourceUnavailable, "Service is stopping"));
        }
        if let Some(key) = &key {
            if let Some(entry) = state
                .entries
                .values()
                .find(|e| e.finished.is_none() && e.key.as_ref() == Some(key))
            {
                return Err(ApiError {
                    related_job_id: Some(entry.status.job_id),
                    ..error(ErrorCode::Busy, "Task already active")
                });
            }
        }
        if state
            .entries
            .values()
            .filter(|e| e.finished.is_none())
            .count()
            >= self.capacity
        {
            return Err(error(ErrorCode::Busy, "Job queue is full"));
        }
        let id = state.next;
        state.next = id
            .checked_add(1)
            .ok_or_else(|| error(ErrorCode::Internal, "Job ID exhausted"))?;
        state.entries.insert(
            id,
            Entry {
                owner,
                epoch,
                deadline,
                key,
                disconnect,
                status: JobStatus {
                    job_id: id,
                    kind,
                    state: JobState::Queued,
                    completed_units: 0,
                    total_units: None,
                    artifact_id: None,
                    error: None,
                },
                stop: Arc::new(AtomicBool::new(false)),
                cancellable: true,
                finished: None,
            },
        );
        state.queue.push_back(Pending {
            id,
            work: Box::new(work),
        });
        self.shared.ready.notify_one();
        Ok(JobAccepted { job_id: id, kind })
    }
    pub fn get(&self, owner: u64, administrator: bool, id: u64) -> JobResult<JobStatus> {
        let mut state = self.shared.state.lock().unwrap();
        prune(&mut state);
        let entry = state
            .entries
            .get(&id)
            .ok_or_else(|| error(ErrorCode::NotFound, "Job not found"))?;
        authorize(owner, administrator, entry.owner)?;
        Ok(entry.status.clone())
    }
    pub fn cancel(&self, owner: u64, administrator: bool, id: u64) -> JobResult<()> {
        let mut state = self.shared.state.lock().unwrap();
        prune(&mut state);
        let entry = state
            .entries
            .get_mut(&id)
            .ok_or_else(|| error(ErrorCode::NotFound, "Job not found"))?;
        authorize(owner, administrator, entry.owner)?;
        if entry.finished.is_some() {
            return Ok(());
        }
        if !entry.cancellable {
            return Err(error(
                ErrorCode::Conflict,
                "Job has entered its commit phase",
            ));
        }
        entry.stop.store(true, Ordering::Release);
        drop_queued_cancelled(&mut state);
        self.shared.ready.notify_all();
        Ok(())
    }
    pub fn disconnect(&self, owner: u64) {
        let mut state = self.shared.state.lock().unwrap();
        for entry in state.entries.values().filter(|e| {
            e.owner == owner
                && e.disconnect == DisconnectPolicy::Cancel
                && e.cancellable
                && e.finished.is_none()
        }) {
            entry.stop.store(true, Ordering::Release);
        }
        drop_queued_cancelled(&mut state);
        self.shared.ready.notify_all();
    }
    /// Signal only; never wait for workers (restore itself runs on a worker).
    pub fn cancel_epoch(&self, epoch: &str) {
        let mut state = self.shared.state.lock().unwrap();
        for entry in state
            .entries
            .values()
            .filter(|e| e.epoch.as_deref() == Some(epoch) && e.cancellable && e.finished.is_none())
        {
            entry.stop.store(true, Ordering::Release);
        }
        drop_queued_cancelled(&mut state);
        self.shared.ready.notify_all();
    }
    pub fn cleanup_expired(&self) {
        drop_queued_cancelled(&mut self.shared.state.lock().unwrap());
    }
    pub(crate) fn begin_shutdown(&mut self) -> Vec<JoinHandle<()>> {
        let mut state = self.shared.state.lock().unwrap();
        state.shutdown = true;
        for entry in state.entries.values().filter(|e| e.cancellable) {
            entry.stop.store(true, Ordering::Release);
        }
        drop_queued_cancelled(&mut state);
        self.shared.ready.notify_all();
        std::mem::take(&mut self.workers)
    }
    pub fn shutdown(&mut self) {
        for handle in self.begin_shutdown() {
            let _ = handle.join();
        }
    }
}
impl Drop for JobManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}
pub(crate) fn authorize(owner: u64, administrator: bool, expected: u64) -> JobResult<()> {
    if administrator || owner == expected {
        Ok(())
    } else {
        Err(error(
            ErrorCode::PermissionDenied,
            "Object belongs to another connection",
        ))
    }
}
fn prune(state: &mut State) {
    let mut completed: Vec<_> = state
        .entries
        .iter()
        .filter_map(|(&id, e)| e.finished.map(|t| (id, t)))
        .collect();
    completed.sort_unstable_by_key(|(_, t)| *t);
    let excess = completed.len().saturating_sub(100);
    for (index, (id, time)) in completed.into_iter().enumerate() {
        if index < excess || time.elapsed() >= Duration::from_secs(3600) {
            state.entries.remove(&id);
        }
    }
}
fn drop_queued_cancelled(state: &mut State) {
    state.queue.retain(|pending| {
        let entry = state.entries.get_mut(&pending.id).unwrap();
        if entry.deadline.is_some_and(|at| Instant::now() >= at) {
            entry.stop.store(true, Ordering::Release);
            entry.status.state = JobState::Failed;
            entry.status.error = Some(error(
                ErrorCode::QueryExpired,
                "Job lease expired before execution",
            ));
            entry.finished = Some(Instant::now());
            false
        } else if entry.stop.load(Ordering::Acquire) {
            entry.status.state = JobState::Cancelled;
            entry.status.error = Some(error(
                ErrorCode::Cancelled,
                "Job cancelled before execution",
            ));
            entry.finished = Some(Instant::now());
            false
        } else {
            true
        }
    });
}
fn worker(shared: Arc<Shared>) {
    loop {
        let (pending, context) = {
            let mut state = shared.state.lock().unwrap();
            while state.queue.is_empty() && !state.shutdown {
                state = shared.ready.wait(state).unwrap();
            }
            let Some(pending) = state.queue.pop_front() else {
                return;
            };
            let entry = state.entries.get_mut(&pending.id).unwrap();
            entry.status.state = JobState::Running;
            let context = JobContext {
                shared: shared.clone(),
                id: pending.id,
                stop: entry.stop.clone(),
            };
            (pending, context)
        };
        let result = context.check_cancelled().and_then(|()| {
            catch_unwind(AssertUnwindSafe(|| (pending.work)(context)))
                .unwrap_or_else(|_| Err(error(ErrorCode::Internal, "Job worker panicked")))
        });
        let mut state = shared.state.lock().unwrap();
        let entry = state.entries.get_mut(&pending.id).unwrap();
        match result {
            Ok(artifact) => {
                entry.status.state = JobState::Succeeded;
                entry.status.artifact_id = artifact;
            }
            Err(e) => {
                entry.status.state = if e.code == ErrorCode::Cancelled {
                    JobState::Cancelled
                } else {
                    JobState::Failed
                };
                entry.status.error = Some(e);
            }
        }
        entry.finished = Some(Instant::now());
        prune(&mut state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    #[test]
    fn epoch_cancellation_and_lease_expiry_drop_queued_work_without_waiting_on_self() {
        let mut manager = JobManager::new(1, 8).unwrap();
        let (started, ready) = mpsc::sync_channel(1);
        let (resume, blocked) = mpsc::sync_channel(1);
        manager
            .submit(
                1,
                true,
                JobKind::Restore,
                Some(JobKey::Restore),
                DisconnectPolicy::Continue,
                move |context| {
                    // A restore running on this same worker must never wait for its queued children.
                    started.send(context.shared.clone()).unwrap();
                    blocked.recv().unwrap();
                    Ok(None)
                },
            )
            .unwrap();
        let worker_shared = ready.recv().unwrap();
        struct Dropped(Arc<AtomicBool>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let epoch_drop = Arc::new(AtomicBool::new(false));
        let captured = Dropped(epoch_drop.clone());
        let old = manager
            .submit_bound(
                1,
                true,
                JobKind::DeviceScan,
                Some(JobKey::DeviceScan(1)),
                DisconnectPolicy::Cancel,
                Some("old".into()),
                None,
                move |_| {
                    let _captured = captured;
                    panic!("queued old scan executed")
                },
            )
            .unwrap();
        let expiry_drop = Arc::new(AtomicBool::new(false));
        let captured = Dropped(expiry_drop.clone());
        let expired = manager
            .submit_bound(
                1,
                false,
                JobKind::HistoryExport,
                None,
                DisconnectPolicy::Cancel,
                Some("new".into()),
                Some(Instant::now() - Duration::from_secs(1)),
                move |_| {
                    let _captured = captured;
                    panic!("expired export executed")
                },
            )
            .unwrap();
        manager.cancel_epoch("old");
        manager.cleanup_expired();
        assert!(epoch_drop.load(Ordering::Acquire));
        assert!(expiry_drop.load(Ordering::Acquire));
        assert_eq!(
            manager.get(1, true, old.job_id).unwrap().state,
            JobState::Cancelled
        );
        let status = manager.get(1, false, expired.job_id).unwrap();
        assert_eq!(status.state, JobState::Failed);
        assert_eq!(status.error.unwrap().code, ErrorCode::QueryExpired);
        // Manager cancellation only mutates state; the currently running restore remains active.
        assert!(worker_shared.state.lock().unwrap().queue.is_empty());
        resume.send(()).unwrap();
        manager.shutdown();
    }
}
