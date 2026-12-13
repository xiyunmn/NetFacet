//! Durable detail facts. These are observations, never shares allocated from an app total.
use std::{cmp::Ordering, collections::BTreeMap};

use netfacet_protocol::*;
use rusqlite::{params, params_from_iter, types::Value};

use crate::{
    CoreError, Result, invalid,
    store::{HostUsage, Store, UsageKey, row_u64},
};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProcessUsageKey {
    pub process: ProcessKey,
    pub usage: UsageKey,
}

#[derive(Debug, Clone)]
pub struct ProcessUsageRow {
    pub key: ProcessUsageKey,
    pub bytes: Bytes,
    pub quality_flags: u32,
}

#[derive(Debug, Clone)]
pub struct ProcessTotal {
    pub process: ProcessKey,
    pub app_id: Option<Id>,
    pub total: Amount,
}

pub fn matches_network(
    selection: &NetworkSelection,
    adapter: Option<Id>,
    profile: Option<Id>,
) -> bool {
    match selection {
        NetworkSelection::AllEligible {} => true,
        NetworkSelection::Selected {
            ids,
            include_unknown,
        } => {
            adapter.is_some_and(|id| ids.contains(&id))
                || profile.is_some_and(|id| ids.contains(&id))
                || (*include_unknown && adapter.is_none() && profile.is_none())
        }
    }
}

impl Store {
    /// Seed the aggregator before accepting new events: batches contain absolute values.
    pub fn load_process_usage(&self) -> Result<Vec<ProcessUsageRow>> {
        self.load_process_usage_since(i64::MIN)
    }
    pub fn load_process_usage_since(&self, cutoff: TimestampMs) -> Result<Vec<ProcessUsageRow>> {
        let mut stmt = self.conn.prepare("SELECT hour_ms,scope,app_id,adapter_id,profile_id,reason,pid,start_time_utc,rx_bytes,tx_bytes,quality_flags FROM process_usage_hourly WHERE hour_ms>=?1")?;
        let mut cursor = stmt.query([cutoff])?;
        let mut rows = Vec::new();
        while let Some(r) = cursor.next()? {
            self.check_detail_budget()?;
            if rows.len() >= 100_000 {
                return Err(CoreError::RangeTooLarge);
            }
            rows.push(ProcessUsageRow {
                key: ProcessUsageKey {
                    process: ProcessKey {
                        pid: r.get(6)?,
                        start_time_utc: r.get(7)?,
                    },
                    usage: UsageKey {
                        hour_ms: r.get(0)?,
                        source: DataSource::Captured,
                        scope: serde_json::from_value(ValueString(r.get(1)?))?,
                        app_id: r.get(2)?,
                        adapter_id: r.get(3)?,
                        profile_id: r.get(4)?,
                        reason: serde_json::from_value(ValueString(r.get(5)?))?,
                    },
                },
                bytes: Bytes {
                    rx: row_u64(r, 8)?,
                    tx: row_u64(r, 9)?,
                },
                quality_flags: r.get(10)?,
            });
        }
        Ok(rows)
    }

    pub fn load_hosts_since(&self, cutoff: TimestampMs) -> Result<Vec<HostUsage>> {
        let mut stmt=self.conn.prepare("SELECT hour_ms,app_id,adapter_id,profile_id,scope,host_key,remote_ip,name_evidence,rx_bytes,tx_bytes,first_ms,last_ms,quality_flags FROM hosts_hourly WHERE hour_ms>=?1")?;
        let mut cursor = stmt.query([cutoff])?;
        let mut rows = Vec::new();
        let mut allocated = 0usize;
        while let Some(r) = cursor.next()? {
            self.check_detail_budget()?;
            let host_len = detail_text_len(r, 5)?;
            let ip_len = detail_text_len(r, 6)?;
            if host_len > 4096 || ip_len > 256 {
                return Err(CoreError::RangeTooLarge);
            }
            allocated += 256 + host_len + ip_len;
            if allocated > 32 * 1024 * 1024 || rows.len() >= 100_000 {
                return Err(CoreError::RangeTooLarge);
            }
            let host: String = r.get(5)?;
            let remote_ip: String = r.get(6)?;
            rows.push(HostUsage {
                hour_ms: r.get(0)?,
                app_id: r.get(1)?,
                adapter_id: r.get(2)?,
                profile_id: r.get(3)?,
                scope: serde_json::from_value(ValueString(r.get(4)?))?,
                host,
                remote_ip,
                evidence: serde_json::from_value(ValueString(r.get(7)?))?,
                bytes: Bytes {
                    rx: row_u64(r, 8)?,
                    tx: row_u64(r, 9)?,
                },
                first_ms: r.get(10)?,
                last_ms: r.get(11)?,
                quality_flags: r.get(12)?,
            });
        }
        Ok(rows)
    }

