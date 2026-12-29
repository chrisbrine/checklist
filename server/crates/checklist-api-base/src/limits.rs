mod mcp_input;

#[cfg(test)]
use checklist_wire::json_input::mcp::mcp_id_fast_strict;
pub use checklist_wire::json_input::mcp::{
    ByteCounter, encode_mcp_rpc, mcp_inbox_budget, mcp_tool_request_bytes as mcp_tool_body_limit,
};
use checklist_wire::json_input::mcp::{MAX_MCP_REQUEST_BYTES, REVIEW_MCP_TOOLS};
pub use mcp_input::{McpEnvelopeFields, McpInput, McpInputError, read_mcp_body};

pub const KIB: usize = 1024;
pub const MIB: usize = 1024 * KIB;

pub const MAX_REQUEST_TARGET: usize = 16 * KIB;
pub const ORDINARY_FRAME_BYTES: usize = MAX_MCP_REQUEST_BYTES;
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
    if method == "message_send" {
        2 * MIB
    } else if REVIEW_MCP_TOOLS.contains(&method) {
        ORDINARY_FRAME_BYTES
    } else {
        MIB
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

/// Why a charged request body could not be read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BodyError {
    Interrupted,
    TooLarge,
    Busy,
    Length,
}

/// Read a request body into a buffer that never outgrows `capacity`, the bytes
/// the caller has already charged for it. A declared length is allocated once
/// and exactly. A chunked body grows by doubling up to `capacity`.
/// `charge_move` charges the old buffer while the allocator moves it.
pub async fn read_charged_body<P>(
    mut body: axum::body::Body,
    capacity: usize,
    declared: Option<u64>,
    mut charge_move: impl FnMut(usize) -> Option<P>,
) -> Result<Vec<u8>, BodyError> {
    use axum::body::HttpBody;
    use std::{future::poll_fn, pin::Pin};
    let mut bytes = Vec::new();
    if let Some(length) = declared {
        bytes
            .try_reserve_exact(length as usize)
            .map_err(|_| BodyError::Busy)?;
    }
    while let Some(frame) = poll_fn(|context| Pin::new(&mut body).poll_frame(context)).await {
        let data = frame
            .map_err(|_| BodyError::Interrupted)?
            .into_data()
            .map_err(|_| BodyError::Interrupted)?;
        if data.len() > capacity - bytes.len() {
            return Err(BodyError::TooLarge);
        }
        grow_charged(&mut bytes, data.len(), capacity, &mut charge_move)?;
        bytes.extend_from_slice(&data);
    }
    if declared.is_some_and(|length| length != bytes.len() as u64) {
        return Err(BodyError::Length);
    }
    Ok(bytes)
}

/// Make room for `additional` more bytes of a chunked body. Capacity doubles
/// but never passes `capacity`, so the caller's charge always covers it.
fn grow_charged<P>(
    bytes: &mut Vec<u8>,
    additional: usize,
    capacity: usize,
    charge_move: impl FnOnce(usize) -> Option<P>,
) -> Result<(), BodyError> {
    let needed = bytes.len() + additional;
    if needed <= bytes.capacity() {
        return Ok(());
    }
    let target = needed.max(bytes.capacity().saturating_mul(2)).min(capacity);
    let _moving = charge_move(bytes.capacity()).ok_or(BodyError::Busy)?;
    bytes
        .try_reserve_exact(target - bytes.len())
        .map_err(|_| BodyError::Busy)
}

