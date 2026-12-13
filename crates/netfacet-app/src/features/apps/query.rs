//! Serial application and proxy queries, publication and per-scope page limits.
use super::Apps;
use crate::{
    NetFacetApp,
    pipe_client::PipeCommand,
    state::{AppsQueryBindKey, BackendMode},
};
use gpui_kit::Context;
use netfacet_protocol::{
    ApiError, AppRow, AppSegment, AppsQuery, Direction, NetworkSelection, Page, PageRequest, Scope,
    Sort, SortField, TrafficFilter,
};

/// Serial two-scope fetch phase for `AppsList` (respecting `PipeClient`'s single `latest_apps_seq`
/// slot without expanding protocol or mixing `Scope::App` bytes under Proxy Core).
#[derive(Debug, Clone, Default)]
pub(super) enum AppsFetchPhase {
    #[default]
    Idle,
    ProxyOnly {
        bind_key: AppsQueryBindKey,
    },
    AppScope {
        bind_key: AppsQueryBindKey,
        frozen_query: AppsQuery,
    },
    ProxyFollowUp {
        bind_key: AppsQueryBindKey,
        regular_rows: Vec<AppRow>,
    },
}

impl Apps {
    pub(crate) fn reset_fetch(&mut self) {
        self.phase = AppsFetchPhase::Idle;
        self.app_scope_seq = None;
        self.proxy_scope_seq = None;
    }

    pub(crate) fn fetch_is_idle(&self) -> bool {
        matches!(self.phase, AppsFetchPhase::Idle)
    }
}

impl NetFacetApp {
    fn build_apps_query_for_scope(
        &self,
        scope: Scope,
        segment: AppSegment,
    ) -> Result<(AppsQuery, AppsQueryBindKey), String> {
        let sort_field = match self.vm.query.apps_sort_field {
            SortField::Name
            | SortField::TotalBytes
            | SortField::RxBytes
            | SortField::TxBytes
            | SortField::RxRate
            | SortField::TxRate => self.vm.query.apps_sort_field,
            _ => SortField::TotalBytes,
        };
        let totals_range = self.vm.query.apps_period.resolve_utc(
            self.vm.data.history_timezone.as_ref(),
            self.vm.data.now_ms,
            self.vm.data.mode == BackendMode::LiveService,
        )?;
        let states = self.vm.query.build_app_state_filter();
        let search = self.vm.query.normalized_apps_search();
        let bind_key = AppsQueryBindKey::from_query_and_range(&self.vm.query, totals_range);
        let query = AppsQuery {
            traffic: TrafficFilter {
                scope,
                networks: NetworkSelection::AllEligible {},
                app_ids: vec![],
                direction: Direction::Total,
            },
            segment,
            grouping: self.vm.query.apps_grouping,
            states,
            search,
            totals_range,
            sort: vec![Sort {
                field: sort_field,
                descending: self.vm.query.apps_sort_desc,
            }],
            page: PageRequest {
                limit: 200,
                cursor: None,
            },
        };
        Ok((query, bind_key))
    }

