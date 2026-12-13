//! Live subscription identity, retention, bootstrap and frame acceptance.
use crate::NetFacetApp;
use crate::pipe_client::{PipeCommand, ServiceConnectionState};
use crate::state::{AcceptedLiveStream, BackendMode, LiveStreamKey};
use gpui_kit::Context;
use netfacet_protocol::{
    Direction, LiveAccepted, LiveSample, LiveSubscribe, NetworkSelection, Scope, TrafficFilter,
};

impl NetFacetApp {
    pub fn build_live_subscribe(&self) -> LiveSubscribe {
        let scope = self.vm.query.overview_scope;
        let networks = self
            .vm
            .query
            .overview_nets_by_scope
            .get(&scope)
            .cloned()
            .unwrap_or(NetworkSelection::AllEligible {});
        let overlay_proxy = self.vm.prefs.overlay_proxy && scope == Scope::App;
        // Root-cause fix for 5m right-side-only bug:
        // Always subscribe at least 300s (5m) covering all common Overview windows so shorter
        // windows (30s/1m/2m) crop locally and switching to 5m immediately shows full retained history;
        // longer Focus windows (15m/30m/1h) explicitly expand the subscription window.
        let window_seconds = self.vm.view.live_chart.temp_window_secs.clamp(300, 3600) as u16;
        LiveSubscribe {
            traffic: TrafficFilter {
                scope,
                networks,
                app_ids: vec![],
                direction: Direction::Total,
            },
            window_seconds,
            include_per_app: false,
            include_per_network: false,
            overlay_proxy,
        }
    }

    pub(crate) fn request_live_subscribe_if_live(&mut self) {
        if self.vm.data.mode != BackendMode::LiveService || self.is_window_hidden() {
            return;
        }
        let target = self.build_live_subscribe();
        let incompatible_ring = self
            .vm
            .data
            .live_ring_stream_key
            .as_ref()
            .is_some_and(|k| !k.matches_target(&target));
        let incompatible_sub = self
            .vm
            .data
            .live_active_subscription
            .as_ref()
            .is_some_and(|a| !a.key.matches_target(&target));
        if incompatible_ring || incompatible_sub {
            self.vm.data.release_live_snapshot();
            if let ServiceConnectionState::Connected(info) = &mut self.vm.data.connection {
                info.live_subscription_id = None;
                info.live_bootstrapping = false;
            }
        }
        if let Some(pipe) = self.session.pipe() {
            pipe.send(PipeCommand::SubscribeLive(target));
        }
    }

    /// Verifies that an incoming `LiveBootstrap` or `LiveFrame` event belongs to the currently
    /// accepted live subscription (`subscription_id`, `stream_epoch`), matches the active ring
    /// stream key and current desired UI target (`traffic`, `include_per_*`, `overlay_proxy`),
    /// respects window visibility & connection state, and is not from an older rule revision.
    fn live_event_matches_active(
        &self,
        subscription_id: u64,
        stream_epoch: &str,
        scope: Scope,
        overlay_proxy: bool,
    ) -> Option<(Scope, bool)> {
        if self.is_window_hidden() || !self.vm.data.connection.is_connected() {
            return None;
        }
        let active = self.vm.data.live_active_subscription.as_ref()?;
        if active.subscription_id != subscription_id || active.stream_epoch != stream_epoch {
            return None;
        }
        if active.key.traffic.scope != scope || active.key.overlay_proxy != overlay_proxy {
            return None;
        }
        if self.vm.data.live_ring_stream_key.as_ref() != Some(&active.key) {
            return None;
        }
        if self.vm.data.rule_revision > 0 && active.key.rule_revision < self.vm.data.rule_revision {
            return None;
        }
        let target = self.build_live_subscribe();
        if !active.key.matches_target(&target) {
            return None;
        }
        Some((active.key.traffic.scope, active.key.overlay_proxy))
    }

