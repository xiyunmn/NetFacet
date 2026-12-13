//! Notification preferences, delivery, list and navigation.
use crate::pipe_client::PipeCommand;
use crate::state::{
    BackendMode, DateSelection, NavTab, NetFacetViewModel, PeriodPreset, make_detail_source_ctx,
};
use crate::theme::Palette;
use crate::tray::{
    NotificationDedupState, SystemNotificationDelivery, SystemNotifier,
    dispatch_system_notifications,
};
use crate::views::dialogs::{open_app_rule_dialog, open_confirm_dialog};
use crate::views::notifications_page::{NotificationsHandlers, render_notifications_page};
use crate::{NetFacetApp, features::rules::default_draft_for_app};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context};
use netfacet_protocol::{
    ApiError, NotificationKind, NotificationSelection, NotificationsQuery, NotificationsSnapshot,
    PageRequest, Request,
};
use netfacet_view_logic::detail_state::DetailTarget;
use netfacet_view_logic::pages_logic::{NotificationNavTarget, format_notification};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

pub fn format_notification_toast(
    vm: &NetFacetViewModel,
    row: &netfacet_protocol::NotificationRow,
) -> (String, String) {
    let f = format_notification(
        row,
        &vm.data.app_names_map(),
        &vm.data.device_names_map(),
        vm.prefs.size_base,
    );
    (f.title, f.detail)
}

pub(crate) struct Notifications {
    notifier: SystemNotifier,
    dedup: Arc<Mutex<NotificationDedupState>>,
}

impl Notifications {
    pub(crate) fn new(enabled: bool) -> Self {
        Self {
            notifier: SystemNotifier::unavailable("未绑定 Windows 托盘通知宿主"),
            dedup: Arc::new(Mutex::new(NotificationDedupState::new(enabled))),
        }
    }
}

impl NetFacetApp {
    pub(crate) fn sync_notification_preferences(&mut self, previously_enabled: bool) {
        let enabled = self.vm.prefs.win_notifications;
        let mut guard = self.notifications.dedup.lock().unwrap();
        guard.set_enabled(enabled);
        guard.size_base = self.vm.prefs.size_base;
        if enabled != previously_enabled {
            let status = if enabled {
                self.notifications
                    .notifier
                    .unavailable_reason()
                    .map(SystemNotificationDelivery::UnavailableNoShellHost)
            } else {
                Some(SystemNotificationDelivery::SuppressedByPreference)
            };
            guard.last_delivery = status.clone();
            self.vm.view.last_system_notification_status = status;
        }
    }
}

impl NetFacetApp {
    /// Attaches the shared native Windows system notifier and dedup cursor from `DesktopShell`.
    pub fn set_system_notifier(
        &mut self,
        notifier: SystemNotifier,
        dedup: Arc<Mutex<NotificationDedupState>>,
    ) {
        self.notifications.notifier = notifier;
        {
            let mut g = dedup.lock().unwrap();
            g.set_enabled(self.vm.prefs.win_notifications);
            g.update_context(
                self.vm.prefs.size_base,
                self.vm.data.app_names_map(),
                self.vm.data.device_names_map(),
            );
            if g.last_delivery.is_none() && self.vm.prefs.win_notifications {
                if let Some(reason) = self.notifications.notifier.unavailable_reason() {
                    g.last_delivery =
                        Some(SystemNotificationDelivery::UnavailableNoShellHost(reason));
                }
            }
            self.vm.view.last_system_notification_status = g.last_delivery.clone();
        }
        self.notifications.dedup = dedup;
    }

