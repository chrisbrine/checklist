pub const KIB: usize = 1024;
pub const MIB: usize = 1024 * KIB;

pub const MAX_REQUEST_TARGET: usize = 16 * KIB;
pub const ORDINARY_FRAME_BYTES: usize = 4 * MIB;
pub const DOCUMENT_FRAME_BYTES: usize = 8 * MIB;
pub const ORDINARY_REQUESTS: usize = 64;
pub const DOCUMENT_REQUESTS: usize = 4;
pub const TRANSIENT_BYTES: usize = 128 * MIB;
pub const ORDINARY_OUTPUT_BYTES: usize = 4 * MIB;
pub const STREAM_OUTPUT_BYTES: usize = 256 * KIB;
/// Decoded charge for one JSON value in an HTTP query. It stays at the 1 MiB
/// ordinary ceiling when the command frame grows.
pub const QUERY_JSON_CHARGE: usize = MIB;
pub const JSON_DEPTH: usize = 64;
pub const PART_BYTES: usize = 256 * KIB;
#[cfg(feature = "difftest-fixture")]
pub const STORED_ENVELOPE_BYTES: usize = 16 * MIB;
#[cfg(feature = "difftest-fixture")]
pub const STORED_ENVELOPE_PARTS: usize = 64;

/// Allowance for a JSON node or object key and its container, capacity slack,
/// and parser bookkeeping. String storage is charged separately.
const JSON_NODE_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LimitError {
    Depth,
    DecodedBytes,
}

/// Count the authenticated review route against the existing ordinary frame.
pub fn command_body_limit(method: &str) -> usize {
    match method {
        "message_send" => 2 * MIB,
        "review_record" | "review_draft_save" | "batch_review_record" => ORDINARY_FRAME_BYTES,
        _ => MIB,
    }
}

pub fn command_decode_budget(limit: usize) -> usize {
    limit.saturating_mul(8)
}

pub fn check_review_input(bytes: &[u8], limit: usize) -> Result<(), LimitError> {
    if limit == ORDINARY_FRAME_BYTES {
        decoded_json_charge(bytes, command_decode_budget(limit))?;
    }
    Ok(())
}

pub fn mcp_tool_body_limit(name: &str) -> usize {
    match name {
        "message_send" => 2 * MIB + 4 * KIB,
        "work_claim" | "work_checkpoint" | "work_scope_adjust" | "work_takeover"
        | "work_delegate" | "work_handoff_offer" | "batch_prepare" | "batch_claim" => {
            ORDINARY_FRAME_BYTES
        }
        _ => command_body_limit(name),
    }
}

fn mcp_request_body_limit(request: &serde_json::Value) -> usize {
    if request["method"] == "tools/call" {
        return mcp_tool_body_limit(request["params"]["name"].as_str().unwrap_or_default());
    }
    command_body_limit("")
}

pub enum McpInputError {
    TooLarge,
    InvalidJson,
}

pub struct McpInput {
    pub bytes: axum::body::Bytes,
    pub request: serde_json::Value,
}

pub async fn read_mcp_body(
    body: axum::body::Body,
    limit: usize,
    parse: impl FnOnce(&[u8]) -> Option<serde_json::Value>,
) -> Result<McpInput, McpInputError> {
    use McpInputError::{InvalidJson, TooLarge};

    let bytes = axum::body::to_bytes(body, limit)
        .await
        .map_err(|_| TooLarge)?;
    let charge = decoded_json_charge(&bytes, command_decode_budget(limit)).map_err(|_| TooLarge)?;
    let request = parse(&bytes).ok_or(InvalidJson)?;
    let limit = mcp_request_body_limit(&request);
    if bytes.len() > limit || charge > command_decode_budget(limit) {
        return Err(TooLarge);
    }
    Ok(McpInput { bytes, request })
}

/// Estimate the storage needed to decode a JSON frame before building a tree.
///
/// The parser still validates grammar and UTF-8. Counting tokens here bounds
/// allocations even for frames dominated by tiny values or oversized arrays.
pub fn decoded_json_charge(frame: &[u8], max_charge: usize) -> Result<usize, LimitError> {
    // UTF-8 output of JSON escapes never exceeds the source byte length.
    // Allow for retained strings, parser scratch and their capacity growth.
    let mut charge = frame.len().saturating_mul(4);
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut in_atom = false;

    for &byte in frame {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        let node = match byte {
            b'"' => {
                in_string = true;
                in_atom = false;
                true
            }
            b'[' | b'{' => {
                depth += 1;
                if depth > JSON_DEPTH {
                    return Err(LimitError::Depth);
                }
                in_atom = false;
                true
            }
            b']' | b'}' => {
                depth = depth.saturating_sub(1);
                in_atom = false;
                false
            }
            b' ' | b'\t' | b'\n' | b'\r' | b',' | b':' => {
                in_atom = false;
                false
            }
            _ => {
                let first = !in_atom;
                in_atom = true;
                first
            }
        };
        if node {
            charge = charge.saturating_add(JSON_NODE_BYTES);
        }
        if charge > max_charge {
            return Err(LimitError::DecodedBytes);
        }
    }
    Ok(charge)
}
