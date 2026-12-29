//! Negotiated internal single-representation MCP tool result framing (CL-724).

mod compact;
#[cfg(test)]
mod tests;

use crate::framing::{ChargedWriter, FrameBudget, FrameError, PROJECTION_CHUNK_BYTES};
use crate::limits::{ByteCounter, KIB, ORDINARY_OUTPUT_BYTES, encode_mcp_rpc};
use axum::{
    http::{HeaderMap, HeaderValue},
    response::Response,
};
use compact::write_compact_result;
use serde_json::Value;
use tokio::sync::OwnedSemaphorePermit;

pub const MCP_RESULT_FORMAT_HEADER: &str = "checklist-mcp-result-format";
const STRUCTURED_V1: &str = "structured-v1";
const REFUSAL_MAX_BYTES: usize = 16 * KIB;
const CONTENT_FIELD_LEN: usize = ",\"content\":[{\"type\":\"text\",\"text\":}]".len();
const CONTENT_BLOCK_SEP_LEN: usize = "{\"type\":\"text\",\"text\":},".len();
const CONTENT_BLOCK_END_LEN: usize = "{\"type\":\"text\",\"text\":}".len();

#[cfg(feature = "difftest-fixture")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WireTooLarge;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WireEncodeError {
    TooLarge,
    Busy,
}

impl From<FrameError> for WireEncodeError {
    fn from(e: FrameError) -> Self {
        match e {
            FrameError::Busy => Self::Busy,
            _ => Self::TooLarge,
        }
    }
}

pub struct ChargedWire {
    pub text: String,
    pub permit: Option<OwnedSemaphorePermit>,
}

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

pub fn negotiate_result_format(headers: &HeaderMap, modern: bool) -> Option<McpResultFormat> {
    let mut values = headers.get_all(MCP_RESULT_FORMAT_HEADER).iter();
    let Some(first) = values.next() else {
        return Some(McpResultFormat::LegacyDual);
    };
    let raw = first
        .to_str()
        .ok()
        .filter(|s| values.next().is_none() && !s.is_empty() && s.len() <= 64)?;
    let (mut matched, mut count) = (false, 0usize);
    for part in raw.split(',') {
        count += 1;
        let t = part.trim_matches([' ', '\t']);
        if count > 8 || !valid_token(t) {
            return None;
        }
        matched |= modern && t == STRUCTURED_V1;
    }
    Some(if matched {
        McpResultFormat::StructuredV1
    } else {
        McpResultFormat::LegacyDual
    })
}

