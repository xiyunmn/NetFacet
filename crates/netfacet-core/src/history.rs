use std::{borrow::Cow, collections::BTreeMap, io::Write, mem::size_of};

use netfacet_protocol::*;
use rusqlite::{Connection, params, params_from_iter, types::Value};

use crate::{
    CoreError, Result, invalid,
    rules::{RuleSet, excludes_from_app_net},
    store::*,
};

const HOUR: i64 = 3_600_000;
const DAY: i64 = 86_400_000;
const MAX_HISTORY_SPAN_MS: i64 = 3660 * DAY;

type HistoryCalendar<'a> = dyn FnMut(&str, TimeRange) -> Result<Vec<HistoryHour>> + 'a;

/// Conservative allocation allowance per query, including its cached rows and page copy.
/// At most two snapshots are retained. This is not an SQLite or process RSS limit.
pub const HISTORY_QUERY_BUDGET_BYTES: usize = 32 * 1024 * 1024;

// Conservative cumulative charges for retained allocations plus the largest temporary
// sweep/text allocation. Not reclaiming charges also covers map-to-row conversion and sort
// overlap. A page limit or Top N never substitutes for a bound on intermediate groups.
struct MemoryBudget {
    limit: usize,
    retained: usize,
    scratch: usize,
    cancellation: Option<QueryBudget>,
}
impl MemoryBudget {
    fn new(limit: usize, cancellation: Option<QueryBudget>) -> Self {
        Self {
            limit: limit.min(HISTORY_QUERY_BUDGET_BYTES),
            retained: 0,
            scratch: 0,
            cancellation,
        }
    }
    fn check(&self) -> Result<()> {
        if let Some(cancellation) = &self.cancellation {
            cancellation.check()?;
        }
        Ok(())
    }
    fn charge(&mut self, bytes: usize) -> Result<()> {
        self.check()?;
        let retained = self
            .retained
            .checked_add(bytes)
            .ok_or(CoreError::RangeTooLarge)?;
        if retained.saturating_add(self.scratch) > self.limit {
            return Err(CoreError::RangeTooLarge);
        }
        self.retained = retained;
        Ok(())
    }
    // Four slots cover Vec's minimum allocation and geometric growth. Tree entries also
    // charge node pointers/padding; owned strings are charged separately before copying.
    fn item<T>(&mut self, heap_bytes: usize) -> Result<()> {
        self.charge((4 * size_of::<T>()).saturating_add(heap_bytes))
    }
    fn scratch(&mut self, bytes: usize) -> Result<()> {
        self.check()?;
        self.scratch = self.scratch.max(bytes);
        if self.retained.saturating_add(self.scratch) > self.limit {
            return Err(CoreError::RangeTooLarge);
        }
        Ok(())
    }
}

/// The service generates timezone offset segments with Windows timezone APIs.
/// Core splits at BOTH local-hour and timezone-transition boundaries.
#[derive(Debug, Clone)]
pub struct OffsetSegment {
    pub range: TimeRange,
    pub utc_offset_minutes: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryHour {
    pub range: TimeRange,
    pub local_date: String,
    pub local_hour: u8,
    pub utc_offset_minutes: i32,
}
impl HistoryHour {
    pub fn contains(&self, timestamp: i64) -> bool {
        timestamp >= self.range.start_ms && timestamp < self.range.end_ms
    }
    pub fn validate(&self) -> Result<()> {
        if self.range.start_ms >= self.range.end_ms
            || self.range.end_ms - self.range.start_ms > HOUR
            || self.local_hour > 23
            || self.utc_offset_minutes.unsigned_abs() > 24 * 60
        {
            return Err(invalid("invalid history hour"));
        }
        parse_date(&self.local_date)?;
        let local = self
            .range
            .start_ms
            .checked_add(i64::from(self.utc_offset_minutes) * 60_000)
            .ok_or_else(|| invalid("timestamp overflow"))?;
        if self.local_date != date_string(local.div_euclid(DAY))
            || self.local_hour != local.rem_euclid(DAY).div_euclid(HOUR) as u8
        {
            return Err(invalid("history hour label disagrees with UTC offset"));
        }
        Ok(())
    }
}
pub fn generate_hours(segments: &[OffsetSegment]) -> Result<Vec<HistoryHour>> {
    let mut hours = Vec::new();
    let mut previous = None;
    for segment in segments {
        if segment.range.start_ms >= segment.range.end_ms
            || previous.is_some_and(|end| end != segment.range.start_ms)
        {
            return Err(invalid("offset segments must be contiguous and ordered"));
        }
        let offset = i64::from(segment.utc_offset_minutes) * 60_000;
        let mut start = segment.range.start_ms;
        while start < segment.range.end_ms {
            let local = start
                .checked_add(offset)
                .ok_or_else(|| invalid("timestamp overflow"))?;
            let end = start
                .checked_add(HOUR - local.rem_euclid(HOUR))
                .ok_or_else(|| invalid("timestamp overflow"))?
                .min(segment.range.end_ms);
            let hour = HistoryHour {
                range: TimeRange {
                    start_ms: start,
                    end_ms: end,
                },
                local_date: date_string(local.div_euclid(DAY)),
                local_hour: local.rem_euclid(DAY).div_euclid(HOUR) as u8,
                utc_offset_minutes: segment.utc_offset_minutes,
            };
            hour.validate()?;
            hours.push(hour);
            start = end;
        }
        previous = Some(segment.range.end_ms);
    }
    Ok(hours)
}

pub(crate) struct QuerySnapshot {
    // Keep the SQLite read transaction pinned across pages; Drop closes and rolls it back.
    pub _reader: Connection,
    pub owner: u64,
    pub created_ms: u64,
    pub fingerprint: String,
    pub result: HistoryResult,
    pub rows: Vec<HistoryRow>,
}

impl Store {
    /// now_monotonic_ms is service uptime. A connection ID scopes cursors and export IDs.
    pub fn history_query(
        &mut self,
        owner: u64,
        query: &HistoryQuery,
        now_monotonic_ms: u64,
    ) -> Result<HistoryResult> {
        self.history_query_with_budget(
            owner,
            query,
            now_monotonic_ms,
            HISTORY_QUERY_BUDGET_BYTES,
        )
    }
    /// A smaller allocation allowance for constrained callers and deterministic budget tests.
    /// Values above the service allowance do not increase it; cursors reuse the checked snapshot.
    pub fn history_query_with_budget(
        &mut self,
        owner: u64,
        query: &HistoryQuery,
        now_monotonic_ms: u64,
        budget_bytes: usize,
    ) -> Result<HistoryResult> {
        self.history_query_inner(owner, query, now_monotonic_ms, budget_bytes, &mut |_, _| {
            Err(CoreError::PrecisionUnavailable)
        })
    }

    /// Use the database's saved time zone to resolve gaps in the persisted calendar.
    /// The resolver returns whole calendar hours that intersect the gap. They are never persisted.
    pub fn history_query_with_calendar(
        &mut self,
        owner: u64,
        query: &HistoryQuery,
        now_monotonic_ms: u64,
        mut calendar: impl FnMut(&str, TimeRange) -> Result<Vec<HistoryHour>>,
    ) -> Result<HistoryResult> {
        self.history_query_inner(
            owner,
            query,
            now_monotonic_ms,
            HISTORY_QUERY_BUDGET_BYTES,
            &mut calendar,
        )
    }

