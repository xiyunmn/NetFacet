//! Live connections and local ports share a table. Historical hosts use a separate query.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};

use gpui_kit::{
    AnyElement, ClipboardItem, Context, Entity, FontWeight, Hsla, TestSupportExt as _, Window,
    assets::IconName,
    component::{
        Disableable as _, ElementExt as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputState},
        menu::{PopupMenu, PopupMenuItem},
        table::{Column, ColumnSort, DataTable, TableDelegate, TableState},
        tooltip::Tooltip,
        v_flex,
    },
    div, img, prelude::*, px,
};
use netfacet_protocol::{
    AdapterClass, AppIdentity, AppKind, ConnectionRouteStatus, HostGrouping, HostRow, Id,
    NameEvidence, NetworkPathEvidence, NetworkPathSource, ProcessKey, SortField, Transport,
};
use netfacet_view_logic::{
    format::SizeBase,
    pages_logic::{
        RealtimeConnSortField, RealtimeConnectionCounts, RealtimeConnectionRow,
        RealtimeStateFilter, RealtimeStateTone, filter_and_sort_hosts,
        filter_and_sort_realtime_connections_by, fmt_amount_value, merge_realtime_connections,
        name_evidence_label,
    },
};

use crate::{
    brand::ui_icon,
    icons::{ExeIconCache, IconLookup},
    pipe_client::ServiceConnectionState,
    proxy_trace::{TraceStatus, TraceUnavailable},
    state::{
        BackendMode, ConnectionsSubTab, NetFacetViewModel, PeriodPreset, current_service_today_day,
    },
    theme::{Palette, text_rem},
    views::apps_page::columns_popover,
    views::ui_kit::{
        SharedCalendarRange, action_btn_primary, action_btn_secondary, action_btn_subtle,
        active_preset_for_selection, panel_card, help_tip, notice_strip, page_title,
        render_shared_date_range_bar, segmented_bar, status_pill,
    },
};

#[derive(Clone, Copy)]
pub struct ConnColSpec<S: Copy + PartialEq = SortField> {
    pub key: &'static str,
    pub label: &'static str,
    pub default_width: f32,
    pub min_width: f32,
    pub right_align: bool,
    pub sort_field: Option<S>,
    pub pinned: bool,
    pub flex_weight: f32,
}

pub const ACTIVE_CONN_COLS: &[ConnColSpec<RealtimeConnSortField>] = &[
    ConnColSpec {
        key: "app",
        label: "进程",
        default_width: 210.0,
        min_width: 150.0,
        right_align: false,
        sort_field: Some(RealtimeConnSortField::Name),
        pinned: true,
        flex_weight: 0.46,
    },
    ConnColSpec {
        key: "pid",
        label: "PID",
        default_width: 72.0,
        min_width: 58.0,
        right_align: true,
        sort_field: Some(RealtimeConnSortField::Pid),
        pinned: false,
        flex_weight: 0.0,
    },
    ConnColSpec {
        key: "proto",
        label: "协议",
        default_width: 82.0,
        min_width: 68.0,
        right_align: false,
        sort_field: Some(RealtimeConnSortField::Protocol),
        pinned: false,
        flex_weight: 0.0,
    },
    ConnColSpec {
        key: "local_addr",
        label: "本地地址",
        default_width: 136.0,
        min_width: 108.0,
        right_align: false,
        sort_field: Some(RealtimeConnSortField::LocalAddress),
        pinned: false,
        flex_weight: 0.22,
    },
    ConnColSpec {
        key: "local_port",
        label: "本地端口",
        default_width: 96.0,
        min_width: 78.0,
        right_align: true,
        sort_field: Some(RealtimeConnSortField::LocalPort),
        pinned: false,
        flex_weight: 0.0,
    },
    ConnColSpec {
        key: "remote_addr",
        label: "远程地址",
        default_width: 142.0,
        min_width: 112.0,
        right_align: false,
        sort_field: Some(RealtimeConnSortField::RemoteAddress),
        pinned: false,
        flex_weight: 0.32,
    },
    ConnColSpec {
        key: "remote_port",
        label: "远程端口",
        default_width: 96.0,
        min_width: 78.0,
        right_align: true,
        sort_field: Some(RealtimeConnSortField::RemotePort),
        pinned: false,
        flex_weight: 0.0,
    },
    ConnColSpec {
        key: "state",
        label: "状态",
        default_width: 102.0,
        min_width: 86.0,
        right_align: false,
        sort_field: Some(RealtimeConnSortField::State),
        pinned: false,
        flex_weight: 0.0,
    },
    // Optional columns (hidden by default; toggleable via 列配置)
    ConnColSpec {
        key: "host",
        label: "远程主机",
        default_width: 176.0,
        min_width: 120.0,
        right_align: false,
        sort_field: None,
        pinned: false,
        flex_weight: 0.25,
    },
    ConnColSpec {
        key: "tx",
        label: "上传",
        default_width: 92.0,
        min_width: 76.0,
        right_align: true,
        sort_field: Some(RealtimeConnSortField::TxBytes),
        pinned: false,
        flex_weight: 0.0,
    },
    ConnColSpec {
        key: "rx",
        label: "下载",
        default_width: 92.0,
        min_width: 76.0,
        right_align: true,
        sort_field: Some(RealtimeConnSortField::RxBytes),
        pinned: false,
        flex_weight: 0.0,
    },
    ConnColSpec {
        key: "total",
        label: "总计",
        default_width: 98.0,
        min_width: 82.0,
        right_align: true,
        sort_field: Some(RealtimeConnSortField::TotalBytes),
        pinned: false,
        flex_weight: 0.0,
    },
];

pub const HOST_COLS: &[ConnColSpec] = &[
    ConnColSpec {
        key: "host",
        label: "远端主机 / IP",
        default_width: 240.0,
        min_width: 160.0,
        right_align: false,
        sort_field: Some(SortField::Name),
        pinned: true,
        flex_weight: 0.50,
    },
    ConnColSpec {
        key: "evidence",
        label: "名称来源",
        default_width: 112.0,
        min_width: 92.0,
        right_align: false,
        sort_field: None,
        pinned: false,
        flex_weight: 0.0,
    },
    ConnColSpec {
        key: "app",
        label: "所属应用",
        default_width: 150.0,
        min_width: 110.0,
        right_align: false,
        sort_field: None,
        pinned: false,
        flex_weight: 0.25,
    },
    ConnColSpec {
        key: "ips",
        label: "关联 IP",
        default_width: 150.0,
        min_width: 110.0,
        right_align: false,
        sort_field: None,
        pinned: false,
        flex_weight: 0.25,
    },
    ConnColSpec {
        key: "tx",
        label: "上传",
        default_width: 98.0,
        min_width: 80.0,
        right_align: true,
        sort_field: Some(SortField::TxBytes),
        pinned: false,
        flex_weight: 0.0,
    },
    ConnColSpec {
        key: "rx",
        label: "下载",
        default_width: 98.0,
        min_width: 80.0,
        right_align: true,
        sort_field: Some(SortField::RxBytes),
        pinned: false,
        flex_weight: 0.0,
    },
    ConnColSpec {
        key: "total",
        label: "总计",
        default_width: 106.0,
        min_width: 84.0,
        right_align: true,
        sort_field: Some(SortField::TotalBytes),
        pinned: false,
        flex_weight: 0.0,
    },
];

fn resolve_columns<S: Copy + PartialEq>(
    specs: &[ConnColSpec<S>],
    layout: &crate::state::TableLayoutPrefs,
    pinned_key: &'static str,
    container_width: f32,
) -> Vec<(ConnColSpec<S>, f32)> {
    let mut ordered = Vec::new();
    for key in &layout.column_order {
        if let Some(spec) = specs.iter().find(|s| s.key == key.as_str()) {
            if layout.is_visible_with_pinned(spec.key, pinned_key) {
                let w = layout
                    .column_widths
                    .get(spec.key)
                    .copied()
                    .unwrap_or(spec.default_width)
                    .max(spec.min_width);
                ordered.push((*spec, w));
            }
        }
    }
    for spec in specs {
        if !ordered.iter().any(|(s, _)| s.key == spec.key)
            && layout.is_visible_with_pinned(spec.key, pinned_key)
        {
            let w = layout
                .column_widths
                .get(spec.key)
                .copied()
                .unwrap_or(spec.default_width)
                .max(spec.min_width);
            ordered.push((*spec, w));
        }
    }

    // Distribute surplus container width to flexible columns so the table fills the card cleanly
    // on 1280px~1920px windows without leaving an awkward blank gutter.
    let target = (container_width - 14.0).max(0.0);
    if target > 320.0 {
        let base_sum: f32 = ordered.iter().map(|(_, w)| *w).sum();
        if target > base_sum + 8.0 {
            let surplus = target - base_sum;
            let weight_sum: f32 = ordered.iter().map(|(s, _)| s.flex_weight).sum();
            if weight_sum > 0.0 {
                for (spec, w) in &mut ordered {
                    if spec.flex_weight > 0.0 {
                        *w += (surplus * (spec.flex_weight / weight_sum)).floor();
                    }
                }
            } else if let Some((_, first_w)) = ordered.first_mut() {
                *first_w += surplus.floor();
            }
        }
    }
    ordered
}

