//! Bounded wire framing; transport never allocates from an unchecked frame length.
use netfacet_protocol::*;

pub fn error(code: ErrorCode, message: &str) -> ApiError {
    ApiError {
        code,
        message: message.into(),
        native_code: None,
        related_job_id: None,
    }
}

pub fn payload_length(header: [u8; 4]) -> Result<usize, ApiError> {
    let length = u32::from_le_bytes(header);
    if length == 0 || length > MAX_FRAME_BYTES {
        return Err(error(
            ErrorCode::InvalidArgument,
            "Frame length is outside 1..4 MiB",
        ));
    }
    Ok(length as usize)
}

/// Check nesting before serde allocates containers. Brackets inside strings are ignored.
pub fn decode(payload: &[u8]) -> Result<ClientMessage, ApiError> {
    if payload.is_empty() || payload.len() > MAX_FRAME_BYTES as usize {
        return Err(error(ErrorCode::InvalidArgument, "Invalid frame size"));
    }
    let mut depth = 0u32;
    let (mut string, mut escaped) = (false, false);
    let mut string_bytes = 0usize;
    for &byte in payload {
        if string {
            string_bytes += 1;
            if string_bytes > 32_768 {
                return Err(error(
                    ErrorCode::InvalidArgument,
                    "JSON string exceeds 32 KiB",
                ));
            }
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                string = false;
            }
        } else {
            match byte {
                b'"' => {
                    string = true;
                    string_bytes = 0;
                }
                b'{' | b'[' => {
                    depth += 1;
                    if depth > 32 {
                        return Err(error(ErrorCode::InvalidArgument, "JSON nesting exceeds 32"));
                    }
                }
                b'}' | b']' => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
    }
    let message: ClientMessage = serde_json::from_slice(payload).map_err(|_| {
        error(
            ErrorCode::InvalidArgument,
            "Malformed request or unknown field",
        )
    })?;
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
    validate(&message.request)?;
    Ok(message)
}

pub fn encode(message: &ServerMessage) -> Result<Vec<u8>, ApiError> {
    let payload = serde_json::to_vec(message)
        .map_err(|_| error(ErrorCode::Internal, "Response serialization failed"))?;
    if payload.len() > MAX_FRAME_BYTES as usize {
        return Err(error(
            ErrorCode::ResponseTooLarge,
            "Response exceeds frame limit",
        ));
    }
    let mut frame = Vec::with_capacity(payload.len() + 4);
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(&payload);
    Ok(frame)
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
pub fn page(page: &PageRequest) -> Result<(), ApiError> {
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
pub fn validate(request: &Request) -> Result<(), ApiError> {
    match request {
        Request::Hello { client_version }
            if client_version.is_empty() || client_version.len() > 128 =>
        {
            return Err(error(ErrorCode::InvalidArgument, "Invalid client version"));
        }
        Request::NetworksList { page: value } | Request::FirewallList { page: value } => {
            page(value)?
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
            page(&v.page)?;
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
            page(&v.page)?;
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
        Request::RulesPreview { draft, .. } | Request::RulesUpsert { draft, .. } => {
            netfacet_core::identity::normalize_match(&draft.matcher).map_err(|e| e.api_error())?;
        }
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
