//! One scheduler per pipe connection. Each lane keeps only its latest pending query.
//! Continuations and snapshot releases use the same active slot as the initial request.

use std::collections::VecDeque;

use netfacet_protocol::{
    ApiError, AppsQuery, ConnectionRow, ConnectionsQuery, DeviceRow, DevicesQuery, ErrorCode,
    FirewallRow, FirewallSnapshot, HistoryQuery, HostRow, HostsQuery, MAX_PAGE_LIMIT,
    NotificationRow, NotificationsQuery, NotificationsSnapshot, Outcome, Page, PageRequest,
    PaginationTarget, PortRow, PortsQuery, Reply, Request, Revision,
};

use super::{HistoryPartKind, MAX_PAGINATION_PAGES, PageKind, PipeEvent};

mod pagination;

pub use pagination::{
    AppsPageAccumulator, AppsPageStep, HistoryPageAccumulator, HistoryPageStep,
    NetworksPageAccumulator, NetworksPageStep,
};
use pagination::{GenericPageAccumulator, GenericPageStep};

impl PageKind {
    fn limit_event<T>(self, query_seq: u64, page: &mut Page<T>) -> Option<PipeEvent> {
        page.next_cursor
            .take()
            .map(|_| PipeEvent::PageLimitReached {
                query_seq,
                kind: self,
                retained_rows: page.rows.len(),
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QueryLane {
    Networks,
    Apps,
    Overview,
    History,
    Connections,
    Hosts,
    DetailHosts,
    Ports,
    Firewall,
    Devices,
    Notifications,
}

impl QueryLane {
    const ALL: [Self; 11] = [
        Self::Networks,
        Self::Apps,
        Self::Overview,
        Self::History,
        Self::Connections,
        Self::Hosts,
        Self::DetailHosts,
        Self::Ports,
        Self::Firewall,
        Self::Devices,
        Self::Notifications,
    ];

    fn next_order(last: Option<Self>) -> [Self; 11] {
        let start = last
            .and_then(|l| {
                Self::ALL
                    .iter()
                    .position(|&x| x == l)
                    .map(|i| (i + 1) % Self::ALL.len())
            })
            .unwrap_or(0);
        let mut out = Self::ALL;
        out.rotate_left(start);
        out
    }
}

#[derive(Debug, Clone)]
struct PendingAppsJob {
    query_seq: u64,
    query: AppsQuery,
}

#[derive(Debug, Clone)]
struct PendingHistoryBundleJob {
    query_seq: u64,
    for_overview: bool,
    parts: VecDeque<(HistoryPartKind, HistoryQuery)>,
}

#[derive(Debug, Clone)]
struct PendingConnectionsJob {
    query_seq: u64,
    query: ConnectionsQuery,
}

#[derive(Debug, Clone)]
struct PendingHostsJob {
    query_seq: u64,
    query: HostsQuery,
}

#[derive(Debug, Clone)]
struct PendingPortsJob {
    query_seq: u64,
    query: PortsQuery,
}

#[derive(Debug, Clone)]
struct PendingDevicesJob {
    query_seq: u64,
    query: DevicesQuery,
}

#[derive(Debug, Clone)]
struct PendingNotificationsJob {
    query_seq: u64,
    query: NotificationsQuery,
}

#[derive(Debug, Clone)]
enum ActiveScheduledQuery {
    Releasing {
        request_id: Option<u64>,
    },
    Networks {
        request_id: Option<u64>,
        acc: NetworksPageAccumulator,
    },
    Apps {
        request_id: Option<u64>,
        acc: AppsPageAccumulator,
    },
    History {
        request_id: Option<u64>,
        acc: HistoryPageAccumulator,
        remaining_parts: VecDeque<(HistoryPartKind, HistoryQuery)>,
    },
    Connections {
        request_id: Option<u64>,
        base_query: ConnectionsQuery,
        acc: GenericPageAccumulator<ConnectionRow>,
    },
    Hosts {
        request_id: Option<u64>,
        for_detail: bool,
        base_query: HostsQuery,
        acc: GenericPageAccumulator<HostRow>,
    },
    Ports {
        request_id: Option<u64>,
        base_query: PortsQuery,
        acc: GenericPageAccumulator<PortRow>,
    },
    Firewall {
        request_id: Option<u64>,
        revision: Option<Revision>,
        management_enabled: bool,
        acc: GenericPageAccumulator<FirewallRow>,
    },
    Devices {
        request_id: Option<u64>,
        base_query: DevicesQuery,
        acc: GenericPageAccumulator<DeviceRow>,
    },
    Notifications {
        request_id: Option<u64>,
        base_query: NotificationsQuery,
        acc: GenericPageAccumulator<NotificationRow>,
    },
}

impl ActiveScheduledQuery {
    fn request_id(&self) -> Option<u64> {
        match self {
            Self::Releasing { request_id }
            | Self::Networks { request_id, .. }
            | Self::Apps { request_id, .. }
            | Self::History { request_id, .. }
            | Self::Connections { request_id, .. }
            | Self::Hosts { request_id, .. }
            | Self::Ports { request_id, .. }
            | Self::Firewall { request_id, .. }
            | Self::Devices { request_id, .. }
            | Self::Notifications { request_id, .. } => *request_id,
        }
    }

    fn set_request_id(&mut self, id: Option<u64>) {
        match self {
            Self::Releasing { request_id }
            | Self::Networks { request_id, .. }
            | Self::Apps { request_id, .. }
            | Self::History { request_id, .. }
            | Self::Connections { request_id, .. }
            | Self::Hosts { request_id, .. }
            | Self::Ports { request_id, .. }
            | Self::Firewall { request_id, .. }
            | Self::Devices { request_id, .. }
            | Self::Notifications { request_id, .. } => *request_id = id,
        }
    }

    fn unfinished_snapshot(&self, outcome: &Outcome) -> Option<PaginationTarget> {
        fn page_identity<T>(page: &Page<T>) -> (&str, bool) {
            (&page.snapshot_id, page.next_cursor.is_some())
        }

        if let Self::History { acc, .. } = self {
            let previous = acc.query_id();
            let reply = match outcome {
                Outcome::Ok(Reply::History(result)) => {
                    Some((result.query_id.as_str(), result.page.next_cursor.is_some()))
                }
                _ => None,
            };
            return unfinished_id(previous, reply).map(|query_id| PaginationTarget::History {
                query_id: query_id.into(),
            });
        }

        let previous = match self {
            Self::Networks { acc, .. } => acc.snapshot_id(),
            Self::Apps { acc, .. } => acc.snapshot_id(),
            Self::Connections { acc, .. } => acc.snapshot_id(),
            Self::Hosts { acc, .. } => acc.snapshot_id(),
            Self::Ports { acc, .. } => acc.snapshot_id(),
            Self::Firewall { acc, .. } => acc.snapshot_id(),
            Self::Devices { acc, .. } => acc.snapshot_id(),
            Self::Notifications { acc, .. } => acc.snapshot_id(),
            Self::History { .. } | Self::Releasing { .. } => return None,
        };
        let reply = match (self, outcome) {
            (Self::Networks { .. }, Outcome::Ok(Reply::Networks(page))) => {
                Some(page_identity(page))
            }
            (Self::Apps { .. }, Outcome::Ok(Reply::Apps(page))) => Some(page_identity(page)),
            (Self::Connections { .. }, Outcome::Ok(Reply::Connections(page))) => {
                Some(page_identity(page))
            }
            (Self::Hosts { .. }, Outcome::Ok(Reply::Hosts(page))) => Some(page_identity(page)),
            (Self::Ports { .. }, Outcome::Ok(Reply::Ports(page))) => Some(page_identity(page)),
            (Self::Devices { .. }, Outcome::Ok(Reply::Devices(page))) => Some(page_identity(page)),
            (Self::Firewall { .. }, Outcome::Ok(Reply::Firewall(snap))) => {
                Some(page_identity(&snap.page))
            }
            (Self::Notifications { .. }, Outcome::Ok(Reply::Notifications(snap))) => {
                Some(page_identity(&snap.page))
            }
            _ => None,
        };
        unfinished_id(previous, reply).map(|snapshot_id| PaginationTarget::Memory {
            snapshot_id: snapshot_id.into(),
        })
    }
}

fn unfinished_id<'a>(previous: Option<&'a str>, reply: Option<(&'a str, bool)>) -> Option<&'a str> {
    match reply {
        Some((id, has_cursor)) if previous.is_none_or(|p| p == id) => has_cursor.then_some(id),
        _ => previous,
    }
}

/// Unified single-connection bounded scheduler for ALL paginated queries (`Networks`, `Apps`,
/// `Overview`, `History`, `Connections`, `Hosts`, `DetailHosts`, `Ports`, `Firewall`, `Devices`,
/// `Notifications`).
#[derive(Debug, Clone)]
pub struct QueryScheduler {
    max_pages: usize,
    release_supported: bool,
    latest_apps_seq: u64,
    latest_overview_seq: u64,
    latest_history_seq: u64,
    latest_connections_seq: u64,
    latest_hosts_seq: u64,
    latest_detail_hosts_seq: u64,
    latest_ports_seq: u64,
    latest_firewall_seq: u64,
    latest_devices_seq: u64,
    latest_notifications_seq: u64,
    pending_networks: bool,
    pending_apps: Option<PendingAppsJob>,
    pending_overview: Option<PendingHistoryBundleJob>,
    pending_history: Option<PendingHistoryBundleJob>,
    pending_connections: Option<PendingConnectionsJob>,
    pending_hosts: Option<PendingHostsJob>,
    pending_detail_hosts: Option<PendingHostsJob>,
    pending_ports: Option<PendingPortsJob>,
    pending_firewall: Option<u64>,
    pending_devices: Option<PendingDevicesJob>,
    pending_notifications: Option<PendingNotificationsJob>,
    active: Option<ActiveScheduledQuery>,
    last_lane: Option<QueryLane>,
}

impl Default for QueryScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl QueryScheduler {
    pub fn new() -> Self {
        Self::with_max_pages(MAX_PAGINATION_PAGES)
    }

    pub fn with_max_pages(max_pages: usize) -> Self {
        Self {
            max_pages: max_pages.max(1),
            release_supported: false,
            latest_apps_seq: 0,
            latest_overview_seq: 0,
            latest_history_seq: 0,
            latest_connections_seq: 0,
            latest_hosts_seq: 0,
            latest_detail_hosts_seq: 0,
            latest_ports_seq: 0,
            latest_firewall_seq: 0,
            latest_devices_seq: 0,
            latest_notifications_seq: 0,
            pending_networks: false,
            pending_apps: None,
            pending_overview: None,
            pending_history: None,
            pending_connections: None,
            pending_hosts: None,
            pending_detail_hosts: None,
            pending_ports: None,
            pending_firewall: None,
            pending_devices: None,
            pending_notifications: None,
            active: None,
            last_lane: None,
        }
    }

    pub(super) fn set_service_version(&mut self, version: &str) {
        // Protocol v1 also serves 0.1.1; that release cannot decode this method.
        let mut parts = version.split('.');
        let mut number = || parts.next().and_then(|part| part.parse::<u32>().ok());
        self.release_supported = match (number(), number(), number()) {
            (Some(major), Some(minor), Some(patch)) => {
                parts.next().is_none() && (major, minor, patch) >= (0, 1, 2)
            }
            _ => false,
        };
    }

    pub fn has_active(&self) -> bool {
        self.active.is_some()
    }

    pub fn pending_slot_count(&self) -> usize {
        usize::from(self.pending_networks)
            + usize::from(self.pending_apps.is_some())
            + usize::from(self.pending_overview.is_some())
            + usize::from(self.pending_history.is_some())
            + usize::from(self.pending_connections.is_some())
            + usize::from(self.pending_hosts.is_some())
            + usize::from(self.pending_detail_hosts.is_some())
            + usize::from(self.pending_ports.is_some())
            + usize::from(self.pending_firewall.is_some())
            + usize::from(self.pending_devices.is_some())
            + usize::from(self.pending_notifications.is_some())
    }

    pub fn enqueue_networks(&mut self) {
        self.pending_networks = true;
    }

    pub fn enqueue_apps(&mut self, query_seq: u64, mut query: AppsQuery) {
        query.page.cursor = None;
        self.latest_apps_seq = query_seq;
        self.pending_apps = Some(PendingAppsJob { query_seq, query });
    }

    pub fn enqueue_connections(&mut self, query_seq: u64, mut query: ConnectionsQuery) {
        query.page.cursor = None;
        self.latest_connections_seq = query_seq;
        self.pending_connections = Some(PendingConnectionsJob { query_seq, query });
    }

    pub fn enqueue_hosts(&mut self, query_seq: u64, for_detail: bool, mut query: HostsQuery) {
        query.page.cursor = None;
        if for_detail {
            self.latest_detail_hosts_seq = query_seq;
            self.pending_detail_hosts = Some(PendingHostsJob { query_seq, query });
        } else {
            self.latest_hosts_seq = query_seq;
            self.pending_hosts = Some(PendingHostsJob { query_seq, query });
        }
    }

    pub fn enqueue_ports(&mut self, query_seq: u64, mut query: PortsQuery) {
        query.page.cursor = None;
        self.latest_ports_seq = query_seq;
        self.pending_ports = Some(PendingPortsJob { query_seq, query });
    }

    pub fn enqueue_firewall(&mut self, query_seq: u64) {
        self.latest_firewall_seq = query_seq;
        self.pending_firewall = Some(query_seq);
    }

    pub fn enqueue_devices(&mut self, query_seq: u64, mut query: DevicesQuery) {
        query.page.cursor = None;
        self.latest_devices_seq = query_seq;
        self.pending_devices = Some(PendingDevicesJob { query_seq, query });
    }

    pub fn enqueue_notifications(&mut self, query_seq: u64, mut query: NotificationsQuery) {
        query.page.cursor = None;
        self.latest_notifications_seq = query_seq;
        self.pending_notifications = Some(PendingNotificationsJob { query_seq, query });
    }

    pub fn enqueue_history_bundle(
        &mut self,
        query_seq: u64,
        for_overview: bool,
        mut trend: HistoryQuery,
        composition: Option<HistoryQuery>,
        calendar: Option<HistoryQuery>,
    ) {
        trend.page.cursor = None;
        let mut parts = VecDeque::with_capacity(3);
        parts.push_back((HistoryPartKind::Trend, trend));
        if let Some(mut comp) = composition {
            comp.page.cursor = None;
            parts.push_back((HistoryPartKind::Composition, comp));
        }
        if let Some(mut cal) = calendar {
            cal.page.cursor = None;
            parts.push_back((HistoryPartKind::Calendar, cal));
        }

        if for_overview {
            self.latest_overview_seq = query_seq;
            self.pending_overview = Some(PendingHistoryBundleJob {
                query_seq,
                for_overview: true,
                parts,
            });
        } else {
            self.latest_history_seq = query_seq;
            self.pending_history = Some(PendingHistoryBundleJob {
                query_seq,
                for_overview: false,
                parts,
            });
        }
    }

    pub fn pump_next(&mut self) -> Option<Request> {
        if self.active.is_some() {
            return None;
        }
        for lane in QueryLane::next_order(self.last_lane) {
            match lane {
                QueryLane::Networks => {
                    if self.pending_networks {
                        self.pending_networks = false;
                        self.last_lane = Some(QueryLane::Networks);
                        let req = Request::NetworksList {
                            page: PageRequest {
                                limit: MAX_PAGE_LIMIT,
                                cursor: None,
                            },
                        };
                        let acc = NetworksPageAccumulator::with_max_pages(self.max_pages);
                        self.active = Some(ActiveScheduledQuery::Networks {
                            request_id: None,
                            acc,
                        });
                        return Some(req);
                    }
                }
                QueryLane::Apps => {
                    if let Some(job) = self.pending_apps.take() {
                        self.last_lane = Some(QueryLane::Apps);
                        let req = Request::AppsList(job.query.clone());
                        let acc = AppsPageAccumulator::with_max_pages(
                            job.query_seq,
                            job.query,
                            self.max_pages,
                        );
                        self.active = Some(ActiveScheduledQuery::Apps {
                            request_id: None,
                            acc,
                        });
                        return Some(req);
                    }
                }
                QueryLane::Overview => {
                    if let Some(mut job) = self.pending_overview.take() {
                        if let Some((part, query)) = job.parts.pop_front() {
                            self.last_lane = Some(QueryLane::Overview);
                            let req = Request::HistoryQuery(query.clone());
                            let acc = HistoryPageAccumulator::with_max_pages(
                                job.query_seq,
                                job.for_overview,
                                part,
                                query,
                                self.max_pages,
                            );
                            self.active = Some(ActiveScheduledQuery::History {
                                request_id: None,
                                acc,
                                remaining_parts: job.parts,
                            });
                            return Some(req);
                        }
                    }
                }
                QueryLane::History => {
                    if let Some(mut job) = self.pending_history.take() {
                        if let Some((part, query)) = job.parts.pop_front() {
                            self.last_lane = Some(QueryLane::History);
                            let req = Request::HistoryQuery(query.clone());
                            let acc = HistoryPageAccumulator::with_max_pages(
                                job.query_seq,
                                job.for_overview,
                                part,
                                query,
                                self.max_pages,
                            );
                            self.active = Some(ActiveScheduledQuery::History {
                                request_id: None,
                                acc,
                                remaining_parts: job.parts,
                            });
                            return Some(req);
                        }
                    }
                }
                QueryLane::Connections => {
                    if let Some(job) = self.pending_connections.take() {
                        self.last_lane = Some(QueryLane::Connections);
                        let req = Request::ConnectionsLive(job.query.clone());
                        let acc =
                            GenericPageAccumulator::new(job.query_seq, "活动连接", self.max_pages);
                        self.active = Some(ActiveScheduledQuery::Connections {
                            request_id: None,
                            base_query: job.query,
                            acc,
                        });
                        return Some(req);
                    }
                }
                QueryLane::Hosts => {
                    if let Some(job) = self.pending_hosts.take() {
                        self.last_lane = Some(QueryLane::Hosts);
                        let req = Request::HostsHistory(job.query.clone());
                        let acc =
                            GenericPageAccumulator::new(job.query_seq, "历史主机", self.max_pages);
                        self.active = Some(ActiveScheduledQuery::Hosts {
                            request_id: None,
                            for_detail: false,
                            base_query: job.query,
                            acc,
                        });
                        return Some(req);
                    }
                }
                QueryLane::DetailHosts => {
                    if let Some(job) = self.pending_detail_hosts.take() {
                        self.last_lane = Some(QueryLane::DetailHosts);
                        let req = Request::HostsHistory(job.query.clone());
                        let acc = GenericPageAccumulator::new(
                            job.query_seq,
                            "应用通信主机",
                            self.max_pages,
                        );
                        self.active = Some(ActiveScheduledQuery::Hosts {
                            request_id: None,
                            for_detail: true,
                            base_query: job.query,
                            acc,
                        });
                        return Some(req);
                    }
                }
                QueryLane::Ports => {
                    if let Some(job) = self.pending_ports.take() {
                        self.last_lane = Some(QueryLane::Ports);
                        let req = Request::PortsLocal(job.query.clone());
                        let acc =
                            GenericPageAccumulator::new(job.query_seq, "本地端口", self.max_pages);
                        self.active = Some(ActiveScheduledQuery::Ports {
                            request_id: None,
                            base_query: job.query,
                            acc,
                        });
                        return Some(req);
                    }
                }
                QueryLane::Firewall => {
                    if let Some(query_seq) = self.pending_firewall.take() {
                        self.last_lane = Some(QueryLane::Firewall);
                        let req = Request::FirewallList {
                            page: PageRequest {
                                limit: MAX_PAGE_LIMIT,
                                cursor: None,
                            },
                        };
                        let acc =
                            GenericPageAccumulator::new(query_seq, "防火墙规则", self.max_pages);
                        self.active = Some(ActiveScheduledQuery::Firewall {
                            request_id: None,
                            revision: None,
                            management_enabled: false,
                            acc,
                        });
                        return Some(req);
                    }
                }
                QueryLane::Devices => {
                    if let Some(job) = self.pending_devices.take() {
                        self.last_lane = Some(QueryLane::Devices);
                        let req = Request::DevicesList(job.query.clone());
                        let acc = GenericPageAccumulator::new(
                            job.query_seq,
                            "局域网设备",
                            self.max_pages,
                        );
                        self.active = Some(ActiveScheduledQuery::Devices {
                            request_id: None,
                            base_query: job.query,
                            acc,
                        });
                        return Some(req);
                    }
                }
                QueryLane::Notifications => {
                    if let Some(job) = self.pending_notifications.take() {
                        self.last_lane = Some(QueryLane::Notifications);
                        let req = Request::NotificationsList(job.query.clone());
                        let acc =
                            GenericPageAccumulator::new(job.query_seq, "通知列表", self.max_pages);
                        self.active = Some(ActiveScheduledQuery::Notifications {
                            request_id: None,
                            base_query: job.query,
                            acc,
                        });
                        return Some(req);
                    }
                }
            }
        }
        None
    }

    pub fn mark_sent(&mut self, request_id: u64) {
        if let Some(active) = self.active.as_mut() {
            active.set_request_id(Some(request_id));
        }
    }

    pub fn on_response(
        &mut self,
        request_id: u64,
        outcome: Outcome,
    ) -> (Vec<PipeEvent>, Option<Request>) {
        if self
            .active
            .as_ref()
            .and_then(ActiveScheduledQuery::request_id)
            != Some(request_id)
        {
            return (Vec::new(), None);
        }

        let Some(active) = self.active.take() else {
            return (Vec::new(), None);
        };

        let unfinished = self
            .release_supported
            .then(|| active.unfinished_snapshot(&outcome))
            .flatten();
        let mut events = Vec::new();
        let mut limit_event = None;
        match active {
            ActiveScheduledQuery::Releasing { .. } => {
                if let Outcome::Error(error) = outcome {
                    log::warn!("pagination_release_failed code={:?}", error.code);
                }
            }
            ActiveScheduledQuery::Networks { mut acc, .. } => match outcome {
                Outcome::Ok(Reply::Networks(page)) => match acc.on_page(page) {
                    NetworksPageStep::NextPage(next_page) => {
                        self.active = Some(ActiveScheduledQuery::Networks {
                            request_id: None,
                            acc,
                        });
                        return (events, Some(Request::NetworksList { page: next_page }));
                    }
                    NetworksPageStep::Complete(full) => {
                        events.push(PipeEvent::NetworksLoaded(Ok(full)));
                    }
                    NetworksPageStep::Error(err) => {
                        events.push(PipeEvent::NetworksLoaded(Err(err)));
                    }
                },
                Outcome::Error(err) => {
                    events.push(PipeEvent::NetworksLoaded(Err(err)));
                }
                Outcome::Ok(_) => {
                    events.push(PipeEvent::NetworksLoaded(Err(ApiError {
                        code: ErrorCode::Internal,
                        message: "网络列表响应类型不匹配".into(),
                        native_code: None,
                        related_job_id: None,
                    })));
                }
            },
            ActiveScheduledQuery::Apps { mut acc, .. } => {
                let query_seq = acc.query_seq;
                match outcome {
                    Outcome::Ok(Reply::Apps(page)) => {
                        match acc.on_page(page, self.latest_apps_seq) {
                            Some(AppsPageStep::NextPage(next_q)) => {
                                self.active = Some(ActiveScheduledQuery::Apps {
                                    request_id: None,
                                    acc,
                                });
                                return (events, Some(Request::AppsList(next_q)));
                            }
                            Some(AppsPageStep::Complete(mut full)) => {
                                limit_event = PageKind::Apps.limit_event(query_seq, &mut full);
                                events.push(PipeEvent::AppsLoaded {
                                    query_seq,
                                    result: Ok(full),
                                });
                            }
                            Some(AppsPageStep::Error(err)) => {
                                events.push(PipeEvent::AppsLoaded {
                                    query_seq,
                                    result: Err(err),
                                });
                            }
                            None => {}
                        }
                    }
                    Outcome::Error(err) => {
                        if let Some(AppsPageStep::Error(err)) =
                            acc.on_error(err, self.latest_apps_seq)
                        {
                            events.push(PipeEvent::AppsLoaded {
                                query_seq,
                                result: Err(err),
                            });
                        }
                    }
                    Outcome::Ok(_) => {
                        if query_seq == self.latest_apps_seq {
                            events.push(PipeEvent::AppsLoaded {
                                query_seq,
                                result: Err(ApiError {
                                    code: ErrorCode::Internal,
                                    message: "应用列表响应类型不匹配".into(),
                                    native_code: None,
                                    related_job_id: None,
                                }),
                            });
                        }
                    }
                }
            }
            ActiveScheduledQuery::History {
                mut acc,
                mut remaining_parts,
                ..
            } => {
                let latest_seq = if acc.for_overview {
                    self.latest_overview_seq
                } else {
                    self.latest_history_seq
                };
                let query_seq = acc.query_seq;
                let for_overview = acc.for_overview;
                let part = acc.part;

                match outcome {
                    Outcome::Ok(Reply::History(history)) => {
                        match acc.on_page(history, latest_seq) {
                            Some(HistoryPageStep::NextPage(next_q)) => {
                                self.active = Some(ActiveScheduledQuery::History {
                                    request_id: None,
                                    acc,
                                    remaining_parts,
                                });
                                return (events, Some(Request::HistoryQuery(next_q)));
                            }
                            Some(HistoryPageStep::Complete(full)) => {
                                events.push(PipeEvent::HistoryPartLoaded {
                                    query_seq,
                                    for_overview,
                                    part,
                                    result: Ok(full),
                                });
                                if let Some((next_part, next_query)) = remaining_parts.pop_front() {
                                    let next_req = Request::HistoryQuery(next_query.clone());
                                    let next_acc = HistoryPageAccumulator::with_max_pages(
                                        query_seq,
                                        for_overview,
                                        next_part,
                                        next_query,
                                        self.max_pages,
                                    );
                                    self.active = Some(ActiveScheduledQuery::History {
                                        request_id: None,
                                        acc: next_acc,
                                        remaining_parts,
                                    });
                                    return (events, Some(next_req));
                                }
                            }
                            Some(HistoryPageStep::Error(err)) => {
                                events.push(PipeEvent::HistoryPartLoaded {
                                    query_seq,
                                    for_overview,
                                    part,
                                    result: Err(err),
                                });
                            }
                            None => {}
                        }
                    }
                    Outcome::Error(err) => {
                        if let Some(HistoryPageStep::Error(err)) = acc.on_error(err, latest_seq) {
                            events.push(PipeEvent::HistoryPartLoaded {
                                query_seq,
                                for_overview,
                                part,
                                result: Err(err),
                            });
                        }
                    }
                    Outcome::Ok(_) => {
                        if query_seq == latest_seq {
                            events.push(PipeEvent::HistoryPartLoaded {
                                query_seq,
                                for_overview,
                                part,
                                result: Err(ApiError {
                                    code: ErrorCode::Internal,
                                    message: "历史查询响应类型不匹配".into(),
                                    native_code: None,
                                    related_job_id: None,
                                }),
                            });
                        }
                    }
                }
            }
            ActiveScheduledQuery::Connections {
                base_query,
                mut acc,
                ..
            } => {
                let query_seq = acc.query_seq();
                match outcome {
                    Outcome::Ok(Reply::Connections(page)) => {
                        match acc.on_page(page, self.latest_connections_seq) {
                            Some(GenericPageStep::NextCursor(cursor)) => {
                                let mut next_q = base_query.clone();
                                next_q.page.cursor = Some(cursor);
                                self.active = Some(ActiveScheduledQuery::Connections {
                                    request_id: None,
                                    base_query,
                                    acc,
                                });
                                return (events, Some(Request::ConnectionsLive(next_q)));
                            }
                            Some(GenericPageStep::Complete(mut full)) => {
                                limit_event =
                                    PageKind::Connections.limit_event(query_seq, &mut full);
                                events.push(PipeEvent::ConnectionsLoaded {
                                    query_seq,
                                    result: Ok(full),
                                });
                            }
                            Some(GenericPageStep::Error(err)) => {
                                events.push(PipeEvent::ConnectionsLoaded {
                                    query_seq,
                                    result: Err(err),
                                });
                            }
                            None => {}
                        }
                    }
                    Outcome::Error(err) => {
                        if query_seq == self.latest_connections_seq {
                            events.push(PipeEvent::ConnectionsLoaded {
                                query_seq,
                                result: Err(err),
                            });
                        }
                    }
                    Outcome::Ok(_) => {
                        if query_seq == self.latest_connections_seq {
                            events.push(PipeEvent::ConnectionsLoaded {
                                query_seq,
                                result: Err(ApiError {
                                    code: ErrorCode::Internal,
                                    message: "活动连接响应类型不匹配".into(),
                                    native_code: None,
                                    related_job_id: None,
                                }),
                            });
                        }
                    }
                }
            }
            ActiveScheduledQuery::Hosts {
                for_detail,
                base_query,
                mut acc,
                ..
            } => {
                let query_seq = acc.query_seq();
                let latest_seq = if for_detail {
                    self.latest_detail_hosts_seq
                } else {
                    self.latest_hosts_seq
                };
                match outcome {
                    Outcome::Ok(Reply::Hosts(page)) => match acc.on_page(page, latest_seq) {
                        Some(GenericPageStep::NextCursor(cursor)) => {
                            let mut next_q = base_query.clone();
                            next_q.page.cursor = Some(cursor);
                            self.active = Some(ActiveScheduledQuery::Hosts {
                                request_id: None,
                                for_detail,
                                base_query,
                                acc,
                            });
                            return (events, Some(Request::HostsHistory(next_q)));
                        }
                        Some(GenericPageStep::Complete(mut full)) => {
                            let kind = if for_detail {
                                PageKind::DetailHosts
                            } else {
                                PageKind::Hosts
                            };
                            limit_event = kind.limit_event(query_seq, &mut full);
                            events.push(PipeEvent::HostsLoaded {
                                query_seq,
                                for_detail,
                                result: Ok(full),
                            });
                        }
                        Some(GenericPageStep::Error(err)) => {
                            events.push(PipeEvent::HostsLoaded {
                                query_seq,
                                for_detail,
                                result: Err(err),
                            });
                        }
                        None => {}
                    },
                    Outcome::Error(err) => {
                        if query_seq == latest_seq {
                            events.push(PipeEvent::HostsLoaded {
                                query_seq,
                                for_detail,
                                result: Err(err),
                            });
                        }
                    }
                    Outcome::Ok(_) => {
                        if query_seq == latest_seq {
                            events.push(PipeEvent::HostsLoaded {
                                query_seq,
                                for_detail,
                                result: Err(ApiError {
                                    code: ErrorCode::Internal,
                                    message: "历史主机响应类型不匹配".into(),
                                    native_code: None,
                                    related_job_id: None,
                                }),
                            });
                        }
                    }
                }
            }
            ActiveScheduledQuery::Ports {
                base_query,
                mut acc,
                ..
            } => {
                let query_seq = acc.query_seq();
                match outcome {
                    Outcome::Ok(Reply::Ports(page)) => {
                        match acc.on_page(page, self.latest_ports_seq) {
                            Some(GenericPageStep::NextCursor(cursor)) => {
                                let mut next_q = base_query.clone();
                                next_q.page.cursor = Some(cursor);
                                self.active = Some(ActiveScheduledQuery::Ports {
                                    request_id: None,
                                    base_query,
                                    acc,
                                });
                                return (events, Some(Request::PortsLocal(next_q)));
                            }
                            Some(GenericPageStep::Complete(mut full)) => {
                                limit_event = PageKind::Ports.limit_event(query_seq, &mut full);
                                events.push(PipeEvent::PortsLoaded {
                                    query_seq,
                                    result: Ok(full),
                                });
                            }
                            Some(GenericPageStep::Error(err)) => {
                                events.push(PipeEvent::PortsLoaded {
                                    query_seq,
                                    result: Err(err),
                                });
                            }
                            None => {}
                        }
                    }
                    Outcome::Error(err) => {
                        if query_seq == self.latest_ports_seq {
                            events.push(PipeEvent::PortsLoaded {
                                query_seq,
                                result: Err(err),
                            });
                        }
                    }
                    Outcome::Ok(_) => {
                        if query_seq == self.latest_ports_seq {
                            events.push(PipeEvent::PortsLoaded {
                                query_seq,
                                result: Err(ApiError {
                                    code: ErrorCode::Internal,
                                    message: "本地端口响应类型不匹配".into(),
                                    native_code: None,
                                    related_job_id: None,
                                }),
                            });
                        }
                    }
                }
            }
            ActiveScheduledQuery::Firewall {
                mut revision,
                mut management_enabled,
                mut acc,
                ..
            } => {
                let query_seq = acc.query_seq();
                match outcome {
                    Outcome::Ok(Reply::Firewall(snap)) => {
                        if revision.is_none() {
                            revision = Some(snap.revision);
                            management_enabled = snap.management_enabled;
                        }
                        match acc.on_page(snap.page, self.latest_firewall_seq) {
                            Some(GenericPageStep::NextCursor(cursor)) => {
                                self.active = Some(ActiveScheduledQuery::Firewall {
                                    request_id: None,
                                    revision,
                                    management_enabled,
                                    acc,
                                });
                                return (
                                    events,
                                    Some(Request::FirewallList {
                                        page: PageRequest {
                                            limit: MAX_PAGE_LIMIT,
                                            cursor: Some(cursor),
                                        },
                                    }),
                                );
                            }
                            Some(GenericPageStep::Complete(mut page)) => {
                                limit_event = PageKind::Firewall.limit_event(query_seq, &mut page);
                                events.push(PipeEvent::FirewallLoaded {
                                    query_seq,
                                    result: Ok(FirewallSnapshot {
                                        revision: revision.unwrap_or(0),
                                        management_enabled,
                                        page,
                                    }),
                                });
                            }
                            Some(GenericPageStep::Error(err)) => {
                                events.push(PipeEvent::FirewallLoaded {
                                    query_seq,
                                    result: Err(err),
                                });
                            }
                            None => {}
                        }
                    }
                    Outcome::Error(err) => {
                        if query_seq == self.latest_firewall_seq {
                            events.push(PipeEvent::FirewallLoaded {
                                query_seq,
                                result: Err(err),
                            });
                        }
                    }
                    Outcome::Ok(_) => {
                        if query_seq == self.latest_firewall_seq {
                            events.push(PipeEvent::FirewallLoaded {
                                query_seq,
                                result: Err(ApiError {
                                    code: ErrorCode::Internal,
                                    message: "防火墙规则响应类型不匹配".into(),
                                    native_code: None,
                                    related_job_id: None,
                                }),
                            });
                        }
                    }
                }
            }
            ActiveScheduledQuery::Devices {
                base_query,
                mut acc,
                ..
            } => {
                let query_seq = acc.query_seq();
                match outcome {
                    Outcome::Ok(Reply::Devices(page)) => {
                        match acc.on_page(page, self.latest_devices_seq) {
                            Some(GenericPageStep::NextCursor(cursor)) => {
                                let mut next_q = base_query.clone();
                                next_q.page.cursor = Some(cursor);
                                self.active = Some(ActiveScheduledQuery::Devices {
                                    request_id: None,
                                    base_query,
                                    acc,
                                });
                                return (events, Some(Request::DevicesList(next_q)));
                            }
                            Some(GenericPageStep::Complete(mut full)) => {
                                limit_event = PageKind::Devices.limit_event(query_seq, &mut full);
                                events.push(PipeEvent::DevicesLoaded {
                                    query_seq,
                                    result: Ok(full),
                                });
                            }
                            Some(GenericPageStep::Error(err)) => {
                                events.push(PipeEvent::DevicesLoaded {
                                    query_seq,
                                    result: Err(err),
                                });
                            }
                            None => {}
                        }
                    }
                    Outcome::Error(err) => {
                        if query_seq == self.latest_devices_seq {
                            events.push(PipeEvent::DevicesLoaded {
                                query_seq,
                                result: Err(err),
                            });
                        }
                    }
                    Outcome::Ok(_) => {
                        if query_seq == self.latest_devices_seq {
                            events.push(PipeEvent::DevicesLoaded {
                                query_seq,
                                result: Err(ApiError {
                                    code: ErrorCode::Internal,
                                    message: "局域网设备响应类型不匹配".into(),
                                    native_code: None,
                                    related_job_id: None,
                                }),
                            });
                        }
                    }
                }
            }
            ActiveScheduledQuery::Notifications {
                base_query,
                mut acc,
                ..
            } => {
                let query_seq = acc.query_seq();
                match outcome {
                    Outcome::Ok(Reply::Notifications(snap)) => {
                        let unread_count = snap.unread_count;
                        match acc.on_page(snap.page, self.latest_notifications_seq) {
                            Some(GenericPageStep::NextCursor(cursor)) => {
                                let mut next_q = base_query.clone();
                                next_q.page.cursor = Some(cursor);
                                self.active = Some(ActiveScheduledQuery::Notifications {
                                    request_id: None,
                                    base_query,
                                    acc,
                                });
                                return (events, Some(Request::NotificationsList(next_q)));
                            }
                            Some(GenericPageStep::Complete(mut page)) => {
                                limit_event =
                                    PageKind::Notifications.limit_event(query_seq, &mut page);
                                events.push(PipeEvent::NotificationsLoaded {
                                    query_seq,
                                    result: Ok(NotificationsSnapshot { unread_count, page }),
                                });
                            }
                            Some(GenericPageStep::Error(err)) => {
                                events.push(PipeEvent::NotificationsLoaded {
                                    query_seq,
                                    result: Err(err),
                                });
                            }
                            None => {}
                        }
                    }
                    Outcome::Error(err) => {
                        if query_seq == self.latest_notifications_seq {
                            events.push(PipeEvent::NotificationsLoaded {
                                query_seq,
                                result: Err(err),
                            });
                        }
                    }
                    Outcome::Ok(_) => {
                        if query_seq == self.latest_notifications_seq {
                            events.push(PipeEvent::NotificationsLoaded {
                                query_seq,
                                result: Err(ApiError {
                                    code: ErrorCode::Internal,
                                    message: "通知列表响应类型不匹配".into(),
                                    native_code: None,
                                    related_job_id: None,
                                }),
                            });
                        }
                    }
                }
            }
        }

        events.extend(limit_event);
        if let Some(target) = unfinished {
            // The service dispatches requests concurrently, so wait for the release before
            // opening a replacement snapshot. One ACK replaces all discarded continuations.
            self.active = Some(ActiveScheduledQuery::Releasing { request_id: None });
            return (events, Some(Request::PaginationRelease { target }));
        }
        (events, self.pump_next())
    }
}
