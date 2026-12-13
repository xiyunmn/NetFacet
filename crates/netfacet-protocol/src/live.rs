use serde::{Deserialize, Serialize};

use crate::{Amount, Id, Rates, Revision, Scope, TimestampMs, TrafficFilter};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LiveSubscribe {
    pub traffic: TrafficFilter,
    pub window_seconds: u16,
    pub include_per_app: bool,
    pub include_per_network: bool,
    pub overlay_proxy: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LiveAccepted {
    pub subscription_id: u64,
    pub stream_epoch: String,
    /// First live frame after the bootstrap snapshot. All bootstrap samples have smaller sequences.
    pub next_seq: u64,
    /// Configured cadence. Compute rates using the elapsed time reported by each sample.
    pub sample_interval_ms: u32,
    /// Earliest sample interval held by the service, which may precede the requested window.
    pub retained_from_ms: TimestampMs,
    pub rule_revision: Revision,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ScopeRate {
    pub scope: Scope,
    pub amount: Amount,
    pub rate: Option<Rates>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AppRate {
    pub app_id: Id,
    pub scope: Scope,
    pub amount: Amount,
    pub rate: Option<Rates>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NetworkRate {
    pub adapter_id: Option<Id>,
    pub profile_id: Option<Id>,
    pub scope: Scope,
    pub amount: Amount,
    pub rate: Option<Rates>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LiveSample {
    pub seq: u64,
    pub start_ms: TimestampMs,
    pub ts_ms: TimestampMs,
    pub elapsed_ms: u64,
    pub scope_rates: Vec<ScopeRate>,
    pub per_app_rates: Vec<AppRate>,
    pub per_network_rates: Vec<NetworkRate>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GapReason {
    SlowClient,
    MemoryLimit,
    Sleep,
    ClockChanged,
    CollectorStopped,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LiveEvent {
    Bootstrap {
        samples: Vec<LiveSample>,
        complete: bool,
    },
    Frame {
        sample: LiveSample,
    },
    Gap {
        // Sleep and clock changes may also deliver a sample for this sequence with no valid rate.
        first_missing_seq: u64,
        last_missing_seq: u64,
        reason: GapReason,
    },
    Invalidated {
        rule_revision: Revision,
    },
}
