//! Exhaustive protocol dispatch. OS work runs outside the persistence thread.
use crate::framing::error;
use netfacet_protocol::*;

#[cfg(windows)]
pub(crate) fn firewall_mutation_result(
    results: &[crate::firewall::FirewallResult],
) -> Result<(), ApiError> {
    if let Some(detail) = results.iter().find_map(|r| r.error.as_deref()) {
        return Err(error(
            ErrorCode::OsError,
            &format!("Database firewall intent saved; OS operation failed: {detail}"),
        ));
    }
    Ok(())
}
pub fn requires_admin(request: &Request) -> bool {
    match request {
        Request::Hello { .. }
        | Request::Cancel { .. }
        | Request::PaginationRelease { .. }
        | Request::NetworksList { .. }
        | Request::LiveSubscribe(_)
        | Request::LiveUnsubscribe { .. }
        | Request::AppsList(_)
        | Request::HistoryQuery(_)
        | Request::HistoryExport { .. }
        | Request::ConnectionsLive(_)
        | Request::ConnectionRoute { .. }
        | Request::HostsHistory(_)
        | Request::PortsLocal(_)
        | Request::RulesList
        | Request::RulesPreview { .. }
        | Request::FirewallList { .. }
        | Request::DevicesList(_)
        | Request::NotificationsList(_)
        | Request::NotificationsMarkRead { .. }
        | Request::NotificationsDismiss { .. }
        | Request::NotificationsWatch { .. }
        | Request::SettingsGet
        | Request::SrumStatus
        | Request::JobsGet { .. }
        | Request::JobsCancel { .. }
        | Request::DiagnosticsSnapshot
        | Request::DiagnosticsExport
        | Request::ArtifactsRead { .. }
        | Request::ArtifactsRelease { .. } => false,
        Request::RulesUpsert { .. }
        | Request::RulesDelete { .. }
        | Request::RulesPatchApps { .. }
        | Request::FirewallUpsert { .. }
        | Request::FirewallDelete { .. }
        | Request::FirewallSetEnabled { .. }
        | Request::FirewallSetManagement { .. }
        | Request::FirewallDisableAll { .. }
        | Request::FirewallDeleteAll { .. }
        | Request::DevicesScan(_)
        | Request::DevicesUpdate { .. }
        | Request::DevicesRemove { .. }
        | Request::DevicesMerge { .. }
        | Request::SettingsUpdate { .. }
        | Request::SettingsReset { .. }
        | Request::SettingsRetryStorage
        | Request::SrumImport
        | Request::StorageBackup
        | Request::StorageRestoreBegin { .. }
        | Request::StorageRestoreWrite { .. }
        | Request::StorageRestoreCommit { .. } => true,
    }
}
pub fn authorize(request: &Request, permissions: &Permissions) -> Result<(), ApiError> {
    if !permissions.read || requires_admin(request) && !permissions.manage_machine {
        Err(error(
            ErrorCode::PermissionDenied,
            "An elevated trusted client is required for this operation",
        ))
    } else {
        Ok(())
    }
}
#[cfg(windows)]
pub fn execute(
    shared: &std::sync::Arc<crate::runtime::Shared>,
    owner: u64,
    request: Request,
    permissions: &Permissions,
    control: crate::storage::RequestControl,
) -> Result<Reply, ApiError> {
    use crate::{
        jobs::{DisconnectPolicy, JobKey},
        storage::Command,
    };
    use std::{
        sync::{Arc, atomic::Ordering, mpsc},
        time::Duration,
    };
    authorize(&request, permissions)?;
    validate_boundary(&request)?;
    control.check()?;
    if shared.maintenance.load(Ordering::Acquire)
        && !matches!(
            request,
            Request::Hello { .. }
                | Request::JobsGet { .. }
                | Request::JobsCancel { .. }
                | Request::ArtifactsRead { .. }
                | Request::ArtifactsRelease { .. }
                | Request::DiagnosticsSnapshot
        )
    {
        return Err(error(ErrorCode::Busy, "Database restore is in progress"));
    }
    let epoch = control.epoch.clone().unwrap_or_else(|| shared.epoch());
    let _gate = shared.database_gate.read().unwrap();
    shared.check_epoch(&epoch)?;
    match request {
        Request::Hello { .. } => Ok(Reply::Hello(Hello {
            protocol_version: PROTOCOL_VERSION,
            service_version: env!("CARGO_PKG_VERSION").into(),
            service_epoch: shared.epoch(),
            now_ms: crate::win::now_ms(),
            history_time_zone: shared.settings.read().unwrap().history_time_zone.clone(),
            permissions: permissions.clone(),
            max_frame_bytes: MAX_FRAME_BYTES,
            components: shared.components(),
        })),
        Request::Cancel { .. }
        | Request::LiveSubscribe(_)
        | Request::LiveUnsubscribe { .. }
        | Request::NotificationsWatch { .. } => Err(error(
            ErrorCode::Internal,
            "Connection-owned operation was routed to dispatch",
        )),
        Request::NetworksList { page } => shared.networks_page(owner, page).map(Reply::Networks),
        Request::PaginationRelease { target } => {
            match target {
                PaginationTarget::Memory { snapshot_id } => {
                    shared.release_page(owner, &snapshot_id)?;
                }
                PaginationTarget::History { query_id } => {
                    shared.storage.release_history_page(owner, query_id)?;
                }
            }
            Ok(Reply::Ack)
        }
        Request::AppsList(query) => shared.apps_page(owner, query, control).map(Reply::Apps),
        Request::HistoryQuery(query) => {
            shared.validate_networks(&query.traffic)?;
            shared.storage.request_control(
                owner,
                Request::HistoryQuery(query),
                shared.uptime(),
                control,
            )
        }
        Request::HistoryExport { query_id, columns } => {
            let storage = shared.storage.clone();
            let artifacts = shared.artifacts()?.clone();
            let lease = storage.reserve_history_export(owner, query_id)?;
            let deadline = lease.deadline;
            let job_shared = Arc::clone(shared);
            control.commit()?;
            let accepted = shared.jobs.lock().unwrap().submit_bound(
                owner,
                permissions.manage_machine,
                JobKind::HistoryExport,
                None,
                DisconnectPolicy::Cancel,
                Some(epoch.clone()),
                Some(deadline),
                move |context| {
                    let _gate = job_shared.enter_job(&epoch, &context)?;
                    storage
                        .export_history(owner, lease, columns, artifacts, context)
                        .map(Some)
                },
            )?;
            Ok(Reply::Job(accepted))
        }
        Request::ConnectionsLive(query) => {
            let mut fingerprint = query.clone();
            fingerprint.page.cursor = None;
            shared
                .paged(
                    owner,
                    query.page.clone(),
                    serde_json::to_string(&fingerprint).unwrap(),
                    || {
                        let tracker = shared
                            .data
                            .read()
                            .unwrap()
                            .connection_snapshot
                            .clone()
                            .ok_or_else(|| {
                                error(
                                    ErrorCode::Busy,
                                    "Initial connection snapshot is being collected",
                                )
                            })?;
                        if crate::win::now_ms() - tracker.as_of_ms() > 2500 {
                            return Err(error(
                                ErrorCode::SourceUnavailable,
                                "No complete current endpoint snapshot",
                            ));
                        }
                        tracker.connection_rows(&query, crate::win::now_ms())
                    },
                )
                .map(Reply::Connections)
        }
        Request::ConnectionRoute {
            connection_id,
            service_epoch,
        } => {
            if service_epoch != epoch {
                return Err(error(
                    ErrorCode::QueryExpired,
                    "Connection service epoch changed",
                ));
            }
            let snapshot = shared
                .data
                .read()
                .unwrap()
                .connection_snapshot
                .clone()
                .ok_or_else(|| {
                    error(
                        ErrorCode::SourceUnavailable,
                        "No complete current endpoint snapshot",
                    )
                })?;
            // The lookup uses immutable evidence. Never hold the database or
            // sampler locks while consulting the current OS routing table.
            drop(_gate);
            let mut lookup =
                snapshot.route(connection_id, crate::win::now_ms(), &control, |a, b| {
                    let rules = shared.rules.read().unwrap();
                    (
                        a.map(|id| rules.flags(id)).unwrap_or_default(),
                        b.map(|id| rules.flags(id)).unwrap_or_default(),
                    )
                })?;
            let current = crate::interfaces::best_route(
                lookup.destination,
                lookup.destination_scope,
                &control,
            )?;
            {
                let data = shared.data.read().unwrap();
                for path in &mut lookup.route.network_path {
                    if let Some(adapter) = data
                        .adapters
                        .iter()
                        .find(|a| Some(a.network.id) == path.adapter_id)
                    {
                        adapter.enrich_path(path);
                    }
                    if path.profile_name.is_none() {
                        path.profile_name = path
                            .profile_id
                            .and_then(|id| data.networks.get(&id))
                            .map(|profile| profile.name.clone());
                    }
                }
                if let Some((luid, mut path)) = current {
                    if let Some(adapter) = data
                        .adapters
                        .iter()
                        .find(|a| a.luid == luid && Some(a.index) == path.interface_index)
                    {
                        adapter.enrich_path(&mut path);
                    }
                    lookup.route.network_path.push(path);
                }
            }
            control.check()?;
            if shared.epoch() != service_epoch {
                return Err(error(
                    ErrorCode::QueryExpired,
                    "Connection service epoch changed",
                ));
            }
            let rules = shared.rules.read().unwrap();
            if lookup
                .selected_app_id
                .is_some_and(|id| rules.flags(id).disable_app_capture)
            {
                return Err(error(
                    ErrorCode::QueryExpired,
                    "Connection is no longer current",
                ));
            }
            if let Some(hop) = &lookup.route.local_proxy {
                let client = hop
                    .client_app_id
                    .map(|id| rules.flags(id))
                    .unwrap_or_default();
                let proxy = hop
                    .proxy_app_id
                    .map(|id| rules.flags(id))
                    .unwrap_or_default();
                if client.disable_app_capture
                    || proxy.disable_app_capture
                    || client.is_proxy_core
                    || !proxy.is_proxy_core
                {
                    lookup.route.status = ConnectionRouteStatus::Unverified;
                    lookup.route.local_proxy = None;
                }
            }
            Ok(Reply::ConnectionRoute(lookup.route))
        }
        Request::PortsLocal(query) => {
            let mut fingerprint = query.clone();
            fingerprint.page.cursor = None;
            shared
                .paged(
                    owner,
                    query.page.clone(),
                    serde_json::to_string(&fingerprint).unwrap(),
                    || {
                        let tracker = shared
                            .data
                            .read()
                            .unwrap()
                            .connection_snapshot
                            .clone()
                            .ok_or_else(|| {
                                error(
                                    ErrorCode::Busy,
                                    "Initial connection snapshot is being collected",
                                )
                            })?;
                        if crate::win::now_ms() - tracker.as_of_ms() > 2500 {
                            return Err(error(
                                ErrorCode::SourceUnavailable,
                                "No complete current endpoint snapshot",
                            ));
                        }
                        tracker.port_rows(&query)
                    },
                )
                .map(Reply::Ports)
        }
        Request::HostsHistory(query) => {
            shared.validate_networks(&query.traffic)?;
            let mut fingerprint = query.clone();
            fingerprint.page.cursor = None;
            shared
                .paged(
                    owner,
                    query.page.clone(),
                    serde_json::to_string(&fingerprint).unwrap(),
                    || {
                        shared.storage.read(control, move |s| {
                            s.hosts_query_rows(&query).map_err(|e| e.api_error())
                        })
                    },
                )
                .map(Reply::Hosts)
        }
        Request::RulesList => {
            if shared.storage.status.lock().unwrap().failed.is_some() {
                return Err(error(ErrorCode::StorageUnavailable, "Storage unavailable"));
            }
            Ok(Reply::Rules(shared.rules.read().unwrap().snapshot()))
        }
        Request::RulesPreview { .. }
        | Request::RulesUpsert { .. }
        | Request::RulesDelete { .. }
        | Request::RulesPatchApps { .. } => {
            let mutation = requires_admin(&request);
            let result =
                shared
                    .storage
                    .request_control(owner, request, shared.uptime(), control)?;
            if mutation {
                shared.update_rules(&epoch)?;
            }
            Ok(result)
        }
        Request::SettingsGet
        | Request::SettingsRetryStorage
        | Request::SettingsUpdate { .. }
        | Request::SettingsReset { .. } => {
            if let Request::SettingsUpdate {
                section: SettingsSection::Limits(limits),
                ..
            } = &request
            {
                shared.validate_networks(&limits.traffic)?;
            }
            let result =
                shared
                    .storage
                    .request_control(owner, request, shared.uptime(), control)?;
            if let Reply::Settings(snapshot) = &result {
                shared.publish_settings(&epoch, snapshot.clone());
            }
            Ok(result)
        }
        Request::FirewallList { .. }
        | Request::FirewallUpsert { .. }
        | Request::FirewallDelete { .. }
        | Request::FirewallSetEnabled { .. }
        | Request::FirewallSetManagement { .. }
        | Request::FirewallDisableAll { .. }
        | Request::FirewallDeleteAll { .. } => {
            let _operation = shared.firewall_operation(&_gate);
            control.check()?;
            let page = if let Request::FirewallList { page } = &request {
                Some(page.clone())
            } else {
                None
            };
            if let Some(page) = &page {
                if page.cursor.is_some() {
                    let ((revision, management_enabled), page): (
                        (Revision, bool),
                        Page<FirewallRow>,
                    ) = shared.paged_metadata(
                        owner,
                        page.clone(),
                        format!("firewall:{}", page.limit),
                        || Err(error(ErrorCode::QueryExpired, "Firewall snapshot expired")),
                    )?;
                    return Ok(Reply::Firewall(FirewallSnapshot {
                        revision,
                        management_enabled,
                        page,
                    }));
                }
            }
            let (reply, rx) = mpsc::sync_channel(1);
            let pending_only = matches!(
                request,
                Request::FirewallSetManagement { enabled: true, .. }
            );
            shared
                .storage
                .commands
                .try_send(Command::FirewallPrepare {
                    request,
                    control: control.clone(),
                    reply,
                })
                .map_err(|_| error(ErrorCode::Busy, "Firewall intent queue full"))?;
            let (mutation, intents, apply) = rx
                .recv_timeout(Duration::from_secs(10))
                .map_err(|_| error(ErrorCode::Busy, "Firewall preparation deadline"))??;
            control.check()?;
            let revision = mutation.as_ref().map(|m| m.revision);
            let results = crate::runtime::firewall_observe_apply(
                shared, intents, apply && mutation.is_some(), pending_only,
            ).map_err(|mut e| {
                if mutation.is_some() {
                    e.code = ErrorCode::OsError;
                    e.message = format!("Database firewall intent saved; OS operation failed or outcome unknown: {}", e.message);
                }
                e
            })?;
            control.check()?;
            let (reply, rx) = mpsc::sync_channel(1);
            shared
                .storage
                .commands
                .try_send(Command::FirewallResults {
                    results: results.clone(),
                    reply,
                })
                .map_err(|_| error(ErrorCode::Busy, "Firewall result queue full"))?;
            rx.recv_timeout(Duration::from_secs(10))
                .map_err(|_| error(ErrorCode::Busy, "Firewall persistence deadline"))??;
            shared.component(
                "firewall",
                if results.iter().any(|r| r.error.is_some()) {
                    ComponentState::Failed
                } else {
                    ComponentState::Running
                },
                results.iter().find_map(|r| r.error.clone()),
            );
            if let Some(page) = page {
                let (rev, management) = shared.storage.read(Default::default(), |s| {
                    let raw: String = s
                        .connection()
                        .query_row(
                            "SELECT value_json FROM settings WHERE domain='_meta'",
                            [],
                            |r| r.get(0),
                        )
                        .map_err(|e| netfacet_core::CoreError::Storage(e).api_error())?;
                    let value: serde_json::Value = serde_json::from_str(&raw).map_err(|_| {
                        error(ErrorCode::StorageUnavailable, "Invalid firewall metadata")
                    })?;
                    Ok((
                        value["firewall_revision"].as_u64().unwrap_or(0),
                        value["management_enabled"].as_bool().unwrap_or(false),
                    ))
                })?;
                let ((revision, management_enabled), page) = shared.paged_metadata(
                    owner,
                    page.clone(),
                    format!("firewall:{}", page.limit),
                    || {
                        Ok((
                            (rev, management),
                            results.into_iter().map(|r| r.row()).collect::<Vec<_>>(),
                        ))
                    },
                )?;
                Ok(Reply::Firewall(FirewallSnapshot {
                    revision,
                    management_enabled,
                    page,
                }))
            } else {
                firewall_mutation_result(&results)?;
                Ok(Reply::Mutation(mutation.unwrap_or(Mutation {
                    revision: revision.unwrap_or(0),
                    affected_ids: vec![],
                })))
            }
        }
        Request::DevicesList(query) => {
            let mut key = query.clone();
            key.page.cursor = None;
            let missing_after = i64::from(
                shared
                    .settings
                    .read()
                    .unwrap()
                    .discovery
                    .missing_after_minutes,
            ) * 60_000;
            shared
                .paged(
                    owner,
                    query.page.clone(),
                    format!("devices:{}", serde_json::to_string(&key).unwrap()),
                    || {
                        shared.storage.read(control, move |s| {
                            let _snapshot = s
                                .connection()
                                .unchecked_transaction()
                                .map_err(|e| netfacet_core::CoreError::Storage(e).api_error())?;
                            let count: i64 = s
                                .connection()
                                .query_row("SELECT COUNT(*) FROM devices", [], |r| r.get(0))
                                .map_err(|e| netfacet_core::CoreError::Storage(e).api_error())?;
                            if count > 20_000 {
                                return Err(error(
                                    ErrorCode::RangeTooLarge,
                                    "Device query exceeds snapshot budget",
                                ));
                            }
                            let mut q = query;
                            q.page = PageRequest {
                                limit: 500,
                                cursor: None,
                            };
                            let mut rows = Vec::new();
                            loop {
                                let page = s
                                    .devices_list(&q, crate::win::now_ms(), missing_after)
                                    .map_err(|e| e.api_error())?;
                                rows.extend(page.rows);
                                match page.next_cursor {
                                    Some(cursor) => q.page.cursor = Some(cursor),
                                    None => break,
                                }
                            }
                            Ok(rows)
                        })
                    },
                )
                .map(Reply::Devices)
        }
        Request::NotificationsList(query) => {
            let mut key = query.clone();
            key.page.cursor = None;
            let (unread_count,page)=shared.paged_metadata(owner,query.page.clone(),format!("notifications:{}",serde_json::to_string(&key).unwrap()),||shared.storage.read(control,move|s|{
                let _snapshot=s.connection().unchecked_transaction().map_err(|e|netfacet_core::CoreError::Storage(e).api_error())?;
                let sql=|e|netfacet_core::CoreError::Storage(e).api_error();
                let unread_count=s.connection().query_row("SELECT COUNT(*) FROM notifications WHERE dismissed_ms IS NULL AND read_ms IS NULL",[],|r|r.get::<_,i64>(0)).map_err(sql)?;
                let mut statement=s.connection().prepare("SELECT id,kind,level,payload_json,first_ms,last_ms,occurrences,read_ms,length(CAST(payload_json AS BLOB)) FROM notifications WHERE dismissed_ms IS NULL ORDER BY last_ms DESC,id DESC").map_err(sql)?;
                let mut cursor=statement.query([]).map_err(sql)?;let mut rows=Vec::new();let mut bytes=0usize;
                while let Some(r)=cursor.next().map_err(sql)?{
                    let size:i64=r.get(8).map_err(sql)?;bytes=bytes.saturating_add(size.max(0) as usize+512);
                    if bytes>16*1024*1024||rows.len()>=20_000{return Err(error(ErrorCode::RangeTooLarge,"Notification query exceeds snapshot budget"));}
                    let parse=|value:String|serde_json::from_value(serde_json::Value::String(value));
                    let kind:NotificationKind=parse(r.get(1).map_err(sql)?).map_err(|_|error(ErrorCode::StorageUnavailable,"Invalid notification kind"))?;
                    let read=r.get::<_,Option<i64>>(7).map_err(sql)?.is_some();
                    if query.unread_only&&read||!query.kinds.is_empty()&&!query.kinds.contains(&kind){continue;}
                    rows.push(NotificationRow{id:r.get(0).map_err(sql)?,kind,level:serde_json::from_value(serde_json::Value::String(r.get(2).map_err(sql)?)).map_err(|_|error(ErrorCode::StorageUnavailable,"Invalid notification level"))?,payload:serde_json::from_str(&r.get::<_,String>(3).map_err(sql)?).map_err(|_|error(ErrorCode::StorageUnavailable,"Invalid notification payload"))?,first_ms:r.get(4).map_err(sql)?,last_ms:r.get(5).map_err(sql)?,occurrences:r.get::<_,i64>(6).map_err(sql)? as u64,read});
                }
                Ok((unread_count as u64,rows))
            }))?;
            Ok(Reply::Notifications(NotificationsSnapshot {
                unread_count,
                page,
            }))
        }
        Request::DevicesUpdate { .. }
        | Request::DevicesRemove { .. }
        | Request::DevicesMerge { .. }
        | Request::NotificationsMarkRead { .. }
        | Request::NotificationsDismiss { .. } => {
            shared
                .storage
                .request_control(owner, request, shared.uptime(), control)
        }
        Request::DevicesScan(query) => {
            let adapter = shared
                .data
                .read()
                .unwrap()
                .adapters
                .iter()
                .find(|a| a.network.id == query.adapter_id)
                .cloned()
                .ok_or_else(|| error(ErrorCode::NotFound, "Connected adapter not found"))?;
            let settings = shared.settings.read().unwrap().discovery.clone();
            if !settings.enabled {
                return Err(error(
                    ErrorCode::SourceUnavailable,
                    "Device discovery is disabled",
                ));
            }
            crate::devices::ipv4_targets(&adapter, query.ipv4_cidr.as_deref())?;
            let shared = Arc::clone(shared);
            let jobs = Arc::clone(&shared);
            control.commit()?;
            let accepted = jobs.jobs.lock().unwrap().submit_bound(
                owner,
                true,
                JobKind::DeviceScan,
                Some(JobKey::DeviceScan(query.adapter_id)),
                DisconnectPolicy::Cancel,
                Some(epoch.clone()),
                None,
                move |context| {
                    let _gate = shared.enter_job(&epoch, &context)?;
                    let settings = shared.settings.read().unwrap().discovery.clone();
                    if !settings.enabled {
                        return Err(error(
                            ErrorCode::SourceUnavailable,
                            "Device discovery is disabled",
                        ));
                    }
                    let adapter = shared
                        .data
                        .read()
                        .unwrap()
                        .adapters
                        .iter()
                        .find(|a| a.network.id == query.adapter_id && a.network.connected)
                        .cloned()
                        .ok_or_else(|| error(ErrorCode::NotFound, "Connected adapter not found"))?;
                    let report = crate::devices::scan(
                        &adapter,
                        &query,
                        &settings,
                        &context.cancellation_flag(),
                        |done, total| context.progress(done, Some(total)),
                    )?;
                    context.check_cancelled()?;
                    let actual = shared
                        .data
                        .read()
                        .unwrap()
                        .adapters
                        .iter()
                        .any(|a| a.network.id == query.adapter_id && a.network.connected);
                    let mut report = report;
                    report.connected &= actual;
                    let warnings = report.warnings.join("; ");
                    let succeeded = report.succeeded;
                    let (reply, rx) = mpsc::sync_channel(1);
                    context.seal_commit()?;
                    shared
                        .storage
                        .commands
                        .try_send(Command::DeviceScan { report, reply })
                        .map_err(|_| error(ErrorCode::Busy, "Scan persistence queue full"))?;
                    rx.recv_timeout(Duration::from_secs(10))
                        .map_err(|_| error(ErrorCode::Busy, "Scan persistence deadline"))??;
                    shared.component(
                        "devices",
                        if succeeded {
                            ComponentState::Running
                        } else {
                            ComponentState::Failed
                        },
                        (!warnings.is_empty()).then_some(warnings.clone()),
                    );
                    if succeeded {
                        Ok(None)
                    } else {
                        Err(error(ErrorCode::OsError, &warnings))
                    }
                },
            )?;
            Ok(Reply::Job(accepted))
        }
        Request::JobsGet { job_id } => shared
            .jobs
            .lock()
            .unwrap()
            .get(owner, permissions.manage_machine, job_id)
            .map(Reply::JobStatus),
        Request::JobsCancel { job_id } => {
            control.commit()?;
            shared
                .jobs
                .lock()
                .unwrap()
                .cancel(owner, permissions.manage_machine, job_id)?;
            Ok(Reply::Ack)
        }
        Request::SrumStatus => Ok(Reply::Srum(shared.srum_status.lock().unwrap().clone())),
        Request::SrumImport => {
            let shared = Arc::clone(shared);
            let jobs = Arc::clone(&shared);
            control.commit()?;
            let accepted=jobs.jobs.lock().unwrap().submit_bound(owner,true,JobKind::SrumImport,Some(JobKey::SrumImport),DisconnectPolicy::Cancel,Some(epoch.clone()),None,move|context|{
                let result:Result<Option<String>,ApiError>=(||{
                    let _gate=shared.enter_job(&epoch,&context)?;
                    let cutoff=shared.storage.read(Default::default(),crate::storage::current_cutoff)?.ok_or_else(||error(ErrorCode::SourceUnavailable,"Capture cutoff has not been established"))?;
                    *shared.srum_status.lock().unwrap()=SrumStatus{state:JobState::Running,job_id:Some(context.id()),last_run_ms:Some(crate::win::now_ms()),imported_range:None,cutoff_ms:Some(cutoff),imported_rows:0,skipped_rows:0,error:None};
                    let mut reader=crate::srum::SrumReader::snapshot(std::path::Path::new("C:\\ProgramData\\NetFacet"),cutoff,&context)?;
                    let mut imported=0;let mut extra_skipped=0;
                    loop{
                        let batch=reader.next_batch(&context)?;if batch.is_empty(){break;}
                        let records=shared.storage.read(Default::default(),move|s|{
                            let mut out=Vec::new();for row in batch {
                                let Some(interval)=row.confirmed_interval else{continue;};
                                let hour=s.connection().query_row("SELECT start_ms FROM history_hours WHERE start_ms<=?1 AND end_ms>=?2",[interval.start_ms,interval.end_ms],|r|r.get::<_,i64>(0)).ok();
                                if let Some(hour)=hour{if let Some(record)=row.to_store_record(cutoff,hour,None,None,None){out.push(record);}}
                            }Ok(out)
                        })?;
                        if !records.is_empty(){let (reply,rx)=mpsc::sync_channel(1);shared.storage.commands.try_send(Command::ImportSrum{records,reply}).map_err(|_|error(ErrorCode::Busy,"SRUM persistence queue full"))?;let (done,skipped)=rx.recv_timeout(Duration::from_secs(10)).map_err(|_|error(ErrorCode::Busy,"SRUM commit deadline"))??;imported+=done as u64;extra_skipped+=skipped as u64;}
                        context.progress(reader.stats.scanned_rows,None);
                    }
                    let reason=reader.stats.skip_reason();let mut status=shared.srum_status.lock().unwrap();status.imported_rows=imported;status.skipped_rows=reader.stats.skipped_rows()+extra_skipped;
                    if let Some(reason)=reason{status.error=Some(error(ErrorCode::PrecisionUnavailable,reason));}
                    Ok(None)
                })();
                let epoch_guard=shared.epoch.read().unwrap();
                if *epoch_guard==epoch { let mut status=shared.srum_status.lock().unwrap();status.last_run_ms=Some(crate::win::now_ms());status.state=match &result{Ok(_)=>JobState::Succeeded,Err(e)if e.code==ErrorCode::Cancelled=>JobState::Cancelled,Err(_)=>JobState::Failed};if let Err(e)=&result{status.error=Some(e.clone());} }
                result
            })?;
            jobs.srum_status.lock().unwrap().job_id = Some(accepted.job_id);
            Ok(Reply::Job(accepted))
        }
        Request::DiagnosticsSnapshot => Ok(Reply::Diagnostics(shared.diagnostics())),
        Request::DiagnosticsExport => {
            let diagnostics = shared.diagnostics();
            let artifacts = shared.artifacts()?.clone();
            let job_shared = Arc::clone(shared);
            control.commit()?;
            shared
                .jobs
                .lock()
                .unwrap()
                .submit_bound(
                    owner,
                    permissions.manage_machine,
                    JobKind::DiagnosticsExport,
                    None,
                    DisconnectPolicy::Cancel,
                    Some(epoch.clone()),
                    None,
                    move |context| {
                        let _gate = job_shared.enter_job(&epoch, &context)?;
                        artifacts
                            .export_diagnostics(owner, &diagnostics, &context)
                            .map(Some)
                    },
                )
                .map(Reply::Job)
        }
        Request::StorageBackup => {
            if shared
                .backup_active
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                return Err(error(ErrorCode::Busy, "A backup is already active"));
            }
            struct BackupSlot(Arc<std::sync::atomic::AtomicBool>);
            impl Drop for BackupSlot {
                fn drop(&mut self) {
                    self.0.store(false, Ordering::Release);
                }
            }
            let slot = BackupSlot(shared.backup_active.clone());
            let path = shared.storage.path.clone();
            let artifacts = shared.artifacts()?.clone();
            let backup_shared = Arc::clone(shared);
            control.commit()?;
            shared
                .jobs
                .lock()
                .unwrap()
                .submit_bound(
                    owner,
                    true,
                    JobKind::Backup,
                    None,
                    DisconnectPolicy::Cancel,
                    Some(epoch.clone()),
                    None,
                    move |context| {
                        context.check_cancelled()?;
                        let _slot = slot;
                        let _gate = backup_shared.enter_job(&epoch, &context)?;
                        let _read = loop {
                            context.check_cancelled()?;
                            if let Ok(guard) = backup_shared.storage.readers.try_lock() {
                                break guard;
                            }
                            std::thread::park_timeout(Duration::from_millis(10));
                        };
                        let s = netfacet_core::store::Store::open_query_file_with_budget(
                            path,
                            std::time::Instant::now() + Duration::from_secs(60),
                            context.cancellation_flag(),
                        )
                        .map_err(|e| e.api_error())?;
                        artifacts.backup(owner, &s, &context).map(Some)
                    },
                )
                .map(Reply::Job)
        }
        Request::StorageRestoreBegin { size_bytes } => {
            control.commit()?;
            shared
                .artifacts()?
                .begin_upload(owner, true, size_bytes)
                .map(Reply::Upload)
        }
        Request::StorageRestoreWrite {
            upload_id,
            offset,
            data,
        } => {
            control.commit()?;
            shared
                .artifacts()?
                .write_upload(owner, true, &upload_id, offset, &data)
                .map(Reply::Upload)
        }
        Request::StorageRestoreCommit { upload_id } => {
            let shared = Arc::clone(shared);
            let jobs = Arc::clone(&shared);
            control.commit()?;
            jobs.jobs
                .lock()
                .unwrap()
                .submit(
                    owner,
                    true,
                    JobKind::Restore,
                    Some(JobKey::Restore),
                    DisconnectPolicy::Cancel,
                    move |context| {
                        let prepared = shared
                            .artifacts()?
                            .prepare_restore(owner, true, &upload_id, 2, &context)?;
                        shared.restore(prepared, &context)?;
                        Ok(None)
                    },
                )
                .map(Reply::Job)
        }
        Request::ArtifactsRead {
            artifact_id,
            offset,
            max_bytes,
        } => {
            control.commit()?;
            shared
                .artifacts()?
                .read(
                    owner,
                    permissions.manage_machine,
                    &artifact_id,
                    offset,
                    max_bytes,
                )
                .map(Reply::Artifact)
        }
        Request::ArtifactsRelease { artifact_id } => {
            control.commit()?;
            shared
                .artifacts()?
                .release(owner, permissions.manage_machine, &artifact_id)?;
            Ok(Reply::Ack)
        }
    }
}

