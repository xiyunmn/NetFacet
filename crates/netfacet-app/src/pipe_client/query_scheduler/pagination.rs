//! Validate snapshot identity and accumulate rows within a per-query page budget.

use netfacet_protocol::{
    ApiError, AppRow, AppsQuery, ErrorCode, HistoryQuery, HistoryResult, HistoryRow,
    MAX_PAGE_LIMIT, NetworkRow, Page, PageRequest, TimestampMs,
};

use super::{HistoryPartKind, MAX_PAGINATION_PAGES};

/// In-memory snapshots keep the first page's timestamp and reject changes of identity.
#[derive(Debug, Clone)]
struct SnapshotPages<T> {
    label: &'static str,
    snapshot_id: Option<String>,
    as_of_ms: TimestampMs,
    rows: Vec<T>,
    pages_fetched: usize,
    max_pages: usize,
}

impl<T> SnapshotPages<T> {
    fn new(label: &'static str, max_pages: usize) -> Self {
        Self {
            label,
            snapshot_id: None,
            as_of_ms: 0,
            rows: Vec::new(),
            pages_fetched: 0,
            max_pages: max_pages.max(1),
        }
    }

    fn push(&mut self, page: Page<T>) -> Result<Option<String>, ApiError> {
        match &self.snapshot_id {
            None => {
                self.snapshot_id = Some(page.snapshot_id);
                self.as_of_ms = page.as_of_ms;
            }
            Some(expected) if expected != &page.snapshot_id => {
                return Err(ApiError {
                    code: ErrorCode::Conflict,
                    message: format!(
                        "{}分页快照不一致（预期 {expected}，收到 {}），已中止续页",
                        self.label, page.snapshot_id
                    ),
                    native_code: None,
                    related_job_id: None,
                });
            }
            Some(_) => {}
        }
        self.rows.extend(page.rows);
        self.pages_fetched += 1;
        Ok(page.next_cursor)
    }

    fn finish(&mut self, next_cursor: Option<String>) -> Page<T> {
        Page {
            snapshot_id: self.snapshot_id.take().unwrap_or_default(),
            as_of_ms: self.as_of_ms,
            rows: std::mem::take(&mut self.rows),
            next_cursor,
        }
    }

