//! Desktop service session, connection lifecycle, refresh timer and tray suspension.
use crate::NetFacetApp;
use crate::elevation::{ElevatedAction, ElevatedSessionHandle};
use crate::pipe_client::{
    DisconnectReason, JobPurpose, PipeClientHandle, PipeCommand, PipeEvent, ServiceConnectionState,
    ServiceSessionInfo, WakeSignal,
};
use crate::state::{
    BackendMode, FocusChartKind, JobOwner, NavTab, PeriodPreset, current_service_today_day,
};
use crate::timezone::HistoryTimeZone;
use gpui_kit::{Context, Task};
use netfacet_protocol::{Hello, LiveSubscribe};
use std::sync::Arc;
use std::time::Duration;

mod elevated;
mod events;
mod jobs;
mod live;

pub type PipeClientFactory = Box<dyn Fn(Arc<WakeSignal>) -> PipeClientHandle>;
pub type ElevatedSessionFactory =
    Box<dyn Fn(&ElevatedAction, Arc<WakeSignal>) -> ElevatedSessionHandle>;

// A receiver and its event pump have the same lifetime. Drop the pump before its handle.
struct Running<T> {
    _pump: Task<()>,
    handle: T,
}

#[derive(Default)]
pub(crate) struct Session {
    window_hidden: bool,
    pipe_factory: Option<PipeClientFactory>,
    live: Option<Running<PipeClientHandle>>,
    refresh: Option<Task<()>>,
    elevated_session_factory: Option<ElevatedSessionFactory>,
    elevated: Option<Running<ElevatedSessionHandle>>,
}

impl Session {
    pub(crate) fn pipe(&self) -> Option<&PipeClientHandle> {
        self.live.as_ref().map(|s| &s.handle)
    }

    pub(crate) fn refresh_active(&self) -> bool {
        self.refresh.is_some()
    }

    pub(crate) fn close(&mut self) {
        self.refresh = None;
        self.elevated = None;
        self.live = None;
    }

    fn connect(pipe: &PipeClientHandle, subscription: LiveSubscribe) {
        pipe.send(PipeCommand::Connect);
        pipe.send(PipeCommand::SubscribeLive(subscription));
        pipe.send(PipeCommand::WatchNotifications { enabled: true });
    }
}

impl NetFacetApp {
    #[cfg(feature = "ui-tests")]
    pub fn set_pipe_factory<F>(&mut self, factory: F)
    where
        F: Fn(Arc<WakeSignal>) -> PipeClientHandle + 'static,
    {
        self.session.pipe_factory = Some(Box::new(factory));
    }

    #[cfg(feature = "ui-tests")]
    pub fn set_elevated_session_factory<F>(&mut self, factory: F)
    where
        F: Fn(&ElevatedAction, Arc<WakeSignal>) -> ElevatedSessionHandle + 'static,
    {
        self.session.elevated_session_factory = Some(Box::new(factory));
    }

    pub fn is_window_hidden(&self) -> bool {
        self.session.window_hidden
    }

    pub fn has_live_pipe(&self) -> bool {
        self.session.live.is_some()
    }

    pub fn has_pipe_task(&self) -> bool {
        self.session.live.is_some()
    }

    pub fn start_live_backend(&mut self, cx: &mut Context<Self>) {
        match self.vm.data.mode {
            BackendMode::DemoMock => self.start_live_timer(cx),
            BackendMode::LiveService => {
                if self.session.live.is_some() {
                    return;
                }
                let wake = WakeSignal::new();
                let pipe = if let Some(factory) = &self.session.pipe_factory {
                    factory(wake.clone())
                } else {
                    PipeClientHandle::spawn(wake.clone())
                };
                Session::connect(&pipe, self.build_live_subscribe());

                let task = cx.spawn(async move |this, cx| {
                    loop {
                        wake.wait().await;
                        let keep_going = this
                            .update(cx, |app, cx| {
                                let events = app
                                    .session
                                    .pipe()
                                    .map(PipeClientHandle::drain_events)
                                    .unwrap_or_default();
                                let only_live_frames = !events.is_empty()
                                    && events
                                        .iter()
                                        .all(|e| matches!(e, PipeEvent::LiveFrame { .. }));
                                for ev in events {
                                    app.apply_pipe_event(ev, cx);
                                }
                                if !(only_live_frames
                                    && app.vm.view.focus_chart
                                        == Some(FocusChartKind::LiveWaveform))
                                {
                                    cx.notify();
                                }
                            })
                            .is_ok();
                        if !keep_going {
                            break;
                        }
                    }
                });
                self.session.live = Some(Running {
                    _pump: task,
                    handle: pipe,
                });
                self.start_live_refresh_task(cx);
            }
        }
    }