    /// App detail is raw captured evidence, retaining hidden/excluded applications and
    /// the v1 history which predates process-level collection.
    pub fn app_totals(
        &self,
        filter: &TrafficFilter,
        range: TimeRange,
    ) -> Result<Vec<(Id, Amount)>> {
        let _snapshot = self.conn.unchecked_transaction()?;
        if matches!(
            filter.scope,
            Scope::Physical | Scope::Virtual | Scope::Unattributed
        ) {
            return Err(invalid("scope has no app detail"));
        }
        self.validate_detail_range(filter, range, None)?;
        let (predicate, values) = detail_predicate(filter, range, None);
        let sql = format!(
            "SELECT f.app_id,SUM(f.rx_bytes),SUM(f.tx_bytes),MAX(f.quality_flags&1)|MAX(f.quality_flags&2)|MAX(f.quality_flags&4)|MAX(f.quality_flags&8)|MAX(f.quality_flags&16)|MAX(f.quality_flags&32) FROM usage_hourly f {predicate} AND f.source='captured' AND f.app_id IS NOT NULL GROUP BY f.app_id ORDER BY f.app_id"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let mut cursor = stmt.query(params_from_iter(values))?;
        let coverage = self.detail_coverage(range, None)?;
        let mut rows = Vec::new();
        while let Some(r) = cursor.next()? {
            self.check_detail_budget()?;
            if rows.len() >= 20_000 {
                return Err(CoreError::RangeTooLarge);
            }
            let flags: u32 = r.get(3)?;
            rows.push((
                r.get(0)?,
                Amount {
                    bytes: direction(
                        Bytes {
                            rx: row_u64(r, 1)?,
                            tx: row_u64(r, 2)?,
                        },
                        filter.direction,
                    ),
                    availability: if coverage.0 && flags == 0 {
                        Availability::Complete
                    } else {
                        Availability::Partial
                    },
                    quality_flags: flags | coverage.1,
                },
            ));
        }
        Ok(rows)
    }

    /// Raw per-process bytes for app/process rows. Current exclusion rules do not erase facts.
    /// Return the complete bounded result; the service owns stable cross-page snapshots.
    pub fn process_totals(
        &self,
        filter: &TrafficFilter,
        range: TimeRange,
        daily: Option<DailyHours>,
    ) -> Result<Vec<ProcessTotal>> {
        let _snapshot = self.conn.unchecked_transaction()?;
        if matches!(filter.scope, Scope::Physical | Scope::Virtual) {
            return Err(invalid("interface counters have no process identity"));
        }
        self.validate_detail_range(filter, range, daily)?;
        let (predicate, values) = detail_predicate(filter, range, daily);
        let sql = format!(
            "SELECT f.pid,f.start_time_utc,f.app_id,SUM(f.rx_bytes),SUM(f.tx_bytes),MAX(f.quality_flags&1)|MAX(f.quality_flags&2)|MAX(f.quality_flags&4)|MAX(f.quality_flags&8)|MAX(f.quality_flags&16)|MAX(f.quality_flags&32) FROM process_usage_hourly f {predicate} GROUP BY f.pid,f.start_time_utc,f.app_id ORDER BY f.pid,f.start_time_utc"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let mut cursor = stmt.query(params_from_iter(values))?;
        let started: i64 = self.conn.query_row(
            "SELECT process_capture_from_ms FROM detail_meta WHERE id=1",
            [],
            |r| r.get(0),
        )?;
        let coverage = self.detail_coverage(range, daily)?;
        let mut rows = Vec::new();
        while let Some(r) = cursor.next()? {
            self.check_detail_budget()?;
            if rows.len() >= 20_000 {
                return Err(CoreError::RangeTooLarge);
            }
            let flags: u32 = r.get(5)?;
            rows.push(ProcessTotal {
                process: ProcessKey {
                    pid: r.get(0)?,
                    start_time_utc: r.get(1)?,
                },
                app_id: r.get(2)?,
                total: Amount {
                    bytes: direction(
                        Bytes {
                            rx: row_u64(r, 3)?,
                            tx: row_u64(r, 4)?,
                        },
                        filter.direction,
                    ),
                    quality_flags: flags | coverage.1,
                    availability: if range.start_ms >= started && coverage.0 && flags == 0 {
                        Availability::Complete
                    } else {
                        Availability::Partial
                    },
                },
            });
        }
        Ok(rows)
    }

    /// Query captured host evidence at its original hour. Daily materializations are maintained
    /// by commit_usage_batch; hourly filtering preserves DST, partial days and daily windows.
    pub fn hosts_query_rows(&self, query: &HostsQuery) -> Result<Vec<HostRow>> {
        let _snapshot = self.conn.unchecked_transaction()?;
        if matches!(query.traffic.scope, Scope::Physical | Scope::Virtual) {
            return Err(invalid("interface counters have no host detail"));
        }
        if query.search.len() > 4096 || query.sort.len() > 8 {
            return Err(invalid("invalid host search/sort"));
        }
        if query.sort.iter().any(|s| {
            !matches!(
                s.field,
                SortField::Name
                    | SortField::RxBytes
                    | SortField::TxBytes
                    | SortField::TotalBytes
                    | SortField::Time
                    | SortField::LastSeen
            )
        }) {
            return Err(invalid("unsupported host sort"));
        }
        self.validate_detail_range(&query.traffic, query.range, query.daily_hours)?;
        let (predicate, values) = detail_predicate(&query.traffic, query.range, query.daily_hours);
        let sql = format!(
            "SELECT f.app_id,f.host_key,f.remote_ip,f.name_evidence,f.rx_bytes,f.tx_bytes,f.first_ms,f.last_ms,f.quality_flags FROM hosts_hourly f {predicate}"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let mut cursor = stmt.query(params_from_iter(values))?;
        let mut groups: BTreeMap<(Option<Id>, String), HostRow> = BTreeMap::new();
        let needle = query.search.to_lowercase();
        let coverage = self.detail_coverage(query.range, query.daily_hours)?;
        let mut allocated = 0usize;
        while let Some(r) = cursor.next()? {
            self.check_detail_budget()?;
            // Evidence strings originate at OS / database boundaries; bound all retained text.
            if detail_text_len(r, 1)? > 4096 || detail_text_len(r, 2)? > 256 {
                return Err(CoreError::RangeTooLarge);
            }
            let host: String = r.get(1)?;
            let ip: String = r.get(2)?;
            if !host.to_lowercase().contains(&needle) && !ip.to_lowercase().contains(&needle) {
                continue;
            }
            let app = if query.grouping == HostGrouping::App {
                r.get(0)?
            } else {
                None
            };
            let evidence: NameEvidence = serde_json::from_value(ValueString(r.get(3)?))?;
            let flags: u32 = r.get(8)?;
            let key = (app, host.clone());
            if !groups.contains_key(&key) {
                allocated += 512 + host.len() * 2;
                if groups.len() >= 20_000 || allocated > 16 * 1024 * 1024 {
                    return Err(CoreError::RangeTooLarge);
                }
                groups.insert(
                    key.clone(),
                    HostRow {
                        app_id: app,
                        host,
                        remote_ips: Vec::new(),
                        evidence,
                        total: Amount {
                            bytes: Bytes::default(),
                            availability: Availability::Partial,
                            quality_flags: coverage.1,
                        },
                        first_seen_ms: r.get(6)?,
                        last_seen_ms: r.get(7)?,
                    },
                );
            }
            let row = groups.get_mut(&key).expect("inserted");
            if !row.remote_ips.contains(&ip) {
                allocated += ip.len() + 32;
                if allocated > 16 * 1024 * 1024 {
                    return Err(CoreError::RangeTooLarge);
                }
                row.remote_ips.push(ip);
            }
            // Mixed name evidence must not promote a weaker IP/PTR observation to DNS proof.
            if row.evidence != evidence {
                row.evidence = NameEvidence::Ip;
            }
            let bytes = direction(
                Bytes {
                    rx: row_u64(r, 4)?,
                    tx: row_u64(r, 5)?,
                },
                query.traffic.direction,
            );
            row.total.bytes.rx = row.total.bytes.rx.saturating_add(bytes.rx);
            row.total.bytes.tx = row.total.bytes.tx.saturating_add(bytes.tx);
            row.total.quality_flags |= flags;
            row.first_seen_ms = row.first_seen_ms.min(r.get(6)?);
            row.last_seen_ms = row.last_seen_ms.max(r.get(7)?);
        }
        let mut rows: Vec<_> = groups.into_values().collect();
        for row in &mut rows {
            row.remote_ips.sort();
            row.total.availability = if coverage.0 && row.total.quality_flags == 0 {
                Availability::Complete
            } else {
                Availability::Partial
            };
        }
        rows.sort_by(|a, b| {
            for s in &query.sort {
                let order = match s.field {
                    SortField::Name => a.host.cmp(&b.host),
                    SortField::RxBytes => a.total.bytes.rx.cmp(&b.total.bytes.rx),
                    SortField::TxBytes => a.total.bytes.tx.cmp(&b.total.bytes.tx),
                    SortField::TotalBytes => a.total.bytes.total().cmp(&b.total.bytes.total()),
                    SortField::Time => a.first_seen_ms.cmp(&b.first_seen_ms),
                    SortField::LastSeen => a.last_seen_ms.cmp(&b.last_seen_ms),
                    _ => unreachable!("validated sort"),
                };
                let order = if s.descending { order.reverse() } else { order };
                if order != Ordering::Equal {
                    return order;
                }
            }
            a.host.cmp(&b.host).then(a.app_id.cmp(&b.app_id))
        });
        Ok(rows)
    }

    fn check_detail_budget(&self) -> Result<()> {
        if let Some(budget) = &self.query_budget {
            budget.check()?;
        }
        Ok(())
    }

    fn validate_detail_range(
        &self,
        filter: &TrafficFilter,
        range: TimeRange,
        daily: Option<DailyHours>,
    ) -> Result<()> {
        if range.start_ms >= range.end_ms
            || filter.app_ids.len() > MAX_BATCH_IDS
            || daily.is_some_and(|d| d.from_hour > 23 || d.to_hour > 24 || d.from_hour == d.to_hour)
        {
            return Err(invalid("invalid detail filter"));
        }
        if let NetworkSelection::Selected { ids, .. } = &filter.networks {
            if ids.len() > MAX_BATCH_IDS {
                return Err(invalid("too many networks"));
            }
            for id in ids {
                let exists: bool = self.conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM networks WHERE id=?1)",
                    [id],
                    |r| r.get(0),
                )?;
                if !exists {
                    return Err(CoreError::NotFound);
                }
            }
        }
        let mut stmt = self.conn.prepare("SELECT start_ms,end_ms FROM history_hours WHERE start_ms>=?1 AND end_ms<=?2 ORDER BY start_ms")?;
        let mut cursor = stmt.query(params![range.start_ms, range.end_ms])?;
        let mut previous = range.start_ms;
        while let Some(r) = cursor.next()? {
            self.check_detail_budget()?;
            let start: i64 = r.get(0)?;
            if start != previous {
                return Err(CoreError::PrecisionUnavailable);
            }
            previous = r.get(1)?;
        }
        if previous != range.end_ms {
            return Err(CoreError::PrecisionUnavailable);
        }
        Ok(())
    }

    fn detail_coverage(&self, range: TimeRange, daily: Option<DailyHours>) -> Result<(bool, u32)> {
        // Every caller has already validated that the calendar covers the full range.
        // Merge contiguous selected hours to avoid rerunning the same coverage index scan.
        let mut windows: Vec<TimeRange> = Vec::new();
        if let Some(d) = daily {
            let mut stmt = self.conn.prepare("SELECT start_ms,end_ms,local_hour FROM history_hours WHERE start_ms>=?1 AND end_ms<=?2 ORDER BY start_ms")?;
            let hours = stmt.query_map(params![range.start_ms, range.end_ms], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, u8>(2)?))
            })?;
            for hour in hours {
                self.check_detail_budget()?;
                let (start_ms, end_ms, h) = hour?;
                let outside = if d.from_hour < d.to_hour {
                    h < d.from_hour || h >= d.to_hour
                } else {
                    h < d.from_hour && h >= d.to_hour
                };
                if outside {
                    continue;
                }
                if let Some(last) = windows.last_mut().filter(|w| w.end_ms == start_ms) {
                    last.end_ms = end_ms;
                } else {
                    windows.push(TimeRange { start_ms, end_ms });
                }
            }
        } else {
            windows.push(range);
        }
        let mut complete = true;
        let mut flags = 0;
        let mut coverage = self.conn.prepare("SELECT start_ms,end_ms,state,quality_flags FROM capture_coverage WHERE source='etw' AND start_ms<?2 AND end_ms>?1 ORDER BY start_ms")?;
        for TimeRange { start_ms: start, end_ms: end } in windows {
            self.check_detail_budget()?;
            let mut reached = start;
            let mut cursor = coverage.query(params![start, end])?;
            while let Some(r) = cursor.next()? {
                self.check_detail_budget()?;
                let from: i64 = r.get(0)?;
                let to: i64 = r.get(1)?;
                let state: String = r.get(2)?;
                let quality: u32 = r.get(3)?;
                flags |= quality;
                if state != "complete" || from > reached {
                    complete = false;
                }
                reached = reached.max(to.min(end));
            }
            complete &= reached == end;
        }
        Ok((complete, flags))
    }
}