    // Keep a cursor on a truncated prefix so the scheduler can report the limit.
    fn push_prefix(&mut self, page: Page<T>) -> GenericPageStep<T> {
        match self.push(page) {
            Err(err) => GenericPageStep::Error(err),
            Ok(Some(cursor)) if self.pages_fetched < self.max_pages => {
                GenericPageStep::NextCursor(cursor)
            }
            Ok(next_cursor) => GenericPageStep::Complete(self.finish(next_cursor)),
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct GenericPageAccumulator<T> {
    query_seq: u64,
    pages: SnapshotPages<T>,
}

pub(super) enum GenericPageStep<T> {
    NextCursor(String),
    Complete(Page<T>),
    Error(ApiError),
}

impl<T> GenericPageAccumulator<T> {
    pub(super) fn new(query_seq: u64, label: &'static str, max_pages: usize) -> Self {
        Self {
            query_seq,
            pages: SnapshotPages::new(label, max_pages),
        }
    }

    pub(super) fn query_seq(&self) -> u64 {
        self.query_seq
    }

    pub(super) fn snapshot_id(&self) -> Option<&str> {
        self.pages.snapshot_id.as_deref()
    }

    pub(super) fn on_page(&mut self, page: Page<T>, latest_seq: u64) -> Option<GenericPageStep<T>> {
        (self.query_seq == latest_seq).then(|| self.pages.push_prefix(page))
    }
}

/// Bounded same-snapshot cursor pagination accumulator for `AppsList`.
#[derive(Debug, Clone)]
pub struct AppsPageAccumulator {
    pub query_seq: u64,
    pub base_query: AppsQuery,
    pages: SnapshotPages<AppRow>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AppsPageStep {
    NextPage(AppsQuery),
    /// The returned cursor marks a display prefix that hit the page budget.
    Complete(Page<AppRow>),
    Error(ApiError),
}

impl AppsPageAccumulator {
    pub fn new(query_seq: u64, base_query: AppsQuery) -> Self {
        Self::with_max_pages(query_seq, base_query, MAX_PAGINATION_PAGES)
    }

    pub fn with_max_pages(query_seq: u64, mut base_query: AppsQuery, max_pages: usize) -> Self {
        base_query.page.cursor = None;
        Self {
            query_seq,
            base_query,
            pages: SnapshotPages::new("应用列表", max_pages),
        }
    }

    pub(super) fn snapshot_id(&self) -> Option<&str> {
        self.pages.snapshot_id.as_deref()
    }

    pub fn on_page(&mut self, page: Page<AppRow>, latest_query_seq: u64) -> Option<AppsPageStep> {
        if self.query_seq != latest_query_seq {
            return None;
        }
        Some(match self.pages.push_prefix(page) {
            GenericPageStep::NextCursor(cursor) => {
                let mut next = self.base_query.clone();
                next.page.cursor = Some(cursor);
                AppsPageStep::NextPage(next)
            }
            GenericPageStep::Complete(full) => AppsPageStep::Complete(full),
            GenericPageStep::Error(err) => AppsPageStep::Error(err),
        })
    }

    pub fn on_error(&self, err: ApiError, latest_query_seq: u64) -> Option<AppsPageStep> {
        if self.query_seq != latest_query_seq {
            return None;
        }
        Some(AppsPageStep::Error(err))
    }
}

/// Bounded same-snapshot cursor pagination accumulator for `HistoryQuery`.
#[derive(Debug, Clone)]
pub struct HistoryPageAccumulator {
    pub query_seq: u64,
    pub for_overview: bool,
    pub part: HistoryPartKind,
    pub base_query: HistoryQuery,
    expected_identity: Option<(String, String)>,
    header: Option<HistoryResult>,
    rows: Vec<HistoryRow>,
    pages_fetched: usize,
    max_pages: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum HistoryPageStep {
    NextPage(HistoryQuery),
    Complete(HistoryResult),
    Error(ApiError),
}

impl HistoryPageAccumulator {
    pub fn new(
        query_seq: u64,
        for_overview: bool,
        part: HistoryPartKind,
        base_query: HistoryQuery,
    ) -> Self {
        Self::with_max_pages(
            query_seq,
            for_overview,
            part,
            base_query,
            MAX_PAGINATION_PAGES,
        )
    }

    pub fn with_max_pages(
        query_seq: u64,
        for_overview: bool,
        part: HistoryPartKind,
        mut base_query: HistoryQuery,
        max_pages: usize,
    ) -> Self {
        base_query.page.cursor = None;
        Self {
            query_seq,
            for_overview,
            part,
            base_query,
            expected_identity: None,
            header: None,
            rows: Vec::new(),
            pages_fetched: 0,
            max_pages: max_pages.max(1),
        }
    }

    pub(super) fn query_id(&self) -> Option<&str> {
        self.expected_identity.as_ref().map(|(id, _)| id.as_str())
    }

    pub fn on_page(
        &mut self,
        mut result: HistoryResult,
        latest_query_seq: u64,
    ) -> Option<HistoryPageStep> {
        if self.query_seq != latest_query_seq {
            return None;
        }
        let next_cursor = result.page.next_cursor.take();
        let page_rows = std::mem::take(&mut result.page.rows);
        match &self.expected_identity {
            None => {
                self.expected_identity =
                    Some((result.query_id.clone(), result.page.snapshot_id.clone()));
                self.header = Some(result);
            }
            Some((exp_qid, exp_sid))
                if exp_qid != &result.query_id || exp_sid != &result.page.snapshot_id =>
            {
                return Some(HistoryPageStep::Error(ApiError {
                    code: ErrorCode::Conflict,
                    message: format!(
                        "历史查询分页快照不一致（预期 {exp_qid}/{exp_sid}，收到 {}/{}），已中止续页",
                        result.query_id, result.page.snapshot_id
                    ),
                    native_code: None,
                    related_job_id: None,
                }));
            }
            Some(_) => {}
        }
        self.rows.extend(page_rows);
        self.pages_fetched += 1;

        match next_cursor {
            Some(cursor) => {
                if self.pages_fetched >= self.max_pages {
                    return Some(HistoryPageStep::Error(ApiError {
                        code: ErrorCode::ResponseTooLarge,
                        message: format!(
                            "历史查询分页超过上限（{} 页，已获取 {} 行）",
                            self.max_pages,
                            self.rows.len()
                        ),
                        native_code: None,
                        related_job_id: None,
                    }));
                }
                let mut next = self.base_query.clone();
                next.page.cursor = Some(cursor);
                Some(HistoryPageStep::NextPage(next))
            }
            None => {
                let mut full = self
                    .header
                    .take()
                    .expect("header initialized on first page");
                full.page.rows = std::mem::take(&mut self.rows);
                full.page.next_cursor = None;
                Some(HistoryPageStep::Complete(full))
            }
        }
    }

    pub fn on_error(&self, err: ApiError, latest_query_seq: u64) -> Option<HistoryPageStep> {
        if self.query_seq != latest_query_seq {
            return None;
        }
        Some(HistoryPageStep::Error(err))
    }
}

/// Bounded same-snapshot cursor pagination accumulator for `NetworksList`.
#[derive(Debug, Clone)]
pub struct NetworksPageAccumulator {
    pages: SnapshotPages<NetworkRow>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum NetworksPageStep {
    NextPage(PageRequest),
    Complete(Page<NetworkRow>),
    Error(ApiError),
}

impl NetworksPageAccumulator {
    pub fn with_max_pages(max_pages: usize) -> Self {
        Self {
            pages: SnapshotPages::new("网络列表", max_pages),
        }
    }

    pub(super) fn snapshot_id(&self) -> Option<&str> {
        self.pages.snapshot_id.as_deref()
    }

    pub fn on_page(&mut self, page: Page<NetworkRow>) -> NetworksPageStep {
        // The network selector needs a complete list, even when other lists allow a prefix.
        match self.pages.push(page) {
            Err(err) => NetworksPageStep::Error(err),
            Ok(Some(cursor)) if self.pages.pages_fetched < self.pages.max_pages => {
                NetworksPageStep::NextPage(PageRequest {
                    limit: MAX_PAGE_LIMIT,
                    cursor: Some(cursor),
                })
            }
            Ok(Some(_)) => NetworksPageStep::Error(ApiError {
                code: ErrorCode::ResponseTooLarge,
                message: format!(
                    "网络列表分页超过上限（{} 页，已获取 {} 行）",
                    self.pages.max_pages,
                    self.pages.rows.len()
                ),
                native_code: None,
                related_job_id: None,
            }),
            Ok(None) => NetworksPageStep::Complete(self.pages.finish(None)),
        }
    }
}
