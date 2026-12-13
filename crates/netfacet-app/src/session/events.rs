//! Route typed IPC replies to their owners. Keep this match exhaustive.
use crate::NetFacetApp;
use crate::features::connections::RealtimePart;
use crate::pipe_client::{MutationKind, PageKind, PipeEvent, ServiceConnectionState};
use gpui_kit::Context;

impl NetFacetApp {
    pub fn apply_pipe_event(&mut self, ev: PipeEvent, cx: &mut Context<Self>) {
        match ev {
            PipeEvent::Connecting => {
                self.vm.data.connection = ServiceConnectionState::Connecting;
            }
            PipeEvent::Connected(hello) => self.connected(hello, cx),
            PipeEvent::Disconnected { reason, detail } => self.disconnected(reason, detail, cx),
            PipeEvent::LiveAccepted {
                accepted,
                query,
                scope,
                overlay_proxy,
            } => self.accept_live_subscription(accepted, query, scope, overlay_proxy, cx),
            PipeEvent::LiveBootstrap {
                subscription_id,
                stream_epoch,
                samples,
                complete,
                scope,
                overlay_proxy,
            } => self.apply_live_bootstrap(
                subscription_id,
                stream_epoch,
                samples,
                complete,
                scope,
                overlay_proxy,
                cx,
            ),
            PipeEvent::LiveFrame {
                subscription_id,
                stream_epoch,
                sample,
                scope,
                overlay_proxy,
            } => self.apply_live_frame(
                subscription_id,
                stream_epoch,
                sample,
                scope,
                overlay_proxy,
                cx,
            ),
            PipeEvent::LiveGap { reason_text, .. } => {
                if let ServiceConnectionState::Connected(info) = &mut self.vm.data.connection {
                    info.live_gap_notice = Some(reason_text.clone());
                }
                self.vm.view.status_toast = Some(reason_text);
            }
            PipeEvent::LiveInvalidated { rule_revision } => {
                self.vm.data.rule_revision = self.vm.data.rule_revision.max(rule_revision);
                self.invalidate_and_refresh_after_rule_change(cx);
                self.sync_live_waveform_panels(cx);
            }
            PipeEvent::LiveError(err) => {
                self.vm.data.live_error = Some(format!("实时订阅失败：{}", err.message));
                self.sync_live_waveform_panels(cx);
            }
            PipeEvent::NotificationsChanged { unread_count, .. } => {
                self.vm.data.unread_notifications = unread_count;
                self.request_notifications_if_live();
            }
            PipeEvent::NetworksLoaded(res) => match res {
                Ok(page) => {
                    self.vm.data.networks = page.rows;
                }
                Err(err) => {
                    self.vm.view.status_toast = Some(format!("获取网络列表失败：{}", err.message));
                }
            },
            PipeEvent::AppsLoaded { query_seq, result } => {
                self.apply_apps_loaded(query_seq, result, cx);
            }
            PipeEvent::ConnectionRouteLoaded {
                request_seq,
                connection_id,
                service_epoch,
                result,
            } => {
                self.apply_connection_route(request_seq, connection_id, service_epoch, result, cx);
            }
            PipeEvent::ConnectionsLoaded { query_seq, result } => {
                self.receive_realtime_part(query_seq, RealtimePart::Connections(result), cx);
            }
            PipeEvent::HostsLoaded {
                query_seq,
                for_detail: false,
                result,
            } => {
                self.apply_connection_hosts(query_seq, result, cx);
            }
            PipeEvent::HostsLoaded {
                query_seq,
                for_detail: true,
                result,
            } => self.apply_detail_hosts(query_seq, result),
            PipeEvent::PortsLoaded { query_seq, result } => {
                self.receive_realtime_part(query_seq, RealtimePart::Ports(result), cx);
            }
            PipeEvent::FirewallLoaded { query_seq, result } => {
                self.apply_firewall_snapshot(query_seq, result)
            }
            PipeEvent::DevicesLoaded { query_seq, result } => self.apply_devices(query_seq, result),
            PipeEvent::NotificationsLoaded { query_seq, result } => {
                self.apply_notifications(query_seq, result)
            }
            PipeEvent::PageLimitReached {
                query_seq,
                kind,
                retained_rows,
            } => match kind {
                PageKind::Apps => self.record_apps_limit(query_seq, retained_rows),
                PageKind::Connections | PageKind::Ports | PageKind::Hosts => {
                    self.vm
                        .data
                        .record_connection_limit(kind, query_seq, retained_rows);
                }
                PageKind::DetailHosts => {
                    if query_seq == self.vm.data.detail_hosts_query_seq
                        && self.active_detail_app_id().is_some_and(|aid| {
                            self.vm
                                .data
                                .detail_hosts_pending_key
                                .as_ref()
                                .or(self.vm.data.detail_hosts_bind_key.as_ref())
                                .is_some_and(|k| k.app_id == aid)
                        })
                    {
                        self.vm.data.detail_hosts_truncated_rows = Some(retained_rows);
                    }
                }
                PageKind::Firewall => {
                    if query_seq == self.vm.data.firewall_query_seq {
                        self.vm.data.firewall_truncated_rows = Some(retained_rows);
                    }
                }
                PageKind::Devices => {
                    if query_seq == self.vm.data.devices_query_seq {
                        self.vm.data.devices_truncated_rows = Some(retained_rows);
                    }
                }
                PageKind::Notifications => {
                    if query_seq == self.vm.data.notifications_query_seq {
                        self.vm.data.notifications_truncated_rows = Some(retained_rows);
                    }
                }
            },
            PipeEvent::RulesLoaded(res) => self.apply_rules(res, cx),
            PipeEvent::RulePreviewLoaded(res) => self.apply_rule_preview(res),
            PipeEvent::DiagnosticsLoaded(res) => self.apply_diagnostics(res),
            PipeEvent::SettingsLoaded(res) => self.apply_settings_snapshot(res, cx),
            PipeEvent::SettingsUpdated(res) => self.apply_settings_update(res, cx),
            PipeEvent::SrumStatusLoaded(res) => self.apply_srum_status(res),
            PipeEvent::HistoryPartLoaded {
                query_seq,
                for_overview,
                part,
                result,
            } => {
                if for_overview {
                    self.apply_overview_history_part(query_seq, part, result);
                } else {
                    self.apply_history_part(query_seq, part, result.map_err(|err| err.message));
                }
            }
            PipeEvent::RulesPatched(res) => self.apply_rules_patch(res, cx),
            PipeEvent::MutationFinished { kind, result } => match result {
                Ok(m) => {
                    match kind {
                        MutationKind::RuleUpsert
                        | MutationKind::RuleDelete
                        | MutationKind::RulePatchApps => {
                            self.vm.data.rule_revision = self.vm.data.rule_revision.max(m.revision);
                            self.vm.view.status_toast = Some("应用规则已更新".into());
                        }
                        _ => {
                            self.vm.data.firewall_revision = m.revision;
                            self.vm.view.status_toast = Some("已更新 NetFacet 防火墙规则".into());
                        }
                    }
                    self.refresh_after_mutation(cx);
                }
                Err(err) => {
                    self.vm.view.status_toast = Some(format!("操作失败：{}", err.message));
                    if !matches!(
                        kind,
                        MutationKind::RuleUpsert
                            | MutationKind::RuleDelete
                            | MutationKind::RulePatchApps
                    ) {
                        self.vm.data.firewall_error = Some(err.message);
                    }
                }
            },
            PipeEvent::DeviceActionFinished { action, result } => match result {
                Ok(()) => {
                    self.vm.view.status_toast = Some(format!("局域网设备操作完成（{action}）"));
                    self.request_devices_if_live();
                }
                Err(err) => {
                    self.vm.view.status_toast = Some(format!("设备操作失败：{}", err.message));
                }
            },
            PipeEvent::NotificationActionFinished { action, result } => match result {
                Ok(()) => {
                    self.vm.view.status_toast = Some(format!("通知操作完成（{action}）"));
                    self.request_notifications_if_live();
                }
                Err(err) => {
                    self.vm.view.status_toast = Some(format!("通知操作失败：{}", err.message));
                }
            },
            PipeEvent::StorageRetried(res) => self.apply_storage_retry(res),
            PipeEvent::JobAccepted { purpose, result } => {
                self.apply_job_accepted(purpose, result, cx)
            }
            PipeEvent::JobStatusLoaded { job_id, result } => {
                self.apply_job_status(job_id, result, cx)
            }
            PipeEvent::JobCancelled { job_id, result } => self.apply_job_cancelled(job_id, result),
            PipeEvent::ArtifactDownloadFinished {
                dest_path, result, ..
            } => self.apply_artifact_download(dest_path, result),
            PipeEvent::RestoreUploadProgress {
                sent_bytes,
                total_bytes,
            } => {
                self.vm.view.restore_upload_progress = Some((sent_bytes, total_bytes));
            }
            PipeEvent::RestoreCommitted(res) => self.apply_restore_commit(res, cx),
        }
    }
}