    pub(crate) fn request_notifications_if_live(&mut self) {
        if self.vm.data.mode != BackendMode::LiveService || !self.vm.data.connection.is_connected()
        {
            return;
        }
        self.vm.data.notifications_query_seq =
            self.vm.data.notifications_query_seq.wrapping_add(1).max(1);
        let seq = self.vm.data.notifications_query_seq;
        self.vm.data.notifications_loading = true;
        self.vm.data.notifications_error = None;
        self.vm.data.notifications_truncated_rows = None;
        if let Some(pipe) = self.session.pipe() {
            pipe.send(PipeCommand::FetchNotifications {
                query_seq: seq,
                query: NotificationsQuery {
                    unread_only: self.vm.query.notifications_unread_only,
                    kinds: self.vm.query.notifications_kind.into_iter().collect(),
                    page: PageRequest {
                        limit: 200,
                        cursor: None,
                    },
                },
            });
        }
    }

    pub(crate) fn apply_notifications(
        &mut self,
        query_seq: u64,
        result: Result<NotificationsSnapshot, ApiError>,
    ) {
        if query_seq != self.vm.data.notifications_query_seq {
            return;
        }
        self.vm.data.notifications_loading = false;
        match result {
            Ok(snap) => {
                self.vm.data.unread_notifications = snap.unread_count;
                self.vm.data.notifications = snap.page.rows;
                self.vm.data.notifications_error = None;
                {
                    let mut guard = self.notifications.dedup.lock().unwrap();
                    guard.set_enabled(self.vm.prefs.win_notifications);
                    guard.update_context(
                        self.vm.prefs.size_base,
                        self.vm.data.app_names_map(),
                        self.vm.data.device_names_map(),
                    );
                }
                if let Some(delivery) = dispatch_system_notifications(
                    &self.notifications.dedup,
                    &self.notifications.notifier,
                    &self.vm.data.notifications,
                ) {
                    if matches!(
                        delivery,
                        SystemNotificationDelivery::UnavailableNoShellHost(_)
                            | SystemNotificationDelivery::RejectedByOs { .. }
                    ) {
                        self.vm.view.status_toast = Some(delivery.summary());
                    }
                    self.vm.view.last_system_notification_status = Some(delivery);
                }
            }
            Err(err) => {
                self.vm.data.notifications_error = Some(err.message);
            }
        }
    }

