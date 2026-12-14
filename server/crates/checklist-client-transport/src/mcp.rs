pub mod asset;
pub mod asset_input;
pub mod intent;
pub mod project_asset;

use crate::{
    Error, FRAME_BYTES,
    http::{media_type, read_json, send, with_json},
    sse::Sse,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{RequestBuilder, Response, StatusCode};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

pub const PROTOCOL: &str = "2026-07-28";

pub async fn post(
    request: RequestBuilder,
    id: &Value,
    method: &str,
    params: &Value,
    budget: Duration,
    deadline: Option<Instant>,
) -> Result<Value, Error> {
    let body = request_body(id, method, params)?;
    let mut request = request
        .timeout(budget)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", PROTOCOL)
        .header("mcp-method", method);

    let name = match method {
        "tools/call" | "prompts/get" => Some("name"),
        "resources/read" => Some("uri"),
        _ => None,
    };
    if let Some(field) = name {
        let value = params[field]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 4096)
            .ok_or(Error::Invalid("missing MCP name or resource URI"))?;
        request = request.header("mcp-name", header_value(value));
    }
    let request = with_json(request, &body)?;
    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        return Err(Error::Network);
    }
    read_response(id, send(request).await?).await
}

pub fn request_body(id: &Value, method: &str, params: &Value) -> Result<Value, Error> {
    let mut params = params.clone();
    let meta = &mut params["_meta"];
    if !meta.is_null() && !meta.is_object() {
        return Err(Error::Invalid("invalid request metadata"));
    }
    // Provider thread IDs are corroboration for the local supervisor only.
    // They do not select an issuer on the server.
    if let Some(meta) = meta.as_object_mut() {
        meta.remove("threadId");
    }
    meta["io.modelcontextprotocol/protocolVersion"] = json!(PROTOCOL);
    meta["io.modelcontextprotocol/clientInfo"] =
        json!({"name":"Checklist","version":env!("CARGO_PKG_VERSION")});
    meta["io.modelcontextprotocol/clientCapabilities"] = json!({});
    Ok(json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}))
}

async fn read_response(id: &Value, response: Response) -> Result<Value, Error> {
    let status = response.status();
    if status.is_redirection()
        || status.is_server_error()
        || matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
    {
        return Err(Error::Http(status));
    }
    if status.is_success() && media_type(&response, "text/event-stream") {
        return read_sse(id, response).await;
    }
    if !media_type(&response, "application/json") {
        return Err(Error::Http(status));
    }
    validate_response(id, read_json(response).await?)
}

async fn read_sse(id: &Value, response: Response) -> Result<Value, Error> {
    let mut stream = Sse::new(response, FRAME_BYTES)?;
    while let Some(frame) = stream.next().await? {
        let response: Value =
            serde_json::from_str(&frame.data).map_err(|_| Error::Protocol("invalid MCP event"))?;
        if response.get("id").is_some() || response["method"].as_str().is_none() {
            return validate_response(id, response);
        }
    }
    Err(Error::Network)
}

fn validate_response(id: &Value, response: Value) -> Result<Value, Error> {
    let result = response.get("result").is_some();
    let error = response["error"].is_object();
    if response["jsonrpc"] != "2.0" || &response["id"] != id || result == error {
        return Err(Error::Protocol(
            "invalid MCP response or request ID mismatch",
        ));
    }
    Ok(response)
}

fn header_value(value: &str) -> String {
    if value.trim_matches([' ', '\t']) == value
        && value.bytes().all(|b| matches!(b, b'\t' | b' '..=b'~'))
        && !(value.starts_with("=?base64?") && value.ends_with("?="))
    {
        value.to_owned()
    } else {
        format!("=?base64?{}?=", STANDARD.encode(value))
    }
}

pub fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc":"2.0", "id":id, "error":{"code":code, "message":message}})
}

pub fn tool_error(id: Value, code: &str, message: &str, command: Option<Uuid>) -> Value {
    tool_error_details(id, code, message, json!({}), command)
}

pub fn tool_error_details(
    id: Value,
    code: &str,
    message: &str,
    details: Value,
    command: Option<Uuid>,
) -> Value {
    let mut data = json!({"error":{"code":code,"message":message,"details":details}});
    if let Some(command) = command {
        data["command_id"] = json!(command);
        data["command_outcome"] = json!("unknown");
    }
    let reply = json!({"jsonrpc":"2.0", "id":id, "result":{
        "isError":true, "content":[{"type":"text","text":message}], "structuredContent":data
    }});
    let cmd = command.map(|id| id.to_string());
    checklist_domain::error_recovery::decorate_client_reply(reply, cmd.as_deref())
}

pub fn unknown_outcome(id: Value, command: Uuid) -> Value {
    let text = format!(
        "Command {command} outcome unknown. Check its receipt or reuse this ID with the original arguments."
    );
    tool_error(id, "COMMAND_OUTCOME_UNKNOWN", &text, Some(command))
}

pub fn setup_result(value: Value) -> Value {
    json!({"isError":false,"content":[{"type":"text","text":value.to_string()}],"structuredContent":value})
}

pub const SOURCE_TOOL: &str = "work_source_capture";

pub fn source_tool() -> Value {
    json!({
            "name":SOURCE_TOOL,
            "description":"Capture the enrolled Git workspace for the current implementation attempt. Use the project-scoped ticket key or internal task ID, the attempt UUID and both current revisions. Nonignored untracked files are automatic. If accepted, use operation_wait with the returned operation_id and project_id on this broker.",
            "inputSchema":{"type":"object","additionalProperties":false,
                "required":["project_id","task_id","attempt_id","ticket_revision","attempt_revision"],
                "properties":{
                    "project_id":{"type":"string"},
                    "task_id":{"type":"string","description":"Exact ticket key in this project or the internal ID from the claim."},
                    "attempt_id":{"type":"string","format":"uuid"},
                    "ticket_revision":{"type":"integer","minimum":1},
                    "attempt_revision":{"type":"integer","minimum":1},
                    "additional_paths":{"type":"array","maxItems":crate::source::MAX_SOURCE_FILES,
                        "description":"Optional extra files, including ignored files. Use workspace-relative paths such as src/file.rs, with / separators and no empty, dot, parent or .git components.",
                        "items":{"type":"string","minLength":1,"maxLength":1024}}
                }
            },
            "annotations":{"readOnlyHint":false,"destructiveHint":false,"idempotentHint":false,"openWorldHint":false}
    })
}
