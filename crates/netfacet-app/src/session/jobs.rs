//! Job ownership, cancellation and artifact completion.
use crate::NetFacetApp;
use crate::pipe_client::{JobPurpose, PipeCommand};
use crate::state::{ActiveJobEntry, BackendMode, JobOwner};
use gpui_kit::{Context, Window};
use netfacet_protocol::{ApiError, ErrorCode, JobAccepted, JobKind, JobState, JobStatus, Request};
use std::path::PathBuf;

fn purpose_to_job_kind(purpose: JobPurpose) -> JobKind {
    match purpose {
        JobPurpose::DeviceScan => JobKind::DeviceScan,
        JobPurpose::SrumImport => JobKind::SrumImport,
        JobPurpose::HistoryExport => JobKind::HistoryExport,
        JobPurpose::DiagnosticsExport => JobKind::DiagnosticsExport,
        JobPurpose::Backup => JobKind::Backup,
        JobPurpose::Restore => JobKind::Restore,
    }
}

impl NetFacetApp {
    pub fn submit_cancel_job(&mut self, job_id: u64, _window: &mut Window, cx: &mut Context<Self>) {
        if self.vm.data.mode == BackendMode::DemoMock {
            let _ = self.vm.data.handle_mock(Request::JobsCancel { job_id });
            self.vm.view.active_jobs.remove(&job_id);
            self.vm.view.devices_scanning = self
                .vm
                .view
                .active_job_for(JobPurpose::DeviceScan)
                .is_some();
            self.vm.view.status_toast = Some(format!("已取消任务 #{job_id}"));
            cx.notify();
            return;
        }
        let owner = self
            .vm
            .view
            .active_jobs
            .get(&job_id)
            .map(|e| e.owner)
            .unwrap_or(JobOwner::MainPipe);
        match owner {
            JobOwner::ElevatedHelper => {
                if let Some(session) = self.session.elevated.as_ref() {
                    session.handle.cancel_job(job_id);
                    self.vm.view.status_toast = Some(format!(
                        "已通过 UAC 提权通道请求取消任务 #{job_id}，等待服务端确认终态…"
                    ));
                } else {
                    self.vm.view.status_toast =
                        Some(format!("提权助手会话已结束，无法取消任务 #{job_id}"));
                }
            }
            JobOwner::MainPipe => {
                // `Request::JobsCancel` is owner-callable for BOTH standard and elevated clients;
                // NEVER route owner cancellation through UAC!
                if let Some(pipe) = self.session.pipe() {
                    pipe.send(PipeCommand::CancelJob { job_id });
                    self.vm.view.status_toast = Some(format!("正在请求取消任务 #{job_id}…"));
                }
            }
        }
        cx.notify();
    }

    fn track_job(&mut self, job_id: u64, purpose: JobPurpose, cx: &mut Context<Self>) {
        let dest_path = self.vm.view.pending_export_dests.remove(&purpose);
        self.vm.view.active_jobs.insert(
            job_id,
            ActiveJobEntry {
                job_id,
                purpose,
                owner: JobOwner::MainPipe,
                cancelling: false,
                status: JobStatus {
                    job_id,
                    kind: purpose_to_job_kind(purpose),
                    state: JobState::Queued,
                    completed_units: 0,
                    total_units: None,
                    artifact_id: None,
                    error: None,
                },
                dest_path,
            },
        );
        if let Some(pipe) = self.session.pipe() {
            pipe.send(PipeCommand::PollJob { job_id });
        }
        cx.notify();
    }

