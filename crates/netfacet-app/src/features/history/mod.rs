//! History queries, section snapshots, CSV exports and page interactions.
mod export;
mod navigation;
mod query;
mod render;
mod results;

use crate::{
    NetFacetApp,
    pipe_client::{HistoryPartKind, JobPurpose},
};
use netfacet_protocol::{HistoryQuery, HistoryResult};
use netfacet_view_logic::history_nav::HistoryView;
use std::{path::PathBuf, time::Duration};

/// In-flight work only. Query settings, published data and UI state stay in the view model.
pub(crate) struct History {
    pending_export: Option<PendingHistoryExport>,
    export_freshness_ttl: Duration,
    next_wire_seq: u64,
    primary_wave: Option<ActiveHistoryWave>,
    background_wave: Option<ActiveHistoryWave>,
}

impl Default for History {
    fn default() -> Self {
        Self {
            pending_export: None,
            export_freshness_ttl: Duration::from_secs(8),
            next_wire_seq: 0,
            primary_wave: None,
            background_wave: None,
        }
    }
}

impl History {
    pub(crate) fn cancel_waves(&mut self) {
        self.primary_wave = None;
        self.background_wave = None;
    }

    pub(crate) fn cancel_pending_export(&mut self) {
        self.pending_export = None;
    }

    fn cancel_unsubmitted_export(&mut self) {
        if self
            .pending_export
            .as_ref()
            .is_some_and(|p| p.submitted_query_id.is_none())
        {
            self.cancel_pending_export();
        }
    }

    fn export_waits_for(&self, query_seq: u64) -> bool {
        self.pending_export
            .as_ref()
            .is_some_and(|p| p.waiting_query_seq == Some(query_seq))
    }
}

impl NetFacetApp {
    pub(crate) fn cancel_history_requests(&mut self) {
        self.history.cancel_waves();
        self.history.cancel_pending_export();
        self.vm
            .view
            .pending_export_dests
            .remove(&JobPurpose::HistoryExport);
    }

    #[cfg(feature = "ui-tests")]
    /// Allows tests to shorten the 8s pre-export freshness threshold without real sleeps.
    pub fn set_history_export_ttl_for_test(&mut self, ttl: Duration) {
        self.history.export_freshness_ttl = ttl;
    }
}

#[derive(Debug, Clone)]
struct PendingHistoryExport {
    dest_path: PathBuf,
    view: HistoryView,
    fingerprint: HistoryQuery,
    waiting_query_seq: Option<u64>,
    submitted_query_id: Option<String>,
    refreshed_once: bool,
}

#[derive(Debug, Clone)]
struct HistoryWaveSlot {
    primary: HistoryView,
    mirrors: Vec<HistoryView>,
    fingerprint: HistoryQuery,
    staged: Option<HistoryResult>,
}

#[derive(Debug, Clone)]
struct ActiveHistoryWave {
    query_seq: u64,
    pending_mask: u8,
    trend: Option<HistoryWaveSlot>,
    composition: Option<HistoryWaveSlot>,
    calendar: Option<HistoryWaveSlot>,
}

impl ActiveHistoryWave {
    fn slot(&self, part: HistoryPartKind) -> Option<&HistoryWaveSlot> {
        match part {
            HistoryPartKind::Trend => self.trend.as_ref(),
            HistoryPartKind::Composition => self.composition.as_ref(),
            HistoryPartKind::Calendar => self.calendar.as_ref(),
        }
    }

    fn staged(&self, part: HistoryPartKind) -> Option<&HistoryResult> {
        self.slot(part)?.staged.as_ref()
    }

    fn slot_mut(&mut self, part: HistoryPartKind) -> Option<&mut HistoryWaveSlot> {
        match part {
            HistoryPartKind::Trend => self.trend.as_mut(),
            HistoryPartKind::Composition => self.composition.as_mut(),
            HistoryPartKind::Calendar => self.calendar.as_mut(),
        }
    }

    fn all_views(&self) -> Vec<HistoryView> {
        let mut out = Vec::new();
        for slot in [&self.trend, &self.composition, &self.calendar]
            .into_iter()
            .flatten()
        {
            out.push(slot.primary);
            out.extend_from_slice(&slot.mirrors);
        }
        out
    }
}