fn col_sort_for<S: Copy + PartialEq>(
    active: S,
    desc: bool,
    spec: &ConnColSpec<S>,
) -> Option<ColumnSort> {
    if spec.sort_field == Some(active) {
        Some(if desc {
            ColumnSort::Descending
        } else {
            ColumnSort::Ascending
        })
    } else {
        Some(ColumnSort::Default)
    }
}

fn app_kind_fallback_icon(kind: Option<AppKind>) -> IconName {
    match kind {
        Some(AppKind::Store) => IconName::LayoutDashboard,
        Some(AppKind::Service) => IconName::Settings,
        Some(AppKind::Background) => IconName::Activity,
        _ => IconName::Layers,
    }
}

fn state_dot_color(tone: RealtimeStateTone, pal: Palette) -> Hsla {
    match tone {
        RealtimeStateTone::Listen => pal.accent,
        RealtimeStateTone::Established => pal.ok,
        RealtimeStateTone::UdpActive => pal.down,
        RealtimeStateTone::UdpBound => pal.text_3,
        RealtimeStateTone::Transition => pal.up,
        RealtimeStateTone::Closed => pal.text_3,
    }
}

pub fn build_realtime_connection_rows(
    vm: &NetFacetViewModel,
) -> (Vec<RealtimeConnectionRow>, RealtimeConnectionCounts) {
    let app_identities: HashMap<Id, AppIdentity> = vm.data.app_identities_map();
    let merged = merge_realtime_connections(&vm.data.connections, &vm.data.ports, &app_identities);
    filter_and_sort_realtime_connections_by(
        &merged,
        vm.query.connections_app_filter,
        vm.query.connections_transport,
        vm.query.connections_state_filter,
        &vm.query.connections_search,
        vm.query.connections_sort_field,
        vm.query.connections_sort_desc,
    )
}

// ============================================================================
// Unified Real-Time Connections & Ports DataTable Delegate
// ============================================================================

pub struct ConnActiveDelegate {
    pub rows: Vec<RealtimeConnectionRow>,
    pub counts: RealtimeConnectionCounts,
    pub cols: Vec<(ConnColSpec<RealtimeConnSortField>, f32)>,
    pub sort_field: RealtimeConnSortField,
    pub sort_desc: bool,
    pub size_base: SizeBase,
    pub row_height: f32,
    pub palette: Palette,
    pub empty_message: String,
    pub icon_cache: Rc<RefCell<ExeIconCache>>,
    pub on_sort_changed:
        Option<Box<dyn Fn(RealtimeConnSortField, bool, &mut Window, &mut gpui_kit::App)>>,
    pub on_icon_enqueued: Option<Box<dyn Fn(&mut gpui_kit::App)>>,
}

impl ConnActiveDelegate {
    pub fn from_vm_with_width(
        vm: &NetFacetViewModel,
        palette: Palette,
        icon_cache: Rc<RefCell<ExeIconCache>>,
        container_width: f32,
    ) -> Self {
        let (rows, counts) = build_realtime_connection_rows(vm);
        let cols = resolve_columns(
            ACTIVE_CONN_COLS,
            &vm.prefs.conn_active_layout,
            "app",
            container_width,
        );
        let no_raw_rows = vm.data.connections.is_empty() && vm.data.ports.is_empty();
        let empty_message = if vm.data.mode == BackendMode::LiveService {
            if !vm.data.connection.is_connected() {
                "未连接到后台服务，暂无实时连接与端口数据".into()
            } else if let Some(err) = vm
                .data
                .connections_error
                .as_ref()
                .or(vm.data.ports_error.as_ref())
            {
                format!("实时连接查询异常：{err}")
            } else if (vm.data.connections_loading || vm.data.ports_loading) && no_raw_rows {
                "正在获取实时连接与本地端口快照…".into()
            } else if no_raw_rows {
                "当前暂无活动连接或本地监听端口".into()
            } else {
                "当前筛选条件下无匹配连接或端口".into()
            }
        } else if no_raw_rows {
            "当前暂无活动连接或本地监听端口".into()
        } else {
            "当前筛选条件下无匹配连接或端口".into()
        };

        Self {
            rows,
            counts,
            cols,
            sort_field: vm.query.connections_sort_field,
            sort_desc: vm.query.connections_sort_desc,
            size_base: vm.prefs.size_base,
            row_height: vm.prefs.metrics().table_row_dense_h,
            palette,
            empty_message,
            icon_cache,
            on_sort_changed: None,
            on_icon_enqueued: None,
        }
    }

    pub fn row_at(&self, row_ix: usize) -> Option<&RealtimeConnectionRow> {
        self.rows.get(row_ix)
    }

    pub fn index_for_stable_selection(&self, target: &RealtimeConnectionRow) -> Option<usize> {
        self.rows
            .iter()
            .position(|row| row.matches_stable_selection(target))
    }

    pub fn col_keys(&self) -> Vec<String> {
        self.cols.iter().map(|(c, _)| c.key.to_string()).collect()
    }

    pub fn col_widths(&self) -> Vec<f32> {
        self.cols.iter().map(|(_, w)| *w).collect()
    }
}

#[derive(Clone, PartialEq, gpui_kit::Action)]
#[action(namespace = netfacet_connections, no_json)]
struct OpenConnectionApp {
    app_id: Id,
    process: Option<ProcessKey>,
}

fn copy_menu_item(label: &'static str, text: String) -> PopupMenuItem {
    PopupMenuItem::new(label).on_click(move |_, _, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
    })
}

impl TableDelegate for ConnActiveDelegate {
    fn columns_count(&self, _: &gpui_kit::App) -> usize {
        self.cols.len()
    }

