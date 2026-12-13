//! Table subscriptions, stable selection, and column layout.
use super::Connections;
use crate::{
    NetFacetApp,
    icons::ExeIconCache,
    state::{
        BackendMode, ConnectionsSubTab, DEFAULT_CONN_ACTIVE_COLUMNS, DEFAULT_CONN_HOSTS_COLUMNS,
        DateSelection, NetFacetViewModel, PeriodPreset, make_detail_source_ctx,
    },
    theme::Palette,
    views::connections_page::{ConnActiveDelegate, ConnHostsDelegate},
};
use gpui_kit::{
    Context, Entity, Window,
    component::{
        input::{InputEvent, InputState},
        table::{TableEvent, TableState},
    },
};
use netfacet_protocol::{Id, ProcessKey};
use netfacet_view_logic::detail_state::DetailTarget;
use std::{cell::RefCell, collections::VecDeque, rc::Rc};

impl Connections {
    pub(crate) fn bind(
        conn_search_input: &Entity<InputState>,
        conn_active_table: &Entity<TableState<ConnActiveDelegate>>,
        conn_hosts_table: &Entity<TableState<ConnHostsDelegate>>,
        window: &mut Window,
        cx: &mut Context<NetFacetApp>,
    ) -> Self {
        let s_conn_search = cx.subscribe(conn_search_input, |this, input, ev, cx| {
            if matches!(ev, InputEvent::Change) {
                this.vm.query.connections_search = input.read(cx).value().to_string();
                // Active connections search is purely client-side; only Hosts queries wire `search`.
                if this.vm.query.connections_subtab == ConnectionsSubTab::Hosts {
                    this.request_connections_current_subtab();
                }
                this.sync_connections_tables(cx);
                cx.notify();
            }
        });

        let s_conn_active =
            cx.subscribe(
                conn_active_table,
                |this, table, ev: &TableEvent, cx| match ev {
                    TableEvent::ColumnWidthsChanged(widths) => {
                        let keys = table.read(cx).delegate().col_keys();
                        for (k, w) in keys.into_iter().zip(widths.iter()) {
                            this.vm
                                .prefs
                                .conn_active_layout
                                .column_widths
                                .insert(k, f32::from(*w));
                        }
                        this.save_preferences();
                    }
                    TableEvent::MoveColumn(from_ix, to_ix) => {
                        this.vm.prefs.conn_active_layout.move_visible_column_for(
                            &DEFAULT_CONN_ACTIVE_COLUMNS,
                            "app",
                            *from_ix,
                            *to_ix,
                        );
                        this.save_preferences();
                        this.sync_connections_tables_with_columns(cx);
                        cx.notify();
                    }
                    TableEvent::SelectRow(row_ix) => {
                        if this.connections.pending_sync_rows.front() == Some(row_ix) {
                            this.connections.pending_sync_rows.pop_front();
                            return;
                        }
                        let row = table.read(cx).delegate().row_at(*row_ix).cloned();
                        let row_epoch = row.as_ref().and_then(|_| {
                            this.vm
                                .data
                                .connections_snapshot_epoch
                                .clone()
                                .or_else(|| this.current_service_epoch())
                        });
                        let next_id = row.as_ref().and_then(|r| r.connection_id);
                        let row_identity_changed = this
                            .vm
                            .view
                            .selected_realtime_conn
                            .as_ref()
                            .map(|r| r.row_id.as_str())
                            != row.as_ref().map(|r| r.row_id.as_str())
                            || this.vm.view.selected_realtime_conn_epoch != row_epoch
                            || this.vm.view.conn_route_trace.connection_id != next_id;
                        if row_identity_changed {
                            this.clear_connection_route_trace(false);
                            this.vm.view.conn_route_trace.connection_id = next_id;
                            this.vm.view.conn_route_trace.selected_row = row.clone();
                        }
                        this.vm.view.selected_realtime_conn = row;
                        this.vm.view.selected_realtime_conn_epoch = row_epoch;
                        cx.notify();
                    }
                    TableEvent::ClearSelection => {
                        if this.connections.pending_clears > 0 {
                            this.connections.pending_clears -= 1;
                            return;
                        }
                        this.vm.view.selected_realtime_conn = None;
                        this.vm.view.selected_realtime_conn_epoch = None;
                        this.clear_connection_route_trace(true);
                        cx.notify();
                    }
                    TableEvent::DoubleClickedRow(row_ix) => {
                        if let Some(row) = table.read(cx).delegate().row_at(*row_ix).cloned() {
                            if let Some(aid) = row.app_id {
                                this.open_connection_detail(aid, row.process, cx);
                            }
                        }
                    }
                    _ => {}
                },
            );

        let s_conn_hosts = cx.subscribe_in(
            conn_hosts_table,
            window,
            |this, table, ev: &TableEvent, _window, cx| match ev {
                TableEvent::ColumnWidthsChanged(widths) => {
                    let keys = table.read(cx).delegate().col_keys();
                    for (k, w) in keys.into_iter().zip(widths.iter()) {
                        this.vm
                            .prefs
                            .conn_hosts_layout
                            .column_widths
                            .insert(k, f32::from(*w));
                    }
                    this.save_preferences();
                }
                TableEvent::MoveColumn(from_ix, to_ix) => {
                    this.vm.prefs.conn_hosts_layout.move_visible_column_for(
                        &DEFAULT_CONN_HOSTS_COLUMNS,
                        "host",
                        *from_ix,
                        *to_ix,
                    );
                    this.save_preferences();
                    this.sync_connections_tables_with_columns(cx);
                    cx.notify();
                }
                _ => {}
            },
        );

        Self {
            trace: Default::default(),
            pending_sync_rows: VecDeque::new(),
            pending_clears: 0,
            _subscriptions: [s_conn_search, s_conn_active, s_conn_hosts],
        }
    }
}

