//! LAN Devices workspace wired to `devices.list`, `devices.scan`, `devices.update`,
//! `devices.remove`, `devices.merge`, `jobs.get`, and `jobs.cancel`.

use std::rc::Rc;

use gpui_kit::{
    Context, Entity, FontWeight, Hsla, TestSupportExt as _, Window,
    assets::IconName,
    component::{
        Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputState},
        popover::Popover,
        v_flex,
    },
    div, prelude::*, px,
};
use netfacet_protocol::{
    AdapterClass, DevicePresence, DeviceRow, Id, NetworkIdentity, SortField,
};
use netfacet_view_logic::pages_logic::{
    ScanAdapterResolution, filter_and_sort_devices, fmt_local_datetime,
    resolve_scan_adapter_candidates,
};

use crate::{
    brand::ui_icon,
    pipe_client::JobPurpose,
    state::{BackendMode, NetFacetViewModel},
    theme::{Palette, text_rem, ui_font},
    views::ui_kit::{
        NetworkChoice, action_btn_secondary, panel_card, help_tip, network_choice_list,
        notice_strip, page_title, popover_check_item, segmented_bar, select_trigger, status_pill,
    },
};

pub struct DevicesHandlers<V: 'static> {
    pub on_presence: Rc<dyn Fn(&mut V, Option<DevicePresence>, &mut Window, &mut Context<V>)>,
    pub on_network: Rc<dyn Fn(&mut V, Option<Id>, &mut Window, &mut Context<V>)>,
    pub on_select_scan_adapter: Rc<dyn Fn(&mut V, Id, &mut Window, &mut Context<V>)>,
    pub on_sort: Rc<dyn Fn(&mut V, SortField, &mut Window, &mut Context<V>)>,
    pub on_toggle_view_mode: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_start_scan: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>,
    pub on_cancel_scan: Rc<dyn Fn(&mut V, u64, &mut Window, &mut Context<V>)>,
    pub on_select_device: Rc<dyn Fn(&mut V, DeviceRow, bool, &mut Window, &mut Context<V>)>,
    pub on_toggle_watch: Rc<dyn Fn(&mut V, DeviceRow, &mut Window, &mut Context<V>)>,
    pub on_rename_device: Rc<dyn Fn(&mut V, DeviceRow, &mut Window, &mut Context<V>)>,
    pub on_merge_device: Rc<dyn Fn(&mut V, DeviceRow, &mut Window, &mut Context<V>)>,
    pub on_remove_device: Rc<dyn Fn(&mut V, DeviceRow, &mut Window, &mut Context<V>)>,
}

