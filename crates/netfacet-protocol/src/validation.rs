//! Typed request constraints shared by the service and the demo backend.
//! The transport checks frame sizes and the service authenticates callers separately.
use crate::*;

pub fn error(code: ErrorCode, message: &str) -> ApiError {
    ApiError {
        code,
        message: message.into(),
        native_code: None,
        related_job_id: None,
    }
}

pub fn validate_envelope(message: &ClientMessage) -> Result<(), ApiError> {
    if message.protocol_version != PROTOCOL_VERSION {
        return Err(error(
            ErrorCode::UnsupportedVersion,
            "Unsupported protocol version",
        ));
    }
    // Connection code retains accepted IDs and enforces its explicit bounded session limit.
    if message.request_id == 0 {
        return Err(error(
            ErrorCode::InvalidArgument,
            "Request ID must be positive",
        ));
    }
    Ok(())
}

pub fn validate_filter(filter: &TrafficFilter) -> Result<(), ApiError> {
    ids(&filter.app_ids)?;
    if matches!(
        filter.scope,
        Scope::Physical | Scope::Virtual | Scope::Unattributed
    ) && !filter.app_ids.is_empty()
    {
        return Err(error(
            ErrorCode::InvalidArgument,
            "This scope does not support application filtering",
        ));
    }
    if let NetworkSelection::Selected { ids: values, .. } = &filter.networks {
        ids(values)?;
    }
    Ok(())
}

pub fn validate_page(page: &PageRequest) -> Result<(), ApiError> {
    if page.limit == 0 || page.limit > MAX_PAGE_LIMIT {
        return Err(error(
            ErrorCode::InvalidArgument,
            "Page limit must be 1..500",
        ));
    }
    if page.cursor.as_ref().is_some_and(|v| v.len() > 256) {
        return Err(error(ErrorCode::InvalidArgument, "Cursor is too long"));
    }
    Ok(())
}

fn ids(values: &[Id]) -> Result<(), ApiError> {
    if values.len() > MAX_BATCH_IDS || values.iter().any(|id| *id <= 0) {
        return Err(error(ErrorCode::InvalidArgument, "Invalid ID collection"));
    }
    Ok(())
}

fn range(range: &TimeRange) -> Result<(), ApiError> {
    if range.start_ms < 0 || range.start_ms >= range.end_ms || range.end_ms > 253_402_300_800_000 {
        return Err(error(ErrorCode::InvalidArgument, "Invalid UTC time range"));
    }
    Ok(())
}

/// Pure request checks performed before the service authorizes the caller.
pub fn validate_request(request: &Request) -> Result<(), ApiError> {
    match request {
        Request::Hello { client_version }
            if client_version.is_empty() || client_version.len() > 128 =>
        {
            return Err(error(ErrorCode::InvalidArgument, "Invalid client version"));
        }
        Request::NetworksList { page: value } | Request::FirewallList { page: value } => {
            validate_page(value)?
        }
        Request::PaginationRelease { target } => {
            let id = match target {
                PaginationTarget::Memory { snapshot_id } => snapshot_id,
                PaginationTarget::History { query_id } => query_id,
            };
            if id.is_empty() || id.len() > 128 {
                return Err(error(
                    ErrorCode::InvalidArgument,
                    "Invalid pagination snapshot ID",
                ));
            }
        }
        Request::LiveSubscribe(v) => {
            validate_filter(&v.traffic)?;
            if v.window_seconds == 0
                || v.window_seconds > 3600
                || (v.overlay_proxy && v.traffic.scope != Scope::App)
            {
                return Err(error(
                    ErrorCode::InvalidArgument,
                    "Invalid live window or overlay scope",
                ));
            }
        }
        Request::AppsList(v) => {
            validate_filter(&v.traffic)?;
            validate_page(&v.page)?;
            range(&v.totals_range)?;
            if v.search.len() > 1024 || v.sort.len() > 8 {
                return Err(error(
                    ErrorCode::InvalidArgument,
                    "App query exceeds limits",
                ));
            }
        }
        Request::HistoryQuery(v) => {
            validate_filter(&v.traffic)?;
            validate_page(&v.page)?;
            range(&v.range)?;
            if v.sort.len() > 8 {
                return Err(error(ErrorCode::InvalidArgument, "Too many sort fields"));
            }
        }
        Request::RulesDelete { ids: values, .. }
        | Request::FirewallDelete { ids: values, .. }
        | Request::FirewallSetEnabled { ids: values, .. }
        | Request::DevicesRemove { ids: values } => ids(values)?,
        Request::RulesPatchApps { app_ids, .. } => ids(app_ids)?,
        Request::StorageRestoreWrite {
            data, upload_id, ..
        } => {
            if data.is_empty()
                || data.len() > MAX_ARTIFACT_CHUNK_BYTES as usize
                || upload_id.len() > 128
            {
                return Err(error(ErrorCode::InvalidArgument, "Invalid upload block"));
            }
        }
        Request::ArtifactsRead {
            max_bytes,
            artifact_id,
            ..
        } => {
            if *max_bytes == 0 || *max_bytes > MAX_ARTIFACT_CHUNK_BYTES || artifact_id.len() > 128 {
                return Err(error(ErrorCode::InvalidArgument, "Invalid artifact block"));
            }
        }
        _ => {}
    }
    Ok(())
}

/// Exhaustive classification shared with the desktop elevation prompt.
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

/// Validate operation parameters after authorization, preserving error precedence.
pub fn validate_boundary(request: &Request) -> Result<(), ApiError> {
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
        validate_page(page)?;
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
            validate_filter(&v.traffic)?;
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
            validate_page(&v.page)?;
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
