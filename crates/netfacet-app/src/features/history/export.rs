use std::path::PathBuf;

use super::PendingHistoryExport;
use crate::{
    NetFacetApp, default_export_dir,
    pipe_client::{JobPurpose, PipeCommand},
    state::{BackendMode, NavTab},
    views::history_page::build_history_dataset_result,
};
use gpui_kit::Context;
use netfacet_protocol::{ErrorCode, Grain, HistoryResult};
use netfacet_view_logic::history_nav::{
    Granularity, HistoryCsvOptions, HistoryView, history_export_columns,
};

impl NetFacetApp {
    pub fn trigger_live_history_export_to_path(
        &mut self,
        dest_path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if self.history.pending_export.is_some() {
            self.vm.view.status_toast = Some("正在确认上一笔历史导出请求，请稍后再导出".into());
            cx.notify();
            return;
        }
        if self.vm.data.mode != BackendMode::LiveService {
            return;
        }
        if !self.vm.data.connection.is_connected() {
            self.vm.view.status_toast = Some("未连接到 NetFacetService，无法导出历史 CSV".into());
            cx.notify();
            return;
        }
        if self.vm.data.history_loading {
            self.vm.view.status_toast =
                Some("历史数据仍在分页加载中，请等待完整加载后再导出 CSV".into());
            cx.notify();
            return;
        }
        if let Some(err) = self.vm.data.history_error.clone() {
            self.vm.view.status_toast = Some(format!("历史数据存在错误，无法导出 CSV：{err}"));
            cx.notify();
            return;
        }

        let view = self.vm.query.history_view;
        let expected_fp = match self.current_history_section_fingerprint(view) {
            Ok(fp) => fp,
            Err(err) => {
                self.vm.view.status_toast = Some(format!("历史查询范围无效，无法导出 CSV：{err}"));
                cx.notify();
                return;
            }
        };
        let fresh_snap = self
            .vm
            .data
            .history_sections
            .matching(view, &expected_fp)
            .filter(|snap| {
                !self
                    .vm
                    .data
                    .consumed_history_query_ids
                    .contains(&snap.result.query_id)
                    && snap.fetched_at.elapsed() < self.history.export_freshness_ttl
            })
            .cloned();

        if let Some(snap) = fresh_snap {
            self.submit_history_export(
                PendingHistoryExport {
                    dest_path,
                    view,
                    fingerprint: expected_fp,
                    waiting_query_seq: None,
                    submitted_query_id: None,
                    refreshed_once: false,
                },
                &snap.result,
                "正在从服务导出历史 CSV…",
            );
        } else {
            self.request_history_for_section(view, false);
            if self.vm.data.history_loading {
                self.history.pending_export = Some(PendingHistoryExport {
                    dest_path,
                    view,
                    fingerprint: expected_fp,
                    waiting_query_seq: Some(self.vm.data.history_query_seq),
                    submitted_query_id: None,
                    refreshed_once: true,
                });
                self.vm.view.status_toast =
                    Some("导出快照已使用或可能过期，正在刷新当前历史分区后导出…".into());
            } else {
                self.history.pending_export = None;
                self.vm.view.status_toast =
                    Some("无法刷新历史数据，请检查查询范围或连接状态".into());
            }
        }
        cx.notify();
    }

    pub(super) fn dispatch_pending_history_export_after_refresh(&mut self) {
        let Some(pending) = self.history.pending_export.take() else {
            return;
        };
        let Some(snap) = self
            .vm
            .data
            .history_sections
            .matching(pending.view, &pending.fingerprint)
            .cloned()
        else {
            self.vm.view.status_toast = Some("历史数据刷新后仍无对应分区快照，无法导出 CSV".into());
            return;
        };

        self.submit_history_export(pending, &snap.result, "已刷新历史视图，正在从服务导出 CSV…");
    }

    fn submit_history_export(
        &mut self,
        mut pending: PendingHistoryExport,
        res: &HistoryResult,
        status: &'static str,
    ) {
        let grain = match res.resolved_grain {
            Grain::Auto => Granularity::Auto,
            Grain::Hour => Granularity::Hour,
            Grain::Day => Granularity::Day,
            Grain::Week => Granularity::Week,
            Grain::Month => Granularity::Month,
        };
        let qid = res.query_id.clone();
        let columns = history_export_columns(pending.view, grain);
        pending.waiting_query_seq = None;
        pending.submitted_query_id = Some(qid.clone());
        self.vm
            .view
            .pending_export_dests
            .insert(JobPurpose::HistoryExport, pending.dest_path.clone());
        self.history.pending_export = Some(pending);
        if let Some(pipe) = self.session.pipe() {
            pipe.send(PipeCommand::StartHistoryExport {
                query_id: qid,
                columns,
            });

            self.vm.view.status_toast = Some(status.into());
        } else {
            self.history.pending_export = None;
            self.vm
                .view
                .pending_export_dests
                .remove(&JobPurpose::HistoryExport);
            self.vm.view.status_toast = Some("服务管道未连接，无法导出历史 CSV".into());
        }
    }

    pub(crate) fn history_export_accepted(&mut self) {
        if let Some(p) = self.history.pending_export.take() {
            if let Some(qid) = p.submitted_query_id {
                self.vm.data.consumed_history_query_ids.insert(qid);
            }
        }
        if self.vm.view.active_tab == NavTab::History {
            self.dispatch_history_background_fill_wave();
        }
    }

