//! Active connections and local ports share a generation and publish together.
//! Host history has its own query sequence, independent of the detail drawer.
use crate::{
    NetFacetApp,
    pipe_client::{PageKind, PipeCommand, ServiceConnectionState},
    state::{BackendMode, ConnectionsSubTab, DataSnapshot, QueryState},
};
use gpui_kit::Context;
use netfacet_protocol::{
    ApiError, ConnectionRow, ConnectionsQuery, Direction, HostRow, HostsQuery, Id,
    NetworkSelection, Page, PageRequest, PortKind, PortRow, PortsQuery, Scope, Sort, SortField,
    TrafficFilter, Transport,
};
use netfacet_view_logic::pages_logic::RealtimeConnSortField;

pub(crate) enum RealtimePart {
    Connections(Result<Page<ConnectionRow>, ApiError>),
    Ports(Result<Page<PortRow>, ApiError>),
}

#[derive(Default)]
pub(crate) struct RealtimeRefresh {
    // Never rewind on reconnect: an old callback can outlive the service session.
    generation: u64,
    phase: RefreshPhase,
}

#[derive(Default)]
enum RefreshPhase {
    #[default]
    Idle,
    Pending(PendingRealtimeRefresh),
    Published,
}

#[derive(Default)]
struct PendingRealtimeRefresh {
    service_epoch: String,
    first: Option<RealtimePart>,
    connections_limit: Option<usize>,
    ports_limit: Option<usize>,
}

impl RealtimeRefresh {
    pub(super) fn reset(&mut self) {
        self.phase = RefreshPhase::Idle;
    }

    pub(crate) fn is_loading(&self) -> bool {
        matches!(self.phase, RefreshPhase::Pending(_))
    }

    fn start(&mut self, service_epoch: String) -> u64 {
        self.generation = self.generation.wrapping_add(1).max(1);
        self.phase = RefreshPhase::Pending(PendingRealtimeRefresh {
            service_epoch,
            ..Default::default()
        });
        self.generation
    }
}

fn publish_rows<T>(
    result: Result<Page<T>, ApiError>,
    rows: &mut Vec<T>,
    error: &mut Option<String>,
) {
    match result {
        Ok(page) => {
            *rows = page.rows;
            *error = None;
        }
        Err(err) => {
            rows.clear();
            *error = Some(err.message);
        }
    }
}

impl DataSnapshot {
    pub(crate) fn record_connection_limit(&mut self, kind: PageKind, seq: u64, retained: usize) {
        if kind == PageKind::Hosts {
            if seq == self.hosts_query_seq {
                self.hosts_truncated_rows = Some(retained);
            }
            return;
        }
        if seq != self.realtime.generation {
            return;
        }
        // The scheduler can emit the limit just before or just after the final page.
        let slot = match (&mut self.realtime.phase, kind) {
            (RefreshPhase::Pending(p), PageKind::Connections) => &mut p.connections_limit,
            (RefreshPhase::Pending(p), PageKind::Ports) => &mut p.ports_limit,
            (RefreshPhase::Published, PageKind::Connections) => {
                &mut self.connections_truncated_rows
            }
            (RefreshPhase::Published, PageKind::Ports) => &mut self.ports_truncated_rows,
            _ => return,
        };
        *slot = Some(retained);
    }

    fn accept_realtime_part(&mut self, seq: u64, part: RealtimePart) -> bool {
        if seq != self.realtime.generation {
            return false;
        }
        let RefreshPhase::Pending(pending) = &mut self.realtime.phase else {
            return false;
        };
        if !matches!(&self.connection, ServiceConnectionState::Connected(info)
            if info.service_epoch == pending.service_epoch)
        {
            self.realtime.reset();
            return false;
        }

        use RealtimePart::{Connections, Ports};
        let (connections, ports) = match (pending.first.take(), part) {
            (Some(Connections(c)), Ports(p)) | (Some(Ports(p)), Connections(c)) => (c, p),
            (first, incoming) => {
                // A duplicate of the first response cannot replace it or finish the pair.
                pending.first = first.or(Some(incoming));
                return false;
            }
        };

        publish_rows(
            connections,
            &mut self.connections,
            &mut self.connections_error,
        );
        publish_rows(ports, &mut self.ports, &mut self.ports_error);
        self.connections_truncated_rows = pending.connections_limit;
        self.ports_truncated_rows = pending.ports_limit;
        self.connections_snapshot_epoch = Some(std::mem::take(&mut pending.service_epoch));
        self.realtime.phase = RefreshPhase::Published;
        true
    }
}

