//! Pure JSON limits and compact MCP compatibility reconstruction (CL-724).
use serde_json::{Value, json, value::RawValue};
pub const MAX_MCP_DECODED_BYTES: usize = 128 * 1024 * 1024;
pub const PUBLIC_MCP_REPLY_BYTES: usize = 16 * 1024 * 1024;
pub const MCP_RESULT_FORMAT_HEADER: &str = "checklist-mcp-result-format";
pub const MCP_RESULT_FORMAT_STRUCTURED_V1: &str = "structured-v1";
#[derive(Clone, Copy, Debug, Eq, PartialEq)] pub enum WireFormat { LegacyDual, StructuredV1 }
pub fn check_decoded_json_limits(frame: &[u8], max: usize) -> Result<usize, &'static str> {
    let err = "MCP response exceeds decoded JSON limits";
    let (mut charge, mut depth, mut q, mut esc, mut atom) = (frame.len().saturating_mul(4), 0usize, false, false, false);
    if charge > max { return Err(err); }
    for &b in frame {
        if q { (q, esc) = (esc || b != b'"', !esc && b == b'\\'); continue; }
        let (node, end) = match b {
            b'"' => { q = true; (true, true) }
            b'{' | b'[' => { depth += 1; (true, true) }
            b'}' | b']' => { depth = depth.saturating_sub(1); (false, true) }
            b' ' | b'\t' | b'\n' | b'\r' | b',' | b':' => (false, true),
            _ => (!atom, false),
        };
        (atom, charge) = (!end, charge.saturating_add(usize::from(node) * 256));
        if depth > 64 || charge > max { return Err(err); }
    }
    Ok(charge)
}
#[derive(serde::Deserialize)] struct CompactEnv<'a> { #[serde(borrow)] result: Option<CompactRes<'a>> }
#[derive(serde::Deserialize)] struct CompactRes<'a> { #[serde(rename = "structuredContent", borrow)] sc: Option<&'a RawValue> }
pub fn extract_structured_content_raw(text: &str) -> Result<Option<&str>, &'static str> {
    let env: CompactEnv<'_> = serde_json::from_str(text).map_err(|_| "duplicate key in compact MCP response")?;
    Ok(env.result.and_then(|r| r.sc).map(RawValue::get))
}
pub fn escaped_json_str_len(raw: &str) -> usize {
    raw.bytes().fold(2usize, |n, b| n.saturating_add(match b { b'"' | b'\\' | 8..=10 | 12..=13 => 2, 0..=31 => 6, _ => 1 }))
}
pub fn expanded_public_wire_len(compact: usize, raw: &str, existing: Option<usize>, sse: usize) -> usize {
    let over = match existing { None => r#","content":[{"type":"text","text":}]"#.len(), Some(0) => r#"{"type":"text","text":}"#.len(), Some(_) => r#"{"type":"text","text":},"#.len() };
    compact.saturating_add(escaped_json_str_len(raw)).saturating_add(over).saturating_add(sse)
}
pub fn decode_mcp_response(id: &Value, bytes: &[u8], format: WireFormat, sse: usize) -> Result<Value, &'static str> {
    let text = std::str::from_utf8(bytes).map_err(|_| "invalid JSON response")?;
    check_decoded_json_limits(bytes, MAX_MCP_DECODED_BYTES)?;
    decode_parsed_response(id, bytes.len(), text, serde_json::from_str(text).map_err(|_| "invalid JSON response")?, format, sse)
}
pub fn decode_parsed_response(id: &Value, len: usize, raw: &str, res: Value, format: WireFormat, sse: usize) -> Result<Value, &'static str> {
    if res["jsonrpc"] != "2.0" || &res["id"] != id || res.get("result").is_some() == res["error"].is_object() { return Err("invalid MCP response or request ID mismatch"); }
    if format == WireFormat::LegacyDual { return Ok(res); }
    reconstruct_compact(id, len, raw, res, sse)
}
fn reconstruct_compact(id: &Value, len: usize, raw: &str, mut res: Value, sse: usize) -> Result<Value, &'static str> {
    if res.get("error").is_some() { return Err("unexpected MCP result format on JSON-RPC error"); }
    let Some(obj) = res.get_mut("result").and_then(Value::as_object_mut) else { return Err("invalid compact MCP result"); };
    if !(obj.get("isError").is_some_and(Value::is_boolean) && obj.contains_key("structuredContent") && obj.get("content").is_none_or(Value::is_array)) { return Err("invalid compact MCP result"); }
    let sc = match extract_structured_content_raw(raw)? { Some(s) => std::borrow::Cow::Borrowed(s), None => std::borrow::Cow::Owned(obj["structuredContent"].to_string()) };
    if expanded_public_wire_len(len, sc.as_ref(), obj.get("content").and_then(Value::as_array).map(Vec::len), sse) > PUBLIC_MCP_REPLY_BYTES { return Ok(oversized_expansion_refusal(id, obj["isError"] == true, &obj["structuredContent"])); }
    let block = json!({"type": "text", "text": sc.into_owned()});
    match obj.get_mut("content").and_then(Value::as_array_mut) { Some(items) => items.insert(0, block), None => { obj.insert("content".into(), Value::Array(vec![block])); } }
    Ok(res)
}
fn oversized_expansion_refusal(id: &Value, is_err: bool, sc: &Value) -> Value {
    let cmd = sc["command_id"].as_str().filter(|s| !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| matches!(b, b' '..=b'~')));
    let data = match cmd {
        Some(c) => json!({"command_id": c, "command_outcome": if !is_err && sc["command_outcome"] == "succeeded" { "succeeded" } else { "unknown" }, "error": {"code": "RECEIPT_UNAVAILABLE", "message": "Expanded MCP command receipt exceeds the public reply limit.", "details": {"reason": "result_too_large", "retryable": false, "limit_bytes": PUBLIC_MCP_REPLY_BYTES, "next_step": "Inspect the changed resource directly instead of repeating the command."}}}),
        None => json!({"error": {"code": "RESULT_TOO_LARGE", "message": "Expanded MCP tool result exceeds the public reply limit.", "details": {"reason": "expanded_reply_too_large", "limit_bytes": PUBLIC_MCP_REPLY_BYTES}}}),
    };
    let mut dec = crate::error_recovery::decorate_client_reply(json!({"jsonrpc": "2.0", "id": id, "result": {"isError": true, "content": [], "structuredContent": data}}), cmd);
    dec["result"]["content"] = json!([{"type": "text", "text": dec["result"]["structuredContent"].to_string()}]);
    dec
}