    pub(crate) fn render_notifications(&self, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let handlers = NotificationsHandlers {
            on_unread_only: Rc::new(|this: &mut Self, unread_only, _, cx| {
                this.vm.query.notifications_unread_only = unread_only;
                this.request_notifications_if_live();
                cx.notify();
            }),
            on_kind_filter: Rc::new(|this: &mut Self, k: Option<NotificationKind>, _, cx| {
                this.vm.query.notifications_kind = k;
                this.request_notifications_if_live();
                cx.notify();
            }),
            on_mark_all_read: Rc::new(|this: &mut Self, window, cx| {
                let sel = NotificationSelection::Matching {
                    kinds: this.vm.query.notifications_kind.into_iter().collect(),
                    before_ms: i64::MAX,
                };
                this.send_or_uac(
                    Request::NotificationsMarkRead {
                        selection: sel.clone(),
                        read: true,
                    },
                    PipeCommand::MarkNotificationsRead {
                        selection: sel,
                        read: true,
                    },
                    Some(window),
                    cx,
                );
            }),
            on_dismiss_all: Rc::new(|this: &mut Self, window, cx| {
                let pal = this.current_palette();
                let weak = cx.entity().downgrade();
                open_confirm_dialog(
                    "确认清空全部通知",
                    "此操作将清除当前全部通知记录，无法撤销。",
                    "清空通知",
                    pal,
                    window,
                    cx,
                    move |win, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            let sel = NotificationSelection::Matching {
                                kinds: this.vm.query.notifications_kind.into_iter().collect(),
                                before_ms: i64::MAX,
                            };
                            this.send_or_uac(
                                Request::NotificationsDismiss {
                                    selection: sel.clone(),
                                },
                                PipeCommand::DismissNotifications { selection: sel },
                                Some(win),
                                cx,
                            );
                        });
                    },
                );
            }),
            on_toggle_read: Rc::new(|this: &mut Self, id, read, window, cx| {
                let sel = NotificationSelection::Ids { ids: vec![id] };
                this.send_or_uac(
                    Request::NotificationsMarkRead {
                        selection: sel.clone(),
                        read,
                    },
                    PipeCommand::MarkNotificationsRead {
                        selection: sel,
                        read,
                    },
                    Some(window),
                    cx,
                );
            }),
            on_dismiss_one: Rc::new(|this: &mut Self, id, window, cx| {
                let sel = NotificationSelection::Ids { ids: vec![id] };
                this.send_or_uac(
                    Request::NotificationsDismiss {
                        selection: sel.clone(),
                    },
                    PipeCommand::DismissNotifications { selection: sel },
                    Some(window),
                    cx,
                );
            }),
            on_toggle_expand: Rc::new(|this: &mut Self, id, _, cx| {
                if !this.vm.view.expanded_notifications.remove(&id) {
                    this.vm.view.expanded_notifications.insert(id);
                }
                cx.notify();
            }),
            on_navigate: Rc::new(|this: &mut Self, target, row_opt, window, cx| {
                if let Some(row) = row_opt.as_ref() {
                    if !row.read {
                        let sel = NotificationSelection::Ids { ids: vec![row.id] };
                        this.send_or_uac(
                            Request::NotificationsMarkRead {
                                selection: sel.clone(),
                                read: true,
                            },
                            PipeCommand::MarkNotificationsRead {
                                selection: sel,
                                read: true,
                            },
                            Some(window),
                            cx,
                        );
                    }
                }
                match target {
                    NotificationNavTarget::App { app_id } => {
                        this.push_quick_return("通知");
                        this.switch_tab_internal(NavTab::Apps, true, cx);
                        let ctx = make_detail_source_ctx(
                            this.vm.query.apps_period,
                            this.vm.data.history_timezone.as_ref(),
                            this.vm.data.now_ms,
                            this.vm.data.mode == BackendMode::LiveService,
                            "通知跳转",
                        );
                        this.vm
                            .view
                            .detail
                            .open_explicit(DetailTarget::App { app_id }, ctx);
                        this.request_detail_hosts(app_id);
                        cx.notify();
                    }
                    NotificationNavTarget::ProxyRuleSuggestion { app_id } => {
                        let app_opt = this
                            .vm
                            .data
                            .apps
                            .iter()
                            .find(|a| a.app.id == app_id)
                            .map(|a| a.app.clone());
                        let mut draft = default_draft_for_app(app_opt.as_ref());
                        draft.flags.is_proxy_core = true;
                        let pal = this.current_palette();
                        let weak = cx.entity().downgrade();
                        open_app_rule_dialog(weak, None, draft, app_opt, pal, window, cx);
                    }
                    NotificationNavTarget::Device { device_id } => {
                        this.push_quick_return("通知");
                        this.switch_tab_internal(NavTab::Devices, true, cx);
                        let mac = this
                            .vm
                            .data
                            .devices
                            .iter()
                            .find(|d| d.id == device_id)
                            .and_then(|d| d.addresses.first().map(|a| a.mac.clone()))
                            .unwrap_or_default();
                        let ctx = make_detail_source_ctx(
                            DateSelection::Preset(PeriodPreset::Today),
                            this.vm.data.history_timezone.as_ref(),
                            this.vm.data.now_ms,
                            this.vm.data.mode == BackendMode::LiveService,
                            "通知跳转",
                        );
                        this.vm
                            .view
                            .detail
                            .open_explicit(DetailTarget::Device { device_id, mac }, ctx);
                        this.vm.data.clear_detail_hosts();
                        cx.notify();
                    }
                    NotificationNavTarget::HistoryLimits => {
                        this.push_quick_return("通知");
                        this.switch_tab_internal(NavTab::History, true, cx);
                    }
                    NotificationNavTarget::AdvancedDiagnostics => {
                        this.push_quick_return("通知");
                        this.open_settings_section_quick("advanced", window, cx);
                    }
                }
            }),
        };
        render_notifications_page(&self.vm, pal, cx, handlers).into_any_element()
    }
}
