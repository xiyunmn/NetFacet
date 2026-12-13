//! Focused waveform and trend overlay.
use crate::{
    NetFacetApp,
    pipe_client::PipeCommand,
    state::{BackendMode, current_service_today_day},
    theme::{Palette, UiMetrics},
    views::{
        focus_chart_overlay::{FocusOverlayHandlers, render_focus_chart_overlay},
        history_page::scope_label,
        overview_trend_chart::OverviewTrendHandlers,
    },
};
use gpui_kit::{AnyElement, Context, IntoElement};
use netfacet_protocol::SettingsSection;
use std::rc::Rc;

impl NetFacetApp {
    pub(crate) fn render_focus_overlay(
        &self,
        pal: Palette,
        metrics: UiMetrics,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.vm.view.focus_chart.map(|kind| {
            let scope_ctx_label = format!(
                "{} · {}",
                scope_label(self.vm.query.overview_scope),
                self.vm
                    .query
                    .overview_period
                    .label(current_service_today_day(&self.vm))
            );
            let trend_model = self.build_overview_trend_model_for_app();
            render_focus_chart_overlay(
                kind,
                &self.vm,
                scope_ctx_label,
                &self.focus_waveform_panel,
                trend_model,
                pal,
                metrics,
                cx,
                FocusOverlayHandlers {
                    on_close: Rc::new(|this: &mut Self, _, cx| {
                        this.vm.view.focus_chart = None;
                        this.sync_live_waveform_panels(cx);
                        cx.notify();
                    }),
                    on_mutate_pref: Rc::new(|this: &mut Self, mutator, window, cx| {
                        let prev_overlay = this.vm.prefs.overlay_proxy;
                        let prev_sample_ms = this.vm.prefs.sample_interval_ms;
                        mutator(&mut this.vm.prefs);
                        if this.vm.prefs.overlay_proxy != prev_overlay {
                            this.request_live_subscribe_if_live();
                        }
                        if this.vm.prefs.sample_interval_ms != prev_sample_ms {
                            if this.vm.data.mode == BackendMode::LiveService {
                                if let Some(snap) = this.vm.data.service_settings.as_ref() {
                                    let mut next_coll = snap.collection.clone();
                                    next_coll.sample_interval_ms = this.vm.prefs.sample_interval_ms;
                                    this.submit_update_service_section(
                                        SettingsSection::Collection(next_coll),
                                        window,
                                        cx,
                                    );
                                } else {
                                    this.vm.prefs.sample_interval_ms = prev_sample_ms;
                                    if this.vm.data.connection.is_connected() {
                                        if let Some(pipe) = this.session.pipe() {
                                            pipe.send(PipeCommand::FetchSettings);
                                        }
                                        this.vm.view.status_toast =
                                            Some("正在读取服务采样配置，请稍后再试".into());
                                    } else {
                                        this.vm.view.status_toast =
                                            Some("未连接监控服务，无法修改服务采样间隔".into());
                                    }
                                }
                            } else if this.session.refresh_active() {
                                this.start_live_timer(cx);
                            }
                        }
                        this.save_preferences();
                        this.sync_live_waveform_panels(cx);
                        cx.notify();
                    }),
                    trend_handlers: OverviewTrendHandlers {
                        on_hover: Rc::new(Self::hover_overview_trend),
                        on_select: Rc::new(Self::select_overview_trend),
                        on_drill_bucket: Rc::new(Self::drill_overview_trend_bucket),
                        on_jump_history: Rc::new(Self::jump_overview_trend_to_history),
                        on_open_focus: None,
                    },
                },
            )
            .into_any_element()
        })
    }
}
