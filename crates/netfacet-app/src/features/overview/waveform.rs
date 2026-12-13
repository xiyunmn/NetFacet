//! Synchronize the embedded and focused waveform panels.
use crate::NetFacetApp;
use crate::pipe_client::ServiceConnectionState;
use crate::state::{BackendMode, FocusChartKind, NavTab};
use crate::views::live_waveform_panel::LiveWaveConfig;
use gpui_kit::{Context, EntityId};
use netfacet_protocol::{Availability, Scope};

use crate::{
    state::NetFacetViewModel,
    views::live_waveform_panel::{LiveWaveEvent, LiveWaveformPanel},
};
use gpui_kit::{AppContext as _, Entity, Window};
use std::rc::Rc;
impl NetFacetApp {
    pub(crate) fn build_waveforms(
        vm: &NetFacetViewModel,
        cx: &mut Context<Self>,
    ) -> (Entity<LiveWaveformPanel>, Entity<LiveWaveformPanel>) {
        let weak_self = cx.entity().downgrade();
        let make_wave_cb = |weak: gpui_kit::WeakEntity<Self>| {
            Rc::new(
                move |ev: LiveWaveEvent,
                      window: &mut Window,
                      cx: &mut Context<LiveWaveformPanel>| {
                    let source_id = cx.entity_id();
                    let _ = weak.update(cx, |this, cx| match ev {
                        LiveWaveEvent::StateChanged {
                            state,
                            needs_resubscribe,
                        } => {
                            this.vm.view.live_chart = state;
                            if needs_resubscribe {
                                this.request_live_subscribe_if_live();
                            }
                            this.sync_live_waveform_panels_except(Some(source_id), cx);
                            cx.notify();
                        }
                        LiveWaveEvent::OpenFocus => {
                            this.vm.view.focus_chart = Some(FocusChartKind::LiveWaveform);
                            this.focus.focus(window, cx);
                            this.sync_live_waveform_panels_except(Some(source_id), cx);
                            cx.notify();
                        }
                        LiveWaveEvent::CopiedReadout(msg) => {
                            this.vm.view.status_toast = Some(msg);
                            cx.notify();
                        }
                    });
                },
            )
        };
        let init_wave_state = vm.view.live_chart.clone();
        let live_waveform_panel = cx.new(|_| {
            LiveWaveformPanel::new(
                "ov-live",
                init_wave_state.clone(),
                make_wave_cb(weak_self.clone()),
            )
        });
        let focus_waveform_panel = cx.new(|_| {
            LiveWaveformPanel::new(
                "focus-live",
                init_wave_state,
                make_wave_cb(weak_self.clone()),
            )
        });

        (live_waveform_panel, focus_waveform_panel)
    }
}

impl NetFacetApp {
    fn build_live_wave_config(&self, is_focus_mode: bool, active_visible: bool) -> LiveWaveConfig {
        let pal = self.current_palette();
        let metrics = self.vm.prefs.metrics();
        let is_live = self.vm.data.mode == BackendMode::LiveService;
        let is_connected = !is_live || self.vm.data.connection.is_connected();
        let sample_interval_ms = match (&self.vm.data.mode, &self.vm.data.connection) {
            (BackendMode::LiveService, ServiceConnectionState::Connected(info)) => {
                info.live_sample_interval_ms
            }
            _ => self.vm.prefs.sample_interval_ms,
        };
        let tz_offset_min = self
            .vm
            .data
            .history_timezone
            .as_ref()
            .and_then(|tz| tz.offset_minutes(self.vm.data.latest_live_ts_ms()).ok())
            .unwrap_or(480);
        let overlay_proxy =
            self.vm.prefs.overlay_proxy && self.vm.query.overview_scope == Scope::App;
        let availability = if is_live {
            self.vm.data.live_latest_availability
        } else {
            Some(Availability::Complete)
        };
        LiveWaveConfig {
            pal,
            metrics,
            rate_unit: self.vm.prefs.rate_unit,
            size_base: self.vm.prefs.size_base,
            curve_style: self.vm.prefs.curve_style,
            area_fill: self.vm.prefs.area_fill,
            y_axis_mode: self.vm.prefs.y_axis_mode,
            show_peak_mean_guides: self.vm.prefs.show_peak_mean_guides,
            show_wave_legend: self.vm.prefs.show_wave_legend,
            overlay_proxy,
            smooth_scroll: self.vm.prefs.smooth_scroll,
            sample_interval_ms,
            tz_offset_min,
            default_window_secs: self.vm.prefs.default_wave_window_secs,
            ring_has_evicted: self.vm.data.ring_has_evicted,
            subscribed_window_secs: self.vm.data.live_subscribed_window_secs.max(300),
            is_connected,
            live_error: self.vm.data.live_error.clone(),
            availability,
            is_focus_mode,
            active_visible,
        }
    }

    pub fn sync_live_waveform_panels(&mut self, cx: &mut Context<Self>) {
        self.sync_live_waveform_panels_except(None, cx);
    }

    pub(crate) fn sync_live_waveform_panels_except(
        &mut self,
        skip: Option<EntityId>,
        cx: &mut Context<Self>,
    ) {
        let ov_visible = !self.is_window_hidden()
            && self.vm.view.active_tab == NavTab::Overview
            && self.vm.view.focus_chart.is_none();
        let focus_visible = !self.is_window_hidden()
            && self.vm.view.focus_chart == Some(FocusChartKind::LiveWaveform);
        let ver = self.vm.data.live_series_version;
        let view_state = self.vm.view.live_chart.clone();
        let cfg_ov = self.build_live_wave_config(false, ov_visible);
        let cfg_focus = LiveWaveConfig {
            active_visible: focus_visible,
            is_focus_mode: true,
            ..cfg_ov.clone()
        };
        let ring = &self.vm.data.live_ring;
        if skip != Some(self.live_waveform_panel.entity_id()) {
            self.live_waveform_panel.update(cx, |panel, cx| {
                panel.sync_from_app(
                    ver,
                    || ring.iter().copied().collect(),
                    &view_state,
                    cfg_ov,
                    cx,
                );
            });
        }
        if skip != Some(self.focus_waveform_panel.entity_id()) {
            self.focus_waveform_panel.update(cx, |panel, cx| {
                panel.sync_from_app(
                    ver,
                    || ring.iter().copied().collect(),
                    &view_state,
                    cfg_focus,
                    cx,
                );
            });
        }
    }

    pub fn tick_live_sample(&mut self, cx: &mut Context<Self>) {
        self.vm.data.push_simulated_live_tick(
            self.vm.prefs.sample_interval_ms,
            &mut self.vm.view.live_chart,
        );
        for row in &mut self.vm.data.apps {
            if let Some(rate) = &mut row.rate {
                if row.app.id == 3 {
                    rate.rx_bytes_per_sec += 250_000.0;
                    row.total.bytes.rx += 250_000;
                } else if row.app.id == 1 {
                    rate.rx_bytes_per_sec = (rate.rx_bytes_per_sec * 0.98).max(100_000.0);
                    row.total.bytes.rx += 50_000;
                }
            }
        }
        self.sync_live_waveform_panels(cx);
        if self.vm.view.active_tab == NavTab::Apps {
            self.sync_apps_table(cx);
        }
        // When Focus live waveform covers the full workspace, only the local Focus entity needs
        // repainting on pure sample arrival (zero unnecessary root re-layout).
        if self.vm.view.focus_chart != Some(FocusChartKind::LiveWaveform) {
            cx.notify();
        }
    }
}