    fn rows_count(&self, _: &gpui_kit::App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, _: &gpui_kit::App) -> Column {
        let (spec, w) = self.cols[col_ix];
        let mut c = Column::new(spec.key, spec.label)
            .width(px(w))
            .min_width(px(spec.min_width));
        if spec.right_align {
            c = c.text_right();
        }
        if spec.sort_field.is_some() {
            if let Some(s) = col_sort_for(self.sort_field, self.sort_desc, &spec) {
                c = c.sort(s);
            }
        }
        c
    }

    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        if let Some((spec, _)) = self.cols.get(col_ix) {
            if let Some(sf) = spec.sort_field {
                let desc = matches!(sort, ColumnSort::Descending);
                self.sort_field = sf;
                self.sort_desc = desc;
                if let Some(cb) = &self.on_sort_changed {
                    cb(sf, desc, window, cx);
                }
            }
        }
    }

    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let Some(row) = self.row_at(row_ix) else {
            return menu;
        };
        let remote = row.remote_addr.as_deref().zip(row.remote_port);
        menu.accessibility_label("实时连接")
            .when_some(row.app_id, |menu, app_id| {
                menu.menu_with_icon(
                    "查看应用详情",
                    IconName::Info,
                    Box::new(OpenConnectionApp {
                        app_id,
                        process: row.process,
                    }),
                )
                .separator()
            })
            .item(copy_menu_item("复制连接信息", connection_summary(row)).icon(IconName::Copy))
            .when_some(remote, |menu, (addr, port)| {
                menu.item(copy_menu_item("复制远程端点", format_endpoint(addr, port)))
            })
            .item(copy_menu_item(
                "复制本地端点",
                format_endpoint(&row.local_addr, row.local_port),
            ))
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let pal = self.palette;
        div()
            .id(("conn-rt-row", row_ix))
            .h(px(self.row_height))
            .border_b_1()
            .border_color(pal.border)
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let pal = self.palette;
        let Some(row) = self.rows.get(row_ix) else {
            return div().into_any_element();
        };
        let Some((spec, _)) = self.cols.get(col_ix) else {
            return div().into_any_element();
        };

        match spec.key {
            "app" => {
                let mut enqueued = false;
                let icon_el: AnyElement = row
                    .exe_path
                    .as_deref()
                    .and_then(|path| match self.icon_cache.borrow_mut().lookup_for_render(path) {
                        IconLookup::Hit(img_opt) => img_opt,
                        IconLookup::Enqueued => {
                            enqueued = true;
                            None
                        }
                        IconLookup::Pending | IconLookup::Empty => None,
                    })
                    .map(|icon| {
                        img(icon)
                            .w(px(16.))
                            .h(px(16.))
                            .rounded(px(3.))
                            .flex_shrink_0()
                            .into_any_element()
                    })
                    .unwrap_or_else(|| {
                        div()
                            .w(px(16.))
                            .h(px(16.))
                            .rounded(px(3.))
                            .bg(pal.bg_subtle)
                            .border_1()
                            .border_color(pal.border)
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .justify_center()
                            .child(ui_icon(
                                app_kind_fallback_icon(row.app_kind),
                                11.0,
                                pal.text_3,
                            ))
                            .into_any_element()
                    });
                if enqueued {
                    if let Some(cb) = &self.on_icon_enqueued {
                        cb(cx);
                    }
                }
                h_flex()
                    .w_full()
                    .h_full()
                    .items_center()
                    .gap_2()
                    .overflow_hidden()
                    .child(icon_el)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(text_rem(13.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(pal.text_1)
                            .child(row.app_name.clone()),
                    )
                    .when(row.confirmed_proxy, |el| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .px_1p5()
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(pal.proxy_soft)
                                .text_size(text_rem(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(pal.proxy)
                                .child("代理"),
                        )
                    })
                    .into_any_element()
            }
            "pid" => h_flex()
                .w_full()
                .h_full()
                .items_center()
                .justify_end()
                .text_size(text_rem(13.))
                .text_color(pal.text_2)
                .child(
                    row.pid
                        .map(|p| p.to_string())
                        .unwrap_or_else(|| "—".into()),
                )
                .into_any_element(),
            "proto" => {
                let proto_text = match row.transport {
                    Transport::Tcp => "TCP",
                    Transport::Udp => "UDP",
                };
                h_flex()
                    .w_full()
                    .h_full()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .text_size(text_rem(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if row.transport == Transport::Tcp {
                                pal.text_1
                            } else {
                                pal.text_2
                            })
                            .child(proto_text),
                    )
                    .when(row.is_ipv6, |el| {
                        el.child(
                            div()
                                .px_1()
                                .rounded(px(4.))
                                .bg(pal.bg_subtle)
                                .border_1()
                                .border_color(pal.border)
                                .text_size(text_rem(11.))
                                .text_color(pal.text_3)
                                .child("v6"),
                        )
                    })
                    .into_any_element()
            }
            "local_addr" => h_flex()
                .w_full()
                .h_full()
                .items_center()
                .overflow_hidden()
                .child(
                    div()
                        .w_full()
                        .truncate()
                        .text_size(text_rem(13.))
                        .text_color(pal.text_2)
                        .child(row.local_addr.clone()),
                )
                .into_any_element(),
            "local_port" => h_flex()
                .w_full()
                .h_full()
                .items_center()
                .justify_end()
                .text_size(text_rem(13.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(pal.text_1)
                .child(row.local_port.to_string())
                .into_any_element(),
            "remote_addr" => {
                let (txt, col) = match row.remote_addr.as_deref() {
                    Some(addr) => (addr.to_string(), pal.text_1),
                    None => ("—".to_string(), pal.text_3),
                };
                h_flex()
                    .w_full()
                    .h_full()
                    .items_center()
                    .overflow_hidden()
                    .child(
                        div()
                            .w_full()
                            .truncate()
                            .text_size(text_rem(13.))
                            .text_color(col)
                            .child(txt),
                    )
                    .into_any_element()
            }
            "remote_port" => {
                let (txt, col) = match row.remote_port {
                    Some(p) => (p.to_string(), pal.text_1),
                    None => ("—".to_string(), pal.text_3),
                };
                h_flex()
                    .w_full()
                    .h_full()
                    .items_center()
                    .justify_end()
                    .text_size(text_rem(13.))
                    .text_color(col)
                    .child(txt)
                    .into_any_element()
            }
            "state" => {
                let dot = state_dot_color(row.state_tone, pal);
                let fg = match row.state_tone {
                    RealtimeStateTone::UdpBound | RealtimeStateTone::Closed => pal.text_3,
                    _ => pal.text_1,
                };
                h_flex()
                    .w_full()
                    .h_full()
                    .items_center()
                    .gap_1p5()
                    .child(div().w(px(7.)).h(px(7.)).rounded_full().bg(dot).flex_shrink_0())
                    .child(
                        div()
                            .truncate()
                            .text_size(text_rem(13.))
                            .font_weight(if matches!(
                                row.state_tone,
                                RealtimeStateTone::Established | RealtimeStateTone::Listen
                            ) {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(fg)
                            .child(row.state_label),
                    )
                    .into_any_element()
            }
            "host" => {
                let host_txt = row
                    .host_label
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let (txt, col) = match host_txt {
                    Some(h) => (h.to_string(), pal.text_2),
                    None => ("—".to_string(), pal.text_3),
                };
                h_flex()
                    .id(("conn-host-name", row_ix))
                    .when(host_txt.is_some(), |cell| {
                        let host = txt.clone();
                        cell.tooltip(move |window, cx| Tooltip::new(host.clone()).build(window, cx))
                    })
                    .w_full()
                    .h_full()
                    .items_center()
                    .overflow_hidden()
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_size(text_rem(13.))
                            .text_color(col)
                            .child(txt),
                    )
                    .into_any_element()
            }
            "rx" => {
                let txt = row
                    .total
                    .map(|t| fmt_amount_value(t.bytes.rx, t.availability, self.size_base))
                    .unwrap_or_else(|| "—".into());
                h_flex()
                    .w_full()
                    .h_full()
                    .items_center()
                    .justify_end()
                    .text_size(text_rem(13.))
                    .text_color(if row.total.is_some() { pal.down } else { pal.text_3 })
                    .child(txt)
                    .into_any_element()
            }
            "tx" => {
                let txt = row
                    .total
                    .map(|t| fmt_amount_value(t.bytes.tx, t.availability, self.size_base))
                    .unwrap_or_else(|| "—".into());
                h_flex()
                    .w_full()
                    .h_full()
                    .items_center()
                    .justify_end()
                    .text_size(text_rem(13.))
                    .text_color(if row.total.is_some() { pal.up } else { pal.text_3 })
                    .child(txt)
                    .into_any_element()
            }
            _ => {
                let txt = row
                    .total
                    .map(|t| fmt_amount_value(t.bytes.total(), t.availability, self.size_base))
                    .unwrap_or_else(|| "—".into());
                h_flex()
                    .w_full()
                    .h_full()
                    .items_center()
                    .justify_end()
                    .text_size(text_rem(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if row.total.is_some() { pal.text_1 } else { pal.text_3 })
                    .child(txt)
                    .into_any_element()
            }
        }
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        v_flex()
            .size_full()
            .justify_center()
            .items_center()
            .gap_2()
            .child(ui_icon(IconName::Globe, 26.0, self.palette.text_3))
            .child(
                div()
                    .text_size(text_rem(14.))
                    .text_color(self.palette.text_2)
                    .child(self.empty_message.clone()),
            )
    }
}

// ============================================================================
// Historical Hosts DataTable Delegate (Strictly Separate Temporal Domain)
// ============================================================================

pub struct ConnHostsDelegate {
    pub rows: Vec<HostRow>,
    pub app_names: HashMap<Id, String>,
    pub cols: Vec<(ConnColSpec, f32)>,
    pub sort_field: SortField,
    pub sort_desc: bool,
    pub size_base: SizeBase,
    pub row_height: f32,
    pub palette: Palette,
    pub empty_message: String,
    pub on_sort_changed: Option<Box<dyn Fn(SortField, bool, &mut Window, &mut gpui_kit::App)>>,
}

impl ConnHostsDelegate {
    pub fn from_vm_with_width(
        vm: &NetFacetViewModel,
        palette: Palette,
        container_width: f32,
    ) -> Self {
        let app_names = vm.data.app_names_map();
        let rows = filter_and_sort_hosts(
            &vm.data.hosts,
            &app_names,
            vm.query.connections_app_filter,
            &vm.query.connections_search,
            vm.query.hosts_sort_field,
            vm.query.hosts_sort_desc,
        );
        let cols = resolve_columns(
            HOST_COLS,
            &vm.prefs.conn_hosts_layout,
            "host",
            container_width,
        );
        let empty_message = if vm.data.mode == BackendMode::LiveService {
            if !vm.data.connection.is_connected() {
                "未连接到后台服务，暂无历史主机数据".into()
            } else if let Some(err) = vm.data.hosts_error.as_ref() {
                format!("历史主机查询异常：{err}")
            } else if vm.data.hosts_loading && vm.data.hosts.is_empty() {
                "正在加载历史主机记录…".into()
            } else if vm.data.hosts.is_empty() {
                "所选时段暂无历史主机记录".into()
            } else {
                "当前筛选条件下无匹配历史主机".into()
            }
        } else if vm.data.hosts.is_empty() {
            "所选时段暂无历史主机记录".into()
        } else {
            "当前筛选条件下无匹配历史主机".into()
        };

        Self {
            rows,
            app_names,
            cols,
            sort_field: vm.query.hosts_sort_field,
            sort_desc: vm.query.hosts_sort_desc,
            size_base: vm.prefs.size_base,
            row_height: vm.prefs.metrics().table_row_h,
            palette,
            empty_message,
            on_sort_changed: None,
        }
    }

    pub fn col_keys(&self) -> Vec<String> {
        self.cols.iter().map(|(c, _)| c.key.to_string()).collect()
    }

    pub fn col_widths(&self) -> Vec<f32> {
        self.cols.iter().map(|(_, w)| *w).collect()
    }
}

impl TableDelegate for ConnHostsDelegate {
    fn columns_count(&self, _: &gpui_kit::App) -> usize {
        self.cols.len()
    }

    fn rows_count(&self, _: &gpui_kit::App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, _: &gpui_kit::App) -> Column {
        let (spec, w) = self.cols[col_ix];
        let mut c = Column::new(spec.key, spec.label)
            .width(px(w))
            .min_width(px(spec.min_width));
        if spec.right_align {
            c = c.text_right();
        }
        if spec.sort_field.is_some() {
            if let Some(s) = col_sort_for(self.sort_field, self.sort_desc, &spec) {
                c = c.sort(s);
            }
        }
        c
    }

    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        if let Some((spec, _)) = self.cols.get(col_ix) {
            if let Some(sf) = spec.sort_field {
                let desc = matches!(sort, ColumnSort::Descending);
                self.sort_field = sf;
                self.sort_desc = desc;
                if let Some(cb) = &self.on_sort_changed {
                    cb(sf, desc, window, cx);
                }
            }
        }
    }

    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let Some(row) = self.rows.get(row_ix) else {
            return menu;
        };
        let host_label = if row.evidence == NameEvidence::Ip {
            "复制 IP"
        } else {
            "复制主机名"
        };
        let has_other_ips = row.remote_ips.iter().any(|ip| ip != &row.host);
        menu.accessibility_label("历史主机")
            .item(copy_menu_item(host_label, row.host.clone()).icon(IconName::Copy))
            .when(has_other_ips, |menu| {
                menu.item(copy_menu_item("复制关联 IP", row.remote_ips.join("\r\n")))
            })
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        div()
            .id(("conn-host-row", row_ix))
            .h(px(self.row_height))
            .border_b_1()
            .border_color(self.palette.border)
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let pal = self.palette;
        let Some(row) = self.rows.get(row_ix) else {
            return div().into_any_element();
        };
        let Some((spec, _)) = self.cols.get(col_ix) else {
            return div().into_any_element();
        };
        match spec.key {
            "evidence" => {
                let (fg, bg) = match row.evidence {
                    NameEvidence::Dns => (pal.ok, pal.ok_soft),
                    NameEvidence::Ptr => (pal.accent_text, pal.accent_soft),
                    NameEvidence::Ip => (pal.text_2, pal.bg_subtle),
                };
                h_flex()
                    .w_full()
                    .h_full()
                    .items_center()
                    .child(
                        div()
                            .px_2()
                            .py(px(2.))
                            .rounded_full()
                            .bg(bg)
                            .text_size(text_rem(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(fg)
                            .child(name_evidence_label(row.evidence)),
                    )
                    .into_any_element()
            }
            _ => {
                let (text, color, bold) = match spec.key {
                    "host" => (row.host.clone(), pal.text_1, true),
                    "app" => (
                        row.app_id
                            .and_then(|id| self.app_names.get(&id))
                            .cloned()
                            .unwrap_or_else(|| "多应用 / 汇总".into()),
                        pal.text_2,
                        false,
                    ),
                    "ips" => (
                        if row.remote_ips.is_empty() {
                            "—".into()
                        } else {
                            row.remote_ips.join(", ")
                        },
                        pal.text_3,
                        false,
                    ),
                    "rx" => (
                        fmt_amount_value(row.total.bytes.rx, row.total.availability, self.size_base),
                        pal.down,
                        false,
                    ),
                    "tx" => (
                        fmt_amount_value(row.total.bytes.tx, row.total.availability, self.size_base),
                        pal.up,
                        false,
                    ),
                    _ => (
                        fmt_amount_value(
                            row.total.bytes.total(),
                            row.total.availability,
                            self.size_base,
                        ),
                        pal.text_1,
                        true,
                    ),
                };
                h_flex()
                    .w_full()
                    .h_full()
                    .items_center()
                    .when(spec.right_align, |e| e.justify_end())
                    .overflow_hidden()
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .when(spec.right_align, |e| e.text_right())
                            .text_size(text_rem(13.5))
                            .when(bold, |e| e.font_weight(FontWeight::MEDIUM))
                            .text_color(color)
                            .child(text),
                    )
                    .into_any_element()
            }
        }
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        v_flex()
            .size_full()
            .justify_center()
            .items_center()
            .gap_2()
            .child(ui_icon(IconName::Globe, 26.0, self.palette.text_3))
            .child(
                div()
                    .text_size(text_rem(14.))
                    .text_color(self.palette.text_2)
                    .child(self.empty_message.clone()),
            )
    }
}

// ============================================================================
// Page Renderer & Handlers
// ============================================================================

pub struct ConnectionsHandlers<V: 'static> {
    pub on_subtab: Rc<dyn Fn(&mut V, ConnectionsSubTab, &mut Window, &mut Context<V>)>,
    pub on_toggle_pause: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_transport: Rc<dyn Fn(&mut V, Option<Transport>, &mut Window, &mut Context<V>)>,
    pub on_state_filter: Rc<dyn Fn(&mut V, RealtimeStateFilter, &mut Window, &mut Context<V>)>,
    pub on_hosts_period: Rc<dyn Fn(&mut V, PeriodPreset, &mut Window, &mut Context<V>)>,
    pub on_hosts_calendar_open_change: Rc<dyn Fn(&mut V, bool, &mut Window, &mut Context<V>)>,
    pub on_hosts_apply_calendar_range: Rc<dyn Fn(&mut V, i32, i32, &mut Window, &mut Context<V>)>,
    pub on_hosts_grouping: Rc<dyn Fn(&mut V, HostGrouping, &mut Window, &mut Context<V>)>,
    pub on_clear_app_filter: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_toggle_column:
        Rc<dyn Fn(&mut V, ConnectionsSubTab, &'static str, &mut Window, &mut Context<V>)>,
    pub on_refresh_now: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_open_row_detail:
        Rc<dyn Fn(&mut V, Id, Option<ProcessKey>, &mut Window, &mut Context<V>)>,
    pub on_table_width_changed: Rc<dyn Fn(&mut V, f32, &mut Context<V>)>,
    pub on_trace_selected: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_retry_trace: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_close_trace: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_toggle_core_config: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_detect_core_config: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_pick_core_config_file: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_apply_core_config: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_clear_core_config: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
}

#[allow(clippy::too_many_arguments)]
pub fn render_connections_page<V: 'static>(
    vm: &NetFacetViewModel,
    pal: Palette,
    search_input: &Entity<InputState>,
    proxy_trace_addr_input: &Entity<InputState>,
    proxy_trace_secret_input: &Entity<InputState>,
    hosts_calendar_state: SharedCalendarRange<'_>,
    active_table: &Entity<TableState<ConnActiveDelegate>>,
    hosts_table: &Entity<TableState<ConnHostsDelegate>>,
    table_width_cell: Rc<Cell<f32>>,
    cx: &mut Context<V>,
    handlers: ConnectionsHandlers<V>,
) -> impl IntoElement {
    let subtab = vm.query.connections_subtab;
    let app_names = vm.data.app_names_map();
    let active_app_name = vm.query.connections_app_filter.map(|id| {
        app_names
            .get(&id)
            .cloned()
            .unwrap_or_else(|| format!("应用 #{id}"))
    });

    let tab_active_btn = {
        let cb = handlers.on_subtab.clone();
        Button::new("conn-active")
            .small()
            .ghost()
            .label("实时连接")
            .when(subtab == ConnectionsSubTab::Active, |b| b.primary())
            .on_click(cx.listener(move |this, _, window, cx| {
                cb(this, ConnectionsSubTab::Active, window, cx)
            }))
    };
    let tab_hosts_btn = {
        let cb = handlers.on_subtab.clone();
        Button::new("conn-hosts")
            .small()
            .ghost()
            .label("历史主机")
            .when(subtab == ConnectionsSubTab::Hosts, |b| b.primary())
            .on_click(cx.listener(move |this, _, window, cx| {
                cb(this, ConnectionsSubTab::Hosts, window, cx)
            }))
    };

    let column_ids = ("conn-cols-pop", "conn-cols-btn", "conn-col-item");
    let on_toggle = handlers.on_toggle_column.clone();
    let toggle = Rc::new(move |this: &mut V, key: &'static str, window: &mut Window, cx: &mut Context<V>| {
        on_toggle(this, subtab, key, window, cx);
    });
    let cols_popover = match subtab {
        ConnectionsSubTab::Active => columns_popover(
            column_ids,
            ACTIVE_CONN_COLS.iter().map(|col| (col.key, col.label, col.pinned)),
            &vm.prefs.conn_active_layout,
            pal,
            cx,
            toggle,
        ),
        ConnectionsSubTab::Hosts => columns_popover(
            column_ids,
            HOST_COLS.iter().map(|col| (col.key, col.label, col.pinned)),
            &vm.prefs.conn_hosts_layout,
            pal,
            cx,
            toggle,
        ),
    };

    let is_refreshing = vm.data.mode == BackendMode::LiveService
        && vm.data.connection.is_connected()
        && match subtab {
            ConnectionsSubTab::Active => vm.data.connections_loading || vm.data.ports_loading,
            ConnectionsSubTab::Hosts => vm.data.hosts_loading,
        };

    // Only surface persistent disconnected/error/truncation states (never transient loading banners!)
    let status_notice: Option<(String, Hsla)> = if vm.data.mode == BackendMode::LiveService {
        if !vm.data.connection.is_connected() {
            Some(("未连接到后台服务，暂无网络连接与端口数据".into(), pal.up))
        } else {
            match subtab {
                ConnectionsSubTab::Active => {
                    match (&vm.data.connections_error, &vm.data.ports_error) {
                        (Some(ce), Some(pe)) => {
                            Some((format!("连接与端口查询失败：{ce} / {pe}"), pal.err))
                        }
                        (Some(ce), None) => {
                            Some((format!("活动连接查询失败（仅显示本地端口）：{ce}"), pal.err))
                        }
                        (None, Some(pe)) => {
                            Some((format!("本地端口查询失败（仅显示活动连接）：{pe}"), pal.err))
                        }
                        (None, None) => None,
                    }
                }
                ConnectionsSubTab::Hosts => vm
                    .data
                    .hosts_error
                    .as_ref()
                    .map(|e| (format!("历史主机查询失败：{e}"), pal.err))
                    .or_else(|| {
                        vm.data
                            .hosts_truncated_rows
                            .map(|n| (format!("仅显示前 {n} 条，请缩小筛选"), pal.up))
                    }),
            }
        }
    } else {
        None
    };

    let rt_counts = active_table.read(cx).delegate().counts;
    let rt_truncation_notice = vm.data.realtime_connections_truncation_notice();

    let on_pause = handlers.on_toggle_pause.clone();
    let on_refresh = handlers.on_refresh_now.clone();
    let on_clear_app = handlers.on_clear_app_filter.clone();
    let on_trace = handlers.on_trace_selected.clone();
    let on_retry_trace = handlers.on_retry_trace.clone();
    let on_close_trace = handlers.on_close_trace.clone();
    let selection_epoch_matches = match (&vm.view.selected_realtime_conn_epoch, &vm.data.connection)
    {
        (Some(sel_ep), ServiceConnectionState::Connected(info)) => sel_ep == &info.service_epoch,
        (Some(sel_ep), ServiceConnectionState::DemoMode) => sel_ep == "mock-epoch-1",
        (Some(_), _) => false,
        (None, _) => true,
    };
    let has_traceable_selection = selection_epoch_matches
        && vm
            .view
            .selected_realtime_conn
            .as_ref()
            .and_then(|r| r.connection_id)
            .is_some();
    let trace_panel_el = if subtab == ConnectionsSubTab::Active && vm.view.conn_route_trace.open {
        Some(render_connection_route_trace_panel(
            vm,
            pal,
            proxy_trace_addr_input,
            proxy_trace_secret_input,
            cx,
            on_retry_trace,
            on_close_trace,
            handlers.on_toggle_core_config.clone(),
            handlers.on_detect_core_config.clone(),
            handlers.on_pick_core_config_file.clone(),
            handlers.on_apply_core_config.clone(),
            handlers.on_clear_core_config.clone(),
        ))
    } else {
        None
    };

    let width_cell = table_width_cell;
    let entity_weak_w = cx.entity().downgrade();
    let on_width_cb = handlers.on_table_width_changed.clone();
    let on_open_app = handlers.on_open_row_detail.clone();
    let metrics = vm.prefs.metrics();

    v_flex()
        .on_action(cx.listener(move |this, action: &OpenConnectionApp, window, cx| {
            on_open_app(this, action.app_id, action.process, window, cx);
        }))
        .size_full()
        .bg(pal.bg_canvas)
        .px(px(metrics.page_pad_x))
        .py(px(metrics.page_pad_y))
        .gap(px(metrics.section_gap))
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .flex_wrap()
                .gap_3()
                .child(
                    h_flex()
                        .gap_3()
                        .items_center()
                        .flex_wrap()
                        .child(page_title("网络连接", pal))
                        .child(
                            segmented_bar(pal)
                                .child(tab_active_btn)
                                .child(tab_hosts_btn),
                        )
                        .when(subtab == ConnectionsSubTab::Active, |el| {
                            el.child(if vm.query.connections_paused {
                                status_pill("已暂停", pal.up, pal.up_fill)
                            } else {
                                status_pill("实时快照", pal.ok, pal.ok_soft)
                            })
                        }),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .flex_wrap()
                        .when(subtab == ConnectionsSubTab::Active, |el| {
                            el.child(
                                action_btn_secondary("conn-trace-btn", "连接追溯", pal)
                                    .when(vm.view.conn_route_trace.open, |b| b.primary())
                                    .disabled(!has_traceable_selection)
                                    .tooltip(if has_traceable_selection {
                                        "按需追溯当前选中连接的本地代理跳与系统路由证据"
                                    } else {
                                        "先单击选中一条实时连接，再按需发起追溯"
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        on_trace(this, window, cx);
                                    })),
                            )
                            .child(
                                action_btn_secondary(
                                    "conn-pause-btn",
                                    if vm.query.connections_paused {
                                        "继续"
                                    } else {
                                        "暂停"
                                    },
                                    pal,
                                )
                                .icon(if vm.query.connections_paused {
                                    IconName::Play
                                } else {
                                    IconName::Pause
                                })
                                .tooltip(if vm.query.connections_paused {
                                    "继续自动刷新实时连接"
                                } else {
                                    "暂停自动刷新实时连接"
                                })
                                .when(vm.query.connections_paused, |b| b.primary())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_pause(this, window, cx);
                                })),
                            )
                        })
                        .child(
                            action_btn_secondary("conn-refresh-btn", "刷新", pal)
                                .icon(IconName::RefreshCw)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_refresh(this, window, cx);
                                })),
                        )
                        .child(cols_popover),
                ),
        )
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .flex_wrap()
                        .child(
                            super::ui_kit::search_input(search_input, "conn-search")
                                .w(px(if subtab == ConnectionsSubTab::Active {
                                    300.
                                } else {
                                    270.
                                })),
                        )
                        .when(subtab == ConnectionsSubTab::Active, |el| {
                            let mk_t = |id: &'static str, lbl: &'static str, t: Option<Transport>| {
                                let act = vm.query.connections_transport == t;
                                let cb = handlers.on_transport.clone();
                                Button::new(id)
                                    .small()
                                    .ghost()
                                    .label(lbl)
                                    .when(act, |b| b.primary())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cb(this, t, window, cx);
                                    }))
                            };
                            let mk_st = |id: &'static str,
                                         lbl: &'static str,
                                         st: RealtimeStateFilter| {
                                let act = vm.query.connections_state_filter == st;
                                let cb = handlers.on_state_filter.clone();
                                Button::new(id)
                                    .small()
                                    .ghost()
                                    .label(lbl)
                                    .when(act, |b| b.primary())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cb(this, st, window, cx);
                                    }))
                            };
                            el.child(
                                segmented_bar(pal)
                                    .child(mk_t("conn-t-all", "全部协议", None))
                                    .child(mk_t("conn-t-tcp", "TCP", Some(Transport::Tcp)))
                                    .child(mk_t("conn-t-udp", "UDP", Some(Transport::Udp))),
                            )
                            .child(
                                segmented_bar(pal)
                                    .child(mk_st(
                                        "conn-st-all",
                                        "全部状态",
                                        RealtimeStateFilter::All,
                                    ))
                                    .child(mk_st(
                                        "conn-st-conn",
                                        "已连接",
                                        RealtimeStateFilter::Connected,
                                    ))
                                    .child(mk_st(
                                        "conn-st-listen",
                                        "监听",
                                        RealtimeStateFilter::Listening,
                                    ))
                                    .child(mk_st("conn-st-udp", "UDP", RealtimeStateFilter::Udp)),
                            )
                        })
                        .when(subtab == ConnectionsSubTab::Hosts, |el| {
                            let hosts_today_opt = current_service_today_day(vm);
                            let hosts_presets_today = hosts_today_opt.unwrap_or(20261210);
                            let hosts_active_preset = active_preset_for_selection(
                                vm.query.hosts_period,
                                hosts_today_opt,
                            );
                            let mk_g = |id: &'static str, lbl: &'static str, g: HostGrouping| {
                                let act = vm.query.hosts_grouping == g;
                                let cb = handlers.on_hosts_grouping.clone();
                                Button::new(id)
                                    .small()
                                    .ghost()
                                    .label(lbl)
                                    .when(act, |b| b.primary())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cb(this, g, window, cx);
                                    }))
                            };
                            el.child(render_shared_date_range_bar(
                                "hosts-period",
                                hosts_calendar_state,
                                hosts_presets_today,
                                hosts_active_preset,
                                true,
                                pal,
                                cx,
                                Some(handlers.on_hosts_period.clone()),
                                handlers.on_hosts_calendar_open_change.clone(),
                                handlers.on_hosts_apply_calendar_range.clone(),
                            ))
                            .child(
                                segmented_bar(pal)
                                    .child(mk_g("hosts-group-host", "按主机", HostGrouping::Host))
                                    .child(mk_g("hosts-group-app", "按应用", HostGrouping::App)),
                            )
                            .child(help_tip(
                                "conn-hosts-tip",
                                "历史主机为所选时间段内的远端通信归档，与实时连接分时态独立呈现；名称来源明确标注 DNS / PTR / 原始 IP。",
                                pal,
                            ))
                        })
                        .when_some(active_app_name, |el, name| {
                            el.child(
                                h_flex()
                                    .id("conn-app-filter-chip")
                                    .test_support()
                                    .px_2p5()
                                    .py(px(3.))
                                    .rounded_full()
                                    .bg(pal.accent_soft)
                                    .gap_1p5()
                                    .items_center()
                                    .text_size(text_rem(13.))
                                    .text_color(pal.accent_text)
                                    .child(format!("已筛选应用：{name}"))
                                    .child(
                                        Button::new("conn-clear-app-filter")
                                            .xsmall()
                                            .ghost()
                                            .icon(IconName::X)
                                            .tooltip("清除应用筛选")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                on_clear_app(this, window, cx);
                                            })),
                                    ),
                            )
                        }),
                ),
        )
        .when_some(status_notice, |el, (msg, col)| {
            el.child(
                notice_strip(msg, col, pal)
                    .id("conn-status-notice")
                    .test_support(),
            )
        })
        .child(
            panel_card(pal)
                .id(match subtab {
                    ConnectionsSubTab::Active => "conn-realtime-table-wrap",
                    ConnectionsSubTab::Hosts => "conn-hosts-table-wrap",
                })
                .test_support()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .on_prepaint(move |bounds, _window, cx| {
                    let w = f32::from(bounds.size.width);
                    let prev = width_cell.get();
                    if w > 240.0 && (w - prev).abs() > 8.0 {
                        width_cell.set(w);
                        let weak = entity_weak_w.clone();
                        let cb = on_width_cb.clone();
                        cx.defer(move |cx| {
                            let _ = weak.update(cx, |this, cx| cb(this, w, cx));
                        });
                    }
                })
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .child(match subtab {
                            ConnectionsSubTab::Active => DataTable::new(active_table)
                                .with_size(vm.prefs.metrics().kit_size())
                                .bordered(false)
                                .stripe(false)
                                .scrollbar_visible(true, true)
                                .into_any_element(),
                            ConnectionsSubTab::Hosts => DataTable::new(hosts_table)
                                .with_size(vm.prefs.metrics().kit_size())
                                .bordered(false)
                                .stripe(false)
                                .scrollbar_visible(true, true)
                                .into_any_element(),
                        }),
                )
                .when(subtab == ConnectionsSubTab::Active, |el| {
                    el.child(
                        h_flex()
                            .id("conn-realtime-footer")
                            .test_support()
                            .w_full()
                            .h(px(34.))
                            .px_3p5()
                            .bg(pal.bg_subtle)
                            .border_t_1()
                            .border_color(pal.border)
                            .justify_between()
                            .items_center()
                            .gap_3()
                            .text_size(text_rem(12.5))
                            .text_color(pal.text_2)
                            .child(
                                h_flex()
                                    .gap_4()
                                    .items_center()
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(
                                                div()
                                                    .w(px(7.))
                                                    .h(px(7.))
                                                    .rounded_full()
                                                    .bg(pal.accent),
                                            )
                                            .child(format!("监听 {}", rt_counts.listening)),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(
                                                div()
                                                    .w(px(7.))
                                                    .h(px(7.))
                                                    .rounded_full()
                                                    .bg(pal.ok),
                                            )
                                            .child(format!("已连接 {}", rt_counts.established)),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(
                                                div()
                                                    .w(px(7.))
                                                    .h(px(7.))
                                                    .rounded_full()
                                                    .bg(pal.down),
                                            )
                                            .child(format!("UDP {}", rt_counts.udp)),
                                    )
                                    .child(
                                        div()
                                            .text_color(pal.text_3)
                                            .child(format!("共 {} 条", rt_counts.total)),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap_2p5()
                                    .items_center()
                                    .when_some(rt_truncation_notice.clone(), |r, msg| {
                                        r.child(
                                            div()
                                                .id("conn-truncation-notice")
                                                .test_support()
                                                .aria_label(msg.clone())
                                                .px_2()
                                                .py(px(1.))
                                                .rounded(px(4.))
                                                .bg(pal.up_fill)
                                                .text_color(pal.up)
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(msg),
                                        )
                                    })
                                    .when(is_refreshing, |r| {
                                        r.child(
                                            div()
                                                .text_color(pal.text_3)
                                                .child("同步中…"),
                                        )
                                    })
                                    .when_some(vm.view.selected_realtime_conn.as_ref(), |r, sel| {
                                        let ep_text = connection_summary(sel);
                                        let open_app = sel.app_id.map(|aid| (aid, sel.process));
                                        let cb_detail = handlers.on_open_row_detail.clone();
                                        r.when_some(open_app, |row_actions, (aid, proc_key)| {
                                            row_actions.child(
                                                Button::new("conn-open-selected-app")
                                                    .xsmall()
                                                    .ghost()
                                                    .compact()
                                                    .label("查看应用详情")
                                                    .on_click(cx.listener(move |this, _, window, cx| {
                                                        cb_detail(this, aid, proc_key, window, cx);
                                                    })),
                                            )
                                        })
                                        .child(
                                            Button::new("conn-copy-selected-endpoint")
                                                .xsmall()
                                                .ghost()
                                                .compact()
                                                .child(ui_icon(IconName::Copy, 12.0, pal.text_2))
                                                .label("复制选中连接")
                                                .tooltip(format!("复制：{ep_text}"))
                                                .on_click(move |_, _, cx| {
                                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                                        ep_text.clone(),
                                                    ));
                                                }),
                                        )
                                    }),
                            ),
                    )
                }),
        )
        .children(trace_panel_el)
}

