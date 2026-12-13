//! UAC confirmation, elevated helper lifetime and streamed outcomes.
use super::Running;
use crate::NetFacetApp;
use crate::elevation::{
    ElevatedAction, ElevatedOutcome, ElevatedSessionHandle, ElevatedUiEvent,
    request_requires_admin, start_uac_elevated_session,
};
use crate::pipe_client::{JobPurpose, PipeCommand, WakeSignal};
use crate::state::{ActiveJobEntry, BackendMode, JobOwner};
use crate::views::dialogs::open_uac_confirm_dialog;
use gpui_kit::{Context, Window};
use netfacet_protocol::{ErrorCode, JobKind, JobState, JobStatus, Outcome, Reply, Request};
use std::sync::Arc;

impl NetFacetApp {
    /// Central mutation dispatcher enforcing the standard-user UAC boundary:
    /// - DemoMock: executes against the complete 48-method `MockBackend`.
    /// - LiveService + `manage_machine`: sends the typed `PipeCommand`.
    /// - LiveService + read-only (`!manage_machine`) on an admin `Request`: opens explicit one-shot UAC dialog.
    pub(crate) fn send_or_uac(
        &mut self,
        request: Request,
        pipe_cmd: PipeCommand,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if self.vm.data.mode == BackendMode::DemoMock {
            match self.vm.data.handle_mock(request) {
                Outcome::Ok(reply) => {
                    self.apply_mock_reply(reply, cx);
                }
                Outcome::Error(err) => {
                    self.vm.view.status_toast = Some(format!("操作失败：{}", err.message));
                }
            }
            cx.notify();
            return;
        }
        if !self.vm.data.connection.is_connected() {
            self.vm.view.status_toast = Some("未连接到 NetFacetService，无法执行此操作".into());
            cx.notify();
            return;
        }
        if request_requires_admin(&request) && !self.vm.data.connection.can_manage_machine() {
            let action = ElevatedAction::from_request(request);
            if let Some(win) = window {
                let pal = self.current_palette();
                let weak = cx.entity().downgrade();
                open_uac_confirm_dialog(weak, action, pal, win, cx);
            } else {
                self.vm.view.status_toast =
                    Some("当前为标准用户只读连接，需要通过一次性 UAC 管理员确认后执行".into());
            }
            cx.notify();
            return;
        }
        if let Some(pipe) = self.session.pipe() {
            pipe.send(pipe_cmd);
        }
    }

    pub(crate) fn apply_mock_reply(&mut self, reply: Reply, cx: &mut Context<Self>) {
        match reply {
            Reply::Mutation(m) => {
                self.vm.data.rule_revision = m.revision;
                self.vm.view.status_toast = Some("已提交变更并刷新视图".into());
            }
            Reply::Settings(snap) => {
                self.vm.data.service_settings = Some(snap);
                self.vm.view.status_toast = Some("已更新服务设置".into());
            }
            Reply::Ack => {
                self.vm.view.status_toast = Some("操作已完成".into());
            }
            _ => {}
        }
        self.vm.data.refresh_all(&self.vm.query);
        self.sync_all_tables(cx);
    }

