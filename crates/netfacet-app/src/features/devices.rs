//! LAN device discovery, device edits and page interactions.
use crate::NetFacetApp;
use crate::elevation::ElevatedAction;
use crate::pipe_client::{JobPurpose, PipeCommand};
use crate::state::{
    ActiveJobEntry, BackendMode, DateSelection, JobOwner, PeriodPreset, make_detail_source_ctx,
};
use crate::theme::Palette;
use crate::views::devices_page::{DevicesHandlers, render_devices_page};
use crate::views::dialogs::{
    open_confirm_dialog, open_device_merge_dialog, open_device_rename_dialog,
    open_uac_confirm_dialog,
};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, Window};
use netfacet_protocol::{
    ApiError, DevicePresence, DeviceRow, DeviceScan, DevicesQuery, ErrorCode, Id, JobKind,
    JobState, JobStatus, NetworkSelection, Outcome, Page, PageRequest, Reply, Request, Sort,
    SortField,
};
use netfacet_view_logic::detail_state::DetailTarget;
use netfacet_view_logic::pages_logic::{
    ScanAdapterResolution, resolve_scan_adapter_candidates, validate_scan_ipv4_cidr,
};
use std::rc::Rc;

use gpui_kit::{
    Entity, Subscription,
    component::input::{InputEvent, InputState},
};
impl NetFacetApp {
    pub(crate) fn bind_device_inputs(
        dev_search_input: &Entity<InputState>,
        dev_scan_cidr_input: &Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> [Subscription; 2] {
        let s_dev_search = cx.subscribe(dev_search_input, |this, input, ev, cx| {
            if matches!(ev, InputEvent::Change) {
                this.vm.query.devices_search = input.read(cx).value().to_string();
                cx.notify();
            }
        });

        let s_dev_cidr = cx.subscribe(dev_scan_cidr_input, |this, input, ev, cx| {
            if matches!(ev, InputEvent::Change) {
                this.vm.query.devices_scan_cidr = input.read(cx).value().to_string();
                this.vm.view.devices_scan_cidr_error = None;
                cx.notify();
            }
        });

        [s_dev_search, s_dev_cidr]
    }
}

impl NetFacetApp {
    pub fn submit_update_device(
        &mut self,
        id: Id,
        label: String,
        watched: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let req = Request::DevicesUpdate {
            id,
            label: label.clone(),
            watched,
        };
        self.send_or_uac(
            req,
            PipeCommand::UpdateDevice { id, label, watched },
            Some(window),
            cx,
        );
    }

    pub fn submit_remove_device(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        let req = Request::DevicesRemove { ids: vec![id] };
        self.send_or_uac(
            req,
            PipeCommand::RemoveDevices { ids: vec![id] },
            Some(window),
            cx,
        );
    }

    pub fn submit_merge_devices(
        &mut self,
        keep_id: Id,
        remove_ids: Vec<Id>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let req = Request::DevicesMerge {
            keep_id,
            remove_ids: remove_ids.clone(),
        };
        self.send_or_uac(
            req,
            PipeCommand::MergeDevices {
                keep_id,
                remove_ids,
            },
            Some(window),
            cx,
        );
    }

    fn resolve_scan_adapter_id(&self) -> Result<Id, String> {
        match resolve_scan_adapter_candidates(
            &self.vm.data.networks,
            self.vm.query.devices_network_id,
        ) {
            ScanAdapterResolution::Single(cand) => Ok(cand.id),
            ScanAdapterResolution::Multiple(cands) => {
                if let Some(sel_id) = self.vm.query.devices_scan_adapter_id {
                    if cands.iter().any(|c| c.id == sel_id) {
                        return Ok(sel_id);
                    }
                }
                Err("存在多个已连接的物理接口，请先在上方选择要扫描的网卡".into())
            }
            ScanAdapterResolution::DisconnectedSelected(name) => {
                Err(format!("所选网络「{name}」已断开，无法发起局域网扫描"))
            }
            ScanAdapterResolution::NoConnectedAdapterForProfile(profile_name) => Err(format!(
                "网络配置文件「{profile_name}」当前未关联已连接的物理网卡，无法发起局域网扫描"
            )),
            ScanAdapterResolution::NoConnectedAdapter => {
                Err("未检测到已连接的物理网络接口，无法发起局域网扫描".into())
            }
        }
    }