    pub(crate) fn request_apps_if_live(&mut self) {
        if self.vm.data.mode != BackendMode::LiveService || !self.vm.data.connection.is_connected()
        {
            return;
        }
        let proxy_only = self.vm.query.apps_segment == AppSegment::ProxyCore;
        let (scope, segment) = if proxy_only {
            (Scope::Proxy, AppSegment::ProxyCore)
        } else {
            (Scope::App, self.vm.query.apps_segment)
        };
        let (query, bind_key) = match self.build_apps_query_for_scope(scope, segment) {
            Ok(pair) => pair,
            Err(err) => {
                self.apps.reset_fetch();
                self.vm.data.apps_app_truncated_rows = None;
                self.vm.data.apps_proxy_truncated_rows = None;
                self.vm.data.apps_loading = false;
                self.vm.data.apps_proxy_loading = false;
                self.vm.data.apps_error = Some(err);
                return;
            }
        };
        // Clear previous truncation notices whenever starting a new Apps query generation.
        self.vm.data.apps_app_truncated_rows = None;
        self.vm.data.apps_proxy_truncated_rows = None;
        self.apps.app_scope_seq = None;
        self.apps.proxy_scope_seq = None;

        // Retain currently displayed rows ONLY when refreshing the exact same bind key;
        // changing period, grouping, segment, search, or filters clears stale rows/summary immediately.
        let retain = self
            .vm
            .data
            .published_apps_query
            .as_deref()
            .is_some_and(|old| {
                old.apps_period == self.vm.query.apps_period
                    && self.vm.data.apps_matches_current_query(old)
            });
        if !retain && self.vm.data.apps_bind_key.as_ref() != Some(&bind_key) {
            self.vm.data.apps.clear();
            self.vm.data.apps_bind_key = None;
        }
        if !retain && self.vm.data.apps_proxy_bind_key.as_ref() != Some(&bind_key) {
            self.vm.data.apps_proxy_rows = None;
            self.vm.data.apps_proxy_bind_key = None;
            self.vm.data.apps_proxy_error = None;
        }
        self.vm.data.apps_query_seq = self.vm.data.apps_query_seq.wrapping_add(1).max(1);
        let query_seq = self.vm.data.apps_query_seq;
        self.vm.data.apps_loading = true;
        self.vm.data.apps_proxy_loading = proxy_only;
        self.vm.data.apps_error = None;
        self.apps.phase = if proxy_only {
            self.apps.proxy_scope_seq = Some(query_seq);
            AppsFetchPhase::ProxyOnly { bind_key }
        } else {
            self.apps.app_scope_seq = Some(query_seq);
            AppsFetchPhase::AppScope {
                bind_key,
                frozen_query: query.clone(),
            }
        };
        if let Some(pipe) = self.session.pipe() {
            pipe.send(PipeCommand::FetchApps { query_seq, query });
        }
    }

    pub(crate) fn record_apps_limit(&mut self, query_seq: u64, retained_rows: usize) {
        if self.apps.app_scope_seq == Some(query_seq) {
            self.vm.data.apps_app_truncated_rows = Some(retained_rows);
        } else if self.apps.proxy_scope_seq == Some(query_seq) {
            self.vm.data.apps_proxy_truncated_rows = Some(retained_rows);
        }
    }

    pub(crate) fn apply_apps_loaded(
        &mut self,
        query_seq: u64,
        result: Result<Page<AppRow>, ApiError>,
        cx: &mut Context<Self>,
    ) {
        if query_seq != self.vm.data.apps_query_seq {
            return;
        }

        match std::mem::take(&mut self.apps.phase) {
            AppsFetchPhase::ProxyOnly { bind_key } => {
                self.vm.data.apps_loading = false;
                self.vm.data.apps_proxy_loading = false;
                match result {
                    Ok(page) => {
                        self.vm.data.published_apps_query = Some(Box::new(self.vm.query.clone()));
                        self.vm.data.record_app_identities(&page.rows);
                        self.vm.data.apps_proxy_rows = Some(page.rows.clone());
                        self.vm.data.apps_proxy_bind_key = Some(bind_key.clone());
                        self.vm.data.apps_bind_key = Some(bind_key);
                        self.vm.data.apps_proxy_error = None;
                        self.vm.data.apps = page.rows;
                        self.vm.data.apps_error = None;
                    }
                    Err(err) => {
                        self.vm.data.apps.clear();
                        self.vm.data.apps_bind_key = None;
                        self.vm.data.apps_proxy_rows = None;
                        self.vm.data.apps_proxy_bind_key = None;
                        self.vm.data.apps_error = Some(err.message);
                    }
                }
                self.sync_apps_table(cx);
            }

            AppsFetchPhase::AppScope {
                bind_key,
                frozen_query,
            } => {
                self.apply_app_scope(bind_key, frozen_query, result, cx);
            }
            AppsFetchPhase::ProxyFollowUp {
                bind_key,
                mut regular_rows,
            } => {
                self.vm.data.apps_loading = false;
                self.vm.data.apps_proxy_loading = false;
                self.vm.data.apps_bind_key = Some(bind_key.clone());
                self.vm.data.published_apps_query = Some(Box::new(self.vm.query.clone()));
                match result {
                    Ok(proxy_page) => {
                        self.vm.data.record_app_identities(&proxy_page.rows);
                        regular_rows.extend(proxy_page.rows.iter().cloned());
                        self.vm.data.apps = regular_rows;
                        self.vm.data.apps_proxy_rows = Some(proxy_page.rows);
                        self.vm.data.apps_proxy_bind_key = Some(bind_key);
                        self.vm.data.apps_proxy_error = None;
                    }
                    Err(err) => {
                        // Never fall back to Scope::App bytes for Proxy Core!
                        self.vm.data.apps = regular_rows;
                        self.vm.data.apps_proxy_rows = None;
                        self.vm.data.apps_proxy_bind_key = None;
                        self.vm.data.apps_proxy_error = Some(err.message);
                    }
                }
                self.sync_apps_table(cx);
            }

            AppsFetchPhase::Idle => {}
        }
    }

