pub mod asset;
pub mod asset_input;
pub mod instructions;
pub mod intent;
pub mod listing;
pub mod project_asset;

use crate::{
    Error, FRAME_BYTES,
    http::{media_type, read_json, send, with_json},
    sse::Sse,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{RequestBuilder, Response, StatusCode};
use serde::{Serialize, Serializer, ser::SerializeMap};
use serde_json::{Map, Value, json};
use std::{borrow::Cow, time::Duration};
use tokio::time::Instant;
use uuid::Uuid;

pub const PROTOCOL: &str = "2026-07-28";
const META_PROTOCOL: &str = "io.modelcontextprotocol/protocolVersion";
const META_CLIENT_INFO: &str = "io.modelcontextprotocol/clientInfo";
const META_CLIENT_CAPS: &str = "io.modelcontextprotocol/clientCapabilities";

pub async fn post(
    request: RequestBuilder, id: &Value, method: &str, params: &Value,
    budget: Duration, deadline: Option<Instant>,
) -> Result<Value, Error> {
    let body = request_body(id, method, params)?;
    let mut request = request
        .timeout(budget)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", PROTOCOL)
        .header("mcp-method", method);
    let name = match method { "tools/call" | "prompts/get" => Some("name"), "resources/read" => Some("uri"), _ => None };
    if let Some(field) = name {
        let value = params[field].as_str().filter(|s| !s.is_empty() && s.len() <= 4096)
            .ok_or(Error::Invalid("missing MCP name or resource URI"))?;
        request = request.header("mcp-name", header_value(value).as_ref());
    }
    let request = with_json(request, &body)?;
    if deadline.is_some_and(|deadline| Instant::now() >= deadline) { return Err(Error::Network); }
    read_response(id, send(request).await?).await
}
#[derive(Serialize)]
pub struct RequestBody<'a> { jsonrpc: &'static str, id: &'a Value, method: &'a str, params: BorrowedParams<'a> }
struct BorrowedParams<'a> { fields: Option<&'a Map<String, Value>>, meta: Option<&'a Map<String, Value>> }
struct BorrowedMeta<'a>(Option<&'a Map<String, Value>>);
#[derive(Serialize)]
struct ClientInfo { name: &'static str, version: &'static str }
struct EmptyObject;
impl Serialize for EmptyObject {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> { s.serialize_map(Some(0))?.end() }
}
impl Serialize for BorrowedMeta<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        for (key, value) in self.0.into_iter().flatten().filter(|(k, _)| {
            !matches!(k.as_str(), "threadId" | META_PROTOCOL | META_CLIENT_INFO | META_CLIENT_CAPS)
        }) {
            map.serialize_entry(key, value)?;
        }
        map.serialize_entry(META_PROTOCOL, PROTOCOL)?;
        map.serialize_entry(META_CLIENT_INFO, &ClientInfo { name: "Checklist", version: env!("CARGO_PKG_VERSION") })?;
        map.serialize_entry(META_CLIENT_CAPS, &EmptyObject)?;
        map.end()
    }
}
impl Serialize for BorrowedParams<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        for (key, value) in self.fields.into_iter().flatten().filter(|(k, _)| *k != "_meta") {
            map.serialize_entry(key, value)?;
        }
        map.serialize_entry("_meta", &BorrowedMeta(self.meta))?;
        map.end()
    }
}
/// Build a zero-clone serializable MCP JSON-RPC request envelope.
pub fn request_body<'a>(id: &'a Value, method: &'a str, params: &'a Value) -> Result<RequestBody<'a>, Error> {
    let fields = match params {
        Value::Null => None,
        Value::Object(fields) => Some(fields),
        _ => return Err(Error::Invalid("invalid request params")),
    };
    // Provider thread IDs are corroboration for the local supervisor only.
    // They do not select an issuer on the server.
    let meta = match fields.and_then(|map| map.get("_meta")) {
        None | Some(Value::Null) => None,
        Some(Value::Object(meta)) => Some(meta),
        Some(_) => return Err(Error::Invalid("invalid request metadata")),
    };
    Ok(RequestBody { jsonrpc: "2.0", id, method, params: BorrowedParams { fields, meta } })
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

fn header_value(value: &str) -> Cow<'_, str> {
    if value.trim_matches([' ', '\t']) == value
        && value.bytes().all(|b| matches!(b, b'\t' | b' '..=b'~'))
        && !(value.starts_with("=?base64?") && value.ends_with("?="))
    {
        Cow::Borrowed(value)
    } else {
        Cow::Owned(format!("=?base64?{}?=", STANDARD.encode(value)))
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
    unknown_outcome_for(id, command, None, None)
}

