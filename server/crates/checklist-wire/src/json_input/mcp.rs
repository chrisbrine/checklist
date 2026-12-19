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

#[cfg(test)]
#[path = "mcp_tests.rs"]
mod tests;
