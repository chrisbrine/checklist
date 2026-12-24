//! Negotiated internal single-representation MCP tool result framing (CL-724).

use crate::limits::{ByteCounter, ORDINARY_OUTPUT_BYTES, encode_mcp_rpc};
use axum::{
    http::{HeaderMap, HeaderValue},
    response::Response,
};
use serde::Serialize;
use serde_json::{Map, Value};
use std::io::{self, Write};

pub const MCP_RESULT_FORMAT_HEADER: &str = "checklist-mcp-result-format";
const STRUCTURED_V1: &str = "structured-v1";
const MAX_FORMAT_HEADER_BYTES: usize = 64;
const MAX_FORMAT_TOKENS: usize = 8;
const SSE_OPEN: &str = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":";
const JSON_OPEN: &str = "{\"jsonrpc\":\"2.0\",\"id\":";
const RPC_RESULT_KEY: &str = ",\"result\":";
const RAW_PUBLIC_PRE: &str = "{\"isError\":false,\"content\":[{\"type\":\"text\",\"text\":";
const RAW_PUBLIC_MID: &str = "}],\"structuredContent\":";
const RAW_COMPACT_PRE: &str = "{\"isError\":false,\"structuredContent\":";
const CONTENT_FIELD_LEN: usize = ",\"content\":[{\"type\":\"text\",\"text\":}]".len();
const CONTENT_BLOCK_SEP_LEN: usize = "{\"type\":\"text\",\"text\":},".len();
const CONTENT_BLOCK_END_LEN: usize = "{\"type\":\"text\",\"text\":}".len();

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum McpResultFormat {
    #[default]
    LegacyDual,
    StructuredV1,
}

