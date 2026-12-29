use serde::de::Error;
use serde_json::Value;

const KIB: usize = 1024;
const MIB: usize = 1024 * KIB;
pub const ORDINARY_MCP_REQUEST_BYTES: usize = MIB;
pub const MESSAGE_MCP_REQUEST_BYTES: usize = 2 * MIB + 4 * KIB;
pub const MAX_MCP_REQUEST_BYTES: usize = 4 * MIB;
pub const ORDINARY_MCP_DECODE_BYTES: usize = 8 * MIB;
const MESSAGE_DECODE_BYTES: usize = 16 * MIB;
const MAX_DECODE_BYTES: usize = 8 * MAX_MCP_REQUEST_BYTES;

/// Review tools whose `tools/call` frame may use the 4 MiB allowance. The
/// server's command route uses the same list.
pub const REVIEW_MCP_TOOLS: [&str; 3] =
    ["review_record", "review_draft_save", "batch_review_record"];

/// Claim and transfer tools whose `tools/call` frame may use the 4 MiB
/// allowance on the MCP route only.
pub const TRANSFER_MCP_TOOLS: [&str; 10] = [
    "work_claim",
    "work_checkpoint",
    "work_scope_adjust",
    "work_takeover",
    "work_delegate",
    "work_handoff_offer",
    "work_handoff_accept",
    "work_child_accept",
    "batch_prepare",
    "batch_claim",
];

/// The one frame limit for an MCP `tools/call` by tool name. The server's
/// `/mcp` route and the local stdio pre-forward check both read it.
pub fn mcp_tool_request_bytes(name: &str) -> usize {
    if name == "message_send" {
        MESSAGE_MCP_REQUEST_BYTES
    } else if REVIEW_MCP_TOOLS.contains(&name) || TRANSFER_MCP_TOOLS.contains(&name) {
        MAX_MCP_REQUEST_BYTES
    } else {
        ORDINARY_MCP_REQUEST_BYTES
    }
}

fn mcp_decode_budget(limit: usize) -> usize {
    match limit {
        MESSAGE_MCP_REQUEST_BYTES => MESSAGE_DECODE_BYTES,
        MAX_MCP_REQUEST_BYTES => MAX_DECODE_BYTES,
        _ => ORDINARY_MCP_DECODE_BYTES,
    }
}
const MAX_DEPTH: usize = 64;
pub const MCP_JSON_NODE_BYTES: usize = 256;

// Match the /mcp request limits before the broker can resolve local paths.
pub fn decode_mcp_request(frame: &[u8]) -> Result<Value, serde_json::Error> {
    if frame.len() > MAX_MCP_REQUEST_BYTES {
        return Err(limit_error());
    }
    let frame = std::str::from_utf8(frame).map_err(serde_json::Error::custom)?;
    let charge = decoded_charge(frame)?;
    let request: Value = super::decode(frame.as_bytes())?;
    let tool = request["params"]["name"]
        .as_str()
        .filter(|_| request["method"] == "tools/call");
    let limit = tool.map_or(ORDINARY_MCP_REQUEST_BYTES, mcp_tool_request_bytes);
    if frame.len() > limit || charge > mcp_decode_budget(limit) {
        return Err(limit_error());
    }
    Ok(request)
}

fn decoded_charge(frame: &str) -> Result<usize, serde_json::Error> {
    let mut charge = frame.len() * 4;
    let mut depth = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    let mut atom = false;
    for byte in frame.bytes() {
        if quoted {
            quoted = escaped || byte != b'"';
            escaped = !escaped && byte == b'\\';
            continue;
        }
        let (start, boundary) = match byte {
            b'{' | b'[' => {
                depth += 1;
                (true, true)
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                (false, true)
            }
            b'"' => {
                quoted = true;
                (true, true)
            }
            b' ' | b'\n' | b'\t' | b'\r' | b':' | b',' => (false, true),
            _ => (!atom, false),
        };
        atom = !boundary;
        charge += usize::from(start) * MCP_JSON_NODE_BYTES;
        if depth > MAX_DEPTH || charge > MAX_DECODE_BYTES {
            return Err(limit_error());
        }
    }
    Ok(charge)
}

fn limit_error() -> serde_json::Error {
    serde_json::Error::custom("Checklist JSON request exceeds the limit")
}

pub fn mcp_id_fast_strict(text: &str, id: Option<&Value>, params_raw: Option<&str>) -> bool {
    match id {
        None | Some(Value::String(_) | Value::Bool(_)) => true,
        Some(Value::Number(n)) => {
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

const EMPTY_RAW_RESULT_LEN: usize =
    r#"{"isError":false,"content":[{"type":"text","text":""}],"structuredContent":}"#.len();
const JSON_INBOX_OVERHEAD: usize =
    r#"{"jsonrpc":"2.0","id":,"result":}"#.len() + EMPTY_RAW_RESULT_LEN;
const SSE_INBOX_OVERHEAD: usize =
    "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":,\"result\":}\n\n".len()
        + EMPTY_RAW_RESULT_LEN;

pub struct ByteCounter(pub usize);

impl std::io::Write for ByteCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub fn mcp_inbox_budget(total_bytes: usize, id: &Value, sse: bool) -> usize {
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
    id: &'a Value,
    result: &'a Value,
}

pub fn encode_mcp_rpc(id: &Value, result: &Value, sse: bool) -> String {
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
    if out.len() > MAX_MCP_REQUEST_BYTES {
        out.shrink_to_fit();
    }
    out
}

#[cfg(test)]
#[path = "mcp_tests.rs"]
mod tests;
