//! Explicit SRUM import, backup, restore and diagnostics export.
use crate::elevation::ElevatedAction;
use crate::pipe_client::{JobPurpose, PipeCommand};
use crate::state::BackendMode;
use crate::views::dialogs::{open_confirm_dialog, open_uac_confirm_dialog};
use crate::{NetFacetApp, default_export_dir};
use gpui_kit::{Context, Window};
use netfacet_protocol::{ApiError, Outcome, Reply, Request, SrumStatus};
use std::path::PathBuf;

impl NetFacetApp {
    pub fn submit_srum_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.vm.data.mode == BackendMode::DemoMock {
            match self.vm.data.handle_mock(Request::SrumImport) {
                Outcome::Ok(Reply::Job(job)) => {
                    self.vm.data.refresh_all(&self.vm.query);
                    self.vm.view.status_toast =
                        Some(format!("SRUM 导入已完成（任务 #{}）", job.job_id));
                }
                Outcome::Error(err) => {
                    self.vm.data.srum_error = Some(err.message.clone());
                    self.vm.view.status_toast = Some(format!("SRUM 导入失败：{}", err.message));
                }
                _ => {}
            }
            cx.notify();
            return;
        }
        if !self.vm.data.connection.is_connected() {
            self.vm.view.status_toast = Some("未连接到 NetFacetService，无法导入 SRUM".into());
            cx.notify();
            return;
        }
        if !self.vm.data.connection.can_manage_machine() {
            let pal = self.current_palette();
            let weak = cx.entity().downgrade();
            open_uac_confirm_dialog(
                weak,
                ElevatedAction::RunJob {
                    request: Request::SrumImport,
                },
                pal,
                window,
                cx,
            );
            return;
        }
        if let Some(pipe) = self.session.pipe() {
            pipe.send(PipeCommand::StartSrumImport);
            self.vm.view.status_toast = Some("已提交 SRUM 历史主动导入任务…".into());
        }
        cx.notify();
    }

    pub fn submit_storage_backup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let initial_dir = default_export_dir();
        let prompt_rx = cx.prompt_for_new_path(&initial_dir, Some("netfacet-backup.db"));
        let needs_uac = self.vm.data.mode == BackendMode::LiveService
            && self.vm.data.connection.is_connected()
            && !self.vm.data.connection.can_manage_machine();
        let pal = self.current_palette();

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(dest))) = prompt_rx.await {
                let _ = this.update_in(cx, |app, window, cx| {
                    if app.vm.data.mode == BackendMode::DemoMock {
                        match app.vm.data.handle_mock(Request::StorageBackup) {
                            Outcome::Ok(Reply::Job(job)) => {
                                if let Outcome::Ok(Reply::JobStatus(st)) = app
                                    .vm
                                    .data
                                    .handle_mock(Request::JobsGet { job_id: job.job_id })
                                {
                                    if let Some(art_id) = st.artifact_id {
                                        app.download_mock_artifact(art_id, dest, "数据库备份");
                                    }
                                }
                            }
                            Outcome::Error(err) => {
                                app.vm.view.status_toast =
                                    Some(format!("备份失败：{}", err.message));
                            }
                            _ => {}
                        }
                        cx.notify();
                        return;
                    }
                    if !app.vm.data.connection.is_connected() {
                        app.vm.view.status_toast =
                            Some("未连接到 NetFacetService，无法备份数据库".into());
                        cx.notify();
                        return;
                    }
                    if needs_uac {
                        let weak = cx.entity().downgrade();
                        open_uac_confirm_dialog(
                            weak,
                            ElevatedAction::BackupToPath { dest_path: dest },
                            pal,
                            window,
                            cx,
                        );
                        return;
                    }
                    app.vm
                        .view
                        .pending_export_dests
                        .insert(JobPurpose::Backup, dest);
                    if let Some(pipe) = app.session.pipe() {
                        pipe.send(PipeCommand::StartStorageBackup);
                        app.vm.view.status_toast = Some("正在创建数据库一致性快照备份…".into());
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn submit_storage_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt_rx = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择 NetFacet 数据库备份文件（.db）".into()),
        });
        let pal = self.current_palette();

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = prompt_rx.await {
                if let Some(src) = paths.into_iter().next() {
                    let _ = this.update_in(cx, |_app, window, cx| {
                        let weak = cx.entity().downgrade();
                        let src_disp = src.display().to_string();
                        open_confirm_dialog(
                            "确认从备份恢复数据库",
                            format!("即将分块上传并恢复备份文件：{src_disp}。恢复过程会替换当前历史数据库，是否继续？"),
                            "确认恢复",
                            pal,
                            window,
                            cx,
                            move |win, cx| {
                                let src_c = src.clone();
                                let _ = weak.update(cx, |this, cx| {
                                    this.execute_storage_restore(src_c, win, cx);
                                });
                            },
                        );
                    });
                }
            }
        })
        .detach();
    }

    fn execute_storage_restore(
        &mut self,
        source_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.vm.data.mode == BackendMode::DemoMock {
            match std::fs::read(&source_path) {
                Ok(bytes) => {
                    let total = bytes.len() as u64;
                    if let Outcome::Ok(Reply::Upload(up)) = self
                        .vm
                        .data
                        .handle_mock(Request::StorageRestoreBegin { size_bytes: total })
                    {
                        for (i, chunk) in bytes.chunks(65536).enumerate() {
                            let _ = self.vm.data.handle_mock(Request::StorageRestoreWrite {
                                upload_id: up.upload_id.clone(),
                                offset: (i * 65536) as u64,
                                data: chunk.to_vec(),
                            });
                        }
                        match self.vm.data.handle_mock(Request::StorageRestoreCommit {
                            upload_id: up.upload_id,
                        }) {
                            Outcome::Ok(_) => {
                                self.vm.view.status_toast = Some(format!(
                                    "已从 {} 恢复数据库（{} 字节）",
                                    source_path.display(),
                                    total
                                ));
                            }
                            Outcome::Error(err) => {
                                self.vm.view.status_toast =
                                    Some(format!("恢复失败：{}", err.message));
                            }
                        }
                    }
                }
                Err(err) => {
                    self.vm.view.status_toast = Some(format!("读取备份文件失败：{err}"));
                }
            }
            cx.notify();
            return;
        }
        if !self.vm.data.connection.is_connected() {
            self.vm.view.status_toast = Some("未连接到 NetFacetService，无法恢复数据库".into());
            cx.notify();
            return;
        }
        if !self.vm.data.connection.can_manage_machine() {
            let pal = self.current_palette();
            let weak = cx.entity().downgrade();
            open_uac_confirm_dialog(
                weak,
                ElevatedAction::RestoreFromPath {
                    src_path: source_path,
                },
                pal,
                window,
                cx,
            );
            return;
        }
        if let Some(pipe) = self.session.pipe() {
            pipe.send(PipeCommand::UploadRestore {
                src_path: source_path,
            });
            self.vm.view.status_toast = Some("正在通过命名管道分块上传数据库备份…".into());
        }
        cx.notify();
    }

    pub fn submit_export_diagnostics(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let initial_dir = default_export_dir();
        let prompt_rx = cx.prompt_for_new_path(&initial_dir, Some("netfacet-diagnostics.json"));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(dest))) = prompt_rx.await {
                let _ = this.update(cx, |app, cx| {
                    if app.vm.data.mode == BackendMode::DemoMock {
                        if let Outcome::Ok(Reply::Job(job)) =
                            app.vm.data.handle_mock(Request::DiagnosticsExport)
                        {
                            if let Outcome::Ok(Reply::JobStatus(st)) = app
                                .vm
                                .data
                                .handle_mock(Request::JobsGet { job_id: job.job_id })
                            {
                                if let Some(art_id) = st.artifact_id {
                                    app.download_mock_artifact(art_id, dest, "运行诊断包");
                                }
                            }
                        }
                        cx.notify();
                        return;
                    }
                    if !app.vm.data.connection.is_connected() {
                        app.vm.view.status_toast =
                            Some("未连接到 NetFacetService，无法导出诊断包".into());
                        cx.notify();
                        return;
                    }
                    app.vm
                        .view
                        .pending_export_dests
                        .insert(JobPurpose::DiagnosticsExport, dest);
                    if let Some(pipe) = app.session.pipe() {
                        pipe.send(PipeCommand::StartDiagnosticsExport);
                        app.vm.view.status_toast = Some("正在生成运行诊断包…".into());
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(crate) fn download_mock_artifact(
        &mut self,
        artifact_id: String,
        dest: PathBuf,
        label: &str,
    ) {
        let mut out = Vec::new();
        let mut offset = 0u64;
        loop {
            match self.vm.data.handle_mock(Request::ArtifactsRead {
                artifact_id: artifact_id.clone(),
                offset,
                max_bytes: 65536,
            }) {
                Outcome::Ok(Reply::Artifact(chunk)) => {
                    offset = offset.saturating_add(chunk.data.len() as u64);
                    out.extend_from_slice(&chunk.data);
                    if chunk.eof || chunk.data.is_empty() {
                        break;
                    }
                }
                _ => break,
            }
        }
        let _ = self
            .vm
            .data
            .handle_mock(Request::ArtifactsRelease { artifact_id });
        match std::fs::write(&dest, &out) {
            Ok(()) => {
                self.vm.view.last_exported_path = Some(dest.clone());
                self.vm.view.status_toast = Some(format!(
                    "已导出{label}（{} 字节）至 {}",
                    out.len(),
                    dest.display()
                ));
            }
            Err(err) => {
                self.vm.view.status_toast = Some(format!("保存{label}失败：{err}"));
            }
        }
    }

    pub(crate) fn apply_srum_status(&mut self, res: Result<SrumStatus, ApiError>) {
        match res {
            Ok(st) => {
                self.vm.data.srum_error = st.error.as_ref().map(|e| e.message.clone());
                self.vm.data.srum_status = Some(st);
            }
            Err(err) => {
                self.vm.data.srum_error = Some(err.message);
            }
        }
    }

    pub(crate) fn apply_storage_retry(&mut self, res: Result<(), ApiError>) {
        match res {
            Ok(()) => {
                self.vm.view.status_toast = Some("已触发存储重试".into());
                if let Some(pipe) = self.session.pipe() {
                    pipe.send(PipeCommand::FetchDiagnostics);
                }
            }
            Err(err) => {
                self.vm.view.status_toast = Some(format!("存储重试失败：{}", err.message));
            }
        }
    }
}