fn adapter_class_short(class: Option<AdapterClass>) -> &'static str {
    match class {
        Some(AdapterClass::Physical) => "物理",
        Some(AdapterClass::Virtual) => "虚拟",
        Some(AdapterClass::Loopback) => "回环",
        Some(AdapterClass::Filter) => "过滤",
        Some(AdapterClass::Unknown) | None => "",
    }
}

fn trace_status_zh(status: TraceStatus) -> String {
    match status {
        TraceStatus::Matched => "核心已匹配".into(),
        TraceStatus::NoMatch => "核心快照中未找到匹配连接".into(),
        TraceStatus::Ambiguous => "核心中存在多条候选连接，无法唯一匹配".into(),
        TraceStatus::Unsupported => "当前连接暂不支持核心匹配".into(),
        TraceStatus::StaleSnapshot => "系统快照已过期，请刷新实时连接后重试".into(),
        TraceStatus::Cancelled => "已取消追溯".into(),
        TraceStatus::Unavailable(TraceUnavailable::ConnectionFailed) => {
            "无法连接本地代理控制接口".into()
        }
        TraceStatus::Unavailable(TraceUnavailable::Unauthorized) => {
            "控制器拒绝连接，请检查外部控制器密钥".into()
        }
        TraceStatus::Unavailable(TraceUnavailable::RedirectBlocked) => {
            "出于安全限制已阻止非回环重定向".into()
        }
        TraceStatus::Unavailable(TraceUnavailable::TimedOut) => "查询本地代理控制接口超时".into(),
        TraceStatus::Unavailable(TraceUnavailable::ResponseTooLarge) => "代理核心返回数据过大".into(),
        TraceStatus::Unavailable(TraceUnavailable::InvalidResponse) => "代理核心返回格式不兼容".into(),
        TraceStatus::Unavailable(TraceUnavailable::HttpStatus(code)) => {
            format!("代理控制接口返回 HTTP {code}")
        }
    }
}