    pub(crate) fn apply_job_accepted(
        &mut self,
        purpose: JobPurpose,
        result: Result<JobAccepted, ApiError>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(job) => {
                if purpose == JobPurpose::HistoryExport {
                    self.history_export_accepted();
                }
                self.track_job(job.job_id, purpose, cx);
            }
            Err(err) => {
                if purpose == JobPurpose::DeviceScan {
                    self.vm.view.devices_scanning = self
                        .vm
                        .view
                        .active_job_for(JobPurpose::DeviceScan)
                        .is_some();
                    if err.code == ErrorCode::RangeTooLarge {
                        self.vm.view.devices_scan_cidr_error =
                            Some(format!("{}（请缩小扫描 CIDR 范围，例如 /24）", err.message));
                    }
                }
                if purpose == JobPurpose::SrumImport {
                    self.vm.data.srum_error = Some(err.message.clone());
                }
                if purpose == JobPurpose::HistoryExport {
                    if self.handle_history_export_rejection(&err.code) {
                        return;
                    }
                }
                self.vm.view.status_toast = Some(format!("启动后台任务失败：{}", err.message));
            }
        }
    }

    pub(crate) fn apply_job_status(
        &mut self,
        job_id: u64,
        result: Result<JobStatus, ApiError>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(st) => {
                let purpose = self
                    .vm
                    .view
                    .active_jobs
                    .get(&job_id)
                    .map(|j| j.purpose)
                    .unwrap_or(JobPurpose::DeviceScan);
                match st.state {
                    JobState::Queued | JobState::Running => {
                        if let Some(entry) = self.vm.view.active_jobs.get_mut(&job_id) {
                            entry.status = st;
                        }
                    }
                    JobState::Succeeded => {
                        let dest = self
                            .vm
                            .view
                            .active_jobs
                            .remove(&job_id)
                            .and_then(|e| e.dest_path);
                        self.vm.view.devices_scanning = self
                            .vm
                            .view
                            .active_job_for(JobPurpose::DeviceScan)
                            .is_some();
                        match purpose {
                            JobPurpose::DeviceScan => {
                                self.vm.view.status_toast = Some("局域网扫描已完成".into());
                                self.request_devices_if_live();
                            }
                            JobPurpose::SrumImport => {
                                self.vm.view.status_toast = Some("SRUM 历史导入任务已完成".into());
                                if let Some(pipe) = self.session.pipe() {
                                    pipe.send(PipeCommand::FetchSrumStatus);
                                }
                            }
                            JobPurpose::Backup
                            | JobPurpose::DiagnosticsExport
                            | JobPurpose::HistoryExport => {
                                if let (Some(artifact_id), Some(dest_path)) = (st.artifact_id, dest)
                                {
                                    if let Some(pipe) = self.session.pipe() {
                                        pipe.send(PipeCommand::DownloadArtifact {
                                            artifact_id,
                                            dest_path,
                                        });
                                    }
                                }
                            }
                            JobPurpose::Restore => {
                                self.vm.view.status_toast = Some("数据库恢复已完成".into());
                                self.refresh_after_mutation(cx);
                            }
                        }
                    }
                    JobState::Failed => {
                        self.vm.view.active_jobs.remove(&job_id);
                        self.vm.view.devices_scanning = self
                            .vm
                            .view
                            .active_job_for(JobPurpose::DeviceScan)
                            .is_some();
                        let err_code = st.error.as_ref().map(|e| e.code);
                        let msg = st
                            .error
                            .map(|e| e.message)
                            .unwrap_or_else(|| "未知错误".into());
                        if purpose == JobPurpose::DeviceScan
                            && err_code == Some(ErrorCode::RangeTooLarge)
                        {
                            self.vm.view.devices_scan_cidr_error =
                                Some(format!("{msg}（请缩小扫描 CIDR 范围，例如 /24）"));
                        }
                        if purpose == JobPurpose::SrumImport {
                            self.vm.data.srum_error = Some(msg.clone());
                            if let Some(pipe) = self.session.pipe() {
                                pipe.send(PipeCommand::FetchSrumStatus);
                            }
                        }
                        self.vm.view.status_toast = Some(format!("后台任务失败：{msg}"));
                    }
                    JobState::Cancelled => {
                        self.vm.view.active_jobs.remove(&job_id);
                        self.vm.view.devices_scanning = self
                            .vm
                            .view
                            .active_job_for(JobPurpose::DeviceScan)
                            .is_some();
                        self.vm.view.status_toast = Some(format!("后台任务 #{job_id} 已确认取消"));
                    }
                }
            }
            Err(err) => {
                if err.code == ErrorCode::NotFound {
                    self.vm.view.active_jobs.remove(&job_id);
                    self.vm.view.devices_scanning = self
                        .vm
                        .view
                        .active_job_for(JobPurpose::DeviceScan)
                        .is_some();
                }
                self.vm.view.status_toast =
                    Some(format!("查询任务 #{job_id} 状态失败：{}", err.message));
            }
        }
    }

    pub(crate) fn apply_job_cancelled(&mut self, job_id: u64, result: Result<(), ApiError>) {
        match result {
            Ok(()) => {
                if let Some(entry) = self.vm.view.active_jobs.get_mut(&job_id) {
                    entry.cancelling = true;
                }
                self.vm.view.status_toast =
                    Some(format!("已提交取消任务 #{job_id}，等待服务端确认终态…"));
            }
            Err(err) => {
                if let Some(entry) = self.vm.view.active_jobs.get_mut(&job_id) {
                    entry.cancelling = false;
                }
                self.vm.view.status_toast = Some(format!(
                    "取消任务 #{job_id} 返回错误（继续追踪直至终态）：{}",
                    err.message
                ));
            }
        }
        if self.vm.view.active_jobs.contains_key(&job_id) {
            if let Some(pipe) = self.session.pipe() {
                pipe.send(PipeCommand::PollJob { job_id });
            }
        }
    }

    pub(crate) fn apply_artifact_download(
        &mut self,
        dest_path: PathBuf,
        result: Result<u64, String>,
    ) {
        match result {
            Ok(bytes) => {
                self.vm.view.last_exported_path = Some(dest_path.clone());
                self.vm.view.status_toast = Some(format!(
                    "已保存导出文件（{bytes} 字节）至 {}",
                    dest_path.display()
                ));
            }
            Err(err) => {
                self.vm.view.status_toast = Some(format!("下载导出文件失败：{err}"));
            }
        }
    }

    pub(crate) fn apply_restore_commit(
        &mut self,
        res: Result<JobAccepted, String>,
        cx: &mut Context<Self>,
    ) {
        self.vm.view.restore_upload_progress = None;
        match res {
            Ok(job) => {
                self.track_job(job.job_id, JobPurpose::Restore, cx);
                self.vm.view.status_toast = Some("备份文件上传完成，正在提交恢复任务…".into());
            }
            Err(err) => {
                self.vm.view.status_toast = Some(format!("恢复数据库失败：{err}"));
            }
        }
    }
}