    fn start_live_refresh_task(&mut self, cx: &mut Context<Self>) {
        if self.vm.data.mode != BackendMode::LiveService || self.session.window_hidden {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let keep_going = this
                    .update(cx, |app, _| {
                        app.refresh_visible_page();
                    })
                    .is_ok();
                if !keep_going {
                    break;
                }
            }
        });
        self.session.refresh = Some(task);
    }

    pub fn start_live_timer(&mut self, cx: &mut Context<Self>) {
        if self.vm.data.mode != BackendMode::DemoMock {
            self.start_live_backend(cx);
            return;
        }
        let interval =
            Duration::from_millis(self.vm.prefs.sample_interval_ms.clamp(250, 5000) as u64);
        let task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(interval).await;
                let keep_going = this
                    .update(cx, |app, cx| {
                        if !app.session.window_hidden {
                            app.tick_live_sample(cx);
                        }
                    })
                    .is_ok();
                if !keep_going {
                    break;
                }
            }
        });
        self.session.refresh = Some(task);
    }

    pub fn on_window_hidden_to_tray(&mut self, cx: &mut Context<Self>) {
        if self.session.window_hidden {
            return;
        }
        self.session.window_hidden = true;
        self.session.refresh = None;
        if let Some(pipe) = self.session.pipe() {
            pipe.send(PipeCommand::SetWindowActive(false));
            pipe.send(PipeCommand::UnsubscribeLive);
        }
        if self.vm.data.mode == BackendMode::LiveService {
            self.vm.data.release_live_snapshot();
            if let ServiceConnectionState::Connected(info) = &mut self.vm.data.connection {
                info.live_subscription_id = None;
                info.live_bootstrapping = false;
            }
        }
        // Immediately suspend all high-frequency canvas animation frames while hidden.
        self.sync_live_waveform_panels(cx);
        cx.notify();
    }

    pub fn on_window_restored_from_tray(&mut self, cx: &mut Context<Self>) {
        let was_hidden = self.session.window_hidden;
        self.session.window_hidden = false;
        match self.vm.data.mode {
            BackendMode::LiveService => {
                if self.session.live.is_none() {
                    self.start_live_backend(cx);
                } else {
                    if let Some(pipe) = self.session.pipe() {
                        pipe.send(PipeCommand::SetWindowActive(true));
                        pipe.send(PipeCommand::SubscribeLive(self.build_live_subscribe()));
                        if self.vm.data.connection.is_connected() {
                            pipe.send(PipeCommand::FetchNetworks);
                            pipe.send(PipeCommand::FetchRules);
                            pipe.send(PipeCommand::FetchDiagnostics);
                            pipe.send(PipeCommand::FetchSrumStatus);
                        }
                    }
                    if self.vm.data.connection.is_connected() {
                        self.refresh_connected_pages();
                    }
                    self.start_live_refresh_task(cx);
                }
            }
            BackendMode::DemoMock => {
                if was_hidden && self.show_demo_badge {
                    self.start_live_timer(cx);
                }
            }
        }
        self.sync_live_waveform_panels(cx);
        cx.notify();
    }

    pub fn reconnect_service(&mut self, cx: &mut Context<Self>) {
        if self.vm.data.mode != BackendMode::LiveService {
            return;
        }
        if self.session.live.is_none() {
            self.start_live_backend(cx);
        } else if let Some(pipe) = self.session.pipe() {
            self.vm.data.connection = ServiceConnectionState::Connecting;
            Session::connect(pipe, self.build_live_subscribe());
        }
        cx.notify();
    }

    fn refresh_visible_page(&mut self) {
        if self.session.window_hidden || !self.vm.data.connection.is_connected() {
            return;
        }
        let job_ids: Vec<u64> = self
            .vm
            .view
            .active_jobs
            .iter()
            .filter(|(_, e)| e.owner == JobOwner::MainPipe)
            .map(|(id, _)| *id)
            .collect();
        if let Some(pipe) = self.session.pipe() {
            for jid in job_ids {
                pipe.send(PipeCommand::PollJob { job_id: jid });
            }
        }
        self.tick_today_status();
        if self.vm.view.active_tab != NavTab::Overview {
            self.overview.reset_periodic_refresh();
        }
        match self.vm.view.active_tab {
            NavTab::Overview => {
                let dispatched_rollover = self.maybe_refresh_overview_on_resolved_range_change();
                if !dispatched_rollover {
                    self.tick_overview_periodic_refresh();
                }
                if !self.vm.data.apps_loading {
                    self.request_apps_if_live();
                }
            }
            NavTab::Apps => {
                if !self.vm.data.apps_loading {
                    self.request_apps_if_live();
                }
            }
            NavTab::Connections => {
                if !self.vm.query.connections_paused {
                    self.request_connections_current_subtab();
                }
            }
            NavTab::Settings => {
                if let Some(pipe) = self.session.pipe() {
                    pipe.send(PipeCommand::FetchDiagnostics);
                }
            }
            _ => {}
        }
    }

    fn refresh_connected_pages(&mut self) {
        self.request_apps_if_live();
        self.request_overview_history_if_live();
        self.request_notifications_if_live();
        match self.vm.view.active_tab {
            NavTab::History => self.request_history_if_live(),
            NavTab::Connections => self.request_connections_current_subtab(),
            NavTab::Firewall => self.request_firewall_if_live(),
            NavTab::Devices => self.request_devices_if_live(),
            _ => {}
        }
    }

    fn connected(&mut self, hello: Hello, cx: &mut Context<Self>) {
        self.reset_connection_session(cx);
        self.vm.data.connections.clear();
        self.vm.data.ports.clear();
        self.vm.data.connections_error = None;
        self.vm.data.ports_error = None;
        self.vm.data.rule_revision = 0;
        self.vm.data.release_live_snapshot();
        self.cancel_and_invalidate_rule_dependent_state();
        self.vm.data.clear_all_truncation_notices();
        self.vm.data.now_ms = hello.now_ms;
        self.vm.data.live_error = None;
        self.vm.data.apps_error = None;
        self.vm.data.history_error = None;
        self.vm.data.overview_error = None;
        match HistoryTimeZone::named(&hello.history_time_zone) {
            Ok(tz) => {
                self.vm.data.history_timezone = Some(tz);
                if let Some(today) = current_service_today_day(&self.vm) {
                    if !self.vm.query.history_range_user_edited {
                        let (from_day, to_day) = PeriodPreset::Last7Days
                            .to_quick_preset()
                            .resolve_days(today);
                        self.vm.query.history_from_day = from_day;
                        self.vm.query.history_to_day = to_day;
                    }
                    self.needs_service_today_widget_sync = true;
                }
            }
            Err(err) => {
                self.vm.data.history_timezone = None;
                self.vm.data.history_error = Some(err.clone());
                self.vm.data.overview_error = Some(err.clone());
                self.vm.data.apps_error = Some(err.clone());
                self.vm.data.hosts_error = Some(err);
            }
        }
        self.vm.data.connection = ServiceConnectionState::Connected(ServiceSessionInfo {
            service_version: hello.service_version,
            service_epoch: hello.service_epoch,
            history_time_zone: hello.history_time_zone,
            permissions: hello.permissions,
            components: hello.components,
            live_subscription_id: None,
            live_bootstrapping: false,
            live_sample_interval_ms: self.vm.prefs.sample_interval_ms,
            live_retained_from_ms: None,
            live_gap_notice: None,
        });
        if let Some(pipe) = self.session.pipe() {
            pipe.send(PipeCommand::FetchNetworks);
            pipe.send(PipeCommand::FetchRules);
            pipe.send(PipeCommand::FetchSettings);
            pipe.send(PipeCommand::FetchDiagnostics);
            pipe.send(PipeCommand::FetchSrumStatus);
            pipe.send(PipeCommand::WatchNotifications { enabled: true });
        }
        self.refresh_connected_pages();
        self.sync_all_tables(cx);
        self.sync_live_waveform_panels(cx);
    }

    fn disconnected(&mut self, reason: DisconnectReason, detail: String, cx: &mut Context<Self>) {
        self.overview.invalidate_queries();
        self.reset_connection_session(cx);
        self.vm.data.live_active_subscription = None;
        self.vm.data.clear_detail_hosts();
        self.vm.data.clear_all_truncation_notices();
        self.apps.reset_fetch();
        self.vm.data.apps_bind_key = None;
        self.vm.data.apps_proxy_loading = false;
        self.vm.data.connection = ServiceConnectionState::Disconnected { reason, detail };
        self.vm.data.apps_loading = false;
        self.vm.data.clear_history_sections();
        self.vm.data.hosts_loading = false;
        self.vm.data.firewall_loading = false;
        self.vm.data.devices_loading = false;
        self.vm.data.notifications_loading = false;
        self.cancel_history_requests();
        self.vm.data.history_timezone = None;
        self.vm.data.clear_overview_snapshots();
        self.vm.data.consumed_history_query_ids.clear();
        self.vm.data.live_latest_availability = None;
        self.vm
            .view
            .active_jobs
            .retain(|_, e| e.owner == JobOwner::ElevatedHelper);
        self.vm.view.devices_scanning = self
            .vm
            .view
            .active_job_for(JobPurpose::DeviceScan)
            .is_some();
    }
}