pub fn format_network_path_evidence_chip(
    ev: &NetworkPathEvidence,
) -> (&'static str, &'static str, String) {
    let iface = ev
        .interface_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| ev.interface_index.map(|idx| format!("接口 #{idx}")))
        .unwrap_or_else(|| "未命名接口".to_string());

    match ev.source {
        NetworkPathSource::ObservedSourceInterface => {
            let cls = adapter_class_short(ev.adapter_class);
            let prof = ev.profile_name.as_deref().map(str::trim).unwrap_or("");
            let mut text = iface;
            if !cls.is_empty() {
                text.push_str(&format!(" ({cls})"));
            }
            if !prof.is_empty() {
                text.push_str(&format!(" · {prof}"));
            }
            (
                "来源网卡",
                "该连接实际源地址绑定的本机网卡接口归属。",
                text,
            )
        }
        NetworkPathSource::SystemRoute => {
            let detail = match ev.next_hop.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(nh) => format!("{iface} · 下一跳 {nh}"),
                None => format!("{iface} · 下一跳未报告"),
            };
            (
                "当前系统路由",
                "按需查询当前系统路由表，仅供参考，不代表最终出站代理链。",
                detail,
            )
        }
    }
}

fn connection_summary(row: &RealtimeConnectionRow) -> String {
    let local = format_endpoint(&row.local_addr, row.local_port);
    let pid = row
        .pid
        .map(|pid| pid.to_string())
        .unwrap_or_else(|| "—".into());
    match (row.remote_addr.as_deref(), row.remote_port) {
        (Some(addr), Some(port)) => {
            let remote = format_endpoint(addr, port);
            format!("{} (PID {pid}) | {local} -> {remote}", row.app_name)
        }
        _ => format!("{} (PID {pid}) | {local}", row.app_name),
    }
}