    pub fn submit_device_scan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.vm.query.devices_scan_cidr = self.dev_scan_cidr_input.read(cx).value().to_string();
        let adapter_id = match self.resolve_scan_adapter_id() {
            Ok(id) => id,
            Err(err) => {
                self.vm.view.status_toast = Some(err);
                cx.notify();
                return;
            }
        };
        let ipv4_cidr = match validate_scan_ipv4_cidr(&self.vm.query.devices_scan_cidr) {
            Ok(cidr) => {
                self.vm.view.devices_scan_cidr_error = None;
                cidr
            }
            Err(err) => {
                self.vm.view.devices_scan_cidr_error = Some(err.clone());
                self.vm.view.status_toast = Some(err);
                cx.notify();
                return;
            }
        };
        let scan = DeviceScan {
            adapter_id,
            ipv4_cidr,
        };
        if self.vm.data.mode == BackendMode::DemoMock {
            match self.vm.data.handle_mock(Request::DevicesScan(scan)) {
                Outcome::Ok(Reply::Job(job)) => {
                    self.vm.view.devices_scanning = true;
                    self.vm.view.active_jobs.insert(
                        job.job_id,
                        ActiveJobEntry {
                            job_id: job.job_id,
                            purpose: JobPurpose::DeviceScan,
                            owner: JobOwner::MainPipe,
                            cancelling: false,
                            status: JobStatus {
                                job_id: job.job_id,
                                kind: JobKind::DeviceScan,
                                state: JobState::Running,
                                completed_units: 35,
                                total_units: Some(100),
                                artifact_id: None,
                                error: None,
                            },
                            dest_path: None,
                        },
                    );
                    self.vm.view.status_toast = Some("正在扫描局域网设备…".into());
                }
                Outcome::Error(err) => {
                    if err.code == ErrorCode::RangeTooLarge {
                        self.vm.view.devices_scan_cidr_error = Some(err.message.clone());
                    }
                    self.vm.view.status_toast = Some(format!("启动扫描失败：{}", err.message));
                }
                _ => {}
            }
            cx.notify();
            return;
        }
        if !self.vm.data.connection.is_connected() {
            self.vm.view.status_toast = Some("未连接到 NetFacetService，无法发起局域网扫描".into());
            cx.notify();
            return;
        }
        if !self.vm.data.connection.can_manage_machine() {
            let pal = self.current_palette();
            let weak = cx.entity().downgrade();
            open_uac_confirm_dialog(
                weak,
                ElevatedAction::RunJob {
                    request: Request::DevicesScan(scan),
                },
                pal,
                window,
                cx,
            );
            return;
        }
        if let Some(pipe) = self.session.pipe() {
            self.vm.view.devices_scanning = true;
            pipe.send(PipeCommand::StartDeviceScan(scan));
        }
        cx.notify();
    }

    pub(crate) fn request_devices_if_live(&mut self) {
        if self.vm.data.mode != BackendMode::LiveService || !self.vm.data.connection.is_connected()
        {
            return;
        }
        self.vm.data.devices_query_seq = self.vm.data.devices_query_seq.wrapping_add(1).max(1);
        let seq = self.vm.data.devices_query_seq;
        self.vm.data.devices_loading = true;
        self.vm.data.devices_error = None;
        self.vm.data.devices_truncated_rows = None;
        let networks = match self.vm.query.devices_network_id {
            Some(id) => NetworkSelection::Selected {
                ids: vec![id],
                include_unknown: false,
            },
            None => NetworkSelection::AllEligible {},
        };
        if let Some(pipe) = self.session.pipe() {
            pipe.send(PipeCommand::FetchDevices {
                query_seq: seq,
                query: DevicesQuery {
                    networks,
                    presence: self.vm.query.devices_presence,
                    search: self.vm.query.devices_search.clone(),
                    sort: vec![Sort {
                        field: self.vm.query.devices_sort_field,
                        descending: self.vm.query.devices_sort_desc,
                    }],
                    page: PageRequest {
                        limit: 200,
                        cursor: None,
                    },
                },
            });
        }
    }

    pub(crate) fn apply_devices(
        &mut self,
        query_seq: u64,
        result: Result<Page<DeviceRow>, ApiError>,
    ) {
        if query_seq != self.vm.data.devices_query_seq {
            return;
        }
        self.vm.data.devices_loading = false;
        match result {
            Ok(page) => {
                self.vm.data.devices = page.rows;
                self.vm.data.devices_error = None;
            }
            Err(err) => {
                self.vm.data.devices.clear();
                self.vm.data.devices_error = Some(err.message);
            }
        }
    }