impl NetFacetApp {
    pub(super) fn open_connection_detail(
        &mut self,
        aid: Id,
        process: Option<ProcessKey>,
        cx: &mut Context<Self>,
    ) {
        let target = match process {
            Some(pk) => DetailTarget::Process {
                app_id: aid,
                pid: pk.pid,
                start_time_utc: pk.start_time_utc,
            },
            None => DetailTarget::App { app_id: aid },
        };
        let ctx = make_detail_source_ctx(
            DateSelection::Preset(PeriodPreset::Today),
            self.vm.data.history_timezone.as_ref(),
            self.vm.data.now_ms,
            self.vm.data.mode == BackendMode::LiveService,
            "实时连接",
        );
        self.vm.view.detail.open_explicit(target, ctx);
        self.request_detail_hosts(aid);
        cx.notify();
    }

    pub(crate) fn build_conn_active_delegate(
        vm: &NetFacetViewModel,
        pal: Palette,
        icon_cache: Rc<RefCell<ExeIconCache>>,
        weak: gpui_kit::WeakEntity<Self>,
        container_width: f32,
    ) -> ConnActiveDelegate {
        let mut d = ConnActiveDelegate::from_vm_with_width(vm, pal, icon_cache, container_width);
        let weak_sort = weak.clone();
        d.on_sort_changed = Some(Box::new(move |field, desc, _, cx| {
            let w = weak_sort.clone();
            cx.defer(move |cx| {
                let _ = w.update(cx, |this, cx| {
                    this.vm.query.connections_sort_field = field;
                    this.vm.query.connections_sort_desc = desc;
                    // Real-time Active table sorting is purely client-side across fused
                    // connections + ports; do not trigger redundant IPC refetches.
                    this.sync_connections_tables_with_columns(cx);
                    cx.notify();
                });
            });
        }));
        d.on_icon_enqueued = Some(Box::new(move |cx| {
            let w = weak.clone();
            cx.defer(move |cx| {
                let _ = w.update(cx, |this, cx| {
                    this.pump_icon_loads(cx);
                });
            });
        }));
        d
    }

    pub(crate) fn build_conn_hosts_delegate(
        vm: &NetFacetViewModel,
        pal: Palette,
        weak: gpui_kit::WeakEntity<Self>,
        container_width: f32,
    ) -> ConnHostsDelegate {
        let mut d = ConnHostsDelegate::from_vm_with_width(vm, pal, container_width);
        d.on_sort_changed = Some(Box::new(move |field, desc, _, cx| {
            let w = weak.clone();
            cx.defer(move |cx| {
                let _ = w.update(cx, |this, cx| {
                    this.vm.query.hosts_sort_field = field;
                    this.vm.query.hosts_sort_desc = desc;
                    this.request_connections_current_subtab();
                    this.sync_connections_tables_with_columns(cx);
                    cx.notify();
                });
            });
        }));
        d
    }

    /// Clears selected real-time connection row, epoch binding, table visual selection, and route
    /// trace panel/in-flight requests in one atomic step.
    pub fn clear_realtime_connection_selection_and_trace(&mut self, cx: &mut Context<Self>) {
        self.vm.view.selected_realtime_conn = None;
        self.vm.view.selected_realtime_conn_epoch = None;
        self.clear_connection_route_trace(true);
        self.clear_connection_cursor(cx);
    }