pub fn unknown_outcome_for(
    id: Value,
    command: Uuid,
    method: Option<&str>,
    project_id: Option<&str>,
) -> Value {
    let text = format!(
        "Command {command} outcome unknown. Check its receipt or reuse this ID with the original arguments."
    );
    let mut reply = tool_error(id, "COMMAND_OUTCOME_UNKNOWN", &text, Some(command));
    let safe_id = |s: &str| !s.is_empty() && s.len() <= 512 && s.trim() == s && !s.bytes().any(|b| b < 0x20 || b == 0x7f);
    let method = method.filter(|m| safe_id(m));
    let project = project_id.filter(|p| safe_id(p));
    let mut read_args = json!({"command_id": command});
    if let Some(p) = project {
        read_args["project_id"] = json!(p);
        if reply["result"]["structuredContent"]["recovery"]["next_action"]["tool"] == "command_status" {
            reply["result"]["structuredContent"]["recovery"]["next_action"]["arguments"]["project_id"] = json!(p);
        }
    }
    let mut rec = json!({
        "outcome": "uncertain", "definitive": false, "command_id": command,
        "identity_scope": {"audience": "agent"},
        "next_read": {"tool": "command_status", "kind": "read", "arguments": read_args,
            "description": "Read the durable command receipt without re-executing or duplicating the write."},
        "stop_condition": {"stop": false, "reason": "reconcile_before_retry",
            "action": "Reconcile once with command_status or the target read before retrying. Reuse command_id only with identical arguments; omit command_id for a new intent only after confirming non-application. Do not schedule background polling."}
    });
    if let Some(m) = method { rec["method"] = json!(m); }
    if let Some(p) = project { rec["project_id"] = json!(p); }
    reply["result"]["structuredContent"]["reconciliation"] = rec;
    reply
}

pub fn setup_result(value: Value) -> Value {
    json!({"isError":false,"content":[{"type":"text","text":value.to_string()}],"structuredContent":value})
}

pub const SOURCE_TOOL: &str = "work_source_capture";

pub fn source_tool() -> Value {
    json!({
            "name":SOURCE_TOOL,
            "description":instructions::labelled(SOURCE_TOOL, "Capture the enrolled Git workspace for your implementation attempt (ticket key or task ID, attempt UUID and both current revisions) and return the capture_id and sha256 that work_submit cites. Nonignored untracked files are included. Unlike attachment_add, it records the source tree."),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_body_serializes_borrowed_params_strips_thread_id_and_avoids_duplicate_meta() {
        let id = json!(7);
        let params = json!({
            "name": "task_get",
            "arguments": {"project_id": "p", "task_id": "t"},
            "_meta": {
                "threadId": "local-only",
                "checklist/command-id": "cmd-1",
                META_PROTOCOL: "stale",
                META_CLIENT_INFO: {"name": "Other"},
                META_CLIENT_CAPS: {"extra": true},
            }
        });
        let raw =
            serde_json::to_string(&request_body(&id, "tools/call", &params).unwrap()).unwrap();
        assert_eq!(raw.matches(META_PROTOCOL).count(), 1);
        assert_eq!(raw.matches(META_CLIENT_INFO).count(), 1);
        assert_eq!(raw.matches(META_CLIENT_CAPS).count(), 1);
        let wire: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(wire["jsonrpc"], "2.0");
        assert_eq!(wire["id"], 7);
        assert_eq!(wire["method"], "tools/call");
        assert_eq!(wire["params"]["arguments"], params["arguments"]);
        assert!(wire["params"]["_meta"].get("threadId").is_none());
        assert_eq!(wire["params"]["_meta"]["checklist/command-id"], "cmd-1");
        assert_eq!(wire["params"]["_meta"][META_PROTOCOL], PROTOCOL);
        assert_eq!(wire["params"]["_meta"][META_CLIENT_CAPS], json!({}));

        let bad = json!({"_meta": 123});
        assert_eq!(
            request_body(&id, "tools/call", &bad).err(),
            Some(Error::Invalid("invalid request metadata"))
        );

        let null_params =
            serde_json::to_value(request_body(&id, "ping", &Value::Null).unwrap()).unwrap();
        assert_eq!(null_params["params"]["_meta"][META_PROTOCOL], PROTOCOL);
    }

    #[test]
    fn request_body_refuses_params_that_are_not_an_object() {
        let id = json!(7);
        for params in [json!([1, 2]), json!("task_get"), json!(3), json!(true)] {
            assert_eq!(request_body(&id, "tools/call", &params).err(), Some(Error::Invalid("invalid request params")), "{params}");
        }
    }

    #[test]
    fn unknown_outcome_for_attaches_reconciliation_without_leaking_invalid_scope() {
        let cmd = Uuid::from_u128(17);
        let reply = unknown_outcome_for(json!(1), cmd, Some("task_edit"), Some("proj-1"));
        let rec = &reply["result"]["structuredContent"]["reconciliation"];
        assert_eq!(rec["outcome"], "uncertain");
        assert_eq!(rec["definitive"], false);
        assert_eq!(rec["method"], "task_edit");
        assert_eq!(rec["project_id"], "proj-1");
        assert_eq!(rec["next_read"]["tool"], "command_status");
        assert_eq!(rec["next_read"]["arguments"], json!({"command_id": cmd, "project_id": "proj-1"}));
        let bad = unknown_outcome_for(json!(2), cmd, Some("bad\nsecret"), Some("bad\x00proj"));
        let brec = &bad["result"]["structuredContent"]["reconciliation"];
        assert!(brec.get("method").is_none() && brec.get("project_id").is_none());
    }
}