fn valid_token(t: &str) -> bool {
    !t.is_empty()
        && t.len() <= 32
        && t.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn maybe_compact_tool_result(error: bool, data: Value, format: McpResultFormat) -> Value {
    if format == McpResultFormat::StructuredV1 {
        serde_json::json!({"isError": error, "structuredContent": data})
    } else {
        super::tool_result(error, data)
    }
}

fn strip_duplicate_content(result: &mut Value) {
    let Some(obj) = result
        .as_object_mut()
        .filter(|o| o.contains_key("structuredContent"))
    else {
        return;
    };
    if let Some(items) = obj.get_mut("content").and_then(Value::as_array_mut) {
        if items.len() > 1 {
            items.remove(0);
        } else {
            obj.remove("content");
        }
    }
}

fn added_public_content_bytes(structured: &str, existing: Option<usize>) -> usize {
    let mut counter = ByteCounter(0);
    let _ = serde_json::to_writer(&mut counter, structured);
    counter.0.saturating_add(match existing {
        None => CONTENT_FIELD_LEN,
        Some(0) => CONTENT_BLOCK_END_LEN,
        Some(_) => CONTENT_BLOCK_SEP_LEN,
    })
}

pub fn encode_mcp_output_budgeted(
    id: &Value,
    (sse, format): (bool, McpResultFormat),
    is_tool: bool,
    result: &mut Value,
    raw: Option<&str>,
    (max_bytes, budget): (usize, Option<&FrameBudget>),
) -> Result<ChargedWire, WireEncodeError> {
    match raw {
        Some(raw) if is_tool => encode_raw_tool_rpc(id, raw, (sse, format), max_bytes, budget),
        Some(raw) => encode_rpc_envelope(
            id,
            sse,
            (max_bytes, budget),
            raw.len().saturating_add(128),
            |w| {
                w.push(raw.as_bytes())?;
                Ok(0)
            },
        ),
        None if is_tool => {
            if format == McpResultFormat::StructuredV1 {
                strip_duplicate_content(result);
            }
            encode_tool_rpc(id, result, (sse, format), max_bytes, budget)
        }
        None => encode_rpc_envelope(id, sse, (max_bytes, budget), 0, |w| {
            w.push_json(result)?;
            Ok(0)
        }),
    }
}

#[cfg(feature = "difftest-fixture")]
pub fn encode_mcp_output(
    id: &Value,
    mode: (bool, McpResultFormat),
    is_tool: bool,
    result: &mut Value,
    raw: Option<String>,
    max_bytes: usize,
) -> Result<String, WireTooLarge> {
    encode_mcp_output_budgeted(id, mode, is_tool, result, raw.as_deref(), (max_bytes, None))
        .map(|w| w.text)
        .map_err(|_| WireTooLarge)
}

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

pub fn encode_bounded_refusal_budgeted(
    id: &Value,
    mode: (bool, McpResultFormat),
    mut refusal: Value,
    budget: Option<&FrameBudget>,
) -> ChargedWire {
    if mode.1 == McpResultFormat::StructuredV1 {
        strip_duplicate_content(&mut refusal);
    }
    encode_tool_rpc(id, &refusal, mode, REFUSAL_MAX_BYTES, budget).unwrap_or_else(|_| {
        let text = encode_tool_rpc(id, &refusal, mode, REFUSAL_MAX_BYTES, None)
            .map_or_else(|_| encode_mcp_rpc(id, &refusal, mode.0), |w| w.text);
        ChargedWire { text, permit: None }
    })
}

#[cfg(feature = "difftest-fixture")]
pub fn encode_bounded_refusal(
    id: &Value,
    mode: (bool, McpResultFormat),
    refusal: Value,
    _max_bytes: usize,
) -> String {
    encode_bounded_refusal_budgeted(id, mode, refusal, None).text
}

fn encode_rpc_envelope(
    id: &Value,
    sse: bool,
    (max_bytes, budget): (usize, Option<&FrameBudget>),
    hint_bytes: usize,
    write_result: impl FnOnce(&mut ChargedWriter<'_>) -> Result<usize, WireEncodeError>,
) -> Result<ChargedWire, WireEncodeError> {
    let (pre, suf) = if sse {
        (
            "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":",
            "}\n\n",
        )
    } else {
        ("{\"jsonrpc\":\"2.0\",\"id\":", "}")
    };
    let mut w = ChargedWriter::with_hint(budget, max_bytes, PROJECTION_CHUNK_BYTES, hint_bytes)?;
    w.push(pre.as_bytes())?;
    w.push_json(id)?;
    w.push(b",\"result\":")?;
    let extra_public = write_result(&mut w)?;
    w.push(suf.as_bytes())?;
    if w.as_slice().len().saturating_add(extra_public) > max_bytes {
        return Err(WireEncodeError::TooLarge);
    }
    let (bytes, permit) = w.finish(Some(ORDINARY_OUTPUT_BYTES))?;
    Ok(ChargedWire {
        text: String::from_utf8(bytes).expect("JSON-RPC serialization is UTF-8"),
        permit,
    })
}

fn encode_raw_tool_rpc(
    id: &Value,
    raw_data: &str,
    (sse, format): (bool, McpResultFormat),
    max_bytes: usize,
    budget: Option<&FrameBudget>,
) -> Result<ChargedWire, WireEncodeError> {
    let structured = format == McpResultFormat::StructuredV1;
    let extra = if structured {
        added_public_content_bytes(raw_data, None)
    } else {
        0
    };
    if raw_data.len().saturating_add(extra) > max_bytes {
        return Err(WireEncodeError::TooLarge);
    }
    let hint = raw_data
        .len()
        .saturating_mul(if structured { 1 } else { 2 })
        .saturating_add(192);
    encode_rpc_envelope(id, sse, (max_bytes, budget), hint, |w| {
        if structured {
            w.push(br#"{"isError":false,"structuredContent":"#)?;
        } else {
            w.push(br#"{"isError":false,"content":[{"type":"text","text":"#)?;
            w.push_json(raw_data)?;
            w.push(br#"}],"structuredContent":"#)?;
        }
        w.push(raw_data.as_bytes())?;
        w.push(b"}")?;
        Ok(extra)
    })
}

fn encode_tool_rpc(
    id: &Value,
    result: &Value,
    (sse, format): (bool, McpResultFormat),
    max_bytes: usize,
    budget: Option<&FrameBudget>,
) -> Result<ChargedWire, WireEncodeError> {
    encode_rpc_envelope(id, sse, (max_bytes, budget), 0, |w| {
        if format == McpResultFormat::StructuredV1
            && let Some(obj) = result.as_object()
            && let Some(structured) = obj.get("structuredContent")
        {
            write_compact_result(w, obj, structured)
        } else {
            w.push_json(result)?;
            Ok(0)
        }
    })
}
