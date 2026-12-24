//! Pure JSON-RPC 2.0 protocol helpers shared by the MCP stdio shim (CL-638, CL-723).

use checklist_client_transport::mcp::{
    PROTOCOL, instructions::session_instructions, rpc_error, unknown_outcome,
};
use serde_json::{Value, json};
use std::io;
use uuid::Uuid;

/// Parameters for building a stdio shim MCP `initialize` reply.
#[derive(Clone, Copy, Debug)]
pub struct ShimInitConfig {
    pub disconnected_notice: &'static str,
    pub server_version: &'static str,
    pub connected: bool,
    pub needs_proof: bool,
    pub list_changed: bool,
    pub resources: bool,
}

/// Result of preflighting a decoded stdio JSON-RPC request before broker routing.
pub enum Preflight {
    Reply(Option<Value>),
    Route,
}

/// Build the stdio shim `initialize` reply, including challenge-proof text only when
/// `cfg.needs_proof` is true (pre-binding Mac `Mode::Pending` and Mac `Mode::Shared`).
pub fn initialize_reply(
    request: &Value,
    id: Value,
    initialized: &mut bool,
    cfg: ShimInitConfig,
) -> Option<Value> {
    let Some(requested) = request["params"]["protocolVersion"].as_str() else {
        return Some(rpc_error(id, -32602, "Missing protocolVersion"));
    };
    let version = match requested {
        "2025-03-26" | "2025-11-25" | PROTOCOL => requested,
        _ => PROTOCOL,
    };
    *initialized = true;
    let instructions = if cfg.connected {
        session_instructions(cfg.needs_proof)
    } else {
        format!(
            "{} {}",
            session_instructions(false),
            cfg.disconnected_notice
        )
    };
    let tools = if cfg.list_changed {
        json!({"listChanged": true})
    } else {
        json!({})
    };
    let mut capabilities = json!({"tools": tools});
    if cfg.resources {
        capabilities["resources"] = json!({});
    }
    Some(json!({"jsonrpc": "2.0", "id": id, "result": {
        "protocolVersion": version,
        "serverInfo": {"name": "Checklist", "version": cfg.server_version},
        "capabilities": capabilities,
        "instructions": instructions
    }}))
}

fn is_valid_rpc_envelope(request: &Value, id: &Value) -> bool {
    let method = request["method"].as_str().unwrap_or("");
    let valid_id = request.get("id").is_none() || id.is_string() || id.is_i64() || id.is_u64();
    request["jsonrpc"] == "2.0" && !method.is_empty() && valid_id
}

/// Validate a stdio JSON-RPC request and handle `initialize`, `ping`, notifications,
/// uninitialized calls, and unsupported methods locally before routing to the broker.
pub fn preflight_request(
    request: &Value,
    initialized: &mut bool,
    init_cfg: impl FnOnce() -> ShimInitConfig,
) -> Preflight {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    if !is_valid_rpc_envelope(request, &id) {
        return Preflight::Reply(Some(rpc_error(Value::Null, -32600, "Invalid Request")));
    }
    if request.get("id").is_none() {
        return Preflight::Reply(None);
    }
    let method = request["method"].as_str().unwrap_or("");
    if method == "initialize" {
        return Preflight::Reply(initialize_reply(request, id, initialized, init_cfg()));
    }
    if !*initialized
        && request["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] != PROTOCOL
    {
        return Preflight::Reply(Some(rpc_error(
            id,
            -32002,
            "MCP connection has not initialized",
        )));
    }
    if method == "ping" {
        return Preflight::Reply(Some(json!({"jsonrpc": "2.0", "id": id, "result": {}})));
    }
    if !matches!(
        method,
        "tools/list" | "tools/call" | "resources/list" | "resources/read"
    ) {
        return Preflight::Reply(Some(rpc_error(id, -32601, "Method not found")));
    }
    Preflight::Route
}

/// Validate that a broker reply is a well-formed JSON-RPC 2.0 response matching `id`.
pub fn validate_broker_response(response: &Value, id: &Value) -> io::Result<()> {
    if response["jsonrpc"] != "2.0"
        || response["id"] != *id
        || response.get("result").is_some() == response["error"].is_object()
    {
        return Err(io::Error::other("invalid Checklist broker response"));
    }
    Ok(())
}

/// Convert a broker exchange result into a shim reply and reconnect flag, preserving
/// unknown-outcome receipts whenever a write command ID was already dispatched or named.
pub fn exchange_outcome(
    request_id: Value,
    reply: io::Result<Option<Value>>,
    cancelled: bool,
    command: Option<Uuid>,
) -> io::Result<(Option<Value>, bool)> {
    match reply {
        Ok(value) => Ok((value, false)),
        Err(error) if cancelled => {
            eprintln!("Checklist cancelled call lost its broker connection: {error}");
            Ok((None, true))
        }
        Err(error) => {
            let command = command.ok_or(error)?;
            Ok((Some(unknown_outcome(request_id, command)), true))
        }
    }
}