    /// Return true when the retry or its specific failure already supplied the status toast.
    pub(crate) fn handle_history_export_rejection(&mut self, code: &ErrorCode) -> bool {
        self.vm
            .view
            .pending_export_dests
            .remove(&JobPurpose::HistoryExport);

        if *code != ErrorCode::QueryExpired {
            self.history.cancel_pending_export();
            return false;
        }
        let Some(mut pending) = self.history.pending_export.take() else {
            return false;
        };
        if let Some(qid) = pending.submitted_query_id.take() {
            self.vm.data.consumed_history_query_ids.insert(qid);
        }
        let current_fp = self.current_history_section_fingerprint(pending.view).ok();
        if self.vm.query.history_view != pending.view
            || current_fp.as_ref() != Some(&pending.fingerprint)
        {
            self.vm.view.status_toast =
                Some("导出快照已过期且查询已改变，请从当前视图重新导出".into());
            return true;
        }
        if !pending.refreshed_once {
            self.request_history_for_section(pending.view, false);
            if self.vm.data.history_loading {
                pending.refreshed_once = true;
                pending.waiting_query_seq = Some(self.vm.data.history_query_seq);
                self.history.pending_export = Some(pending);
                self.vm.view.status_toast =
                    Some("导出快照已过期，正在刷新最新历史数据并重试导出（最多 1 次）…".into());
                return true;
            }
            self.vm.view.status_toast =
                Some("导出快照已过期且当前无法刷新历史查询，请重新加载后导出".into());
            return true;
        }
        self.vm.view.status_toast =
            Some("导出快照在刷新后再次过期，已停止重试（请重新点击导出）".into());

        true
    }

    pub(super) fn start_history_csv_export(&mut self, cx: &mut Context<Self>) {
        if self.history.pending_export.is_some() {
            self.vm.view.status_toast = Some("正在确认上一笔历史导出请求，请稍后再导出".into());
            cx.notify();
            return;
        }
        let view = self.vm.query.history_view;
        let view_tag = match view {
            HistoryView::Trend => "trend",
            HistoryView::Breakdown => "breakdown",
            HistoryView::Calendar => "calendar",
            HistoryView::Treemap => "treemap",
            HistoryView::Table => "table",
        };
        let (suggested_name, demo_csv) = if self.vm.data.mode == BackendMode::LiveService {
            if !self.vm.data.connection.is_connected() {
                self.vm.view.status_toast =
                    Some("未连接到 NetFacetService，无法导出历史 CSV".into());
                cx.notify();
                return;
            }
            if self.vm.data.history_loading {
                self.vm.view.status_toast =
                    Some("历史数据仍在分页加载中，请等待完整加载后再导出 CSV".into());
                cx.notify();
                return;
            }
            if let Some(err) = self.vm.data.history_error.clone() {
                self.vm.view.status_toast = Some(format!("历史数据存在错误，无法导出 CSV：{err}"));
                cx.notify();
                return;
            }
            let (lo, hi) = if self.vm.query.history_from_day <= self.vm.query.history_to_day {
                (self.vm.query.history_from_day, self.vm.query.history_to_day)
            } else {
                (self.vm.query.history_to_day, self.vm.query.history_from_day)
            };
            (format!("netfacet-history-{lo}-{hi}-{view_tag}.csv"), None)
        } else {
            let ds = match build_history_dataset_result(&self.vm) {
                Ok(ds) => ds,
                Err(err) => {
                    self.vm.view.status_toast =
                        Some(format!("历史数据解析失败，无法导出 CSV：{err}"));
                    cx.notify();
                    return;
                }
            };
            let csv_opts = HistoryCsvOptions {
                breakdown_limit: self.vm.query.history_breakdown_limit,
                breakdown_sort: self.vm.query.history_breakdown_sort,
                table_group_by: self.vm.query.history_table_group_by,
                table_sort_field: self.vm.query.history_table_sort_field,
                table_sort_desc: self.vm.query.history_table_sort_desc,
                already_server_projected: false,
            };
            let csv = ds.export_csv_with_options(view, &csv_opts);
            let rows = csv.lines().count().saturating_sub(1);
            (
                format!(
                    "netfacet-history-{}-{}-{view_tag}.csv",
                    ds.from_day, ds.to_day
                ),
                Some((csv, rows)),
            )
        };
        let initial_dir = default_export_dir();
        let prompt_rx = cx.prompt_for_new_path(&initial_dir, Some(&suggested_name));

        cx.spawn(async move |this, cx| {
            let picked = prompt_rx.await;
            let _ = this.update(cx, |app, cx| {
                match picked {
                    Ok(Ok(Some(path))) => {
                        if app.vm.data.mode == BackendMode::LiveService {
                            app.trigger_live_history_export_to_path(path, cx);
                        } else if let Some((csv, rows)) = demo_csv {
                            match std::fs::write(&path, csv.as_bytes()) {
                                Ok(()) => {
                                    app.vm.view.last_exported_csv = Some(csv);
                                    app.vm.view.last_exported_path = Some(path.clone());
                                    app.vm.view.status_toast = Some(format!(
                                        "已导出当前视图 CSV（{rows} 行）至 {}",
                                        path.display()
                                    ));
                                }
                                Err(io_err) => {
                                    app.vm.view.status_toast =
                                        Some(format!("导出 CSV 失败：{io_err}"));
                                }
                            }
                        }
                    }
                    Ok(Ok(None)) => {
                        app.vm.view.status_toast = Some("已取消导出 CSV".into());
                    }
                    Ok(Err(err)) => {
                        app.vm.view.status_toast = Some(format!("无法打开保存对话框：{err}"));
                    }
                    Err(_) => {
                        app.vm.view.status_toast = Some("已取消导出 CSV".into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