    fn apply_app_scope(
        &mut self,
        bind_key: AppsQueryBindKey,
        frozen_query: AppsQuery,
        result: Result<Page<AppRow>, ApiError>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(page) => {
                self.vm.data.record_app_identities(&page.rows);
                let mut regular_rows = Vec::with_capacity(page.rows.len());
                let mut has_proxy = false;
                for row in page.rows {
                    if row.rule.flags.is_proxy_core {
                        has_proxy = true;
                    } else {
                        regular_rows.push(row);
                    }
                }
                self.vm.data.apps_error = None;
                if !has_proxy {
                    self.vm.data.apps_bind_key = Some(bind_key.clone());
                    self.vm.data.published_apps_query = Some(Box::new(self.vm.query.clone()));
                    self.vm.data.apps_loading = false;
                    self.vm.data.apps_proxy_loading = false;
                    self.vm.data.apps_proxy_rows = None;
                    self.vm.data.apps_proxy_bind_key = None;
                    self.vm.data.apps_proxy_error = None;
                    self.vm.data.apps = regular_rows;
                } else {
                    self.request_proxy_follow_up(bind_key, frozen_query, regular_rows);
                }
            }
            Err(err) => {
                self.vm.data.apps_loading = false;
                self.vm.data.apps_proxy_loading = false;
                self.vm.data.apps.clear();
                self.vm.data.apps_bind_key = None;
                self.vm.data.apps_proxy_rows = None;
                self.vm.data.apps_proxy_bind_key = None;
                self.vm.data.apps_error = Some(err.message);
            }
        }
        if !self.vm.data.apps_proxy_loading {
            self.sync_apps_table(cx);
        }
    }

    fn request_proxy_follow_up(
        &mut self,
        bind_key: AppsQueryBindKey,
        frozen_query: AppsQuery,
        regular_rows: Vec<AppRow>,
    ) {
        // Keep the published table intact until both groups are ready.
        // Build Wave 2 directly from Wave 1's frozen query
        // so both waves share the exact same totals_range, grouping,
        // states, and search (never re-resolving across midnight).
        let mut proxy_query = frozen_query;
        proxy_query.traffic.scope = Scope::Proxy;
        proxy_query.segment = AppSegment::ProxyCore;
        proxy_query.page.cursor = None;

        self.vm.data.apps_query_seq = self.vm.data.apps_query_seq.wrapping_add(1).max(1);
        let seq2 = self.vm.data.apps_query_seq;
        // Keep `app_scope_seq` and `apps_app_truncated_rows` intact
        // so Wave 1's trailing `PageLimitReached` is never swallowed by Wave 2!
        self.apps.proxy_scope_seq = Some(seq2);
        self.vm.data.apps_proxy_loading = true;
        self.vm.data.apps_proxy_error = None;
        self.apps.phase = AppsFetchPhase::ProxyFollowUp {
            bind_key,
            regular_rows,
        };
        if let Some(pipe) = self.session.pipe() {
            pipe.send(PipeCommand::FetchApps {
                query_seq: seq2,
                query: proxy_query,
            });
        }
    }
}