pub fn render_devices_page<V: 'static>(
    vm: &NetFacetViewModel,
    pal: Palette,
    search_input: &Entity<InputState>,
    scan_cidr_input: &Entity<InputState>,
    cx: &mut Context<V>,
    handlers: DevicesHandlers<V>,
) -> impl IntoElement {
    let is_live = vm.data.mode == BackendMode::LiveService;
    let is_connected = vm.data.connection.is_connected();

    let rows = filter_and_sort_devices(
        &vm.data.devices,
        vm.query.devices_presence,
        vm.query.devices_network_id,
        &vm.query.devices_search,
        vm.query.devices_sort_field,
        vm.query.devices_sort_desc,
    );

    let active_scan = vm.view.active_job_for(JobPurpose::DeviceScan).cloned();
    let scanning = active_scan.is_some() || vm.view.devices_scanning;

    let tz_offset_min = vm
        .data
        .history_timezone
        .as_ref()
        .and_then(|tz| tz.offset_minutes(vm.data.now_ms).ok())
        .unwrap_or(480);

    let cur_net_id = vm.query.devices_network_id;
    let physical_nets: Vec<_> = vm
        .data
        .networks
        .iter()
        .filter(|n| {
            matches!(
                n.identity,
                NetworkIdentity::Adapter {
                    class: AdapterClass::Physical,
                    ..
                } | NetworkIdentity::Profile { .. }
            )
        })
        .map(|row| NetworkChoice::new(row, cur_net_id == Some(row.id)))
        .collect();

    let selected_net_label = match cur_net_id {
        None => "全部网络".to_string(),
        Some(id) => physical_nets
            .iter()
            .find(|row| row.id == id)
            .map(|row| row.name.clone())
            .unwrap_or_else(|| format!("网络 #{id}")),
    };

    let entity_weak = cx.entity().downgrade();
    let on_net_cb = handlers.on_network.clone();
    let net_popover = Popover::new("dev-net-popover")
        .anchor(gpui_kit::Anchor::TopRight)
        .trigger(
            select_trigger(
                "dev-net-btn",
                format!("网络：{selected_net_label}"),
                cur_net_id.is_some(),
                pal,
            )
            .max_w(text_rem(220.))
            .tooltip(selected_net_label),
        )
        .content(move |_, window, cx| {
            let pop_weak = cx.entity().downgrade();
            let w_all = entity_weak.clone();
            let cb_all = on_net_cb.clone();
            let p_all = pop_weak.clone();
            v_flex()
                .font(ui_font(cx))
                .gap_1()
                .child(
                    popover_check_item("dev-net-all", "全部网络", cur_net_id.is_none(), false, None, pal)
                        .on_click(move |_, window, cx| {
                            let cb_i = cb_all.clone();
                            let _ = w_all.update(cx, |this, cx| cb_i(this, None, window, cx));
                            let _ = p_all.update(cx, |p, cx| p.dismiss(window, cx));
                        }),
                )
                .child(network_choice_list(
                    "dev-net",
                    &physical_nets,
                    pal,
                    window,
                    cx,
                    |id, button| {
                        let owner = entity_weak.clone();
                        let select = on_net_cb.clone();
                        let popup = pop_weak.clone();
                        button.on_click(move |_, window, cx| {
                            let _ = owner.update(cx, |this, cx| select(this, Some(id), window, cx));
                            let _ = popup.update(cx, |state, cx| state.dismiss(window, cx));
                        })
                    },
                ))
        });

    let on_scan = handlers.on_start_scan.clone();
    let on_view = handlers.on_toggle_view_mode.clone();

    let pres_btn = |id: &'static str, lbl: &'static str, p: Option<DevicePresence>| {
        let active = vm.query.devices_presence == p;
        let cb = handlers.on_presence.clone();
        Button::new(id)
            .small()
            .ghost()
            .label(lbl)
            .when(active, |b| b.primary())
            .on_click(cx.listener(move |this, _, window, cx| cb(this, p, window, cx)))
    };

    let sort_btn = |id: &'static str, lbl: &'static str, f: SortField| {
        let active = vm.query.devices_sort_field == f;
        let cb = handlers.on_sort.clone();
        Button::new(id)
            .small()
            .ghost()
            .label(lbl)
            .when(active, |b| b.primary())
            .on_click(cx.listener(move |this, _, window, cx| cb(this, f, window, cx)))
    };

    let scan_resolution =
        resolve_scan_adapter_candidates(&vm.data.networks, vm.query.devices_network_id);

    let status_notice: Option<(String, Hsla)> = if is_live && !is_connected {
        Some(("未连接到监控服务，无法获取局域网设备列表".into(), pal.up))
    } else if let Some(err) = vm.data.devices_error.clone() {
        Some((format!("局域网设备查询失败：{err}"), pal.err))
    } else if let Some(n) = vm.data.devices_truncated_rows {
        Some((format!("仅显示前 {n} 台设备，请缩小筛选"), pal.up))
    } else {
        None
    };

    let scan_adapter_bar = match &scan_resolution {
        ScanAdapterResolution::Single(cand) => {
            let lower = cand.name.to_ascii_lowercase();
            let is_wifi = lower.contains("wi-fi")
                || lower.contains("wifi")
                || lower.contains("wlan")
                || cand.name.contains("无线");
            h_flex()
                .id("dev-scan-adapter-info")
                .test_support()
                .gap_2()
                .items_center()
                .text_size(text_rem(13.5))
                .child(ui_icon(
                    if is_wifi {
                        IconName::Wifi
                    } else {
                        IconName::Network
                    },
                    15.0,
                    pal.text_3,
                ))
                .child(div().text_color(pal.text_2).child(format!(
                    "扫描网卡：{}",
                    cand.name
                )))
                .into_any_element()
        }
        ScanAdapterResolution::Multiple(cands) => {
            let selected_adapter = vm.query.devices_scan_adapter_id;
            h_flex()
                .id("dev-scan-adapter-picker")
                .test_support()
                .gap_1p5()
                .flex_wrap()
                .items_center()
                .text_size(text_rem(13.5))
                .child(div().text_color(pal.up).child("存在多个物理接口，请选择扫描网卡："))
                .children(cands.iter().map(|c| {
                    let cid = c.id;
                    let active = selected_adapter == Some(cid);
                    let cb = handlers.on_select_scan_adapter.clone();
                    Button::new(("dev-scan-adapter", cid as usize))
                        .small()
                        .ghost()
                        .label(c.name.clone())
                        .when(active, |b| b.primary())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cb(this, cid, window, cx);
                        }))
                }))
                .into_any_element()
        }
        ScanAdapterResolution::DisconnectedSelected(name) => div()
            .id("dev-scan-adapter-info")
            .test_support()
            .text_size(text_rem(13.5))
            .text_color(pal.up)
            .child(format!("所选网络「{name}」已断开，无法发起扫描"))
            .into_any_element(),
        ScanAdapterResolution::NoConnectedAdapterForProfile(profile_name) => div()
            .id("dev-scan-adapter-info")
            .test_support()
            .text_size(text_rem(13.5))
            .text_color(pal.up)
            .child(format!("网络配置文件「{profile_name}」当前未关联已连接的物理网卡"))
            .into_any_element(),
        ScanAdapterResolution::NoConnectedAdapter => div()
            .id("dev-scan-adapter-info")
            .test_support()
            .text_size(text_rem(13.5))
            .text_color(pal.text_3)
            .child("未检测到已连接的物理网络接口")
            .into_any_element(),
    };

    let row_count = rows.len();
    let card_mode = vm.query.devices_card_mode;
    let metrics = vm.prefs.metrics();

    v_flex()
        .size_full()
        .px(px(metrics.page_pad_x))
        .py(px(metrics.page_pad_y))
        .gap(px(metrics.section_gap))
        // header row
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .flex_wrap()
                .gap_3()
                .child(
                    h_flex()
                        .gap_2p5()
                        .items_center()
                        .flex_wrap()
                        .child(page_title("局域网设备", pal))
                        .child(help_tip(
                            "dev-help-tip",
                            "发现当前物理局域网内的在线设备与厂商信息。可指定 CIDR 网段扫描，或手动合并使用随机 MAC 的重复设备。",
                            pal,
                        ))
                        .child(
                            div()
                                .px_2p5()
                                .py(px(3.))
                                .rounded_full()
                                .bg(pal.bg_subtle)
                                .text_size(text_rem(13.))
                                .text_color(pal.text_2)
                                .child(format!("共 {row_count} 台")),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .flex_wrap()
                        .child(super::ui_kit::search_input(search_input, "dev-search").w(px(236.)))
                        .child(net_popover)
                        .child(
                            Input::new(scan_cidr_input)
                                .id("dev-scan-cidr-input")
                                .small()
                                .w(px(228.)),
                        )
                        .child(
                            action_btn_secondary(
                                "dev-view-toggle",
                                if card_mode { "卡片" } else { "列表" },
                                pal,
                            )
                            .icon(if card_mode { IconName::LayoutDashboard } else { IconName::List })
                            .tooltip(if card_mode { "切换到列表视图" } else { "切换到卡片视图" })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_view(this, window, cx);
                            })),
                        )
                        .child(
                            Button::new("dev-scan-btn")
                                .small()
                                .primary()
                                .disabled(scanning)
                                .label(if scanning { "扫描中…" } else { "扫描局域网" })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_scan(this, window, cx);
                                })),
                        ),
                ),
        )
        // Filter & Scan Adapter strip
        .child(
            panel_card(pal)
                .px_4()
                .py_2p5()
                .gap_2()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            segmented_bar(pal)
                                .child(pres_btn("dev-pres-all", "全部", None))
                                .child(pres_btn("dev-pres-seen", "在线", Some(DevicePresence::Seen)))
                                .child(pres_btn(
                                    "dev-pres-missing",
                                    "未发现",
                                    Some(DevicePresence::Missing),
                                ))
                                .child(pres_btn(
                                    "dev-pres-disc",
                                    "网络断开",
                                    Some(DevicePresence::NetworkDisconnected),
                                )),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .flex_wrap()
                                .child(div().text_size(text_rem(13.)).text_color(pal.text_3).child("排序"))
                                .child(
                                    segmented_bar(pal)
                                        .child(sort_btn("dev-sort-state", "状态", SortField::State))
                                        .child(sort_btn("dev-sort-name", "名称", SortField::Name))
                                        .child(sort_btn(
                                            "dev-sort-seen",
                                            "最近发现",
                                            SortField::LastSeen,
                                        )),
                                ),
                        ),
                )
                .child(
                    h_flex()
                        .pt_1p5()
                        .border_t_1()
                        .border_color(pal.border)
                        .justify_between()
                        .items_center()
                        .flex_wrap()
                        .gap_2()
                        .child(scan_adapter_bar)
                        .when_some(vm.view.devices_scan_cidr_error.clone(), |el, err| {
                            el.child(
                                div()
                                    .id("dev-scan-cidr-error")
                                    .test_support()
                                    .text_size(text_rem(13.5))
                                    .text_color(pal.err)
                                    .child(err),
                            )
                        }),
                ),
        )
        // Real scan job progress banner
        .when_some(active_scan, |el, job| {
            let job_id = job.job_id;
            let cancelling = job.cancelling;
            let cb_cancel = handlers.on_cancel_scan.clone();
            let prog = if cancelling {
                "正在取消局域网扫描…".to_string()
            } else {
                match job.status.total_units {
                    Some(tot) if tot > 0 => format!(
                        "正在扫描局域网设备：{} / {}（{:.0}%）",
                        job.status.completed_units,
                        tot,
                        (job.status.completed_units as f64 / tot as f64 * 100.0).min(100.0)
                    ),
                    _ => format!(
                        "正在扫描局域网设备：已完成 {} 项…",
                        job.status.completed_units
                    ),
                }
            };
            el.child(
                h_flex()
                    .id("dev-scan-progress")
                    .test_support()
                    .px_4()
                    .py_2p5()
                    .rounded(px(10.))
                    .bg(pal.accent_soft)
                    .border_1()
                    .border_color(pal.accent)
                    .justify_between()
                    .items_center()
                    .gap_3()
                    .child(div().text_size(text_rem(14.)).text_color(pal.accent_text).child(prog))
                    .child(
                        Button::new("dev-scan-cancel")
                            .small()
                            .ghost()
                            .disabled(cancelling)
                            .label(if cancelling { "正在取消…" } else { "取消扫描" })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cb_cancel(this, job_id, window, cx);
                            })),
                    ),
            )
        })
        .when_some(status_notice, |el, (msg, col)| {
            el.child(
                notice_strip(msg, col, pal)
                    .id("dev-status-notice")
                    .test_support(),
            )
        })
        // Device list / card workspace
        .child({
            let no_devices_at_all = vm.data.devices.is_empty();
            let empty_title = if vm.data.devices_loading {
                "正在加载局域网设备列表…"
            } else if no_devices_at_all {
                "尚未发现局域网设备"
            } else {
                "当前筛选条件下无匹配设备"
            };
            let empty_sub = if no_devices_at_all {
                "点击右上角「扫描局域网」开始发现同网段设备"
            } else {
                "可切换在线状态、网络筛选或清空搜索关键词"
            };
            if card_mode {
                div()
                    .id("dev-list-wrap")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .restrict_scroll_to_axis()
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_3()
                            .items_stretch()
                            .when(rows.is_empty(), |el| {
                                el.w_full().child(
                                    panel_card(pal)
                                        .w_full()
                                        .min_h(px(240.))
                                        .py_12()
                                        .items_center()
                                        .justify_center()
                                        .gap_2()
                                        .child(ui_icon(IconName::Monitor, 28.0, pal.text_3))
                                        .child(
                                            div()
                                                .text_size(text_rem(14.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(pal.text_2)
                                                .child(empty_title),
                                        )
                                        .when(!vm.data.devices_loading, |e| {
                                            e.child(
                                                div()
                                                    .text_size(text_rem(13.))
                                                    .text_color(pal.text_3)
                                                    .child(empty_sub),
                                            )
                                        }),
                                )
                            })
                            .children(rows.into_iter().map(|d| {
                                render_device_card(d, tz_offset_min, pal, &handlers, cx)
                            })),
                    )
                    .into_any_element()
            } else {
                panel_card(pal)
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(
                        v_flex()
                            .id("dev-list-wrap")
                            .test_support()
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .restrict_scroll_to_axis()
                            .when(rows.is_empty(), |el| {
                                el.child(
                                    v_flex()
                                        .flex_1()
                                        .py_12()
                                        .items_center()
                                        .justify_center()
                                        .gap_2()
                                        .child(ui_icon(IconName::Monitor, 28.0, pal.text_3))
                                        .child(
                                            div()
                                                .text_size(text_rem(14.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(pal.text_2)
                                                .child(empty_title),
                                        )
                                        .when(!vm.data.devices_loading, |e| {
                                            e.child(
                                                div()
                                                    .text_size(text_rem(13.))
                                                    .text_color(pal.text_3)
                                                    .child(empty_sub),
                                            )
                                        }),
                                )
                            })
                            .children(rows.into_iter().enumerate().map(|(ix, d)| {
                                let is_last = ix + 1 == row_count;
                                render_device_row(
                                    d,
                                    is_last,
                                    vm.prefs.metrics().table_row_h,
                                    tz_offset_min,
                                    pal,
                                    &handlers,
                                    cx,
                                )
                            })),
                    )
                    .into_any_element()
            }
        })
}

fn render_device_row<V: 'static>(
    d: DeviceRow,
    is_last: bool,
    row_h: f32,
    tz_offset_min: i32,
    pal: Palette,
    handlers: &DevicesHandlers<V>,
    cx: &Context<V>,
) -> gpui_kit::AnyElement {
    let id = d.id;
    let ip = d
        .addresses
        .first()
        .map(|a| a.ip.clone())
        .unwrap_or_else(|| "—".into());
    let mac = d
        .addresses
        .first()
        .map(|a| a.mac.clone())
        .unwrap_or_else(|| "—".into());
    let extra_macs = d.addresses.len().saturating_sub(1);
    let (st_lbl, st_col) = match d.presence {
        DevicePresence::Seen => ("在线", pal.ok),
        DevicePresence::Missing => ("未发现", pal.text_3),
        DevicePresence::NetworkDisconnected => ("网络断开", pal.text_3),
    };
    let last_seen = fmt_local_datetime(d.last_seen_ms, tz_offset_min);

    let d_sel = d.clone();
    let d_watch = d.clone();
    let d_ren = d.clone();
    let d_merge = d.clone();
    let d_rem = d.clone();
    let cb_sel = handlers.on_select_device.clone();
    let cb_watch = handlers.on_toggle_watch.clone();
    let cb_ren = handlers.on_rename_device.clone();
    let cb_merge = handlers.on_merge_device.clone();
    let cb_rem = handlers.on_remove_device.clone();

    h_flex()
        .id(("dev-row", id as usize))
        .test_support()
        .min_h(px(row_h + 16.0))
        .px_4()
        .py_2p5()
        .when(!is_last, |el| el.border_b_1().border_color(pal.border))
        .hover(|s| s.bg(pal.bg_hover))
        .justify_between()
        .items_center()
        .flex_wrap()
        .gap_3()
        .cursor_pointer()
        .on_click(cx.listener(move |this, ev: &gpui_kit::ClickEvent, window, cx| {
            cb_sel(this, d_sel.clone(), ev.click_count() >= 2, window, cx);
        }))
        .child(
            v_flex()
                .w(px(220.))
                .min_w_0()
                .gap_0p5()
                .child(
                    h_flex()
                        .min_w_0()
                        .gap_1p5()
                        .items_center()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(text_rem(14.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(pal.text_1)
                                .child(d.label.clone()),
                        )
                        .when(d.watched, |el| {
                            el.child(
                                h_flex()
                                    .flex_shrink_0()
                                    .gap_0p5()
                                    .items_center()
                                    .px_1p5()
                                    .py(px(1.))
                                    .rounded(px(4.))
                                    .bg(Hsla {
                                        a: 0.14,
                                        ..pal.up
                                    })
                                    .text_size(text_rem(12.))
                                    .text_color(pal.up)
                                    .child(ui_icon(IconName::StarFill, 10.5, pal.up))
                                    .child("已关注"),
                            )
                        }),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(text_rem(13.))
                        .text_color(pal.text_3)
                        .child(d.vendor.clone().unwrap_or_else(|| "未知厂商".into())),
                ),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w(px(180.))
                .gap_0p5()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(text_rem(14.))
                        .text_color(pal.text_1)
                        .child(ip),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(text_rem(13.))
                        .text_color(pal.text_3)
                        .child(if extra_macs > 0 {
                            format!("{mac}（+{extra_macs} 个已合并地址）")
                        } else {
                            mac
                        }),
                ),
        )
        .child(
            div().w(px(88.)).flex_shrink_0().child(status_pill(
                st_lbl,
                st_col,
                Hsla {
                    a: 0.13,
                    ..st_col
                },
            )),
        )
        .child(
            div()
                .w(px(150.))
                .flex_shrink_0()
                .text_size(text_rem(13.))
                .text_color(pal.text_3)
                .child(last_seen),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .gap_1()
                .child(
                    Button::new(("dev-watch", id as usize))
                        .small()
                        .ghost()
                        .label(if d.watched { "取消关注" } else { "关注" })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cb_watch(this, d_watch.clone(), window, cx);
                        })),
                )
                .child(
                    Button::new(("dev-rename", id as usize))
                        .small()
                        .ghost()
                        .label("改名")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cb_ren(this, d_ren.clone(), window, cx);
                        })),
                )
                .child(
                    Button::new(("dev-merge", id as usize))
                        .small()
                        .ghost()
                        .label("合并")
                        .tooltip("手动合并随机 MAC 产生的重复设备记录")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cb_merge(this, d_merge.clone(), window, cx);
                        })),
                )
                .child(
                    Button::new(("dev-remove", id as usize))
                        .small()
                        .ghost()
                        .label("移除")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cb_rem(this, d_rem.clone(), window, cx);
                        })),
                ),
        )
        .into_any_element()
}