fn direction(b: Bytes, d: Direction) -> Bytes {
    match d {
        Direction::Total => b,
        Direction::Download => Bytes { rx: b.rx, tx: 0 },
        Direction::Upload => Bytes { rx: 0, tx: b.tx },
    }
}

fn detail_text_len(row: &rusqlite::Row<'_>, index: usize) -> Result<usize> {
    match row.get_ref(index)? {
        rusqlite::types::ValueRef::Text(text) => Ok(text.len()),
        _ => Err(invalid("detail text column has invalid type")),
    }
}

#[allow(non_snake_case)]
fn ValueString(s: String) -> serde_json::Value {
    serde_json::Value::String(s)
}

fn detail_predicate(
    filter: &TrafficFilter,
    range: TimeRange,
    daily: Option<DailyHours>,
) -> (String, Vec<Value>) {
    let mut sql = " JOIN history_hours h ON h.start_ms=f.hour_ms WHERE f.hour_ms>=? AND f.hour_ms<? AND f.scope=?".to_owned();
    let mut values = vec![
        Value::Integer(range.start_ms),
        Value::Integer(range.end_ms),
        Value::Text(crate::tag(&filter.scope)),
    ];
    fn ids(sql: &mut String, values: &mut Vec<Value>, ids: &[Id]) {
        for (i, id) in ids.iter().enumerate() {
            if i > 0 {
                sql.push(',');
            }
            sql.push('?');
            values.push(Value::Integer(*id));
        }
    }
    if !filter.app_ids.is_empty() {
        sql.push_str(" AND f.app_id IN (");
        ids(&mut sql, &mut values, &filter.app_ids);
        sql.push(')');
    }
    if let NetworkSelection::Selected {
        ids: selected,
        include_unknown,
    } = &filter.networks
    {
        sql.push_str(" AND (f.adapter_id IN (");
        ids(&mut sql, &mut values, selected);
        sql.push_str(") OR f.profile_id IN (");
        ids(&mut sql, &mut values, selected);
        sql.push(')');
        if *include_unknown {
            sql.push_str(" OR (f.adapter_id IS NULL AND f.profile_id IS NULL)");
        }
        sql.push(')');
    }
    if let Some(d) = daily {
        sql.push_str(if d.from_hour < d.to_hour {
            " AND (h.local_hour>=? AND h.local_hour<?)"
        } else {
            " AND (h.local_hour>=? OR h.local_hour<?)"
        });
        values.extend([
            Value::Integer(d.from_hour.into()),
            Value::Integer(d.to_hour.into()),
        ]);
    }
    (sql, values)
}