    pub(crate) fn accept_live_subscription(
        &mut self,
        accepted: LiveAccepted,
        query: LiveSubscribe,
        scope: Scope,
        overlay_proxy: bool,
        cx: &mut Context<Self>,
    ) {
        if self.is_window_hidden() || !self.vm.data.connection.is_connected() {
            return;
        }
        if query.traffic.scope != scope || query.overlay_proxy != overlay_proxy {
            return;
        }
        let target = self.build_live_subscribe();
        let stream_key = LiveStreamKey::from_accepted(&query, &accepted);
        if !stream_key.matches_target(&target) {
            // Late/queued LiveAccepted from a superseded filter/scope/network/overlay:
            // drop cleanly without polluting ring key, subscribed window, or active sub.
            return;
        }
        if self.vm.data.rule_revision > 0 && accepted.rule_revision < self.vm.data.rule_revision {
            return;
        }
        self.vm.data.live_error = None;
        let subscribed_window_secs = u32::from(query.window_seconds);
        // Preserve existing ring ONLY when expanding window on the exact same frozen
        // traffic/overlay query + stream_epoch + rule_revision + sample_interval;
        // clear on any scope/networks/app_ids/direction/overlay/epoch/rule_revision change.
        self.vm
            .data
            .begin_live_stream(stream_key.clone(), subscribed_window_secs);
        self.vm.data.live_active_subscription = Some(AcceptedLiveStream {
            subscription_id: accepted.subscription_id,
            stream_epoch: accepted.stream_epoch.clone(),
            query,
            key: stream_key,
        });
        if let ServiceConnectionState::Connected(info) = &mut self.vm.data.connection {
            info.live_subscription_id = Some(accepted.subscription_id);
            info.live_bootstrapping = true;
            info.live_sample_interval_ms = accepted.sample_interval_ms;
            info.live_retained_from_ms = Some(accepted.retained_from_ms);
            info.live_gap_notice = None;
        }
        let prev = self.vm.data.rule_revision;
        if prev > 0 && accepted.rule_revision > prev {
            self.vm.data.rule_revision = accepted.rule_revision;
            self.invalidate_and_refresh_after_rule_change_internal(true, cx);
        } else {
            self.vm.data.rule_revision = prev.max(accepted.rule_revision);
        }
        self.sync_live_waveform_panels(cx);
    }

    pub(crate) fn apply_live_bootstrap(
        &mut self,
        subscription_id: u64,
        stream_epoch: String,
        samples: Vec<LiveSample>,
        complete: bool,
        scope: Scope,
        overlay_proxy: bool,
        cx: &mut Context<Self>,
    ) {
        let Some((active_scope, active_overlay)) =
            self.live_event_matches_active(subscription_id, &stream_epoch, scope, overlay_proxy)
        else {
            return;
        };
        for s in &samples {
            self.vm.data.apply_protocol_live_sample(
                s,
                active_scope,
                active_overlay,
                &mut self.vm.view.live_chart,
            );
        }
        if complete {
            if let ServiceConnectionState::Connected(info) = &mut self.vm.data.connection {
                info.live_bootstrapping = false;
            }
            self.maybe_refresh_overview_on_resolved_range_change();
        }
        self.sync_live_waveform_panels(cx);
    }

    pub(crate) fn apply_live_frame(
        &mut self,
        subscription_id: u64,
        stream_epoch: String,
        sample: LiveSample,
        scope: Scope,
        overlay_proxy: bool,
        cx: &mut Context<Self>,
    ) {
        let Some((active_scope, active_overlay)) =
            self.live_event_matches_active(subscription_id, &stream_epoch, scope, overlay_proxy)
        else {
            return;
        };
        self.vm.data.apply_protocol_live_sample(
            &sample,
            active_scope,
            active_overlay,
            &mut self.vm.view.live_chart,
        );
        self.maybe_refresh_overview_on_resolved_range_change();
        self.sync_live_waveform_panels(cx);
    }
}