impl QueryState {
    // Search and state filters operate on the merged rows, not on individual wire pages.
    fn realtime_queries(&self) -> (ConnectionsQuery, PortsQuery) {
        let app_ids: Vec<Id> = self.connections_app_filter.into_iter().collect();
        let conn_sort = match self.connections_sort_field {
            RealtimeConnSortField::Name => SortField::Name,
            RealtimeConnSortField::Pid => SortField::Pid,
            RealtimeConnSortField::Protocol | RealtimeConnSortField::State => SortField::State,
            RealtimeConnSortField::LocalAddress => SortField::LocalAddress,
            RealtimeConnSortField::LocalPort => SortField::LocalPort,
            RealtimeConnSortField::RemoteAddress => SortField::RemoteAddress,
            RealtimeConnSortField::RemotePort => SortField::RemotePort,
            RealtimeConnSortField::RxBytes => SortField::RxBytes,
            RealtimeConnSortField::TxBytes => SortField::TxBytes,
            RealtimeConnSortField::TotalBytes => SortField::TotalBytes,
            RealtimeConnSortField::Time => SortField::Time,
        };
        let conn_q = ConnectionsQuery {
            app_ids: app_ids.clone(),
            networks: NetworkSelection::AllEligible {},
            transport: self.connections_transport,
            states: Vec::new(),
            search: String::new(),
            sort: vec![Sort {
                field: conn_sort,
                descending: self.connections_sort_desc,
            }],
            page: PageRequest {
                limit: 200,
                cursor: None,
            },
        };

        let port_kind = match self.connections_transport {
            Some(Transport::Tcp) => Some(PortKind::TcpListen),
            Some(Transport::Udp) => Some(PortKind::UdpBound),
            None => None,
        };
        let port_sort = match self.connections_sort_field {
            RealtimeConnSortField::LocalAddress => SortField::LocalAddress,
            RealtimeConnSortField::LocalPort => SortField::LocalPort,
            RealtimeConnSortField::Pid => SortField::Pid,
            RealtimeConnSortField::Name => SortField::Name,
            _ => SortField::LocalPort,
        };
        let ports_q = PortsQuery {
            app_ids,
            kind: port_kind,
            search: String::new(),
            sort: vec![Sort {
                field: port_sort,
                descending: self.connections_sort_desc,
            }],
            page: PageRequest {
                limit: 200,
                cursor: None,
            },
        };
        (conn_q, ports_q)
    }
}

impl NetFacetApp {
    pub(crate) fn receive_realtime_part(
        &mut self,
        seq: u64,
        part: RealtimePart,
        cx: &mut Context<Self>,
    ) {
        if self.vm.data.accept_realtime_part(seq, part) {
            self.sync_connections_tables(cx);
        }
    }

    pub(crate) fn apply_connection_hosts(
        &mut self,
        seq: u64,
        result: Result<Page<HostRow>, ApiError>,
        cx: &mut Context<Self>,
    ) {
        let data = &mut self.vm.data;
        if data.hosts_query_seq == seq {
            data.hosts_loading = false;
            publish_rows(result, &mut data.hosts, &mut data.hosts_error);
            self.sync_connections_tables(cx);
        }
    }

    pub(crate) fn request_connections_current_subtab(&mut self) {
        if self.vm.data.mode == BackendMode::DemoMock {
            self.vm.data.refresh_all(&self.vm.query);
            return;
        }
        if !self.vm.data.connection.is_connected() {
            return;
        }
        match self.vm.query.connections_subtab {
            ConnectionsSubTab::Active => {
                let Some(service_epoch) = self.current_service_epoch() else {
                    return;
                };
                let gen_seq = self.vm.data.realtime.start(service_epoch);
                self.vm.data.connections_truncated_rows = None;
                self.vm.data.ports_truncated_rows = None;
                let (conn_q, ports_q) = self.vm.query.realtime_queries();
                if let Some(pipe) = self.session.pipe() {
                    pipe.send(PipeCommand::FetchConnections {
                        query_seq: gen_seq,
                        query: conn_q,
                    });
                    pipe.send(PipeCommand::FetchPorts {
                        query_seq: gen_seq,
                        query: ports_q,
                    });
                }
            }
            ConnectionsSubTab::Hosts => {
                let app_ids = self.vm.query.connections_app_filter.into_iter().collect();
                let range = match self.vm.query.hosts_period.resolve_utc(
                    self.vm.data.history_timezone.as_ref(),
                    self.vm.data.now_ms,
                    true,
                ) {
                    Ok(r) => r,
                    Err(e) => {
                        self.vm.data.hosts_loading = false;
                        self.vm.data.hosts_error = Some(e);
                        self.vm.data.hosts_truncated_rows = None;
                        return;
                    }
                };
                self.vm.data.hosts_query_seq = self.vm.data.hosts_query_seq.wrapping_add(1).max(1);
                let seq = self.vm.data.hosts_query_seq;
                self.vm.data.hosts_loading = true;
                self.vm.data.hosts_error = None;
                self.vm.data.hosts_truncated_rows = None;
                let q = HostsQuery {
                    traffic: TrafficFilter {
                        scope: Scope::App,
                        networks: NetworkSelection::AllEligible {},
                        app_ids,
                        direction: Direction::Total,
                    },
                    range,
                    daily_hours: None,
                    grouping: self.vm.query.hosts_grouping,
                    search: self.vm.query.connections_search.clone(),
                    sort: vec![Sort {
                        field: self.vm.query.hosts_sort_field,
                        descending: self.vm.query.hosts_sort_desc,
                    }],
                    page: PageRequest {
                        limit: 200,
                        cursor: None,
                    },
                };
                if let Some(pipe) = self.session.pipe() {
                    pipe.send(PipeCommand::FetchHosts {
                        query_seq: seq,
                        for_detail: false,
                        query: q,
                    });
                }
            }
        }
    }
}
