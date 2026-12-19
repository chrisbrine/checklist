use super::*;
use serde_json::json;

fn frame(method: &str, name: &str, len: usize) -> Vec<u8> {
    let mut frame = serde_json::to_vec(&json!({
        "jsonrpc":"2.0","id":1,"method":method,"params":{"name":name}
    }))
    .unwrap();
    frame.resize(len, b' ');
    frame
}

fn assert_exact_limit(method: &str, name: &str, limit: usize) {
    let mut request = frame(method, name, limit);
    assert!(decode_mcp_request(&request).is_ok(), "{method} {name}");
    request.push(b' ');
    assert!(decode_mcp_request(&request).is_err(), "{method} {name}");
}

#[test]
fn transfer_tools_get_the_server_four_mib_frame() {
    assert_eq!(TRANSFER_MCP_TOOLS.len(), 10);
    for name in TRANSFER_MCP_TOOLS {
        assert_eq!(
            mcp_tool_request_bytes(name),
            MAX_MCP_REQUEST_BYTES,
            "{name}"
        );
        assert_exact_limit("tools/call", name, MAX_MCP_REQUEST_BYTES);
    }
}

#[test]
fn review_message_and_ordinary_tools_keep_their_frames() {
    for name in REVIEW_MCP_TOOLS {
        assert_eq!(
            mcp_tool_request_bytes(name),
            MAX_MCP_REQUEST_BYTES,
            "{name}"
        );
        assert_exact_limit("tools/call", name, MAX_MCP_REQUEST_BYTES);
    }
    assert_eq!(mcp_tool_request_bytes("message_send"), 2 * MIB + 4 * KIB);
    assert_exact_limit("tools/call", "message_send", MESSAGE_MCP_REQUEST_BYTES);
    for name in [
        "work_submit",
        "work_release",
        "attachment_add",
        "task_context",
    ] {
        assert_eq!(mcp_tool_request_bytes(name), MIB, "{name}");
        assert_exact_limit("tools/call", name, ORDINARY_MCP_REQUEST_BYTES);
    }
}

#[test]
fn a_transfer_name_outside_tools_call_stays_ordinary() {
    assert_exact_limit("tools/list", "work_claim", ORDINARY_MCP_REQUEST_BYTES);
    assert_exact_limit("prompts/get", "batch_claim", ORDINARY_MCP_REQUEST_BYTES);
}

#[test]
fn no_tool_frame_passes_the_four_mib_ceiling() {
    let request = frame("tools/call", "work_claim", MAX_MCP_REQUEST_BYTES + 1);
    assert!(decode_mcp_request(&request).is_err());
}