fn format_endpoint(addr: &str, port: u16) -> String {
    if addr.contains(':') && !addr.starts_with('[') {
        format!("[{addr}]:{port}")
    } else {
        format!("{addr}:{port}")
    }
}

#[allow(clippy::too_many_arguments)]
fn render_connection_route_trace_panel<V: 'static>(
    vm: &NetFacetViewModel,
    pal: Palette,
    addr_input: &Entity<InputState>,
    secret_input: &Entity<InputState>,
    cx: &mut Context<V>,
    on_retry: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    on_close: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    on_toggle_core_config: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    on_detect_core_config: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    on_pick_core_config_file: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    on_apply_core_config: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    on_clear_core_config: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
) -> AnyElement {
    let trace = &vm.view.conn_route_trace;
    let app_names = vm.data.app_names_map();
    let resolve_app = |aid: Option<Id>, pid: u32| -> String {
        aid.and_then(|id| app_names.get(&id).cloned())
            .unwrap_or_else(|| format!("PID {pid}"))
    };

    let endpoint_summary = trace.selected_row.as_ref().map(|r| {
        let local = format_endpoint(&r.local_addr, r.local_port);
        match (r.remote_addr.as_deref(), r.remote_port) {
            (Some(ra), Some(rp)) => format!("{} · {} → {}", r.app_name, local, format_endpoint(ra, rp)),
            _ => format!("{} · {}", r.app_name, local),
        }
    });

    let core_matched = trace
        .core_result
        .as_ref()
        .and_then(|res| res.evidence.as_ref())
        .is_some();

    let status_badge = trace.route.as_ref().map(|r| {
        let has_virtual_path = r
            .network_path
            .iter()
            .any(|ev| ev.adapter_class == Some(AdapterClass::Virtual));
        match r.status {
            ConnectionRouteStatus::ConfirmedLocalProxy => {
                status_pill("已确认本地代理", pal.proxy, pal.proxy_soft)
            }
            ConnectionRouteStatus::Ambiguous => status_pill("候选多对端", pal.up, pal.up_fill),
            ConnectionRouteStatus::Unverified => {
                if core_matched {
                    status_pill("核心已匹配", pal.proxy, pal.proxy_soft)
                } else if has_virtual_path {
                    status_pill("经虚拟网卡 · 代理待核对", pal.accent_text, pal.accent_soft)
                } else {
                    status_pill("未见本地代理", pal.text_2, pal.bg_subtle)
                }
            }
        }
    });

    let body: AnyElement = if trace.loading {
        div()
            .id("conn-trace-loading")
            .test_support()
            .text_size(text_rem(13.))
            .text_color(pal.text_3)
            .child("正在按需查询系统连接快照…")
            .into_any_element()
    } else if let Some(err) = trace.error.as_ref() {
        let retry_err = on_retry.clone();
        h_flex()
            .id("conn-trace-error")
            .test_support()
            .justify_between()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .rounded(px(7.))
            .bg(pal.err_soft)
            .border_1()
            .border_color(pal.err)
            .child(
                div()
                    .text_size(text_rem(13.))
                    .text_color(pal.text_1)
                    .child(err.clone()),
            )
            .child(
                action_btn_secondary("conn-trace-err-retry", "重试", pal).on_click(
                    cx.listener(move |this, _, window, cx| {
                        retry_err(this, window, cx);
                    }),
                ),
            )
            .into_any_element()
    } else if let Some(route) = trace.route.as_ref() {
        let hop_row = if let Some(hop) = route.local_proxy.as_ref() {
            let client_lbl = resolve_app(hop.client_app_id, hop.client_process.pid);
            let proxy_lbl = resolve_app(hop.proxy_app_id, hop.proxy_process.pid);
            h_flex()
                .id("conn-trace-hop")
                .test_support()
                .gap_2()
                .items_center()
                .flex_wrap()
                .child(
                    h_flex()
                        .px_2p5()
                        .py_1()
                        .rounded(px(6.))
                        .bg(pal.bg_subtle)
                        .border_1()
                        .border_color(pal.border)
                        .gap_1p5()
                        .items_center()
                        .child(
                            div()
                                .text_size(text_rem(12.))
                                .text_color(pal.text_3)
                                .child("来源应用"),
                        )
                        .child(
                            div()
                                .text_size(text_rem(13.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(pal.text_1)
                                .child(format!(
                                    "{client_lbl} (PID {}) · {}",
                                    hop.client_process.pid,
                                    format_endpoint(&hop.client.address, hop.client.port)
                                )),
                        ),
                )
                .child(div().text_size(text_rem(13.)).text_color(pal.proxy).child("→"))
                .child(
                    h_flex()
                        .px_2p5()
                        .py_1()
                        .rounded(px(6.))
                        .bg(pal.proxy_soft)
                        .border_1()
                        .border_color(pal.proxy)
                        .gap_1p5()
                        .items_center()
                        .child(
                            div()
                                .text_size(text_rem(12.))
                                .text_color(pal.proxy)
                                .child("本地代理"),
                        )
                        .child(
                            div()
                                .text_size(text_rem(13.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(pal.text_1)
                                .child(format!(
                                    "{proxy_lbl} (PID {}) · {}",
                                    hop.proxy_process.pid,
                                    format_endpoint(&hop.proxy.address, hop.proxy.port)
                                )),
                        ),
                )
                .into_any_element()
        } else {
            let has_virtual_path = route
                .network_path
                .iter()
                .any(|ev| ev.adapter_class == Some(AdapterClass::Virtual));
            let msg = match route.status {
                ConnectionRouteStatus::Ambiguous => {
                    "检测到多个候选本地对端，暂无法唯一确认本地代理跳。"
                }
                _ if has_virtual_path => "经由虚拟网卡路由，未匹配本地代理端口。",
                _ => "未匹配到本地代理端口。",
            };
            h_flex()
                .gap_1p5()
                .items_center()
                .child(div().text_size(text_rem(13.)).text_color(pal.text_2).child(msg))
                .when(route.status == ConnectionRouteStatus::Unverified, |row| {
                    row.child(help_tip(
                        "trace-tip-unverified",
                        "系统仅检查本地回环或代理端口对端；若流量经由虚拟网卡（TUN）或系统路由转发，单凭系统快照无法直接判定是否直连，可连接代理核心进一步核对。",
                        pal,
                    ))
                })
                .into_any_element()
        };

        let net_chips: Vec<AnyElement> = route
            .network_path
            .iter()
            .enumerate()
            .map(|(ix, ev)| {
                let (tag, tip, detail) = format_network_path_evidence_chip(ev);
                h_flex()
                    .id(("conn-trace-net", ix))
                    .test_support()
                    .aria_label(format!("{tag}:{detail}"))
                    .px_2p5()
                    .py_1()
                    .rounded(px(6.))
                    .bg(pal.bg_subtle)
                    .border_1()
                    .border_color(pal.border)
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .text_size(text_rem(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(pal.accent_text)
                            .child(tag),
                    )
                    .child(
                        div()
                            .text_size(text_rem(12.5))
                            .text_color(pal.text_1)
                            .child(detail),
                    )
                    .child(help_tip(
                        match ev.source {
                            NetworkPathSource::ObservedSourceInterface => "trace-tip-src-iface",
                            NetworkPathSource::SystemRoute => "trace-tip-sys-route",
                        },
                        tip,
                        pal,
                    ))
                    .into_any_element()
            })
            .collect();

        v_flex()
            .gap_2()
            .child(hop_row)
            .when(!net_chips.is_empty(), |el| {
                el.child(h_flex().gap_2().flex_wrap().items_center().children(net_chips))
            })
            .child({
                let core_body: AnyElement = if trace.core_loading {
                    div()
                        .text_size(text_rem(12.5))
                        .text_color(pal.text_3)
                        .child("正在查询本地代理控制接口…")
                        .into_any_element()
                } else if let Some(res) = trace.core_result.as_ref() {
                    if let Some(ev) = res.evidence.as_ref() {
                        let target_str = match (
                            ev.target.domain.as_deref().filter(|s| !s.is_empty()),
                            ev.target.ip,
                            ev.target.port,
                        ) {
                            (Some(d), _, Some(p)) => format!("{d}:{p}"),
                            (Some(d), _, None) => d.to_string(),
                            (None, Some(ip), Some(p)) => format_endpoint(&ip.to_string(), p),
                            (None, Some(ip), None) => ip.to_string(),
                            _ => "—".into(),
                        };
                        let rule_str = match (
                            ev.rule.as_deref().filter(|s| !s.is_empty()),
                            ev.rule_payload.as_deref().filter(|s| !s.is_empty()),
                        ) {
                            (Some(r), Some(p)) => format!("{r}({p})"),
                            (Some(r), None) => r.to_string(),
                            _ => "—".into(),
                        };
                        let chain_str = if ev.chains.is_empty() {
                            "—".into()
                        } else {
                            ev.chains.join(" → ")
                        };
                        h_flex()
                            .id("conn-trace-core-evidence")
                            .test_support()
                            .gap_3()
                            .flex_wrap()
                            .items_center()
                            .text_size(text_rem(12.5))
                            .child(
                                h_flex()
                                    .gap_1()
                                    .child(div().text_color(pal.text_3).child("目标"))
                                    .child(
                                        div()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(pal.text_1)
                                            .child(target_str),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .child(div().text_color(pal.text_3).child("规则"))
                                    .child(div().text_color(pal.accent_text).child(rule_str)),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .child(div().text_color(pal.text_3).child("代理链"))
                                    .child(div().text_color(pal.proxy).child(chain_str)),
                            )
                            .into_any_element()
                    } else {
                        div()
                            .text_size(text_rem(12.5))
                            .text_color(pal.text_2)
                            .child(trace_status_zh(res.status))
                            .into_any_element()
                    }
                } else if let Some(addr) = trace.core_configured_addr.as_deref() {
                    div()
                        .text_size(text_rem(12.5))
                        .text_color(pal.text_3)
                        .child(format!("已配置 {addr} · 点击「重试」补充核心报告"))
                        .into_any_element()
                } else {
                    div()
                        .text_size(text_rem(12.5))
                        .text_color(pal.text_3)
                        .child("仅系统观测")
                        .into_any_element()
                };

                let on_toggle_cfg = on_toggle_core_config.clone();
                let on_detect_cfg = on_detect_core_config.clone();
                let on_pick_cfg = on_pick_core_config_file.clone();
                let on_apply_cfg = on_apply_core_config.clone();
                let on_clear_cfg = on_clear_core_config.clone();
                v_flex()
                    .id("conn-trace-core-slot")
                    .test_support()
                    .pt_1p5()
                    .border_t_1()
                    .border_color(pal.border)
                    .gap_2()
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .flex_wrap()
                                    .child(
                                        div()
                                            .text_size(text_rem(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(pal.text_2)
                                            .child("核心报告"),
                                    )
                                    .child(core_body)
                                    .child(help_tip(
                                        "trace-tip-core",
                                        "系统可显示本地端点、网卡和当前路由。连接兼容 Clash API 的控制器后，可核对目标、规则与代理链。密钥仅在本次运行中使用。",
                                        pal,
                                    )),
                            )
                            .child(
                                action_btn_subtle(
                                    "conn-trace-core-cfg-btn",
                                    if trace.core_configured_addr.is_some() {
                                        "代理核心控制接口"
                                    } else {
                                        "连接代理核心"
                                    },
                                    pal,
                                )
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_toggle_cfg(this, window, cx);
                                })),
                            ),
                    )
                    .when(trace.core_config_open, |el| {
                        el.child(
                            v_flex()
                                .id("conn-trace-core-cfg-bar")
                                .test_support()
                                .gap_2()
                                .w_full()
                                .px_2p5()
                                .py_2()
                                .rounded(px(6.))
                                .bg(pal.bg_subtle)
                                .border_1()
                                .border_color(pal.border)
                                .child(h_flex().items_center().gap_2().flex_wrap()
                                    .child(action_btn_secondary(
                                        "conn-trace-core-detect",
                                        if trace.core_detecting { "检测中…" } else { "检测 FlClash" },
                                        pal,
                                    ).disabled(trace.core_detecting)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        on_detect_cfg(this, window, cx);
                                    })))
                                .child(
                                    action_btn_secondary(
                                        "conn-trace-core-config-file",
                                        "从配置文件读取…",
                                        pal,
                                    )
                                    .disabled(trace.core_detecting)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        on_pick_cfg(this, window, cx);
                                    })),
                                )
                                .child(help_tip("trace-config-help",
                                    "选择 Mihomo / Clash 的 YAML 或 sing-box 的 JSON 运行配置。手动填写外部控制器地址，例如 127.0.0.1:9090，不是代理端口 7890。也支持本机 HTTP 命名管道。", pal)))
                                .child(h_flex().items_end().flex_wrap().gap_2()
                                    .child(v_flex().gap_1().text_size(text_rem(12.)).text_color(pal.text_2)
                                        .child("外部控制器地址")
                                        .child(Input::new(addr_input).id("conn-trace-addr-input")
                                            .small().w(px(220.))))
                                    .child(v_flex().gap_1().text_size(text_rem(12.)).text_color(pal.text_2)
                                        .child("访问密钥")
                                        .child(Input::new(secret_input).id("conn-trace-secret-input")
                                            .small().w(px(160.))))
                                    .child(action_btn_primary("conn-trace-core-apply", "连接")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            on_apply_cfg(this, window, cx);
                                        })))
                                .when(trace.core_configured_addr.is_some(), |b| {
                                    b.child(
                                        action_btn_subtle("conn-trace-core-clear", "断开", pal)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                on_clear_cfg(this, window, cx);
                                            })),
                                    )
                                })
                                )
                                .when_some(trace.core_config_error.clone(), |b, err| {
                                    b.child(
                                        div()
                                            .text_size(text_rem(12.))
                                            .text_color(pal.err)
                                            .child(err),
                                    )
                                }),
                        )
                    })
            })
            .into_any_element()
    } else {
        div()
            .text_size(text_rem(13.))
            .text_color(pal.text_3)
            .child("点击「重试」按需追溯当前选中连接。")
            .into_any_element()
    };

    let copy_route_summary: Option<String> = endpoint_summary.as_ref().map(|ep| {
        let mut parts = vec![ep.clone()];
        if let Some(route) = trace.route.as_ref() {
            if let Some(hop) = route.local_proxy.as_ref() {
                let p_lbl = resolve_app(hop.proxy_app_id, hop.proxy_process.pid);
                parts.push(format!(
                    "本地代理: {} (PID {}) {}",
                    p_lbl,
                    hop.proxy_process.pid,
                    format_endpoint(&hop.proxy.address, hop.proxy.port)
                ));
            }
            for ev in &route.network_path {
                let (tag, _, detail) = format_network_path_evidence_chip(ev);
                parts.push(format!("{tag}: {detail}"));
            }
        }
        if let Some(ev) = trace.core_result.as_ref().and_then(|r| r.evidence.as_ref()) {
            if let Some(rule) = ev.rule.as_deref().filter(|s| !s.is_empty()) {
                let rule_full = match ev.rule_payload.as_deref().filter(|s| !s.is_empty()) {
                    Some(p) => format!("{rule}({p})"),
                    None => rule.to_string(),
                };
                parts.push(format!("规则: {rule_full}"));
            }
            if !ev.chains.is_empty() {
                parts.push(format!("代理链: {}", ev.chains.join(" -> ")));
            }
        }
        parts.join(" | ")
    });

    panel_card(pal)
        .id("conn-route-trace-panel")
        .test_support()
        .w_full()
        .px_3p5()
        .py_2p5()
        .gap_2()
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(text_rem(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.text_1)
                                .child("连接追溯"),
                        )
                        .children(status_badge.map(|b| div().flex_shrink_0().child(b)))
                        .when_some(endpoint_summary, |el, ep| {
                            el.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(text_rem(12.))
                                    .text_color(pal.text_2)
                                    .child(ep),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_1p5()
                        .items_center()
                        .when_some(copy_route_summary, |el, summary| {
                            el.child(
                                Button::new("conn-trace-copy-summary")
                                    .xsmall()
                                    .ghost()
                                    .compact()
                                    .child(ui_icon(IconName::Copy, 12.0, pal.text_2))
                                    .label("复制摘要")
                                    .tooltip("复制端点与路由追溯摘要（不含密钥）")
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            summary.clone(),
                                        ));
                                    }),
                            )
                        })
                        .child(
                            action_btn_secondary("conn-trace-retry", "重试", pal).on_click(
                                cx.listener(move |this, _, window, cx| {
                                    on_retry(this, window, cx);
                                }),
                            ),
                        )
                        .child(
                            action_btn_subtle("conn-trace-close", "关闭", pal).on_click(
                                cx.listener(move |this, _, window, cx| {
                                    on_close(this, window, cx);
                                }),
                            ),
                        ),
                ),
        )
        .child(body)
        .into_any_element()
}