    fn history_query_inner(
        &mut self,
        owner: u64,
        query: &HistoryQuery,
        now_monotonic_ms: u64,
        budget_bytes: usize,
        calendar: &mut HistoryCalendar<'_>,
    ) -> Result<HistoryResult> {
        validate_query(query)?;
        self.expire_queries(now_monotonic_ms);
        let mut budget = MemoryBudget::new(budget_bytes, self.query_budget.clone());
        let network_ids = match &query.traffic.networks {
            NetworkSelection::Selected { ids, .. } => ids.len(),
            _ => 0,
        };
        budget.charge(
            4096_usize
                .saturating_add(query.sort.len().saturating_mul(128))
                .saturating_add((query.traffic.app_ids.len() + network_ids).saturating_mul(64))
                .saturating_add(
                    query
                        .page
                        .cursor
                        .as_ref()
                        .map_or(0, |c| c.len().saturating_mul(2)),
                ),
        )?;
        let fingerprint = query_fingerprint(query)?;
        if let Some(cursor) = &query.page.cursor {
            let (id, offset) = parse_cursor(cursor)?;
            let snapshot = self.snapshots.get(&id).ok_or(CoreError::QueryExpired)?;
            if snapshot.owner != owner || snapshot.fingerprint != fingerprint {
                return Err(invalid("cursor does not belong to this query/connection"));
            }
            return page(snapshot, offset, query.page.limit);
        }
        if self.snapshots.len() >= 2 {
            return Err(CoreError::Busy);
        }
        let reader = self.reader()?;
        // First read establishes the database snapshot, including its exact rule revision.
        let meta_bytes: i64 = reader.query_row(
            "SELECT length(CAST(value_json AS BLOB)) FROM settings WHERE domain='_meta'",
            [],
            |r| r.get(0),
        )?;
        budget.charge(
            usize::try_from(meta_bytes)
                .unwrap_or(usize::MAX)
                .saturating_mul(4),
        )?;
        let raw: String = reader.query_row(
            "SELECT value_json FROM settings WHERE domain='_meta'",
            [],
            |r| r.get(0),
        )?;
        let meta: Meta = serde_json::from_str(&raw)?;
        // load_rules builds the identity/effective-rule maps. Bound their input before allocating.
        for sql in [
            "SELECT 768 + 4 * (length(CAST(display_name AS BLOB)) + coalesce(length(CAST(exe_path AS BLOB)),0) + coalesce(length(CAST(msix_key AS BLOB)),0)) FROM apps",
            "SELECT 512 + 4 * (length(CAST(match_key AS BLOB)) + length(CAST(display_value AS BLOB))) FROM app_rules",
        ] {
            let mut stmt = reader.prepare(sql)?;
            let mut cursor = stmt.query([])?;
            while let Some(row) = cursor.next()? {
                budget.charge(usize::try_from(row.get::<_, i64>(0)?).unwrap_or(usize::MAX))?;
            }
        }
        let rules = load_rules(&reader, meta.rule_revision)?;
        let id = format!("{}-q{}", meta.database_id, self.next_query);
        self.next_query += 1;
        let (result, rows) = execute(&reader, &meta, &rules, query, &id, &mut budget, calendar)?;
        let snapshot = QuerySnapshot {
            _reader: reader,
            owner,
            created_ms: now_monotonic_ms,
            fingerprint,
            result,
            rows,
        };
        let result = page(&snapshot, 0, query.page.limit)?;
        self.snapshots.insert(id, snapshot);
        Ok(result)
    }
    /// Release expired SQLite read transactions even when clients stop making requests.
    /// The service calls this periodically using the same uptime clock as history_query.
    pub fn expire_queries(&mut self, now_monotonic_ms: u64) {
        self.snapshots
            .retain(|_, s| now_monotonic_ms.saturating_sub(s.created_ms) < 10_000);
    }
    pub fn release_queries(&mut self, owner: u64) {
        self.snapshots.retain(|_, s| s.owner != owner);
    }
    pub fn cancel_query(&mut self, owner: u64, query_id: &str) -> Result<()> {
        let snapshot = self
            .snapshots
            .get(query_id)
            .ok_or(CoreError::QueryExpired)?;
        if snapshot.owner != owner {
            return Err(invalid("query belongs to another connection"));
        }
        self.snapshots.remove(query_id);
        Ok(())
    }
    /// Export takes ownership of the pinned query and releases it even on writer failure.
    /// Acquire a still-live query (10 seconds); an acquired export has at most 60 seconds.
    pub fn export_history_csv(
        &mut self,
        owner: u64,
        query_id: &str,
        columns: &[String],
        now_monotonic_ms: u64,
        writer: &mut impl Write,
    ) -> Result<()> {
        let snapshot = self
            .snapshots
            .get(query_id)
            .ok_or(CoreError::QueryExpired)?;
        if snapshot.owner != owner {
            return Err(invalid("query belongs to another connection"));
        }
        if now_monotonic_ms.saturating_sub(snapshot.created_ms) >= 10_000 {
            self.snapshots.remove(query_id);
            return Err(CoreError::QueryExpired);
        }
        let columns = if columns.is_empty() {
            vec![
                "local_label".into(),
                "label".into(),
                "rx_bytes".into(),
                "tx_bytes".into(),
                "total_bytes".into(),
                "availability".into(),
                "quality_flags".into(),
            ]
        } else {
            columns.to_vec()
        };
        if columns.iter().any(|c| {
            ![
                "start_ms",
                "end_ms",
                "local_label",
                "label",
                "rx_bytes",
                "tx_bytes",
                "total_bytes",
                "availability",
                "quality_flags",
                "utc_offset_minutes",
            ]
            .contains(&c.as_str())
        }) {
            return Err(invalid("unknown CSV column"));
        }
        let snapshot = self.snapshots.remove(query_id).expect("checked query");
        let started = std::time::Instant::now();
        write_csv_row(writer, &columns)?;
        for r in snapshot.rows {
            if started.elapsed() >= std::time::Duration::from_secs(60) {
                return Err(CoreError::QueryExpired);
            }
            let cells = columns
                .iter()
                .map(|c| match c.as_str() {
                    "start_ms" => r.interval.start_ms.to_string(),
                    "end_ms" => r.interval.end_ms.to_string(),
                    "local_label" => r.local_label.clone(),
                    "label" => r.label.clone().unwrap_or_default(),
                    "rx_bytes" => r.amount.bytes.rx.to_string(),
                    "tx_bytes" => r.amount.bytes.tx.to_string(),
                    "total_bytes" => r.amount.bytes.total().to_string(),
                    "availability" => crate::tag(&r.amount.availability),
                    "quality_flags" => r.amount.quality_flags.to_string(),
                    "utc_offset_minutes" => r.utc_offset_minutes.to_string(),
                    _ => unreachable!(),
                })
                .collect::<Vec<_>>();
            write_csv_row(writer, &cells)?;
        }
        Ok(())
    }
}

pub fn csv_cell(value: &str) -> String {
    let trimmed = value.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    let prefix = trimmed.starts_with(['=', '+', '-', '@']) || value.starts_with(['\t', '\r', '\n']);
    let safe = if prefix {
        format!("'{value}")
    } else {
        value.to_owned()
    };
    format!("\"{}\"", safe.replace('"', "\"\""))
}
fn write_csv_row(writer: &mut impl Write, cells: &[String]) -> Result<()> {
    writeln!(
        writer,
        "{}\r",
        cells
            .iter()
            .map(|s| csv_cell(s))
            .collect::<Vec<_>>()
            .join(",")
    )?;
    Ok(())
}
fn validate_query(q: &HistoryQuery) -> Result<()> {
    if q.range.start_ms >= q.range.end_ms || !(1..=MAX_PAGE_LIMIT).contains(&q.page.limit) {
        return Err(invalid("invalid range/page size"));
    }
    if q.range.end_ms.saturating_sub(q.range.start_ms) > MAX_HISTORY_SPAN_MS {
        return Err(CoreError::RangeTooLarge);
    }
    if q.traffic.app_ids.len() > MAX_BATCH_IDS {
        return Err(invalid("too many applications"));
    }
    if let NetworkSelection::Selected { ids, .. } = &q.traffic.networks {
        if ids.len() > MAX_BATCH_IDS {
            return Err(invalid("too many networks"));
        }
    }
    if q.daily_hours
        .is_some_and(|h| h.from_hour > 23 || h.to_hour > 24 || h.from_hour == h.to_hour)
    {
        return Err(invalid("invalid daily hours"));
    }
    if q.top_n.is_some_and(|n| n == 0 || n > 500) {
        return Err(invalid("invalid top_n"));
    }
    if q.source != DataSource::Captured && q.traffic.scope != Scope::App {
        return Err(CoreError::UnsupportedSourceForScope);
    }
    if matches!(q.traffic.scope, Scope::Physical | Scope::Virtual)
        && (!q.traffic.app_ids.is_empty()
            || (matches!(q.view, HistoryView::Composition | HistoryView::Details)
                && q.group_by != GroupBy::Interface))
    {
        return Err(invalid("interface scopes have no application/host detail"));
    }
    if q.group_by == GroupBy::Host && q.source != DataSource::Captured {
        return Err(CoreError::UnsupportedSourceForScope);
    }
    if q.sort.iter().any(|s| {
        !matches!(
            s.field,
            SortField::Name
                | SortField::RxBytes
                | SortField::TxBytes
                | SortField::TotalBytes
                | SortField::Time
        )
    }) {
        return Err(invalid("unsupported history sort field"));
    }
    Ok(())
}
fn query_fingerprint(q: &HistoryQuery) -> Result<String> {
    let mut q = q.clone();
    q.page.cursor = None;
    // Store the complete canonical typed query, rather than accepting a client-supplied hash.
    Ok(serde_json::to_string(&q)?)
}
fn parse_cursor(cursor: &str) -> Result<(String, usize)> {
    let (id, offset) = cursor
        .rsplit_once(':')
        .ok_or_else(|| invalid("invalid cursor"))?;
    Ok((
        id.into(),
        offset
            .parse()
            .map_err(|_| invalid("invalid cursor offset"))?,
    ))
}
fn page(snapshot: &QuerySnapshot, offset: usize, limit: u16) -> Result<HistoryResult> {
    if offset > snapshot.rows.len() || offset % usize::from(limit) != 0 {
        return Err(invalid("invalid cursor offset"));
    }
    let end = offset.saturating_add(limit.into()).min(snapshot.rows.len());
    let mut result = snapshot.result.clone();
    result.page.rows = snapshot.rows[offset..end].to_vec();
    result.page.next_cursor =
        (end < snapshot.rows.len()).then(|| format!("{}:{end}", result.query_id));
    Ok(result)
}

#[derive(Clone)]
struct Network {
    id: Id,
    name: String,
    class: Option<AdapterClass>,
    first_ms: i64,
    removed_ms: Option<i64>,
}
struct Inputs {
    hours: Vec<HistoryHour>,
    coverage: Vec<Coverage>,
    coverage_max_end: Vec<i64>,
    networks: Vec<Network>,
    bindings: Vec<(Id, Id, i64, Option<i64>)>,
    fact_start_ms: i64,
}
fn load_inputs(
    conn: &Connection,
    meta: &Meta,
    q: &HistoryQuery,
    budget: &mut MemoryBudget,
    calendar: &mut HistoryCalendar<'_>,
) -> Result<Inputs> {
    let mut hours = Vec::new();
    let mut stmt = conn.prepare(
        "SELECT start_ms,end_ms,local_date,local_hour,utc_offset_minutes FROM history_hours
         WHERE start_ms>?3 AND start_ms<?2 AND end_ms>?1 ORDER BY start_ms",
    )?;
    let mut cursor = stmt.query(params![
        q.range.start_ms,
        q.range.end_ms,
        q.range.start_ms.saturating_sub(HOUR),
    ])?;
    let mut previous_end = q.range.start_ms;
    while let Some(r) = cursor.next()? {
        budget.check()?;
        let start: i64 = r.get(0)?;
        let end: i64 = r.get(1)?;
        if start < previous_end || end > q.range.end_ms {
            return Err(CoreError::PrecisionUnavailable);
        }
        if start > previous_end {
            append_calendar_gap(&mut hours, q, meta, previous_end, start, budget, calendar)?;
        }
        previous_end = end;
        let hour: u8 = r.get(3)?;
        if !matches_daily(q.daily_hours, hour) {
            continue;
        }
        budget.item::<HistoryHour>(text_len(r, 2)?)?;
        hours.push(HistoryHour {
            range: TimeRange {
                start_ms: start,
                end_ms: end,
            },
            local_date: r.get(2)?,
            local_hour: hour,
            utc_offset_minutes: r.get(4)?,
        });
    }
    if previous_end < q.range.end_ms {
        append_calendar_gap(
            &mut hours,
            q,
            meta,
            previous_end,
            q.range.end_ms,
            budget,
            calendar,
        )?;
    }
    // A bounded retention pass may leave older facts awaiting deletion.
    let fact_start_ms = q
        .range
        .start_ms
        .max(meta.retention_start_ms.unwrap_or(q.range.start_ms));
    let mut coverage: Vec<Coverage> = Vec::new();
    let mut latest = std::collections::HashMap::<Option<Id>, usize>::new();
    let mut coverage_max_end = Vec::new();
    let interfaces = matches!(q.traffic.scope, Scope::Physical | Scope::Virtual);
    let source = if interfaces { "interface" } else { "etw" };
    let mut stmt=conn.prepare("SELECT adapter_id,start_ms,end_ms,state,quality_flags FROM capture_coverage WHERE end_ms>?1 AND start_ms<?2 AND source=?3 AND ?4<>'srum' ORDER BY start_ms")?;
    let mut cursor = stmt.query(params![
        fact_start_ms,
        q.range.end_ms,
        source,
        crate::tag(&q.source)
    ])?;
    while let Some(r) = cursor.next()? {
        let adapter_id = r.get(0)?;
        let start_ms = r.get::<_, i64>(1)?.max(fact_start_ms);
        let end_ms: i64 = r.get(2)?;
        let state = match r.get_ref(3)?.as_str().map_err(|_| invalid("invalid coverage state"))? {
            "complete" => CoverageState::Complete,
            "partial" => CoverageState::Partial,
            "disabled" => CoverageState::Disabled,
            "failed" => CoverageState::Failed,
            _ => return Err(invalid("unknown coverage state")),
        };
        let quality_flags = r.get(4)?;
        if let Some(&index) = latest.get(&adapter_id) {
            let prior = &mut coverage[index];
            if prior.range.end_ms == start_ms && prior.state == state && prior.quality_flags == quality_flags {
                prior.range.end_ms = end_ms;
                continue;
            }
        } else {
            budget.item::<(Option<Id>, usize)>(0)?;
        }
        budget.item::<(Coverage, i64)>(0)?;
        latest.insert(adapter_id, coverage.len());
        coverage.push(Coverage {
            source: if interfaces { CoverageSource::Interface } else { CoverageSource::Etw },
            adapter_id,
            range: TimeRange { start_ms, end_ms },
            state,
            quality_flags,
            continue_previous: false,
        });
    }
    coverage_max_end.reserve_exact(coverage.len());
    for c in &coverage {
        coverage_max_end.push(c.range.end_ms.max(coverage_max_end.last().copied().unwrap_or(c.range.end_ms)));
    }
    let mut networks = Vec::new();
    let mut sql =
        "SELECT id,name,adapter_class,first_seen_ms,removed_ms FROM networks WHERE ".to_owned();
    let mut values = Vec::new();
    if interfaces || q.group_by == GroupBy::Interface {
        sql.push_str("1");
    } else if let NetworkSelection::Selected { ids, .. } = &q.traffic.networks {
        sql.push_str("id IN (");
        append_ids(&mut sql, &mut values, ids);
        sql.push(')');
    } else {
        sql.push('0');
    }
    let mut stmt = conn.prepare(&sql)?;
    let mut cursor = stmt.query(params_from_iter(values))?;
    while let Some(r) = cursor.next()? {
        budget.item::<Network>(text_len(r, 1)?)?;
        let class: Option<String> = r.get(2)?;
        networks.push(Network {
            id: r.get(0)?,
            name: r.get(1)?,
            class: class
                .map(|c| serde_json::from_value(serde_json::Value::String(c)))
                .transpose()?,
            first_ms: r.get(3)?,
            removed_ms: r.get(4)?,
        });
    }
    let mut bindings = Vec::new();
    if interfaces && matches!(q.traffic.networks, NetworkSelection::Selected { .. }) {
        let mut stmt=conn.prepare("SELECT adapter_id,profile_id,start_ms,end_ms FROM network_bindings WHERE start_ms<?2 AND (end_ms IS NULL OR end_ms>?1)")?;
        let mut cursor = stmt.query(params![q.range.start_ms, q.range.end_ms])?;
        while let Some(r) = cursor.next()? {
            budget.item::<(Id, Id, i64, Option<i64>)>(0)?;
            bindings.push((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?));
        }
    }
    Ok(Inputs {
        hours,
        coverage,
        coverage_max_end,
        networks,
        bindings,
        fact_start_ms,
    })
}

fn append_calendar_gap(
    hours: &mut Vec<HistoryHour>,
    q: &HistoryQuery,
    meta: &Meta,
    start_ms: i64,
    end_ms: i64,
    budget: &mut MemoryBudget,
    calendar: &mut HistoryCalendar<'_>,
) -> Result<()> {
    let mut previous_end = start_ms;
    let gap = calendar(&meta.history_time_zone, TimeRange { start_ms, end_ms })?;
    for mut hour in gap {
        budget.check()?;
        // A persisted short bucket can bound the interior gap inside a calendar hour.
        // Only the persisted seam can split that otherwise empty hour.
        if start_ms != q.range.start_ms {
            hour.range.start_ms = hour.range.start_ms.max(start_ms);
        }
        if end_ms != q.range.end_ms {
            hour.range.end_ms = hour.range.end_ms.min(end_ms);
        }
        if hour.range.start_ms != previous_end || hour.range.end_ms > end_ms {
            return Err(CoreError::PrecisionUnavailable);
        }
        previous_end = hour.range.end_ms;
        if matches_daily(q.daily_hours, hour.local_hour) {
            budget.item::<HistoryHour>(hour.local_date.len())?;
            hours.push(hour);
        }
    }
    if previous_end != end_ms {
        return Err(CoreError::PrecisionUnavailable);
    }
    Ok(())
}
fn matches_daily(daily: Option<DailyHours>, hour: u8) -> bool {
    daily.is_none_or(|daily| if daily.from_hour < daily.to_hour {
        hour >= daily.from_hour && hour < daily.to_hour
    } else {
        hour >= daily.from_hour || hour < daily.to_hour
    })
}
fn append_ids(sql: &mut String, values: &mut Vec<Value>, ids: &[Id]) {
    for (i, id) in ids.iter().enumerate() {
        if i > 0 { sql.push(','); }
        sql.push('?');
        values.push(Value::Integer(*id));
    }
}
// Both fact readers use the same time, application and network predicates. Network IDs are
// a union predicate on a fact, never a join that could multiply an adapter/profile match.
fn fact_filter(q: &HistoryQuery, fact_start_ms: i64) -> (String, Vec<Value>) {
    let mut sql = " JOIN history_hours h ON h.start_ms=f.hour_ms WHERE f.hour_ms>=? AND f.hour_ms<? AND f.scope=?".to_owned();
    let mut values = vec![Value::Integer(fact_start_ms), Value::Integer(q.range.end_ms), Value::Text(crate::tag(&q.traffic.scope))];
    if !q.traffic.app_ids.is_empty() {
        sql.push_str(" AND f.app_id IN (");
        append_ids(&mut sql, &mut values, &q.traffic.app_ids);
        sql.push(')');
    }
    if let NetworkSelection::Selected { ids, include_unknown } = &q.traffic.networks {
        sql.push_str(" AND (f.adapter_id IN (");
        append_ids(&mut sql, &mut values, ids);
        sql.push_str(") OR f.profile_id IN (");
        append_ids(&mut sql, &mut values, ids);
        sql.push(')');
        if *include_unknown { sql.push_str(" OR (f.adapter_id IS NULL AND f.profile_id IS NULL)"); }
        sql.push(')');
    }
    if let Some(daily) = q.daily_hours {
        sql.push_str(if daily.from_hour < daily.to_hour {
            " AND (h.local_hour>=? AND h.local_hour<?)"
        } else {
            " AND (h.local_hour>=? OR h.local_hour<?)"
        });
        values.extend([Value::Integer(daily.from_hour.into()), Value::Integer(daily.to_hour.into())]);
    }
    (sql, values)
}
fn validate_networks(q: &HistoryQuery, networks: &[Network]) -> Result<()> {
    if let NetworkSelection::Selected { ids, .. } = &q.traffic.networks {
        for id in ids {
            let net = networks
                .iter()
                .find(|n| n.id == *id)
                .ok_or(CoreError::NotFound)?;
            if (q.traffic.scope == Scope::Physical
                && net.class.is_some_and(|c| c != AdapterClass::Physical))
                || (q.traffic.scope == Scope::Virtual
                    && net.class.is_some_and(|c| c != AdapterClass::Virtual))
            {
                return Err(CoreError::InvalidNetworkForScope);
            }
        }
    }
    Ok(())
}
fn apply_direction(bytes: Bytes, direction: Direction) -> Bytes {
    match direction {
        Direction::Total => bytes,
        Direction::Download => Bytes {
            rx: bytes.rx,
            tx: 0,
        },
        Direction::Upload => Bytes {
            rx: 0,
            tx: bytes.tx,
        },
    }
}
fn add(to: &mut Bytes, bytes: Bytes) {
    to.rx += bytes.rx;
    to.tx += bytes.tx;
}
fn merge_windows(hours: &[HistoryHour]) -> Vec<TimeRange> {
    let mut windows: Vec<TimeRange> = Vec::new();
    for h in hours {
        if let Some(last) = windows.last_mut().filter(|w| w.end_ms == h.range.start_ms) {
            last.end_ms = h.range.end_ms;
        } else {
            windows.push(h.range);
        }
    }
    windows
}

/// Sweep disjoint UTC segments, never add durations of overlapping adapters.
fn captured_quality(
    inputs: &Inputs,
    q: &HistoryQuery,
    windows: &[TimeRange],
    budget: &mut MemoryBudget,
) -> Result<(Availability, u64, u32)> {
    let interfaces = matches!(q.traffic.scope, Scope::Physical | Scope::Virtual);
    let source = if interfaces {
        CoverageSource::Interface
    } else {
        CoverageSource::Etw
    };
    let mut any = false;
    let mut all = true;
    let mut disabled = true;
    let mut covered = 0;
    let mut quality = 0;
    let mut missing = false;
    // Reuse sweep buffers across windows and charge for their maximum combined capacity.
    let max_edges = 2_usize.saturating_add(inputs.coverage.len().saturating_mul(2))
        .saturating_add(inputs.networks.len().saturating_mul(2))
        .saturating_add(inputs.bindings.len().saturating_mul(2));
    budget.scratch(max_edges.saturating_mul(size_of::<i64>())
        .saturating_add(inputs.coverage.len().saturating_mul(size_of::<&Coverage>()))
        .saturating_add(inputs.hours.len().saturating_mul(8 * size_of::<TimeRange>())))?;
    let mut edges = Vec::new();
    let mut active = Vec::new();
    for w in windows {
        budget.check()?;
        edges.clear();
        active.clear();
        let end_index = inputs.coverage.partition_point(|c| c.range.start_ms < w.end_ms);
        let start_index = inputs.coverage_max_end[..end_index].partition_point(|end| *end <= w.start_ms);
        let candidates = &inputs.coverage[start_index..end_index];
        let extra = if interfaces { inputs.networks.len() + inputs.bindings.len() } else { 0 };
        edges.reserve_exact(2 + 2 * (candidates.len() + extra));
        active.reserve_exact(candidates.len());
        edges.extend([w.start_ms, w.end_ms]);
        for c in candidates {
            if c.source != source || c.range.end_ms <= w.start_ms {
                continue;
            }
            edges.push(c.range.start_ms.max(w.start_ms));
            edges.push(c.range.end_ms.min(w.end_ms));
        }
        if interfaces {
            for n in &inputs.networks {
                if n.first_ms > w.start_ms && n.first_ms < w.end_ms {
                    edges.push(n.first_ms);
                }
                if let Some(end) = n.removed_ms {
                    if end > w.start_ms && end < w.end_ms {
                        edges.push(end);
                    }
                }
            }
            for (_, _, start, end) in &inputs.bindings {
                if *start > w.start_ms && *start < w.end_ms {
                    edges.push(*start);
                }
                if let Some(end) = end {
                    if *end > w.start_ms && *end < w.end_ms {
                        edges.push(*end);
                    }
                }
            }
        }
        edges.sort_unstable();
        edges.dedup();
        let mut upcoming = candidates.iter().peekable();
        for pair in edges.windows(2) {
            budget.check()?;
            let start = pair[0];
            let end = pair[1];
            active.retain(|c: &&Coverage| c.range.end_ms > start);
            while let Some(c) = upcoming.next_if(|c| c.range.start_ms <= start) {
                if c.source == source && c.range.end_ms > start {
                    active.push(c);
                }
            }
            let mut expected = inputs
                    .networks
                    .iter()
                    .filter(|n| {
                        interfaces && n.class
                            == Some(if q.traffic.scope == Scope::Physical {
                                AdapterClass::Physical
                            } else {
                                AdapterClass::Virtual
                            })
                            && n.first_ms < end
                            && n.removed_ms.is_none_or(|r| r > start)
                    })
                    .filter(|n| match &q.traffic.networks {
                        NetworkSelection::AllEligible {} => true,
                        NetworkSelection::Selected { ids, .. } => {
                            ids.contains(&n.id)
                                || inputs.bindings.iter().any(|(a, p, s, e)| {
                                    *a == n.id
                                        && ids.contains(p)
                                        && *s < end
                                        && e.is_none_or(|e| e > start)
                                })
                        }
                    })
                    .map(|n| Some(n.id))
                    .chain((!interfaces).then_some(None))
                    .peekable();
            let has_expected = expected.peek().is_some();
            let mut segment_all = has_expected;
            let mut segment_any = false;
            let mut segment_disabled = has_expected;
            let mut segment_covered = has_expected;
            for adapter in expected {
                budget.check()?;
                // Every coverage boundary inside the window is a sweep edge, so an active
                // interval covers this whole segment.
                let applicable = active.iter().filter(|c| !interfaces || c.adapter_id == adapter);
                let (mut found, mut complete, mut bad, mut active, mut all_disabled) =
                    (false, false, false, false, true);
                for c in applicable {
                    found = true;
                    complete |= c.state == CoverageState::Complete && c.quality_flags == 0;
                    bad |= c.state != CoverageState::Complete || c.quality_flags != 0;
                    active |= matches!(c.state, CoverageState::Complete | CoverageState::Partial);
                    all_disabled &= c.state == CoverageState::Disabled;
                    quality |= c.quality_flags;
                }
                segment_all &= complete && !bad;
                segment_any |= active;
                segment_covered &= active;
                segment_disabled &= found && all_disabled;
            }
            if segment_covered {
                covered += (end - start) as u64;
            } else {
                missing = true;
            }
            any |= segment_any;
            all &= segment_all;
            disabled &= segment_disabled;
        }
    }
    let state = if windows.is_empty() {
        Availability::Complete
    } else if all {
        Availability::Complete
    } else if disabled {
        Availability::Disabled
    } else if any {
        Availability::Partial
    } else {
        Availability::NoData
    };
    if missing && any {
        quality |= quality_flags::SOURCE_GAP;
    }
    Ok((state, covered, quality))
}
fn amount(bytes: Bytes, availability: Availability, quality_flags: u32) -> Amount {
    let quality_flags = quality_flags
        | if bytes.total() > 0
            && matches!(availability, Availability::NoData | Availability::Disabled)
        {
            quality_flags::SOURCE_GAP
        } else {
            0
        };
    let availability = if bytes.total() > 0
        && matches!(availability, Availability::NoData | Availability::Disabled)
    {
        Availability::Partial
    } else if quality_flags != 0 && availability == Availability::Complete {
        Availability::Partial
    } else {
        availability
    };
    Amount {
        bytes,
        availability,
        quality_flags,
    }
}
fn combine_availability(
    a: Availability,
    b: Availability,
    a_requested: bool,
    b_requested: bool,
) -> Availability {
    if !a_requested {
        return b;
    }
    if !b_requested {
        return a;
    }
    if a == Availability::Complete && b == Availability::Complete {
        Availability::Complete
    } else if matches!(a, Availability::Complete | Availability::Partial)
        || matches!(b, Availability::Complete | Availability::Partial)
    {
        Availability::Partial
    } else if a == Availability::Disabled && b == Availability::Disabled {
        Availability::Disabled
    } else {
        Availability::NoData
    }
}

fn execute(
    conn: &Connection,
    meta: &Meta,
    rules: &RuleSet,
    q: &HistoryQuery,
    query_id: &str,
    budget: &mut MemoryBudget,
    calendar: &mut HistoryCalendar<'_>,
) -> Result<(HistoryResult, Vec<HistoryRow>)> {
    let inputs = load_inputs(conn, meta, q, budget, calendar)?;
    validate_networks(q, &inputs.networks)?;
    budget.charge(inputs.hours.len().saturating_mul(4 * size_of::<TimeRange>()))?;
    let windows = merge_windows(&inputs.hours);
    let requested_ms = windows.iter().map(|w| (w.end_ms - w.start_ms) as u64).sum();
    let grain = resolve_grain(q.grain, requested_ms);
    let (mut times, hour_times) = time_buckets(&inputs, q, grain, budget)?;
    let temporal = matches!(q.view, HistoryView::Trend | HistoryView::Calendar);
    let mut buckets = BTreeMap::new();
    if temporal {
        for time in 0..times.len() {
            insert_bucket(&mut buckets, time, None, &times, &inputs, rules, budget)?;
        }
    }
    let mut captured = Bytes::default();
    let mut srum = Bytes::default();
    let mut excluded = Bytes::default();
    let mut hidden = Bytes::default();
    let mut captured_flags = 0;
    let mut srum_flags = 0;
    let mut net = Bytes::default();
    let mut any_srum = false;
    let (filter, mut values) = fact_filter(q, inputs.fact_start_ms);
    let mut sql = format!("SELECT f.hour_ms,f.source='srum',f.app_id,f.adapter_id,f.rx_bytes,f.tx_bytes,f.quality_flags FROM usage_hourly f{filter}");
    match q.source {
        DataSource::Captured | DataSource::Srum => {
            sql.push_str(" AND f.source=?");
            values.push(Value::Text(crate::tag(&q.source)));
        }
        DataSource::CapturedWithSrumBeforeInstall => {
            sql.push_str(" AND (f.source='captured' OR (f.source='srum' AND h.end_ms<=?))");
            values.push(meta.cutoff_ms.map(Value::Integer).unwrap_or(Value::Null));
        }
    }
    let mut stmt = conn.prepare(&sql)?;
    let mut cursor = stmt.query(params_from_iter(values))?;
    while let Some(r) = cursor.next()? {
        budget.check()?;
        let hour: i64 = r.get(0)?;
        let time = hour_times[inputs.hours.binary_search_by_key(&hour, |h| h.range.start_ms)
            .expect("SQL selected a validated hour")];
        let is_srum: bool = r.get(1)?;
        let app: Option<Id> = r.get(2)?;
        let bytes = apply_direction(Bytes { rx: crate::store::row_u64(r, 4)?, tx: crate::store::row_u64(r, 5)? }, q.traffic.direction);
        let quality: u32 = r.get(6)?;
        if is_srum {
            any_srum = true;
            add(&mut srum, bytes);
            srum_flags |= quality | quality_flags::SRUM_COARSE;
        } else {
            add(&mut captured, bytes);
            captured_flags |= quality;
        }
        let flags = app.map(|id| rules.flags(id)).unwrap_or_default();
        // App drill-down retains excluded raw details, as in summary and CSV.
        if q.traffic.scope == Scope::App
            && q.traffic.app_ids.is_empty()
            && excludes_from_app_net(flags)
        {
            add(&mut excluded, bytes);
            continue;
        }
        add(&mut net, bytes);
        if flags.hide_from_ranking { add(&mut hidden, bytes); }
        times[time].has_srum |= is_srum;
        if !temporal && q.group_by == GroupBy::Host { continue; }
        let key = if temporal { None } else { Some(match q.group_by {
            GroupBy::App if flags.hide_from_ranking && q.traffic.app_ids.is_empty() => GroupKey::Other,
            GroupBy::App => app.map(GroupKey::App).unwrap_or(GroupKey::Unknown),
            GroupBy::Interface => r.get::<_, Option<Id>>(3)?.map(GroupKey::Interface).unwrap_or(GroupKey::Unknown),
            GroupBy::Host => unreachable!(),
        }) };
        let b = insert_bucket(&mut buckets, time, key, &times, &inputs, rules, budget)?;
        add(&mut b.bytes, bytes);
        b.quality |= quality;
    }
    let captured_windows = if q.source == DataSource::CapturedWithSrumBeforeInstall {
        windows
            .iter()
            .filter_map(|w| {
                let start_ms = w.start_ms.max(meta.cutoff_ms.unwrap_or(w.start_ms));
                (start_ms < w.end_ms).then_some(TimeRange {
                    start_ms,
                    end_ms: w.end_ms,
                })
            })
            .collect::<Vec<_>>()
    } else {
        windows.clone()
    };
    let (coverage_state, covered_ms, coverage_flags) =
        captured_quality(&inputs, q, &captured_windows, budget)?;
    let mut captured_state = coverage_state;
    if captured.total() == 0
        && !q.traffic.app_ids.is_empty()
        && q.traffic
            .app_ids
            .iter()
            .all(|id| rules.flags(*id).disable_app_capture)
    {
        captured_state = Availability::Disabled;
    }
    let has_captured = q.source != DataSource::Srum;
    let has_srum = q.source != DataSource::Captured;
    let captured_amount = if has_captured {
        amount(captured, captured_state, captured_flags | coverage_flags)
    } else {
        amount(Bytes::default(), Availability::NotApplicable, 0)
    };
    let srum_amount = if has_srum {
        amount(
            srum,
            if any_srum {
                Availability::Partial
            } else {
                Availability::NoData
            },
            srum_flags,
        )
    } else {
        amount(Bytes::default(), Availability::NotApplicable, 0)
    };
    // SRUM has no coverage proof. Restrict the combined missing/partial state to actual source windows.
    let captured_requested = has_captured
        && (q.source == DataSource::Captured
            || windows
                .iter()
                .any(|w| meta.cutoff_ms.is_none_or(|c| w.end_ms > c)));
    let srum_requested = has_srum
        && (q.source == DataSource::Srum
            || windows
                .iter()
                .any(|w| meta.cutoff_ms.is_some_and(|c| w.start_ms < c)));
    let state = combine_availability(
        captured_amount.availability,
        srum_amount.availability,
        captured_requested,
        srum_requested,
    );
    let summary = HistorySummary {
        net: amount(
            net,
            state,
            captured_amount.quality_flags | srum_amount.quality_flags,
        ),
        captured: captured_amount,
        srum: srum_amount,
        excluded_bytes: excluded,
        hidden_bytes: hidden,
        covered_ms: if has_captured { covered_ms } else { 0 },
        requested_ms,
    };
    if !temporal && q.group_by == GroupBy::Host {
        read_hosts(conn, &inputs, rules, q, &times, &hour_times, &mut buckets, budget)?;
    }
    let mut rows = build_rows(&inputs, rules, q, buckets, &times, &summary, meta,
        (coverage_state, coverage_flags), budget)?;
    budget.check()?;
    sort_rows(&mut rows, &q.sort);
    budget.check()?;
    let result = HistoryResult {
        query_id: query_id.into(),
        rule_revision: rules.revision(),
        time_zone: meta.history_time_zone.clone(),
        effective_windows: windows,
        resolved_grain: grain,
        summary,
        page: Page {
            snapshot_id: query_id.into(),
            as_of_ms: q.range.end_ms,
            rows: Vec::new(),
            next_cursor: None,
        },
    };
    Ok((result, rows))
}
fn resolve_grain(grain: Grain, ms: u64) -> Grain {
    if grain != Grain::Auto {
        return grain;
    }
    if ms <= 3 * DAY as u64 {
        Grain::Hour
    } else if ms <= 90 * DAY as u64 {
        Grain::Day
    } else if ms <= 730 * DAY as u64 {
        Grain::Week
    } else {
        Grain::Month
    }
}
// Hour membership belongs to a time bucket once, not once per app/host group.
struct TimeBucket {
    interval: TimeRange,
    label: String,
    offset: i32,
    hours: Vec<usize>,
    has_srum: bool,
}
struct Bucket {
    time: usize,
    key: Option<GroupKey>,
    name: Option<String>,
    bytes: Bytes,
    quality: u32,
}
type Buckets = BTreeMap<(usize, String), Bucket>;

fn time_buckets(inputs: &Inputs, q: &HistoryQuery, grain: Grain, budget: &mut MemoryBudget)
    -> Result<(Vec<TimeBucket>, Vec<usize>)>
{
    let grain = if q.view == HistoryView::Calendar { Grain::Day } else { grain };
    let mut times: Vec<TimeBucket> = Vec::new();
    let mut by_label = BTreeMap::new();
    let mut hour_times = Vec::new();
    for (index, hour) in inputs.hours.iter().enumerate() {
        budget.check()?;
        let label = if q.view == HistoryView::Composition { String::new() }
            else { grain_label(hour, grain, q.week_start)? };
        let id = if q.view != HistoryView::Composition && grain == Grain::Hour {
            hour.range.start_ms.to_string()
        } else { label.clone() };
        let time = if let Some(time) = by_label.get(&id) { *time } else {
            budget.item::<TimeBucket>(label.len() + 128 + id.len())?;
            let time = times.len();
            times.push(TimeBucket {
                interval: if q.view == HistoryView::Composition { q.range } else { hour.range },
                label,
                offset: hour.utc_offset_minutes,
                hours: Vec::new(),
                has_srum: false,
            });
            by_label.insert(id, time);
            time
        };
        let b = &mut times[time];
        b.interval.end_ms = if q.view == HistoryView::Composition { q.range.end_ms } else { hour.range.end_ms };
        budget.item::<usize>(0)?;
        b.hours.push(index);
        budget.item::<usize>(0)?;
        hour_times.push(time);
    }
    Ok((times, hour_times))
}

fn insert_bucket<'a>(buckets: &'a mut Buckets, time: usize, key: Option<GroupKey>,
    times: &[TimeBucket], inputs: &Inputs, rules: &RuleSet, budget: &mut MemoryBudget) -> Result<&'a mut Bucket>
{
    budget.check()?;
    let id = key.as_ref().map(serde_json::to_string).transpose()?.unwrap_or_default();
    let lookup = (time, id);
    match buckets.entry(lookup) {
        std::collections::btree_map::Entry::Occupied(entry) => Ok(entry.into_mut()),
        std::collections::btree_map::Entry::Vacant(entry) => {
            let name = key.as_ref().map(|key| key_label(key, rules, inputs));
            let key_bytes = match &key { Some(GroupKey::Host(host)) => host.len(), _ => 0 };
            let text_bytes = key_bytes + name.as_ref().map_or(0, |s| s.len());
            budget.item::<Bucket>(128 + entry.key().1.len() + text_bytes)?;
            budget.charge(4 * size_of::<HistoryRow>() + 3 * (text_bytes + times[time].label.len()))?;
            let name = name.map(Cow::into_owned);
            Ok(entry.insert(Bucket { time, key, name, bytes: Bytes::default(), quality: 0 }))
        }
    }
}
fn grain_label(h: &HistoryHour, grain: Grain, week: WeekStart) -> Result<String> {
    match grain {
        Grain::Hour => Ok(format!(
            "{} {:02}:00 {}{:02}:{:02}",
            h.local_date,
            h.local_hour,
            if h.utc_offset_minutes < 0 { "-" } else { "+" },
            h.utc_offset_minutes.unsigned_abs() / 60,
            h.utc_offset_minutes.unsigned_abs() % 60
        )),
        Grain::Day => Ok(h.local_date.clone()),
        Grain::Month => Ok(h.local_date[..7].into()),
        Grain::Week => {
            let (y, m, d) = parse_date(&h.local_date)?;
            let day = days_from_civil(y, m, d);
            let weekday = (day + 3).rem_euclid(7);
            let first = match week {
                WeekStart::Monday => 0,
                WeekStart::Sunday => 6,
                WeekStart::Saturday => 5,
            };
            Ok(date_string(day - (weekday - first).rem_euclid(7)))
        }
        Grain::Auto => unreachable!("resolved grain"),
    }
}
fn key_label<'a>(key: &'a GroupKey, rules: &'a RuleSet, inputs: &'a Inputs) -> Cow<'a, str> {
    match key {
        GroupKey::App(id) => rules
            .apps
            .get(id)
            .map(|a| Cow::Borrowed(a.display_name.as_str()))
            .unwrap_or_else(|| Cow::Owned(id.to_string())),
        GroupKey::Interface(id) => inputs
            .networks
            .iter()
            .find(|n| n.id == *id)
            .map(|n| Cow::Borrowed(n.name.as_str()))
            .unwrap_or_else(|| Cow::Owned(id.to_string())),
        GroupKey::Host(s) => Cow::Borrowed(s),
        GroupKey::Unknown => "Unknown".into(),
        GroupKey::Other => "Other (including hidden)".into(),
    }
}
#[allow(clippy::too_many_arguments)]
fn read_hosts(conn: &Connection, inputs: &Inputs, rules: &RuleSet, q: &HistoryQuery,
    times: &[TimeBucket], hour_times: &[usize], buckets: &mut Buckets, budget: &mut MemoryBudget) -> Result<()>
{
    let (filter, values) = fact_filter(q, inputs.fact_start_ms);
    let sql = format!("SELECT f.hour_ms,f.app_id,f.host_key,f.rx_bytes,f.tx_bytes,f.quality_flags FROM hosts_hourly f{filter}");
    let mut stmt = conn.prepare(&sql)?;
    let mut cursor = stmt.query(params_from_iter(values))?;
    while let Some(r) = cursor.next()? {
        budget.check()?;
        let app: Option<Id> = r.get(1)?;
        if q.traffic.scope == Scope::App
            && q.traffic.app_ids.is_empty()
            && app.is_some_and(|id| excludes_from_app_net(rules.flags(id)))
        {
            continue;
        }
        // Bound the host text before copying it out of SQLite or serializing the group key.
        budget.scratch(text_len(r, 2)?.saturating_mul(24).saturating_add(4096))?;
        let host = r.get(2)?;
        let hour = r.get(0)?;
        let time = hour_times[inputs.hours.binary_search_by_key(&hour, |h| h.range.start_ms)
            .expect("SQL selected a validated hour")];
        let bytes = apply_direction(Bytes { rx: crate::store::row_u64(r, 3)?, tx: crate::store::row_u64(r, 4)? }, q.traffic.direction);
        let b = insert_bucket(buckets, time, Some(GroupKey::Host(host)), times, inputs, rules, budget)?;
        add(&mut b.bytes, bytes);
        b.quality |= r.get::<_, u32>(5)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn build_rows(inputs: &Inputs, rules: &RuleSet, q: &HistoryQuery, buckets: Buckets,
    times: &[TimeBucket], summary: &HistorySummary, meta: &Meta, coverage: (Availability, u32),
    budget: &mut MemoryBudget) -> Result<Vec<HistoryRow>>
{
    // Calculate coverage once per time bucket, shared by every app/interface/host in it.
    let mut qualities = Vec::new();
    for time in times {
        budget.check()?;
        budget.item::<(Availability, u32, bool, bool)>(0)?;
        budget.scratch(inputs.hours.len().saturating_mul(8 * size_of::<TimeRange>()))?;
        let mut windows: Vec<TimeRange> = Vec::new();
        for &index in &time.hours {
            let range = inputs.hours[index].range;
            if let Some(last) = windows.last_mut().filter(|w| w.end_ms == range.start_ms) {
                last.end_ms = range.end_ms;
            } else { windows.push(range); }
        }
        let captured_windows = captured_windows(&windows, q.source, meta.cutoff_ms);
        let (state, flags) = if times.len() == 1 {
            coverage
        } else {
            let (state, _, flags) = captured_quality(inputs, q, &captured_windows, budget)?;
            (state, flags)
        };
        let captured_requested = !captured_windows.is_empty();
        let srum_requested = windows.iter().any(|w| meta.cutoff_ms.is_some_and(|c| w.start_ms < c));
        qualities.push((state, flags, captured_requested, srum_requested));
    }
    let all_disabled = !q.traffic.app_ids.is_empty()
        && q.traffic.app_ids.iter().all(|id| rules.flags(*id).disable_app_capture);
    let mut rows = Vec::new();
    for b in buckets.into_values() {
        budget.check()?;
        let time = &times[b.time];
        let (mut state, flags, captured_requested, srum_requested) = qualities[b.time];
        if b.bytes.total() == 0 && all_disabled { state = Availability::Disabled; }
        let srum_state = if time.has_srum { Availability::Partial } else { Availability::NoData };
        let availability = match q.source {
            DataSource::Captured => state,
            DataSource::Srum => srum_state,
            DataSource::CapturedWithSrumBeforeInstall => combine_availability(
                state, srum_state, captured_requested, srum_requested),
        };
        rows.push(HistoryRow {
            interval: time.interval,
            local_label: time.label.clone(),
            utc_offset_minutes: time.offset,
            key: b.key,
            label: b.name,
            amount: amount(b.bytes, availability, b.quality
                | if time.has_srum { quality_flags::SRUM_COARSE } else { 0 }
                | if q.source != DataSource::Srum { flags } else { 0 }),
        });
    }
    let temporal = matches!(q.view, HistoryView::Trend | HistoryView::Calendar);
    if q.group_by == GroupBy::Host && !temporal
        && rows.iter().map(|r| r.amount.bytes.total()).sum::<u64>() < summary.net.bytes.total()
    {
        for r in &mut rows { budget.check()?; r.amount.availability = Availability::Partial; }
    }
    if q.view == HistoryView::Composition {
        let mut other = rows.iter().position(|r| r.key == Some(GroupKey::Other)).map(|i| rows.remove(i));
        if let Some(n) = q.top_n {
            budget.check()?;
            rows.sort_by_key(|r| std::cmp::Reverse(r.amount.bytes.total()));
            budget.check()?;
            if rows.len() > n as usize {
                for row in rows.drain(n as usize..) {
                    budget.check()?;
                    if let Some(other) = &mut other {
                        add(&mut other.amount.bytes, row.amount.bytes);
                        other.amount.quality_flags |= row.amount.quality_flags;
                    } else { other = Some(row); }
                }
            }
        }
        if let Some(mut other) = other {
            other.key = Some(GroupKey::Other);
            other.label = Some("Other (including hidden)".into());
            rows.push(other);
        }
    }
    Ok(rows)
}
fn captured_windows(windows: &[TimeRange], source: DataSource, cutoff: Option<i64>) -> Vec<TimeRange> {
    windows.iter().filter_map(|w| {
        let start_ms = if source == DataSource::CapturedWithSrumBeforeInstall {
            w.start_ms.max(cutoff.unwrap_or(w.start_ms))
        } else { w.start_ms };
        (start_ms < w.end_ms).then_some(TimeRange { start_ms, end_ms: w.end_ms })
    }).collect()
}
fn text_len(row: &rusqlite::Row<'_>, column: usize) -> Result<usize> {
    match row.get_ref(column)? {
        rusqlite::types::ValueRef::Text(bytes) => Ok(bytes.len()),
        _ => Err(invalid("expected database text")),
    }
}
fn sort_rows(rows: &mut [HistoryRow], sort: &[Sort]) {
    rows.sort_by(|a, b| {
        for s in sort {
            let order = match s.field {
                SortField::Name => a.label.cmp(&b.label),
                SortField::RxBytes => a.amount.bytes.rx.cmp(&b.amount.bytes.rx),
                SortField::TxBytes => a.amount.bytes.tx.cmp(&b.amount.bytes.tx),
                SortField::TotalBytes => a.amount.bytes.total().cmp(&b.amount.bytes.total()),
                SortField::Time => a.interval.start_ms.cmp(&b.interval.start_ms),
                _ => unreachable!("validated sort"),
            };
            let order = if s.descending { order.reverse() } else { order };
            if !order.is_eq() {
                return order;
            }
        }
        a.interval
            .start_ms
            .cmp(&b.interval.start_ms)
            .then_with(|| a.local_label.cmp(&b.local_label))
            .then_with(|| format!("{:?}", a.key).cmp(&format!("{:?}", b.key)))
    });
}

fn parse_date(s: &str) -> Result<(i64, i64, i64)> {
    let parts: Vec<_> = s.split('-').collect();
    if parts.len() != 3 || s.len() != 10 {
        return Err(invalid("invalid local date"));
    }
    let parse = |s: &str| s.parse::<i64>().map_err(|_| invalid("invalid local date"));
    let (y, m, d) = (parse(parts[0])?, parse(parts[1])?, parse(parts[2])?);
    if !(1..=9999).contains(&y) || !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) {
        return Err(invalid("invalid local date"));
    }
    Ok((y, m, d))
}
pub fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 => {
            if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) {
                29
            } else {
                28
            }
        }
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}
pub fn monthly_period_dates(local_date: &str, reset_day: u8) -> Result<(String, String)> {
    if !(1..=31).contains(&reset_day) {
        return Err(invalid("invalid month reset day"));
    }
    let (y, m, d) = parse_date(local_date)?;
    let this = i64::from(reset_day).min(days_in_month(y, m));
    let start_month = if d < this {
        (y * 12 + m - 1) - 1
    } else {
        y * 12 + m - 1
    };
    let format = |index: i64| {
        let y = index.div_euclid(12);
        let m = index.rem_euclid(12) + 1;
        format!(
            "{y:04}-{m:02}-{:02}",
            i64::from(reset_day).min(days_in_month(y, m))
        )
    };
    Ok((format(start_month), format(start_month + 1)))
}
pub fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468
}
fn date_string(days: i64) -> String {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    y += i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}