/// Estimate the storage needed to decode a JSON frame before building a tree.
///
/// The parser still validates grammar and UTF-8. Counting tokens here bounds
/// allocations even for frames dominated by tiny values or oversized arrays.
pub fn decoded_json_charge(frame: &[u8], max_charge: usize) -> Result<usize, LimitError> {
    // UTF-8 output of JSON escapes never exceeds the source byte length.
    // Allow for retained strings, parser scratch and their capacity growth.
    let mut charge = frame.len().saturating_mul(4);
    if charge > max_charge {
        return Err(LimitError::DecodedBytes);
    }
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut in_atom = false;

    for &byte in frame {
        if in_string {
            in_string = escaped || byte != b'"';
            escaped = !escaped && byte == b'\\';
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
        if depth > JSON_DEPTH {
            return Err(LimitError::Depth);
        }
        if node {
            charge = charge.saturating_add(JSON_NODE_BYTES);
        }
        if charge > max_charge {
            return Err(LimitError::DecodedBytes);
        }
    }
    Ok(charge)
}

#[cfg(test)]
mod body_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

    #[test]
    fn decoded_json_charge_enforces_depth_strings_and_fast_overflow() {
        let ok_depth = "[".repeat(JSON_DEPTH) + "0" + &"]".repeat(JSON_DEPTH);
        assert!(decoded_json_charge(ok_depth.as_bytes(), MIB).is_ok());

        let too_deep = "[".repeat(JSON_DEPTH + 1) + "0" + &"]".repeat(JSON_DEPTH + 1);
        assert_eq!(
            decoded_json_charge(too_deep.as_bytes(), MIB),
            Err(LimitError::Depth)
        );

        let quoted = format!(r#""{}""#, r#"[{\"\\"#.repeat(JSON_DEPTH));
        assert!(decoded_json_charge(quoted.as_bytes(), MIB).is_ok());

        let oversized = vec![b'a'; 1024];
        assert_eq!(
            decoded_json_charge(&oversized, 4095),
            Err(LimitError::DecodedBytes)
        );
    }

    #[test]
    fn mcp_route_shares_the_stdio_tool_limits() {
        use checklist_wire::json_input::mcp::TRANSFER_MCP_TOOLS;
        for name in TRANSFER_MCP_TOOLS.into_iter().chain(REVIEW_MCP_TOOLS) {
            assert_eq!(mcp_tool_body_limit(name), ORDINARY_FRAME_BYTES, "{name}");
        }
        for name in TRANSFER_MCP_TOOLS {
            assert_eq!(command_body_limit(name), MIB, "{name}");
        }
        assert_eq!(mcp_tool_body_limit("message_send"), 2 * MIB + 4 * KIB);
        assert_eq!(command_body_limit("message_send"), 2 * MIB);
        assert_eq!(mcp_tool_body_limit("work_submit"), MIB);
        assert_eq!(ORDINARY_FRAME_BYTES, 4 * MIB);
    }

    #[tokio::test]
    async fn read_mcp_body_enforces_tool_and_charge_limits() {
        let over_ordinary = format!(r#""{}""#, "x".repeat(MIB));
        let input = read_mcp_body(Body::from(over_ordinary), ORDINARY_FRAME_BYTES)
            .await
            .unwrap();
        assert!(
            input
                .enforce_limit(Some("tools/call"), Some("review_record"))
                .is_ok()
        );
        assert!(
            input
                .enforce_limit(Some("tools/call"), Some("message_send"))
                .is_ok()
        );
        assert!(matches!(
            input.enforce_limit(Some("tools/call"), Some("work_submit")),
            Err(McpInputError::TooLarge)
        ));
        assert!(matches!(
            input.enforce_limit(Some("tools/list"), None),
            Err(McpInputError::TooLarge)
        ));
    }

    #[test]
    fn mcp_inbox_budget_and_encode_match_envelope_builders() {
        use crate::mcp::{raw_tool_result, rpc_result};
        use serde_json::json;

        for (id, sse) in [
            (json!(42), false),
            (json!(42), true),
            (json!("req-\"quoted\""), false),
            (json!("req-\"quoted\""), true),
        ] {
            let expected = (16 * MIB) - rpc_result(&id, &raw_tool_result(""), sse).len();
            assert_eq!(mcp_inbox_budget(16 * MIB, &id, sse), expected);
            let result = json!({"ok": true});
            assert_eq!(
                encode_mcp_rpc(&id, &result, sse),
                rpc_result(&id, &result.to_string(), sse)
            );
        }
        let normal = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        assert!(mcp_id_fast_strict(normal, Some(&json!(1)), None));
        let wrapped =
            r#"{"jsonrpc":"2.0","id":{"$serde_json::private::Number":"1"},"method":"ping"}"#;
        assert!(!mcp_id_fast_strict(wrapped, Some(&json!(1)), None));
    }

    #[test]
    fn large_encoded_replies_hold_no_serializer_slack() {
        use serde_json::json;

        let result = json!({"text": "x".repeat(ORDINARY_OUTPUT_BYTES + KIB)});
        for sse in [false, true] {
            let encoded = encode_mcp_rpc(&json!(1), &result, sse);
            assert!(encoded.len() > ORDINARY_OUTPUT_BYTES);
            assert_eq!(encoded.capacity(), encoded.len());
        }
    }
}