    fn clear_connection_cursor(&mut self, cx: &mut Context<Self>) {
        if self.conn_active_table.read(cx).selected_row().is_some() {
            self.connections.pending_clears = self.connections.pending_clears.saturating_add(1);
            self.conn_active_table
                .update(cx, |t, cx| t.clear_selection(cx));
        }
    }

    /// Reconciles `selected_realtime_conn` + `conn_active_table` visual cursor + `conn_route_trace`
    /// against the latest delegate rows and active `service_epoch`:
    /// - Epoch mismatch -> clear selection, table selection, and trace.
    /// - Same epoch with published snapshot -> relocate by stable row key; if row disappeared or
    ///   was filtered out, clear selection, table selection, and revoke trace.
    fn reconcile_realtime_connection_selection(&mut self, cx: &mut Context<Self>) {
        let Some(sel) = self.vm.view.selected_realtime_conn.clone() else {
            self.vm.view.selected_realtime_conn_epoch = None;
            self.clear_connection_cursor(cx);
            return;
        };

        let active_epoch = self.current_service_epoch();
        if self.vm.view.selected_realtime_conn_epoch.is_some()
            && self.vm.view.selected_realtime_conn_epoch != active_epoch
        {
            self.clear_realtime_connection_selection_and_trace(cx);
            return;
        }

        // A connection handshake can arrive before the first table snapshot.
        if self.vm.data.connections_snapshot_epoch.is_none() {
            return;
        }
        if self.vm.data.connections_snapshot_epoch != active_epoch {
            self.clear_realtime_connection_selection_and_trace(cx);
            return;
        }

        let found = {
            let d = self.conn_active_table.read(cx).delegate();
            d.index_for_stable_selection(&sel)
                .and_then(|ix| d.row_at(ix).cloned().map(|fresh| (ix, fresh)))
        };

        match found {
            Some((ix, fresh)) => {
                self.vm.view.selected_realtime_conn = Some(fresh.clone());
                self.vm.view.selected_realtime_conn_epoch = active_epoch;
                if self
                    .vm
                    .view
                    .conn_route_trace
                    .selected_row
                    .as_ref()
                    .is_some_and(|r| r.matches_stable_selection(&sel))
                {
                    self.vm.view.conn_route_trace.selected_row = Some(fresh);
                }
                if self.conn_active_table.read(cx).selected_row() != Some(ix) {
                    self.connections.pending_sync_rows.push_back(ix);
                    self.conn_active_table
                        .update(cx, |t, cx| t.set_selected_row(ix, cx));
                }
            }
            None => {
                self.clear_realtime_connection_selection_and_trace(cx);
            }
        }
    }

    pub fn sync_connections_tables(&mut self, cx: &mut Context<Self>) {
        self.update_connection_tables(false, cx);
    }

    pub fn sync_connections_tables_with_columns(&mut self, cx: &mut Context<Self>) {
        self.update_connection_tables(true, cx);
    }

    fn update_connection_tables(&mut self, force_columns: bool, cx: &mut Context<Self>) {
        let pal = self.current_palette();
        let weak = cx.entity().downgrade();
        let w = self.conn_table_width.get();
        let da = Self::build_conn_active_delegate(
            &self.vm,
            pal,
            self.icon_cache.clone(),
            weak.clone(),
            w,
        );
        let dh = Self::build_conn_hosts_delegate(&self.vm, pal, weak, w);
        self.conn_active_table.update(cx, |t, cx| {
            let meta_changed = force_columns
                || t.delegate().col_keys() != da.col_keys()
                || t.delegate().col_widths() != da.col_widths()
                || t.delegate().sort_field != da.sort_field
                || t.delegate().sort_desc != da.sort_desc;
            *t.delegate_mut() = da;
            if meta_changed {
                t.refresh(cx);
            }
            cx.notify();
        });
        self.conn_hosts_table.update(cx, |t, cx| {
            let meta_changed = force_columns
                || t.delegate().col_keys() != dh.col_keys()
                || t.delegate().col_widths() != dh.col_widths()
                || t.delegate().sort_field != dh.sort_field
                || t.delegate().sort_desc != dh.sort_desc;
            *t.delegate_mut() = dh;
            if meta_changed {
                t.refresh(cx);
            }
            cx.notify();
        });
        self.reconcile_realtime_connection_selection(cx);
    }
}
