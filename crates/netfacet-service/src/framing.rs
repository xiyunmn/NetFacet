//! Bounded wire framing; transport never allocates from an unchecked frame length.
use netfacet_protocol::*;

pub use netfacet_protocol::validation::{error, validate_filter, validate_page as page};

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
    validation::validate_envelope(&message)?;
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

pub fn validate(request: &Request) -> Result<(), ApiError> {
    validation::validate_request(request)?;
    // Rule normalization depends on core identity semantics, not the wire format.
    if let Request::RulesPreview { draft, .. } | Request::RulesUpsert { draft, .. } = request {
        netfacet_core::identity::normalize_match(&draft.matcher).map_err(|e| e.api_error())?;
    }
    Ok(())
}
