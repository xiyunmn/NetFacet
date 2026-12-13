use std::collections::BTreeMap;

use netfacet_protocol::*;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::{Result, sql_u64, tag};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ThresholdState {
    #[default]
    Below,
    Warned,
    Exceeded,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    row: NotificationRow,
    read_ms: Option<i64>,
    dismissed_ms: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NotificationState {
    thresholds: BTreeMap<String, ThresholdState>,
    entries: BTreeMap<String, Entry>,
    next_id: Id,
}

pub struct LimitSample<'a> {
    pub limit_kind: &'a str,
    pub settings_revision: Revision,
    pub scope: Scope,
    pub period: TimeRange,
    pub recorded_bytes: u64,
    pub threshold_bytes: u64,
    pub warning_percent: u8,
    pub quality_flags: u32,
    pub now_ms: i64,
}

impl NotificationState {
    pub fn next_sequence(&self) -> Id {
        self.next_id + 1
    }
    pub fn contains_key(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }
    pub fn last_id(&self) -> Option<Id> {
        self.entries
            .values()
            .filter(|e| e.dismissed_ms.is_none())
            .map(|e| e.row.id)
            .max()
    }
    pub fn evaluate_limit(&mut self, sample: LimitSample<'_>) -> Option<Id> {
        let LimitSample {
            limit_kind,
            settings_revision,
            scope,
            period,
            recorded_bytes,
            threshold_bytes,
            warning_percent,
            quality_flags,
            now_ms,
        } = sample;
        let key = format!("{limit_kind}:{settings_revision}:{}", period.start_ms);
        let state = self.thresholds.get(&key).copied().unwrap_or_default();
        let new = if recorded_bytes >= threshold_bytes {
            ThresholdState::Exceeded
        } else if u128::from(recorded_bytes) * 100
            >= u128::from(threshold_bytes) * u128::from(warning_percent)
        {
            ThresholdState::Warned
        } else {
            ThresholdState::Below
        };
        if new <= state {
            return None;
        }
        self.thresholds.insert(key.clone(), new);
        let (kind, level) = if new == ThresholdState::Exceeded {
            (NotificationKind::LimitExceeded, Level::Error)
        } else {
            (NotificationKind::LimitWarning, Level::Warning)
        };
        Some(self.record(
            format!("limit:{key}:{new:?}"),
            kind,
            level,
            NotificationPayload::Limit {
                scope,
                period,
                recorded_bytes,
                threshold_bytes,
                quality_flags,
            },
            now_ms,
        ))
    }
    pub fn record(
        &mut self,
        key: String,
        kind: NotificationKind,
        level: Level,
        payload: NotificationPayload,
        now: i64,
    ) -> Id {
        if let Some(e) = self.entries.get_mut(&key) {
            e.row.occurrences += 1;
            e.row.last_ms = now;
            e.row.payload = payload;
            e.row.level = level;
            e.row.read = false;
            e.read_ms = None;
            // Dismiss is persistent deduplication, not deletion or re-creation.
            return e.row.id;
        }
        self.next_id += 1;
        let id = self.next_id;
        self.entries.insert(
            key,
            Entry {
                row: NotificationRow {
                    id,
                    kind,
                    level,
                    payload,
                    first_ms: now,
                    last_ms: now,
                    occurrences: 1,
                    read: false,
                },
                read_ms: None,
                dismissed_ms: None,
            },
        );
        id
    }
    pub fn rows(&self) -> Vec<NotificationRow> {
        let mut rows: Vec<_> = self
            .entries
            .values()
            .filter(|e| e.dismissed_ms.is_none())
            .map(|e| e.row.clone())
            .collect();
        rows.sort_by_key(|r| (std::cmp::Reverse(r.last_ms), std::cmp::Reverse(r.id)));
        rows
    }
    pub fn unread_count(&self) -> u64 {
        self.entries
            .values()
            .filter(|e| e.dismissed_ms.is_none() && e.read_ms.is_none())
            .count() as u64
    }
    pub fn mark_read(&mut self, selection: &NotificationSelection, read: bool, now: i64) {
        for e in self
            .entries
            .values_mut()
            .filter(|e| selected(&e.row, selection))
        {
            e.row.read = read;
            e.read_ms = read.then_some(now);
        }
    }
    pub fn dismiss(&mut self, selection: &NotificationSelection, now: i64) {
        for e in self
            .entries
            .values_mut()
            .filter(|e| selected(&e.row, selection))
        {
            e.dismissed_ms = Some(now);
        }
    }
    pub(crate) fn write_rows(&self, conn: &Connection) -> Result<()> {
        let mut statement=conn.prepare("INSERT INTO notifications VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10) ON CONFLICT(dedupe_key) DO UPDATE SET last_ms=excluded.last_ms,occurrences=excluded.occurrences,level=excluded.level,payload_json=excluded.payload_json,read_ms=excluded.read_ms,dismissed_ms=excluded.dismissed_ms")?;
        for (key, e) in &self.entries {
            let r = &e.row;
            statement.execute(params![
                r.id,
                tag(&r.kind),
                key,
                r.first_ms,
                r.last_ms,
                sql_u64(r.occurrences)?,
                tag(&r.level),
                serde_json::to_string(&r.payload)?,
                e.read_ms,
                e.dismissed_ms
            ])?;
        }
        Ok(())
    }
}

fn selected(row: &NotificationRow, selection: &NotificationSelection) -> bool {
    match selection {
        NotificationSelection::Ids { ids } => ids.contains(&row.id),
        NotificationSelection::Matching { kinds, before_ms } => {
            (kinds.is_empty() || kinds.contains(&row.kind)) && row.last_ms < *before_ms
        }
    }
}

/// Missing is meaningful only after a successful scan of a still-connected, awake network.
pub fn device_presence(
    connected: bool,
    awake: bool,
    scan_succeeded: bool,
    last_seen_ms: i64,
    now_ms: i64,
    missing_after_ms: i64,
) -> DevicePresence {
    if !connected {
        DevicePresence::NetworkDisconnected
    } else if awake && scan_succeeded && now_ms.saturating_sub(last_seen_ms) >= missing_after_ms {
        DevicePresence::Missing
    } else {
        DevicePresence::Seen
    }
}
