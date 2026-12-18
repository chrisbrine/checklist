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
    let (limit, budget) = match tool {
        Some("message_send") => (MESSAGE_MCP_REQUEST_BYTES, MESSAGE_DECODE_BYTES),
        Some("review_record" | "review_draft_save" | "batch_review_record") => {
            (MAX_MCP_REQUEST_BYTES, MAX_DECODE_BYTES)
        }
        _ => (ORDINARY_MCP_REQUEST_BYTES, ORDINARY_MCP_DECODE_BYTES),
    };
    if frame.len() > limit || charge > budget {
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
