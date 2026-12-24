pub use checklist_wire::json_input::mcp::mcp_tool_request_bytes as mcp_tool_body_limit;
use checklist_wire::json_input::mcp::{MAX_MCP_REQUEST_BYTES, REVIEW_MCP_TOOLS};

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

const EMPTY_RAW_RESULT_LEN: usize =
    r#"{"isError":false,"content":[{"type":"text","text":""}],"structuredContent":}"#.len();
const JSON_INBOX_OVERHEAD: usize =
    r#"{"jsonrpc":"2.0","id":,"result":}"#.len() + EMPTY_RAW_RESULT_LEN;
const SSE_INBOX_OVERHEAD: usize =
    "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":,\"result\":}\n\n".len()
        + EMPTY_RAW_RESULT_LEN;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum McpInputError {
    TooLarge,
    InvalidJson,
}

pub struct McpInput {
    pub bytes: axum::body::Bytes,
    pub charge: usize,
}

/// The method, ID and raw params that `McpInput::parse_mcp` reads from an envelope.
pub type McpEnvelopeFields<'a, 'r> = (&'a str, Option<&'r serde_json::Value>, Option<&'a str>);

impl McpInput {
    fn enforce_limit(&self, method: Option<&str>, tool: Option<&str>) -> Result<(), McpInputError> {
        let limit = if method == Some("tools/call") {
            mcp_tool_body_limit(tool.unwrap_or_default())
        } else {
            command_body_limit("")
        };
        if self.bytes.len() > limit || self.charge > command_decode_budget(limit) {
            return Err(McpInputError::TooLarge);
        }
        Ok(())
    }

    /// Parse an MCP JSON-RPC frame once on the fast path, validating `params`
    /// with `parse_strict` without re-parsing the outer envelope. The caller
    /// still validates the method and ID of a returned envelope.
    pub fn parse_mcp<'a, R>(
        &'a self,
        parse_envelope: impl FnOnce(&'a str) -> Option<R>,
        inspect: impl for<'r> FnOnce(&'r R) -> McpEnvelopeFields<'a, 'r>,
        parse_strict: impl Fn(&str) -> Option<serde_json::Value>,
    ) -> Result<Option<(R, serde_json::Value)>, McpInputError> {
        let text = std::str::from_utf8(&self.bytes).map_err(|_| McpInputError::InvalidJson)?;
        let Some(rpc) = parse_envelope(text) else {
            let req = parse_strict(text).ok_or(McpInputError::InvalidJson)?;
            self.enforce_limit(req["method"].as_str(), req["params"]["name"].as_str())?;
            return Ok(None);
        };
        let (method, id, raw_params) = inspect(&rpc);
        if !mcp_id_fast_strict(text, id, raw_params) {
            let req = parse_strict(text).ok_or(McpInputError::InvalidJson)?;
            self.enforce_limit(req["method"].as_str(), req["params"]["name"].as_str())?;
            let params = raw_params.map_or_else(
                || serde_json::Value::Object(serde_json::Map::new()),
                |_| req["params"].clone(),
            );
            return Ok(Some((rpc, params)));
        }
        let params = match raw_params {
            Some(raw) => parse_strict(raw).ok_or(McpInputError::InvalidJson)?,
            None => serde_json::Value::Object(serde_json::Map::new()),
        };
        self.enforce_limit(Some(method), params["name"].as_str())?;
        Ok(Some((rpc, params)))
    }
}

pub async fn read_mcp_body(
    body: axum::body::Body,
    limit: usize,
) -> Result<McpInput, McpInputError> {
    let bytes = axum::body::to_bytes(body, limit)
        .await
        .map_err(|_| McpInputError::TooLarge)?;
    let charge = decoded_json_charge(&bytes, command_decode_budget(limit))
        .map_err(|_| McpInputError::TooLarge)?;
    Ok(McpInput { bytes, charge })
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

fn mcp_id_fast_strict(
    text: &str,
    id: Option<&serde_json::Value>,
    params_raw: Option<&str>,
) -> bool {
    match id {
        None | Some(serde_json::Value::String(_) | serde_json::Value::Bool(_)) => true,
        Some(serde_json::Value::Number(n)) => {
            n.as_f64().is_some_and(f64::is_finite) && !has_nested_brace(text, params_raw)
        }
        Some(_) => false,
    }
}

fn has_nested_brace(text: &str, params_raw: Option<&str>) -> bool {
    let trimmed = text.trim_start();
    let rest = trimmed.strip_prefix('{').unwrap_or(trimmed);
    let Some(raw) = params_raw else {
        return rest.as_bytes().contains(&b'{');
    };
    let Some(start) = (raw.as_ptr() as usize).checked_sub(rest.as_ptr() as usize) else {
        return true;
    };
    let end = start.saturating_add(raw.len());
    end > rest.len()
        || rest.as_bytes()[..start].contains(&b'{')
        || rest.as_bytes()[end..].contains(&b'{')
}

pub(crate) struct ByteCounter(pub(crate) usize);

impl std::io::Write for ByteCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Compute the remaining `session_inbox` byte budget without allocating the
/// outer JSON-RPC / raw tool envelopes.
pub fn mcp_inbox_budget(total_bytes: usize, id: &serde_json::Value, sse: bool) -> usize {
    let mut id_len = ByteCounter(0);
    let _ = serde_json::to_writer(&mut id_len, id);
    let overhead = id_len.0
        + if sse {
            SSE_INBOX_OVERHEAD
        } else {
            JSON_INBOX_OVERHEAD
        };
    total_bytes.saturating_sub(overhead)
}

#[derive(serde::Serialize)]
struct RpcResultEnvelope<'a> {
    jsonrpc: &'static str,
    id: &'a serde_json::Value,
    result: &'a serde_json::Value,
}

/// Serialize a JSON-RPC result envelope directly in one pass without an
/// intermediate `result.to_string()` copy.
pub fn encode_mcp_rpc(id: &serde_json::Value, result: &serde_json::Value, sse: bool) -> String {
    let envelope = RpcResultEnvelope {
        jsonrpc: "2.0",
        id,
        result,
    };
    let mut out = if sse {
        let mut out = Vec::from(&b"event: message\ndata: "[..]);
        serde_json::to_writer(&mut out, &envelope).expect("JSON-RPC serialization is infallible");
        out.extend_from_slice(b"\n\n");
        String::from_utf8(out).expect("JSON-RPC serialization is UTF-8")
    } else {
        serde_json::to_string(&envelope).expect("JSON-RPC serialization is infallible")
    };
    // A reply above the ordinary output pool is charged by its capacity, so
    // drop the serializer's doubling slack before it is reserved.
    if out.len() > ORDINARY_OUTPUT_BYTES {
        out.shrink_to_fit();
    }
    out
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