    pub(crate) fn render_devices(&self, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let handlers = DevicesHandlers {
            on_presence: Rc::new(|this: &mut Self, p: Option<DevicePresence>, _, cx| {
                this.vm.query.devices_presence = p;
                this.request_devices_if_live();
                cx.notify();
            }),
            on_network: Rc::new(|this: &mut Self, nid, _, cx| {
                this.vm.query.devices_network_id = nid;
                this.vm.query.devices_scan_adapter_id = None;
                this.vm.view.devices_scan_cidr_error = None;
                this.request_devices_if_live();
                cx.notify();
            }),
            on_select_scan_adapter: Rc::new(|this: &mut Self, adapter_id, _, cx| {
                this.vm.query.devices_scan_adapter_id = Some(adapter_id);
                this.vm.view.devices_scan_cidr_error = None;
                cx.notify();
            }),
            on_sort: Rc::new(|this: &mut Self, field, _, cx| {
                if this.vm.query.devices_sort_field == field {
                    this.vm.query.devices_sort_desc = !this.vm.query.devices_sort_desc;
                } else {
                    this.vm.query.devices_sort_field = field;
                    this.vm.query.devices_sort_desc = field != SortField::Name;
                }
                cx.notify();
            }),
            on_toggle_view_mode: Rc::new(|this: &mut Self, _, cx| {
                this.vm.query.devices_card_mode = !this.vm.query.devices_card_mode;
                cx.notify();
            }),
            on_start_scan: Rc::new(|this: &mut Self, window, cx| {
                this.submit_device_scan(window, cx);
            }),
            on_cancel_scan: Rc::new(|this: &mut Self, jid, window, cx| {
                this.submit_cancel_job(jid, window, cx);
            }),
            on_select_device: Rc::new(|this: &mut Self, dev: DeviceRow, explicit, _, cx| {
                let mac = dev
                    .addresses
                    .first()
                    .map(|a| a.mac.clone())
                    .unwrap_or_default();
                let target = DetailTarget::Device {
                    device_id: dev.id,
                    mac,
                };
                let ctx = make_detail_source_ctx(
                    DateSelection::Preset(PeriodPreset::Today),
                    this.vm.data.history_timezone.as_ref(),
                    this.vm.data.now_ms,
                    this.vm.data.mode == BackendMode::LiveService,
                    "局域网设备",
                );
                if explicit {
                    this.vm.view.detail.open_explicit(target, ctx);
                    this.sync_open_detail_hosts();
                } else {
                    this.vm.view.detail.on_list_select(
                        target,
                        ctx,
                        this.vm.prefs.open_detail_on_single_click,
                    );
                    if !this.vm.view.detail.locked {
                        this.sync_open_detail_hosts();
                    }
                }
                cx.notify();
            }),
            on_toggle_watch: Rc::new(|this: &mut Self, dev: DeviceRow, window, cx| {
                this.submit_update_device(dev.id, dev.label, !dev.watched, window, cx);
            }),
            on_rename_device: Rc::new(|this: &mut Self, dev: DeviceRow, window, cx| {
                let pal = this.current_palette();
                let weak = cx.entity().downgrade();
                open_device_rename_dialog(weak, dev, pal, window, cx);
            }),
            on_merge_device: Rc::new(|this: &mut Self, dev: DeviceRow, window, cx| {
                let pal = this.current_palette();
                let weak = cx.entity().downgrade();
                let all = this.vm.data.devices.clone();
                open_device_merge_dialog(weak, dev, all, pal, window, cx);
            }),
            on_remove_device: Rc::new(|this: &mut Self, dev: DeviceRow, window, cx| {
                let pal = this.current_palette();
                let weak = cx.entity().downgrade();
                let id = dev.id;
                open_confirm_dialog(
                    "确认删除设备记录",
                    format!(
                        "即将移除局域网设备记录「{}」。若设备重新上线，下次扫描会重新发现。",
                        dev.label
                    ),
                    "确认删除",
                    pal,
                    window,
                    cx,
                    move |win, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.submit_remove_device(id, win, cx);
                        });
                    },
                );
            }),
        };
        render_devices_page(
            &self.vm,
            pal,
            &self.dev_search_input,
            &self.dev_scan_cidr_input,
            cx,
            handlers,
        )
        .into_any_element()
    }
}