impl McpResultFormat {
    pub fn header_value(self) -> Option<HeaderValue> {
        matches!(self, Self::StructuredV1).then_some(HeaderValue::from_static(STRUCTURED_V1))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WireTooLarge;

/// Negotiate the response representation from request headers.
/// Returns `None` on duplicate or malformed header values (HTTP 400).
pub fn negotiate_result_format(headers: &HeaderMap, modern: bool) -> Option<McpResultFormat> {
    let mut values = headers.get_all(MCP_RESULT_FORMAT_HEADER).iter();
    let Some(first) = values.next() else {
        return Some(McpResultFormat::LegacyDual);
    };
    if values.next().is_some() {
        return None;
    }
    let raw = first.to_str().ok()?;
    if raw.is_empty() || raw.len() > MAX_FORMAT_HEADER_BYTES {
        return None;
    }
    let (mut matched, mut count) = (false, 0usize);
    for part in raw.split(',') {
        count += 1;
        if count > MAX_FORMAT_TOKENS {
            return None;
        }
        matched |= parse_format_token(part.trim_matches([' ', '\t']), modern)?;
    }
    Some(if matched {
        McpResultFormat::StructuredV1
    } else {
        McpResultFormat::LegacyDual
    })
}

fn parse_format_token(token: &str, modern: bool) -> Option<bool> {
    let valid = !token.is_empty()
        && token.len() <= 32
        && token
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    valid.then_some(modern && token == STRUCTURED_V1)
}
pub fn maybe_compact_tool_result(error: bool, data: Value, format: McpResultFormat) -> Value {
    if format == McpResultFormat::StructuredV1 {
        serde_json::json!({"isError": error, "structuredContent": data})
    } else {
        super::tool_result(error, data)
    }
}
fn strip_duplicate_content(result: &mut Value) {
    let Some(obj) = result.as_object_mut() else {
        return;
    };
    if !obj.contains_key("structuredContent") {
        return;
    }
    let remove_key = match obj.get_mut("content").and_then(Value::as_array_mut) {
        Some(items) if items.len() > 1 => {
            items.remove(0);
            false
        }
        Some(_) => true,
        None => return,
    };
    if remove_key {
        obj.remove("content");
    }
}
fn json_byte_len<T: Serialize + ?Sized>(value: &T) -> usize {
    let mut counter = ByteCounter(0);
    let _ = serde_json::to_writer(&mut counter, value);
    counter.0
}
fn added_public_content_bytes(structured: &str, existing: Option<usize>) -> usize {
    let overhead = match existing {
        None => CONTENT_FIELD_LEN,
        Some(0) => CONTENT_BLOCK_END_LEN,
        Some(_) => CONTENT_BLOCK_SEP_LEN,
    };
    json_byte_len(structured).saturating_add(overhead)
}

/// Encode any MCP RPC output (`tools/call`, `tools/list`, or ordinary RPC methods),
/// enforcing both wire size and expanded public reply size for tool calls.
pub fn encode_mcp_output(
    id: &Value,
    (sse, format): (bool, McpResultFormat),
    is_tool: bool,
    result: &mut Value,
    raw: Option<String>,
    max_bytes: usize,
) -> Result<String, WireTooLarge> {
    match raw {
        Some(raw) if is_tool => encode_raw_tool_rpc(id, &raw, sse, format, max_bytes),
        Some(raw) => Ok(super::rpc_result(id, &raw, sse)),
        None if is_tool => {
            if format == McpResultFormat::StructuredV1 {
                strip_duplicate_content(result);
            }
            encode_tool_rpc(id, result, sse, format, max_bytes)
        }
        None => Ok(encode_mcp_rpc(id, result, sse)),
    }
}

/// Attach SSE and negotiated format headers to successful MCP responses.
pub fn apply_wire_headers(response: &mut Response, sse: bool, format: McpResultFormat) {
    if !response.status().is_success() {
        return;
    }
    if sse {
        super::sse_headers(response);
    }
    if let Some(value) = format.header_value() {
        response
            .headers_mut()
            .insert(MCP_RESULT_FORMAT_HEADER, value);
    }
}

/// Encode a bounded MCP refusal body, stripping duplicate text in compact mode.
pub fn encode_bounded_refusal(
    id: &Value,
    (sse, format): (bool, McpResultFormat),
    mut refusal: Value,
    max_bytes: usize,
) -> String {
    if format == McpResultFormat::StructuredV1 {
        strip_duplicate_content(&mut refusal);
    }
    encode_tool_rpc(id, &refusal, sse, format, max_bytes)
        .unwrap_or_else(|_| encode_mcp_rpc(id, &refusal, sse))
}

fn encode_rpc_envelope(
    id: &Value,
    sse: bool,
    max_bytes: usize,
    write_result: impl FnOnce(&mut LimitedWriter) -> Result<usize, WireTooLarge>,
) -> Result<String, WireTooLarge> {
    let (pre, suf) = if sse {
        (SSE_OPEN, "}\n\n")
    } else {
        (JSON_OPEN, "}")
    };
    let mut w = LimitedWriter {
        buf: Vec::new(),
        max: max_bytes,
        overflow: false,
    };
    w.bytes(pre.as_bytes())?;
    w.json(id)?;
    w.bytes(RPC_RESULT_KEY.as_bytes())?;
    let extra_public = write_result(&mut w)?;
    w.bytes(suf.as_bytes())?;
    if w.buf.len().saturating_add(extra_public) > max_bytes {
        return Err(WireTooLarge);
    }
    Ok(w.into_string())
}

fn encode_raw_tool_rpc(
    id: &Value,
    raw_data: &str,
    sse: bool,
    format: McpResultFormat,
    max_bytes: usize,
) -> Result<String, WireTooLarge> {
    let extra = if format == McpResultFormat::StructuredV1 {
        added_public_content_bytes(raw_data, None)
    } else {
        0
    };
    if raw_data.len().saturating_add(extra) > max_bytes {
        return Err(WireTooLarge);
    }
    encode_rpc_envelope(id, sse, max_bytes, |w| {
        if format == McpResultFormat::StructuredV1 {
            w.bytes(RAW_COMPACT_PRE.as_bytes())?;
        } else {
            w.bytes(RAW_PUBLIC_PRE.as_bytes())?;
            w.json(raw_data)?;
            w.bytes(RAW_PUBLIC_MID.as_bytes())?;
        }
        w.bytes(raw_data.as_bytes())?;
        w.bytes(b"}")?;
        Ok(extra)
    })
}

fn encode_tool_rpc(
    id: &Value,
    result: &Value,
    sse: bool,
    format: McpResultFormat,
    max_bytes: usize,
) -> Result<String, WireTooLarge> {
    if format == McpResultFormat::StructuredV1
        && let Some(obj) = result.as_object()
        && let Some(structured) = obj.get("structuredContent")
    {
        return encode_rpc_envelope(id, sse, max_bytes, |w| {
            write_compact_result(w, obj, structured)
        });
    }
    encode_rpc_envelope(id, sse, max_bytes, |w| {
        w.json(result)?;
        Ok(0)
    })
}

fn write_compact_result(
    w: &mut LimitedWriter,
    obj: &Map<String, Value>,
    structured: &Value,
) -> Result<usize, WireTooLarge> {
    w.bytes(b"{")?;
    let (mut first, mut existing) = (true, None);
    for (key, value) in obj {
        if key == "structuredContent" {
            continue;
        }
        if key == "content" {
            existing = value.as_array().map(Vec::len);
        }
        write_key(w, &mut first, key)?;
        w.json(value)?;
    }
    write_key(w, &mut first, "structuredContent")?;
    let sc_start = w.buf.len();
    w.json(structured)?;
    let sc_end = w.buf.len();
    w.bytes(b"}")?;
    let sc_str = std::str::from_utf8(&w.buf[sc_start..sc_end]).expect("JSON is UTF-8");
    Ok(added_public_content_bytes(sc_str, existing))
}

fn write_key(w: &mut LimitedWriter, first: &mut bool, key: &str) -> Result<(), WireTooLarge> {
    if !*first {
        w.bytes(b",")?;
    }
    *first = false;
    w.json(key)?;
    w.bytes(b":")
}

struct LimitedWriter {
    buf: Vec<u8>,
    max: usize,
    overflow: bool,
}

impl LimitedWriter {
    fn bytes(&mut self, bytes: &[u8]) -> Result<(), WireTooLarge> {
        self.write_all(bytes).map_err(|_| WireTooLarge)
    }
    fn json<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), WireTooLarge> {
        serde_json::to_writer(&mut *self, value).map_err(|_| WireTooLarge)
    }
    fn into_string(mut self) -> String {
        if self.buf.len() > ORDINARY_OUTPUT_BYTES {
            self.buf.shrink_to_fit();
        }
        String::from_utf8(self.buf).expect("JSON-RPC serialization is UTF-8")
    }
}

impl Write for LimitedWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.overflow || data.len() > self.max.saturating_sub(self.buf.len()) {
            self.overflow = true;
            self.buf = Vec::new();
            return Err(io::Error::other("MCP wire reply exceeds limit"));
        }
        let (needed, cap) = (self.buf.len() + data.len(), self.buf.capacity());
        if needed > cap {
            let target = needed.max(cap.saturating_mul(2)).min(self.max);
            self.buf
                .try_reserve_exact(target - self.buf.len())
                .map_err(|_| io::Error::other("MCP wire reply allocation failed"))?;
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