fn validate_boundary(request: &Request) -> Result<(), ApiError> {
    let ids = |values: &[Id]| {
        if values.len() > MAX_BATCH_IDS || values.iter().any(|id| *id <= 0) {
            Err(error(
                ErrorCode::InvalidArgument,
                "Invalid identity collection",
            ))
        } else {
            Ok(())
        }
    };
    let networks = |selection: &NetworkSelection| {
        if let NetworkSelection::Selected { ids: values, .. } = selection {
            ids(values)
        } else {
            Ok(())
        }
    };
    let query = |search: &str, sort: &[Sort], page: &PageRequest| {
        crate::framing::page(page)?;
        if search.len() > 1024 || sort.len() > 8 {
            Err(error(
                ErrorCode::InvalidArgument,
                "Query exceeds boundary limits",
            ))
        } else {
            Ok(())
        }
    };
    match request {
        Request::ConnectionRoute {
            connection_id,
            service_epoch,
        } if *connection_id == 0 || service_epoch.is_empty() => {
            return Err(error(
                ErrorCode::InvalidArgument,
                "Connection id and service epoch are required",
            ));
        }
        Request::ConnectionsLive(v) => {
            ids(&v.app_ids)?;
            networks(&v.networks)?;
            query(&v.search, &v.sort, &v.page)?;
            if v.states.len() > 14 {
                return Err(error(
                    ErrorCode::InvalidArgument,
                    "Too many connection states",
                ));
            }
        }
        Request::PortsLocal(v) => {
            ids(&v.app_ids)?;
            query(&v.search, &v.sort, &v.page)?;
        }
        Request::HostsHistory(v) => {
            crate::framing::validate_filter(&v.traffic)?;
            query(&v.search, &v.sort, &v.page)?;
            if v.range.start_ms < 0 || v.range.end_ms <= v.range.start_ms {
                return Err(error(
                    ErrorCode::InvalidArgument,
                    "Invalid host history range",
                ));
            }
        }
        Request::DevicesList(v) => {
            networks(&v.networks)?;
            query(&v.search, &v.sort, &v.page)?;
        }
        Request::DevicesMerge {
            keep_id,
            remove_ids,
        } => {
            ids(remove_ids)?;
            if *keep_id <= 0 || remove_ids.contains(keep_id) {
                return Err(error(
                    ErrorCode::InvalidArgument,
                    "Invalid device merge identities",
                ));
            }
        }
        Request::DevicesUpdate { id, label, .. } => {
            if *id <= 0 || label.len() > 256 || label.contains('\0') {
                return Err(error(
                    ErrorCode::InvalidArgument,
                    "Invalid device label or identity",
                ));
            }
        }
        Request::NotificationsList(v) => {
            crate::framing::page(&v.page)?;
            if v.kinds.len() > 7 {
                return Err(error(
                    ErrorCode::InvalidArgument,
                    "Too many notification kinds",
                ));
            }
        }
        Request::NotificationsMarkRead { selection, .. }
        | Request::NotificationsDismiss { selection } => match selection {
            NotificationSelection::Ids { ids: values } => ids(values)?,
            NotificationSelection::Matching { kinds, .. } => {
                if kinds.len() > 7 {
                    return Err(error(
                        ErrorCode::InvalidArgument,
                        "Too many notification kinds",
                    ));
                }
            }
        },
        Request::HistoryExport { columns, .. } => {
            if columns.len() > 10 {
                return Err(error(ErrorCode::InvalidArgument, "Too many export columns"));
            }
        }
        _ => {}
    }
    Ok(())
}