    pub fn run_uac_elevated_action(&mut self, action: ElevatedAction, cx: &mut Context<Self>) {
        if self.vm.view.uac_elevating || self.session.elevated.is_some() {
            self.vm.view.status_toast =
                Some("已有一个 UAC 管理员操作正在执行中，请等待完成".into());
            cx.notify();
            return;
        }
        let wake = WakeSignal::new();
        let session = if let Some(factory) = &self.session.elevated_session_factory {
            factory(&action, Arc::clone(&wake))
        } else {
            start_uac_elevated_session(action, Arc::clone(&wake))
        };
        self.vm.view.uac_elevating = true;
        self.vm.view.status_toast = Some("正在等待 Windows UAC 管理员确认…".into());
        cx.notify();

        let task = cx.spawn(async move |this, cx| {
            loop {
                wake.wait().await;
                let mut finished = false;
                let keep_going = this
                    .update(cx, |app, cx| {
                        let events = app
                            .session
                            .elevated
                            .as_ref()
                            .map(|s| &s.handle)
                            .map(ElevatedSessionHandle::drain_events)
                            .unwrap_or_default();
                        for ev in events {
                            if app.apply_elevated_ui_event(ev, cx) {
                                finished = true;
                            }
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !keep_going || finished {
                    break;
                }
            }
        });
        self.session.elevated = Some(Running {
            _pump: task,
            handle: session,
        });
    }

    /// Applies one streamed event from an active UAC elevated helper session.
    /// Returns `true` when the session reached a terminal `Finished` outcome.
    fn apply_elevated_ui_event(&mut self, ev: ElevatedUiEvent, cx: &mut Context<Self>) -> bool {
        match ev {
            ElevatedUiEvent::JobAccepted(job) => {
                let purpose = match job.kind {
                    JobKind::DeviceScan => JobPurpose::DeviceScan,
                    JobKind::SrumImport => JobPurpose::SrumImport,
                    JobKind::HistoryExport => JobPurpose::HistoryExport,
                    JobKind::DiagnosticsExport => JobPurpose::DiagnosticsExport,
                    JobKind::Backup => JobPurpose::Backup,
                    JobKind::Restore => JobPurpose::Restore,
                };
                if purpose == JobPurpose::DeviceScan {
                    self.vm.view.devices_scanning = true;
                }
                self.vm.view.active_jobs.insert(
                    job.job_id,
                    ActiveJobEntry {
                        job_id: job.job_id,
                        purpose,
                        owner: JobOwner::ElevatedHelper,
                        cancelling: false,
                        status: JobStatus {
                            job_id: job.job_id,
                            kind: job.kind,
                            state: JobState::Queued,
                            completed_units: 0,
                            total_units: None,
                            artifact_id: None,
                            error: None,
                        },
                        dest_path: None,
                    },
                );
                self.vm.view.status_toast =
                    Some(format!("已通过 UAC 管理员通道启动任务 #{}…", job.job_id));
                false
            }
            ElevatedUiEvent::JobProgress(st) => {
                if let Some(entry) = self.vm.view.active_jobs.get_mut(&st.job_id) {
                    entry.status = st;
                }
                false
            }
            ElevatedUiEvent::CancelResult { job_id, result } => {
                match result {
                    Ok(()) => {
                        if let Some(entry) = self.vm.view.active_jobs.get_mut(&job_id) {
                            entry.cancelling = true;
                        }
                        self.vm.view.status_toast =
                            Some(format!("正在取消提权任务 #{job_id}（等待服务端确认终态）…"));
                    }
                    Err(err) => {
                        if let Some(entry) = self.vm.view.active_jobs.get_mut(&job_id) {
                            entry.cancelling = false;
                        }
                        self.vm.view.status_toast = Some(format!(
                            "取消提权任务 #{job_id} 失败（任务仍在运行）：{}",
                            err.message
                        ));
                    }
                }
                false
            }
            ElevatedUiEvent::RestoreUploadProgress {
                sent_bytes,
                total_bytes,
            } => {
                self.vm.view.restore_upload_progress = Some((sent_bytes, total_bytes));
                false
            }
            ElevatedUiEvent::Finished(outcome) => {
                self.vm.view.uac_elevating = false;
                self.vm.view.restore_upload_progress = None;
                self.session.elevated = None;
                let helper_job_ids: Vec<(u64, JobPurpose)> = self
                    .vm
                    .view
                    .active_jobs
                    .iter()
                    .filter(|(_, e)| e.owner == JobOwner::ElevatedHelper)
                    .map(|(id, e)| (*id, e.purpose))
                    .collect();
                for (jid, purpose) in helper_job_ids {
                    self.vm.view.active_jobs.remove(&jid);
                    if purpose == JobPurpose::DeviceScan {
                        self.vm.view.devices_scanning = false;
                    }
                }
                match outcome {
                    ElevatedOutcome::Replied(out) => match out {
                        Outcome::Ok(reply) => {
                            if let Reply::Settings(snap) = reply {
                                self.vm.data.service_settings = Some(snap);
                                self.vm.view.status_toast =
                                    Some("已通过一次性 UAC 管理员确认更新服务设置".into());
                            } else {
                                self.vm.view.status_toast =
                                    Some("已通过一次性 UAC 管理员模式完成操作".into());
                            }
                            self.refresh_after_mutation(cx);
                        }
                        Outcome::Error(err) => {
                            if err.code == ErrorCode::RangeTooLarge {
                                self.vm.view.devices_scan_cidr_error = Some(format!(
                                    "{}（请缩小扫描 CIDR 范围，例如 /24）",
                                    err.message
                                ));
                            }
                            if self.vm.data.connection.is_connected() {
                                if let Some(pipe) = self.session.pipe() {
                                    pipe.send(PipeCommand::FetchSettings);
                                }
                            }
                            self.vm.view.status_toast =
                                Some(format!("管理员操作失败：{}", err.message));
                        }
                    },
                    ElevatedOutcome::JobCompleted { status } => {
                        match status.state {
                            JobState::Succeeded => {
                                self.vm.view.status_toast = Some(match status.kind {
                                    JobKind::DeviceScan => "局域网扫描已完成（UAC 通道）".into(),
                                    JobKind::SrumImport => "SRUM 历史导入已完成（UAC 通道）".into(),
                                    _ => format!("管理员任务 #{} 已完成", status.job_id),
                                });
                            }
                            JobState::Cancelled => {
                                self.vm.view.status_toast =
                                    Some(format!("管理员任务 #{} 已取消", status.job_id));
                            }
                            JobState::Failed | JobState::Queued | JobState::Running => {
                                let msg = status
                                    .error
                                    .as_ref()
                                    .map(|e| e.message.clone())
                                    .unwrap_or_else(|| format!("{:?}", status.state));
                                if status.kind == JobKind::SrumImport {
                                    self.vm.data.srum_error = Some(msg.clone());
                                }
                                if status.kind == JobKind::DeviceScan
                                    && status
                                        .error
                                        .as_ref()
                                        .is_some_and(|e| e.code == ErrorCode::RangeTooLarge)
                                {
                                    self.vm.view.devices_scan_cidr_error =
                                        Some(format!("{msg}（请缩小扫描 CIDR 范围，例如 /24）"));
                                }
                                self.vm.view.status_toast = Some(format!("管理员任务失败：{msg}"));
                            }
                        }
                        self.refresh_after_mutation(cx);
                    }
                    ElevatedOutcome::BackupSaved {
                        dest_path,
                        bytes_written,
                    } => {
                        self.vm.view.last_exported_path = Some(dest_path.clone());
                        self.vm.view.status_toast = Some(format!(
                            "已通过 UAC 管理员流式备份数据库（{bytes_written} 字节）至 {}",
                            dest_path.display()
                        ));
                    }
                    ElevatedOutcome::BackupStreamCompleted { bytes_sent } => {
                        self.vm.view.status_toast =
                            Some(format!("已完成数据库备份流传输（{bytes_sent} 字节）"));
                    }
                    ElevatedOutcome::RestoreCompleted { state, error, .. } => {
                        if state == JobState::Succeeded {
                            self.vm.view.status_toast =
                                Some("已通过 UAC 管理员模式完成数据库恢复".into());
                        } else {
                            let msg = error
                                .map(|e| e.message)
                                .unwrap_or_else(|| format!("{state:?}"));
                            self.vm.view.status_toast =
                                Some(format!("UAC 数据库恢复未成功：{msg}"));
                        }
                        self.refresh_after_mutation(cx);
                    }
                    ElevatedOutcome::CancelledByUser => {
                        self.vm.view.status_toast =
                            Some("已取消 UAC 管理员提权，未执行修改".into());
                    }
                    ElevatedOutcome::FailedBeforeSend(detail) => {
                        self.vm.view.status_toast = Some(format!("UAC 管理员操作未发送：{detail}"));
                    }
                    ElevatedOutcome::UnknownAfterSend(detail) => {
                        self.vm.view.status_toast = Some(format!(
                            "警告：管理员请求结果未知（已按安全策略禁止自动重放）：{detail}"
                        ));
                        self.refresh_after_mutation(cx);
                    }
                }
                true
            }
        }
    }
}
