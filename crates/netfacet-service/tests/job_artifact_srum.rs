#![cfg(windows)]
use netfacet_protocol::{ErrorCode, JobKind, JobState};
use netfacet_service::jobs::{DisconnectPolicy, JobContext, JobKey, JobManager};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

fn wait(manager: &JobManager, owner: u64, id: u64) -> netfacet_protocol::JobStatus {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let status = manager.get(owner, false, id).unwrap();
        if matches!(
            status.state,
            JobState::Succeeded | JobState::Failed | JobState::Cancelled
        ) {
            return status;
        }
        assert!(Instant::now() < deadline, "job did not finish");
        std::thread::yield_now();
    }
}
#[test]
fn queue_owner_cancel_and_commit_are_real() {
    let manager = JobManager::new(1, 2).unwrap();
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let first = manager
        .submit(
            7,
            true,
            JobKind::SrumImport,
            Some(JobKey::SrumImport),
            DisconnectPolicy::Continue,
            move |ctx| {
                ctx.progress(12, None);
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                ctx.check_cancelled()?;
                Ok(None)
            },
        )
        .unwrap();
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let busy = manager
        .submit(
            7,
            true,
            JobKind::SrumImport,
            Some(JobKey::SrumImport),
            DisconnectPolicy::Continue,
            |_| Ok(None),
        )
        .unwrap_err();
    assert_eq!(busy.related_job_id, Some(first.job_id));
    assert_eq!(
        manager.get(8, false, first.job_id).unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    let queued = manager
        .submit(
            7,
            false,
            JobKind::HistoryExport,
            None,
            DisconnectPolicy::Cancel,
            |_| panic!("cancelled work must not run"),
        )
        .unwrap();
    assert_eq!(
        manager
            .submit(
                7,
                false,
                JobKind::DiagnosticsExport,
                None,
                DisconnectPolicy::Cancel,
                |_| Ok(None)
            )
            .unwrap_err()
            .code,
        ErrorCode::Busy
    );
    assert_eq!(
        manager.cancel(8, false, queued.job_id).unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    manager.cancel(8, true, queued.job_id).unwrap();
    release_tx.send(()).unwrap();
    assert_eq!(wait(&manager, 7, first.job_id).state, JobState::Succeeded);
    assert_eq!(wait(&manager, 7, queued.job_id).state, JobState::Cancelled);

    let (sealed_tx, sealed_rx) = mpsc::sync_channel(1);
    let (finish_tx, finish_rx) = mpsc::sync_channel(1);
    let committed = manager
        .submit(
            7,
            true,
            JobKind::Restore,
            Some(JobKey::Restore),
            DisconnectPolicy::Continue,
            move |ctx: JobContext| {
                ctx.seal_commit()?;
                sealed_tx.send(()).unwrap();
                finish_rx.recv().unwrap();
                Ok(None)
            },
        )
        .unwrap();
    sealed_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(
        manager.cancel(7, true, committed.job_id).unwrap_err().code,
        ErrorCode::Conflict
    );
    finish_tx.send(()).unwrap();
    assert_eq!(
        wait(&manager, 7, committed.job_id).state,
        JobState::Succeeded
    );
}

#[test]
fn disconnected_exports_cancel_and_failures_stay_failures() {
    let manager = JobManager::new(1, 2).unwrap();
    let (started_tx, started_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let id = manager
        .submit(
            2,
            false,
            JobKind::HistoryExport,
            None,
            DisconnectPolicy::Cancel,
            move |ctx| {
                started_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                ctx.check_cancelled()?;
                Ok(None)
            },
        )
        .unwrap()
        .job_id;
    started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    manager.disconnect(2);
    release_tx.send(()).unwrap();
    assert_eq!(wait(&manager, 2, id).state, JobState::Cancelled);
    let id = manager
        .submit(
            2,
            false,
            JobKind::DiagnosticsExport,
            None,
            DisconnectPolicy::Cancel,
            |_| {
                Err(netfacet_service::jobs::error(
                    ErrorCode::StorageUnavailable,
                    "disk failed",
                ))
            },
        )
        .unwrap()
        .job_id;
    assert_eq!(
        wait(&manager, 2, id).error.unwrap().code,
        ErrorCode::StorageUnavailable
    );
    assert_eq!(
        manager
            .submit(
                2,
                false,
                JobKind::Backup,
                None,
                DisconnectPolicy::Cancel,
                |_| Ok(None)
            )
            .unwrap_err()
            .code,
        ErrorCode::PermissionDenied
    );
}