fn render_device_card<V: 'static>(
    d: DeviceRow,
    tz_offset_min: i32,
    pal: Palette,
    handlers: &DevicesHandlers<V>,
    cx: &Context<V>,
) -> gpui_kit::AnyElement {
    let id = d.id;
    let ip = d
        .addresses
        .first()
        .map(|a| a.ip.clone())
        .unwrap_or_else(|| "—".into());
    let mac = d
        .addresses
        .first()
        .map(|a| a.mac.clone())
        .unwrap_or_else(|| "—".into());
    let extra_macs = d.addresses.len().saturating_sub(1);
    let (st_lbl, st_col) = match d.presence {
        DevicePresence::Seen => ("在线", pal.ok),
        DevicePresence::Missing => ("未发现", pal.text_3),
        DevicePresence::NetworkDisconnected => ("网络断开", pal.text_3),
    };
    let last_seen = fmt_local_datetime(d.last_seen_ms, tz_offset_min);

    let d_sel = d.clone();
    let d_watch = d.clone();
    let d_ren = d.clone();
    let d_merge = d.clone();
    let d_rem = d.clone();
    let cb_sel = handlers.on_select_device.clone();
    let cb_watch = handlers.on_toggle_watch.clone();
    let cb_ren = handlers.on_rename_device.clone();
    let cb_merge = handlers.on_merge_device.clone();
    let cb_rem = handlers.on_remove_device.clone();

    panel_card(pal)
        .id(("dev-row", id as usize))
        .test_support()
        .w(px(340.))
        .p_4()
        .gap_2p5()
        .cursor_pointer()
        .on_click(cx.listener(move |this, ev: &gpui_kit::ClickEvent, window, cx| {
            cb_sel(this, d_sel.clone(), ev.click_count() >= 2, window, cx);
        }))
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1p5()
                        .items_center()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(text_rem(15.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.text_1)
                                .child(d.label.clone()),
                        )
                        .when(d.watched, |el| {
                            el.child(ui_icon(IconName::StarFill, 12.0, pal.up))
                        }),
                )
                .child(
                    div().flex_shrink_0().child(status_pill(
                        st_lbl,
                        st_col,
                        Hsla {
                            a: 0.13,
                            ..st_col
                        },
                    )),
                ),
        )
        .child(
            v_flex()
                .gap_1()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(text_rem(14.))
                        .text_color(pal.text_1)
                        .child(ip),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(text_rem(13.))
                        .text_color(pal.text_2)
                        .child(if extra_macs > 0 {
                            format!("{mac}（+{extra_macs}）")
                        } else {
                            mac
                        }),
                )
                .child(
                    h_flex()
                        .justify_between()
                        .gap_2()
                        .text_size(text_rem(13.))
                        .text_color(pal.text_3)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(d.vendor.clone().unwrap_or_else(|| "未知厂商".into())),
                        )
                        .child(div().flex_shrink_0().child(last_seen)),
                ),
        )
        .child(
            h_flex()
                .pt_2()
                .border_t_1()
                .border_color(pal.border)
                .gap_1()
                .flex_wrap()
                .child(
                    Button::new(("dev-watch", id as usize))
                        .small()
                        .ghost()
                        .label(if d.watched { "取消关注" } else { "关注" })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cb_watch(this, d_watch.clone(), window, cx);
                        })),
                )
                .child(
                    Button::new(("dev-rename", id as usize))
                        .small()
                        .ghost()
                        .label("改名")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cb_ren(this, d_ren.clone(), window, cx);
                        })),
                )
                .child(
                    Button::new(("dev-merge", id as usize))
                        .small()
                        .ghost()
                        .label("合并")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cb_merge(this, d_merge.clone(), window, cx);
                        })),
                )
                .child(
                    Button::new(("dev-remove", id as usize))
                        .small()
                        .ghost()
                        .label("移除")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cb_rem(this, d_rem.clone(), window, cx);
                        })),
                ),
        )
        .into_any_element()
}
