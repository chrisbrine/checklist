use super::{Registry, bearer, commands, no_store, single};
use crate::object_routes::{AttachmentCommand, ObjectCommands};
use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::{Request, State},
    http::{Extensions, HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use checklist_domain::identity::{Audience, Permission};
use checklist_store::{
    Error,
    activity::HistoryQuery,
    admission::CommandId,
    communication::{InboxBudget, pickup_actions},
    identity::{
        ActivityAuthority, AgentAction, AuthError, CommunicationProjection, CommunicationRead,
        Mutation, ReceiptLocator, Subject,
    },
    projects::ReadError,
};
use serde::Deserialize;
use serde_json::{Map, Value, json, value::RawValue};
use std::{
    collections::BTreeMap,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use uuid::Uuid;

const MODERN: &str = "2026-07-28";
const LEGACY: [&str; 2] = ["2025-11-25", "2025-03-26"];
const IDLE: Duration = Duration::from_secs(1800);
const SESSION_LIMIT: usize = 128;
const STATUS_URI: &str = "checklist://service/status";
const PROJECTS_URI: &str = "checklist://projects";

const READS: &[&str] = &[
    "project_list",
    "project_resolve",
    "project_settings_get",
    "policy_get",
    "policy_preview",
    "taxonomy_get",
    "task_list",
    "task_get",
    "task_context",
    "epic_list",
    "triage_list",
    "relation_list",
    "session_inbox",
    "session_list",
    "message_delivery_list",
    "review_context",
    "review_prepare",
    "review_request_get",
    "history_list",
    "work_health_get",
    "batch_list",
    "batch_get",
    "review_batch_inputs",
    "import_receipt_get",
    "ticket_cleanup_receipts",
    "cleanup_job_list",
    "cleanup_job_get",
    "backup_retention_status",
    "command_status",
    "operation_get",
    "operation_wait",
];

#[derive(Default)]
pub(super) struct Sessions(Mutex<BTreeMap<Uuid, Session>>);

struct Session {
    issuer: String,
    generation: i64,
    protocol: &'static str,
    touched: Instant,
}

impl Sessions {
    fn open(&self, subject: &Subject, protocol: &'static str) -> Result<Uuid, Error> {
        let mut sessions = self.0.lock().map_err(|_| Error::Conflict)?;
        sessions.retain(|_, session| session.touched.elapsed() < IDLE);
        if sessions.len() >= SESSION_LIMIT {
            return Err(Error::Conflict);
        }
        let id = Uuid::new_v4();
        sessions.insert(
            id,
            Session {
                issuer: subject.issuer_id().into(),
                generation: subject.generation(),
                protocol,
                touched: Instant::now(),
            },
        );
        Ok(id)
    }

    fn check(&self, headers: &HeaderMap, subject: &Subject, close: bool) -> Result<(), Error> {
        let id = single(headers, "mcp-session-id")?
            .ok_or(Error::NotFound)?
            .parse::<Uuid>()
            .map_err(|_| Error::NotFound)?;
        let protocol = single(headers, "mcp-protocol-version")?;
        let mut sessions = self.0.lock().map_err(|_| Error::Conflict)?;
        let session = sessions.get_mut(&id).ok_or(Error::NotFound)?;
        if session.issuer != subject.issuer_id()
            || session.generation != subject.generation()
            || session.touched.elapsed() >= IDLE
        {
            return Err(Error::NotFound);
        }
        if protocol.is_some_and(|protocol| protocol != session.protocol) {
            return Err(Error::InvalidInput);
        }
        if close {
            sessions.remove(&id);
        } else {
            session.touched = Instant::now();
        }
        Ok(())
    }
}

pub(super) fn router(registry: Registry) -> Router {
    Router::new()
        .route("/mcp", post(exchange).delete(close))
        .with_state(registry)
}

pub(super) fn stream_router(registry: Registry) -> Router {
    Router::new()
        .route("/mcp", get(legacy_stream))
        .with_state(registry)
}

pub(super) fn protect(registry: Registry, router: Router) -> Router {
    router.route_layer(middleware::from_fn(move |request: Request, next: Next| {
        let registry = registry.clone();
        let headers = request.headers().clone();
        async move {
            match authenticate(&registry, &headers).await {
                Ok(_) => next.run(request).await,
                Err(AuthError::Unauthenticated) => StatusCode::UNAUTHORIZED.into_response(),
                Err(AuthError::Store(Error::Unauthorized)) => StatusCode::FORBIDDEN.into_response(),
                Err(AuthError::Store(Error::InvalidInput)) => {
                    StatusCode::BAD_REQUEST.into_response()
                }
                Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            }
        }
    }))
}

async fn authenticate<'a>(
    registry: &Registry,
    headers: &'a HeaderMap,
) -> Result<(&'a str, Subject), AuthError> {
    if single(headers, "origin")?.is_some_and(|origin| origin != registry.0.config.origin.as_str())
    {
        return Err(Error::Unauthorized.into());
    }
    let access = bearer(headers)?;
    if !access.starts_with("agent.access.") {
        return Err(AuthError::Unauthenticated);
    }
    let subject = registry
        .0
        .config
        .identity
        .authenticate(access, Audience::Agent)
        .await?;
    Ok((access, subject))
}

async fn close(State(registry): State<Registry>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    if single(&parts.headers, "mcp-protocol-version")
        .ok()
        .flatten()
        == Some(MODERN)
    {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let result = async {
        let (_, subject) = authenticate(&registry, &parts.headers).await?;
        registry.0.mcp.check(&parts.headers, &subject, true)?;
        Ok(())
    }
    .await;
    match result {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => registry.reject(&parts.extensions, error),
    }
}

async fn legacy_stream(State(registry): State<Registry>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    if single(&parts.headers, "mcp-protocol-version")
        .ok()
        .flatten()
        == Some(MODERN)
    {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let (access, subject) = match authenticate(&registry, &parts.headers).await {
        Ok(value) => value,
        Err(error) => return registry.reject(&parts.extensions, error),
    };
    if let Err(error) = registry.0.mcp.check(&parts.headers, &subject, false) {
        return registry.reject(&parts.extensions, error.into());
    }
    let check = {
        let access = std::sync::Arc::<str>::from(access);
        let headers = std::sync::Arc::new(parts.headers);
        crate::activity::StreamAuthority::new(move || {
            let (registry, access, headers) = (registry.clone(), access.clone(), headers.clone());
            async move {
                registry.0.config.identity.authenticate(&access, Audience::Agent).await
                    .is_ok_and(|subject| registry.0.mcp.check(&headers, &subject, false).is_ok())
            }
        })
    };
    let body = Body::from_stream(futures_util::stream::unfold(
        (check.clone(), true),
        |(check, first)| async move {
            if !first {
                tokio::time::sleep(crate::activity::HEARTBEAT).await;
            }
            let allowed = tokio::time::timeout(crate::activity::SEND_BUDGET, check.check())
                .await.ok()?;
            allowed.then_some((
                Ok::<_, std::convert::Infallible>(Bytes::from_static(b": heartbeat\n\n")),
                (check, false),
            ))
        },
    ));
    let mut response = Response::new(body);
    response.extensions_mut().insert(check);
    sse_headers(&mut response);
    response
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rpc<'a> {
    jsonrpc: &'a str,
    id: Option<Value>,
    method: &'a str,
    #[serde(borrow)]
    params: Option<&'a RawValue>,
}

async fn exchange(State(registry): State<Registry>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let ext = &parts.extensions;
    let headers = &parts.headers;
    let (access, subject) = match authenticate(&registry, headers).await {
        Ok(result) => result,
        Err(error) => return registry.reject(ext, error),
    };
    let invalid = || {
        rpc_error(
            &registry,
            ext,
            None,
            -32600,
            "Invalid request",
            StatusCode::BAD_REQUEST,
        )
    };
    if parts.uri.query().is_some()
        || single(headers, "content-type")
            .ok()
            .flatten()
            .and_then(|value| value.split(';').next())
            .map(str::trim)
            != Some("application/json")
    {
        return invalid();
    }
    let version = match single(headers, "mcp-protocol-version") {
        Ok(version) if version.is_none_or(|value| value == MODERN || LEGACY.contains(&value)) => {
            version
        }
        _ => return invalid(),
    };
    let limit = if single(headers, "mcp-name").ok().flatten() == Some("message_send") {
        516 * 1024
    } else {
        256 * 1024
    };
    let Ok(bytes) = to_bytes(body, limit).await else {
        return registry.fail(
            ext,
            StatusCode::PAYLOAD_TOO_LARGE,
            "PAYLOAD_TOO_LARGE",
            json!({}),
        );
    };
    if crate::base::limits::decoded_json_charge(&bytes, 2 * 1024 * 1024).is_err() {
        return registry.fail(
            ext,
            StatusCode::PAYLOAD_TOO_LARGE,
            "PAYLOAD_TOO_LARGE",
            json!({}),
        );
    }
    if serde_json::from_slice::<crate::identity::StrictJson>(&bytes).is_err() {
        return rpc_error(
            &registry,
            ext,
            None,
            -32700,
            "Invalid JSON",
            StatusCode::BAD_REQUEST,
        );
    }
    let Ok(rpc) = serde_json::from_slice::<Rpc<'_>>(&bytes) else {
        return invalid();
    };
    if rpc.jsonrpc != "2.0"
        || rpc
            .id
            .as_ref()
            .is_some_and(|id| !id.is_string() && !id.is_i64() && !id.is_u64())
    {
        return invalid();
    }
    let raw = rpc.params.map_or("{}", RawValue::get);
    let Ok(params) = serde_json::from_str::<Map<String, Value>>(raw) else {
        return rpc_error(
            &registry,
            ext,
            rpc.id,
            -32602,
            "Invalid params",
            StatusCode::BAD_REQUEST,
        );
    };
    let params = Value::Object(params);
    if version == Some(MODERN) {
        if !modern_headers(headers, rpc.method, &params) {
            return rpc_error(
                &registry,
                ext,
                rpc.id,
                -32602,
                "Invalid protocol headers",
                StatusCode::BAD_REQUEST,
            );
        }
    } else if rpc.method == "initialize" {
        return initialize(&registry, ext, headers, &subject, rpc.id, &params);
    } else if let Err(error) = registry.0.mcp.check(headers, &subject, false) {
        return registry.reject(ext, error.into());
    }
    let Some(id) = rpc.id else {
        return StatusCode::ACCEPTED.into_response();
    };
    let only_sse = accepts_only_sse(headers);
    let mut output = ToolOutput::default();
    let result = match rpc.method {
        "ping" => json!({}),
        "tools/list" => {
            if params.get("cursor").is_some() {
                return rpc_error(
                    &registry,
                    ext,
                    Some(id),
                    -32602,
                    "Invalid cursor",
                    StatusCode::BAD_REQUEST,
                );
            }
            match registry.catalog(access).await {
                Ok(tools) => json!({"tools":tools}),
                Err(error) => return registry.reject(ext, error),
            }
        }
        "tools/call" => {
            let Some(name) = params["name"].as_str() else {
                return rpc_error(
                    &registry,
                    ext,
                    Some(id),
                    -32602,
                    "Invalid tool name",
                    StatusCode::BAD_REQUEST,
                );
            };
            // Empty data accounts for both nested MCP envelopes and the
            // quoted text copy. The store charges the data as it reads rows.
            let inbox_budget = InboxBudget {
                bytes: super::BOUNDED_RAW_BYTES.saturating_sub(
                    rpc_result(&id, &raw_tool_result(""), only_sse).len(),
                ),
                include_text_copy: true,
            };
            registry
                .call_tool(access, name, &params, raw, inbox_budget, &mut output)
                .await
        }
        "resources/list" => {
            let tools = registry
                .0
                .config
                .identity
                .agent_has_action(access, read_action("project_list"))
                .await;
            let mut resources = vec![resource(STATUS_URI, "Checklist connection status")];
            match tools {
                Ok(true) => resources.push(resource(PROJECTS_URI, "Checklist projects")),
                Ok(false) => (),
                Err(error) => return registry.reject(ext, error),
            }
            json!({"resources":resources})
        }
        "resources/read" => {
            let data = match params["uri"].as_str() {
                Some(STATUS_URI) => registry.service_info().await.map_err(ReadError::from),
                Some(PROJECTS_URI) => {
                    registry
                        .read_named(access, "project_list", &json!({}))
                        .await
                }
                _ => {
                    return rpc_error(
                        &registry,
                        ext,
                        Some(id),
                        -32602,
                        "Unknown resource URI",
                        StatusCode::BAD_REQUEST,
                    );
                }
            };
            match data {
                Ok(data) => {
                    json!({"contents":[{"uri":params["uri"],"mimeType":"application/json","text":data.to_string()}]})
                }
                Err(error) => return registry.refused_read(ext, error),
            }
        }
        _ => {
            return rpc_error(
                &registry,
                ext,
                Some(id),
                -32601,
                "Method not found",
                StatusCode::OK,
            );
        }
    };
    registry.render_result(ext, &id, only_sse, result, output)
}

#[derive(Default)]
struct ToolOutput {
    raw: Option<String>,
    receipt_id: Option<String>,
}

fn rpc_result(id: &Value, result: &str, sse: bool) -> String {
    if sse {
        format!("event: message\ndata: {{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{result}}}\n\n")
    } else {
        format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{result}}}")
    }
}

impl Registry {
    fn render_result(
        &self,
        ext: &Extensions,
        id: &Value,
        sse: bool,
        result: Value,
        output: ToolOutput,
    ) -> Response {
        let mut response = match output.raw {
            Some(raw) => self.raw(ext, rpc_result(id, &raw, sse)),
            None if sse => self.raw(ext, rpc_result(id, &result.to_string(), true)),
            None => self.json(ext, &json!({"jsonrpc":"2.0","id":id,"result":result}), StatusCode::OK),
        };
        if !response.status().is_success() {
            let refusal = projection_refusal(&result, output.receipt_id.as_deref());
            if let Some(refusal) = refusal {
                // The bounded refusal must still be delivered when the normal
                // output pool is exhausted. Only the caller's RPC ID is echoed.
                response = Response::new(Body::from(rpc_result(id, &refusal.to_string(), sse)));
                response.extensions_mut().insert(super::BoundedRawOutput);
                response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
                no_store(&mut response);
            }
        }
        if sse && response.status().is_success() {
            sse_headers(&mut response);
        }
        response
    }
}

fn projection_refusal(result: &Value, receipt_id: Option<&str>) -> Option<Value> {
    let structured = &result["structuredContent"];
    let code = (result["isError"] == true)
        .then(|| structured["error"]["code"].as_str())
        .flatten();
    if code == Some("COMMAND_RESULT_EXPIRED") {
        return Some(tool_failure(Error::ResultExpired.into()));
    }
    let receipt_id = receipt_id.or_else(|| {
        (code == Some("RECEIPT_UNAVAILABLE"))
            .then(|| structured["command_id"].as_str())
            .flatten()
    });
    if let Some(id) = receipt_id {
        return Some(tool_result(true, commands::unavailable_receipt(id)));
    }
    (code == Some("RESULT_TOO_LARGE")).then(|| {
        tool_failure(ReadError::Rule("RESULT_TOO_LARGE", json!({})))
    })
}

fn accepts_only_sse(headers: &HeaderMap) -> bool {
    let accepts: Vec<&str> = headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|kind| kind.split(';').next())
        .map(str::trim)
        .collect();
    accepts.contains(&"text/event-stream")
        && !accepts.contains(&"application/json")
        && !accepts.contains(&"*/*")
}

fn modern_headers(headers: &HeaderMap, method: &str, params: &Value) -> bool {
    if single(headers, "mcp-session-id").ok() != Some(None)
        || single(headers, "mcp-method").ok().flatten() != Some(method)
        || params["_meta"]["io.modelcontextprotocol/protocolVersion"] != MODERN
    {
        return false;
    }
    let expected = match method {
        "tools/call" => params["name"].as_str(),
        "resources/read" => params["uri"].as_str(),
        _ => None,
    };
    single(headers, "mcp-name").is_ok_and(|actual| actual == expected)
}

fn initialize(
    registry: &Registry,
    ext: &Extensions,
    headers: &HeaderMap,
    subject: &Subject,
    id: Option<Value>,
    params: &Value,
) -> Response {
    let Some(id) = id else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let protocol = params["protocolVersion"]
        .as_str()
        .and_then(|requested| LEGACY.iter().copied().find(|value| *value == requested));
    let Some(protocol) = protocol.filter(|_| single(headers, "mcp-session-id").ok() == Some(None))
    else {
        return rpc_error(
            registry,
            ext,
            Some(id),
            -32602,
            "Unsupported protocol version",
            StatusCode::BAD_REQUEST,
        );
    };
    let Ok(session) = registry.0.mcp.open(subject, protocol) else {
        return registry.fail(
            ext,
            StatusCode::TOO_MANY_REQUESTS,
            "MCP_SESSIONS_BUSY",
            json!({}),
        );
    };
    let mut response = registry.json(ext, &json!({
        "jsonrpc":"2.0","id":id,"result":{
            "protocolVersion":protocol, "serverInfo":{"name":"Checklist","version":env!("CARGO_PKG_VERSION")},
            "capabilities":{"tools":{},"resources":{}},
        }
    }), StatusCode::OK);
    response.headers_mut().insert(
        "mcp-session-id",
        HeaderValue::from_str(&session.to_string()).expect("UUID header"),
    );
    response
}

fn rpc_error(
    registry: &Registry,
    ext: &Extensions,
    id: Option<Value>,
    code: i32,
    message: &'static str,
    status: StatusCode,
) -> Response {
    registry.json(
        ext,
        &json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}),
        status,
    )
}

fn resource(uri: &str, name: &str) -> Value {
    json!({"uri":uri,"name":name,"mimeType":"application/json"})
}

fn sse_headers(response: &mut Response) {
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    no_store(response);
}

struct Tool {
    name: &'static str,
    read_only: bool,
    schema: Value,
}

fn standard_tool(name: &'static str, read_only: bool, fields: &[&str], required: &[&str]) -> Tool {
    let mut properties = Map::new();
    for field in fields {
        let value = match *field {
            "command_id" | "operation_id" => json!({"type":"string","format":"uuid"}),
            "object_version" => json!({"type":"integer","minimum":1}),
            "offset" => json!({"type":"integer","minimum":0}),
            "length" if name == "attachment_read" => json!({
                "type":"integer","minimum":1,"maximum":checklist_objects::versions::MAX_RANGE_BYTES
            }),
            "representation" if name == "attachment_read" => json!({"enum":["original","preview"]}),
            "sort_order" => json!({"type":"integer"}),
            "timeout_seconds" => json!({"type":"number","minimum":0}),
            "limit"
            | "expected_revision"
            | "expected_task_revision"
            | "revision"
            | "settings_revision"
            | "acceptance_revision" => json!({"type":"integer","minimum":0}),
            "include_archived" | "cleanup" | "archived" | "blocking" | "include_unrecorded"
            | "required" | "preview" => json!({"type":"boolean"}),
            "changes" if name == "task_bulk_edit" => json!({"type":"object"}),
            "observation" if name == "session_update" => json!({"type":["string","object"]}),
            "fields" | "tag_ids" | "direction_ids" => {
                json!({"type":"array","items":{"type":"string"}})
            }
            "recipient" => {
                json!({"type":"object","properties":{"kind":{"const":"session"},"session_id":{"type":"string"}},
                "required":["kind","session_id"],"additionalProperties":false})
            }
            "selections" if name == "message_mentions_prepare" => mention_selections(),
            "members" | "file_scopes" | "lane_scopes" | "findings" | "questions"
            | "file_requests" | "relations" | "aliases" | "tasks" | "changes" => {
                json!({"type":"array","items":{"type":"object"}})
            }
            "content"
            | "expected_member_revisions"
            | "expected_task_revisions"
            | "view"
            | "archive_storage"
            | "evidence_manifest"
            | "evidence"
            | "policy" => json!({"type":"object"}),
            _ => json!({"type":"string"}),
        };
        properties.insert((*field).into(), value);
    }
    Tool {
        name,
        read_only,
        schema: json!({
            "type":"object","properties":properties,"required":required,"additionalProperties":false
        }),
    }
}

fn tools() -> &'static [Tool] {
    static TOOLS: OnceLock<Vec<Tool>> = OnceLock::new();
    TOOLS.get_or_init(build_tools)
}

fn mention_selections() -> Value {
    let identifier = json!({"type":"string","minLength":1,"maxLength":4000});
    json!({"type":"array","maxItems":50,"items":{
        "type":"object","required":["start","end","target"],"additionalProperties":false,
        "properties":{
            "start":{"type":"integer","minimum":0,"maximum":65536},
            "end":{"type":"integer","minimum":1,"maximum":65536},
            "target":{"oneOf":[
                {"type":"object","required":["kind","task_id"],"additionalProperties":false,
                 "properties":{"kind":{"const":"ticket"},"task_id":identifier}},
                {"type":"object","required":["kind","session_id","authorization_generation"],
                 "additionalProperties":false,
                 "properties":{"kind":{"const":"session"},"session_id":identifier,
                               "authorization_generation":identifier}},
            ]},
        },
    }})
}

fn build_tools() -> Vec<Tool> {
    let mut tools = vec![standard_tool("service_info", true, &[], &[])];
    for &name in READS {
        let (fields, required): (&[&str], &[&str]) = match name {
            "project_list" => (&["include_archived"], &[]),
            "project_resolve" => (&[], &[]),
            "command_status" => (&["command_id", "project_id"], &["command_id"]),
            "operation_get" => (&["operation_id", "project_id"], &["operation_id"]),
            "operation_wait" => (
                &["operation_id", "project_id", "timeout_seconds"],
                &["operation_id"],
            ),
            "task_get" => (&["project_id", "task_id", "key"], &["project_id"]),
            "task_list" => (
                &["project_id", "cursor", "limit", "archived"],
                &["project_id"],
            ),
            "epic_list" => (
                &["project_id", "epic_id", "key", "cursor", "limit"],
                &["project_id"],
            ),
            "history_list" => (
                &[
                    "project_id",
                    "task_id",
                    "triage_id",
                    "epic_id",
                    "conversation_id",
                    "entity",
                    "cursor",
                    "limit",
                ],
                &["project_id"],
            ),
            "triage_list" => (
                &[
                    "project_id",
                    "triage_id",
                    "key",
                    "fields",
                    "include_archived",
                ],
                &["project_id"],
            ),
            "work_health_get" | "task_context" => {
                (&["project_id", "task_id"], &["project_id", "task_id"])
            }
            "review_prepare" => (
                &[
                    "project_id",
                    "task_id",
                    "review_request_id",
                    "target_manifest_id",
                    "gate",
                    "provider",
                ],
                &[
                    "project_id",
                    "task_id",
                    "review_request_id",
                    "target_manifest_id",
                    "gate",
                    "provider",
                ],
            ),
            "message_delivery_list" => (
                &["project_id", "message_id", "task_id", "triage_id"],
                &["project_id", "message_id"],
            ),
            "session_inbox" => (&["project_id"], &[]),
            "session_list" => (&["project_id", "task_id"], &["project_id"]),
            "policy_preview" => (&["project_id", "policy", "mode"], &["project_id", "policy"]),
            "batch_get" | "review_batch_inputs" => {
                (&["project_id", "batch_id"], &["project_id", "batch_id"])
            }
            "review_context" | "review_request_get" => (
                &[
                    "project_id",
                    "review_request_id",
                    "task_id",
                    "target_manifest_id",
                    "gate",
                ],
                &["project_id", "review_request_id"],
            ),
            "import_receipt_get" => (&["project_id", "receipt_id"], &["project_id", "receipt_id"]),
            "ticket_cleanup_receipts" => (
                &["project_id", "receipt_id", "section", "cursor", "limit"],
                &["project_id"],
            ),
            "cleanup_job_get" => (
                &["project_id", "cleanup_job_id"],
                &["project_id", "cleanup_job_id"],
            ),
            "cleanup_job_list" => (&["project_id", "task_id"], &["project_id"]),
            "backup_retention_status" => (&["project_id"], &["project_id"]),
            _ => (&["project_id", "revision"], &["project_id"]),
        };
        tools.push(standard_tool(name, true, fields, required));
    }
    tools.push(standard_tool(
        "message_send",
        false,
        &[
            "command_id",
            "project_id",
            "task_id",
            "triage_id",
            "epic_id",
            "body",
            "recipient",
            "kind",
            "reply_to",
            "mention_target",
            "owner_request_ref",
            "audience",
            "correction_of",
            "content",
        ],
        &["command_id", "project_id", "body"],
    ));
    tools.push(standard_tool(
        "message_mentions_prepare",
        false,
        &["command_id", "project_id", "task_id", "body", "reply_to", "selections"],
        &["command_id", "project_id", "task_id", "body"],
    ));
    tools.push(standard_tool(
        "message_ack",
        false,
        &[
            "command_id",
            "project_id",
            "delivery_id",
            "stage",
            "reaction",
        ],
        &["command_id", "project_id", "delivery_id"],
    ));
    for (name, fields) in [
        ("triage_create", &["name", "purpose"][..]),
        (
            "triage_edit",
            &["triage_id", "name", "purpose", "expected_revision"][..],
        ),
        (
            "triage_save",
            &[
                "triage_id",
                "name",
                "purpose",
                "archived",
                "expected_revision",
            ][..],
        ),
        (
            "group_edit",
            &[
                "group_id",
                "kind",
                "name",
                "purpose",
                "brief",
                "archived",
                "expected_revision",
            ][..],
        ),
        (
            "triage_transition",
            &[
                "triage_id",
                "status_id",
                "expected_revision",
                "expected_member_revisions",
            ][..],
        ),
        (
            "triage_orchestrate",
            &[
                "triage_id",
                "action",
                "name",
                "progress",
                "reason",
                "expected_revision",
            ][..],
        ),
        (
            "group_membership",
            &[
                "group_id",
                "task_id",
                "action",
                "expected_revision",
                "expected_task_revision",
            ][..],
        ),
        (
            "triage_membership",
            &[
                "triage_id",
                "task_id",
                "action",
                "expected_revision",
                "expected_task_revision",
            ][..],
        ),
        (
            "task_create",
            &[
                "title",
                "brief",
                "status_id",
                "epic_id",
                "kind",
                "readiness",
                "tag_ids",
            ][..],
        ),
        (
            "work_health_respond",
            &[
                "task_id",
                "request_id",
                "expected_revision",
                "progress",
                "known_wait",
            ][..],
        ),
        (
            "work_claim",
            &[
                "task_id",
                "key",
                "phase",
                "policy_revision",
                "expected_revision",
                "file_scopes",
                "lane_scopes",
                "review_request_id",
                "target_manifest_id",
                "gate",
                "direction_cursor",
            ][..],
        ),
        (
            "work_checkpoint",
            &[
                "attempt_id",
                "claim_token",
                "expected_revision",
                "progress",
                "waiting_for_resource",
                "direction_ids",
            ][..],
        ),
        (
            "work_release",
            &["attempt_id", "claim_token", "expected_revision", "reason"][..],
        ),
        (
            "work_takeover",
            &[
                "task_id",
                "key",
                "expected_revision",
                "reason",
                "direction_cursor",
            ][..],
        ),
        (
            "work_submit",
            &[
                "task_id",
                "attempt_id",
                "claim_token",
                "expected_revision",
                "direction_cursor",
                "manifest_id",
                "summary",
                "acceptance_revision",
                "evidence_manifest",
            ][..],
        ),
        (
            "review_request",
            &[
                "task_id",
                "manifest_id",
                "gate",
                "expected_revision",
                "direction_cursor",
            ][..],
        ),
        (
            "review_record",
            &[
                "review_request_id",
                "attempt_id",
                "claim_token",
                "expected_revision",
                "manifest_id",
                "gate",
                "verdict",
                "reason",
                "blocked_on",
                "direction_cursor",
                "findings",
            ][..],
        ),
        (
            "task_complete",
            &[
                "task_id",
                "expected_revision",
                "current_manifest_id",
                "direction_cursor",
                "target_status_id",
            ][..],
        ),
    ] {
        let mut fields = fields.to_vec();
        fields.extend(["command_id", "project_id"]);
        tools.push(standard_tool(
            name,
            false,
            &fields,
            &["command_id", "project_id"],
        ));
    }
    for (name, required, optional) in additional_commands() {
        let mut required = required.to_vec();
        required.extend(["command_id", "project_id"]);
        let mut fields = required.clone();
        fields.extend(*optional);
        tools.push(standard_tool(name, false, &fields, &required));
    }
    tools.extend(
        crate::media_authoring::worker_tools().map(|(method, schema)| Tool {
            name: method.name(),
            read_only: method.read(),
            schema,
        }),
    );
    tools.extend(
        crate::media_intake::worker_tools().map(|(method, schema)| Tool {
            name: method.name(),
            read_only: method.name() == "media_intake_get",
            schema,
        }),
    );
    tools.extend(
        crate::media_decisions::worker_tools().map(|(method, schema)| Tool {
            name: method.name(),
            read_only: method.read(),
            schema,
        }),
    );
    tools.sort_unstable_by_key(|tool| tool.name);
    tools
}

type CommandSchema = (
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
);

fn additional_commands() -> &'static [CommandSchema] {
    &[
        ("codex_thread_start", &["task_id"], &[]),
        ("session_attach_task", &["task_id"], &[]),
        ("session_update", &["expected_revision"], &["state", "observation"]),
        ("policy_propose", &["policy"], &["mode"]),
        ("policy_apply", &["expected_revision", "reason"], &["policy", "mode", "proposal_id", "digest"]),
        ("policy_acknowledge", &["attempt_id", "claim_token", "reason"], &["task_id", "expected_revision"]),
        ("project_icon_clear", &["expected_revision"], &[]),
        (
            "attachment_read",
            &["attachment_id", "representation"],
            &["object_version", "offset", "length"],
        ),
        ("attachment_read_release", &["read_hold_id"], &[]),
        (
            "project_edit",
            &["expected_revision"],
            &["name", "description", "rules", "policy"],
        ),
        (
            "project_archive",
            &["expected_revision"],
            &["action", "reason"],
        ),
        ("epic_create", &["name"], &["description", "purpose"]),
        (
            "epic_edit",
            &["epic_id", "expected_revision"],
            &["name", "purpose", "archived"],
        ),
        (
            "epic_delete",
            &["epic_id", "expected_revision"],
            &["reason"],
        ),
        (
            "status_create",
            &["name"],
            &["category", "color", "sort_order"],
        ),
        (
            "status_edit",
            &["status_id", "expected_revision"],
            &["name", "color", "sort_order"],
        ),
        (
            "status_retire",
            &["status_id", "expected_revision"],
            &["remap_target_status_id", "expected_task_revisions"],
        ),
        ("tag_create", &["name"], &["color", "sort_order"]),
        (
            "tag_edit",
            &["tag_id", "expected_revision"],
            &["name", "color", "sort_order"],
        ),
        ("tag_retire", &["tag_id", "expected_revision"], &[]),
        (
            "task_edit",
            &["task_id", "expected_revision"],
            &[
                "title",
                "brief",
                "status_id",
                "epic_id",
                "kind",
                "readiness",
                "priority",
                "tag_ids",
            ],
        ),
        (
            "task_transition",
            &["task_id", "expected_revision", "status_id"],
            &["reason"],
        ),
        (
            "task_archive",
            &["task_id", "expected_revision"],
            &["action", "cleanup", "cleanup_preview_id", "reason"],
        ),
        (
            "task_link",
            &["expected_revision"],
            &[
                "task_id",
                "key",
                "action",
                "relation",
                "target_task_id",
                "relation_id",
                "reason",
            ],
        ),
        (
            "relation_import",
            &["expected_revision"],
            &["relations", "aliases"],
        ),
        ("task_bulk_edit", &["tasks", "changes"], &["preview"]),
        (
            "task_bulk_undo",
            &["tasks", "original_command_id"],
            &["preview"],
        ),
        (
            "work_recover",
            &["task_id", "expected_revision"],
            &["key", "reason"],
        ),
        (
            "work_scope_adjust",
            &["attempt_id", "claim_token", "expected_revision"],
            &["file_scopes", "lane_scopes", "reason"],
        ),
        (
            "work_handoff_offer",
            &["attempt_id", "claim_token", "expected_revision"],
            &[
                "recipient_session_id",
                "reason",
                "file_scopes",
                "lane_scopes",
            ],
        ),
        (
            "work_delegate",
            &["attempt_id", "claim_token", "expected_revision"],
            &[
                "recipient_session_id",
                "reason",
                "file_scopes",
                "lane_scopes",
            ],
        ),
        (
            "work_handoff_accept",
            &["handoff_id"],
            &["expected_revision"],
        ),
        (
            "work_child_accept",
            &["delegation_id"],
            &["expected_revision"],
        ),
        (
            "review_draft_save",
            &["attempt_id", "claim_token"],
            &[
                "review_request_id",
                "target_manifest_id",
                "gate",
                "reason",
                "findings",
                "evidence",
                "verdict",
                "expected_revision",
            ],
        ),
        (
            "review_draft_submit",
            &["attempt_id", "claim_token"],
            &[
                "review_request_id",
                "target_manifest_id",
                "gate",
                "expected_revision",
            ],
        ),
        (
            "review_evidence_add",
            &["attempt_id", "claim_token", "title", "body"],
            &[
                "review_request_id",
                "target_manifest_id",
                "gate",
                "expected_revision",
            ],
        ),
        (
            "batch_prepare",
            &["phase"],
            &["members", "triage_id", "direction_cursor", "reason"],
        ),
        (
            "batch_claim",
            &["batch_id", "expected_revision"],
            &["direction_cursor"],
        ),
        (
            "batch_discard",
            &["batch_id", "expected_revision"],
            &["reason"],
        ),
        (
            "batch_release",
            &["batch_id", "expected_revision"],
            &["reason"],
        ),
        (
            "batch_submit",
            &["batch_id", "expected_revision"],
            &["members"],
        ),
        (
            "batch_review_record",
            &["batch_id", "expected_revision"],
            &["members"],
        ),
        (
            "batch_complete_passing",
            &["batch_id", "expected_revision"],
            &["members"],
        ),
        (
            "batch_retriage_remaining",
            &["batch_id", "expected_revision"],
            &["triage_id", "members"],
        ),
        (
            "human_request_create",
            &["title"],
            &[
                "task_id",
                "triage_id",
                "owner_request_ref",
                "blocking",
                "questions",
                "file_requests",
                "target_attachment_id",
                "target_manifest_id",
                "review_request_id",
                "target_digest",
            ],
        ),
        (
            "human_request_revise",
            &["request_id", "expected_revision"],
            &[
                "title",
                "blocking",
                "questions",
                "file_requests",
                "target_attachment_id",
                "target_manifest_id",
                "review_request_id",
                "target_digest",
            ],
        ),
        (
            "human_request_snooze",
            &["request_id", "expected_revision"],
            &["snooze_until", "reason"],
        ),
        (
            "human_request_cancel",
            &["request_id", "expected_revision"],
            &["reason"],
        ),
        (
            "direction_waive",
            &["message_id", "reason"],
            &["task_id", "review_id", "attempt_id", "manifest_id"],
        ),
        (
            "orchestrator_designation_apply_answer",
            &["request_id", "response_id"],
            &[],
        ),
        ("backup_create", &[], &["reason", "qualification_name"]),
        ("backup_incomplete_preview", &[], &[]),
        ("backup_incomplete_retire", &["preview_sha256"], &[]),
        (
            "backup_retention_apply_answer",
            &["request_id", "response_id"],
            &[],
        ),
        ("attachment_cleanup_preview", &["task_id"], &[]),
        (
            "archive_storage_settings",
            &["archive_storage"],
            &["expected_revision", "settings_revision"],
        ),
        (
            "cleanup_job_cancel",
            &["cleanup_job_id"],
            &["expected_revision"],
        ),
        (
            "cleanup_job_retry",
            &["cleanup_job_id"],
            &["expected_revision"],
        ),
        (
            "import_preview",
            &["staged_upload", "source_format", "source_namespace"],
            &["epic_id"],
        ),
        (
            "import_commit",
            &[
                "staged_upload",
                "source_format",
                "source_namespace",
                "expected_revision",
                "preview_digest",
            ],
            &["epic_id"],
        ),
        ("import_rollback", &["receipt_id", "expected_revision"], &[]),
    ]
}

fn read_action(method: &'static str) -> AgentAction {
    AgentAction {
        method,
        capability: if method == "project_settings_get" {
            "settings_read"
        } else {
            method
        },
        role: if matches!(
            method,
            "review_context" | "review_prepare" | "review_batch_inputs"
        ) {
            "reviewer"
        } else {
            "worker"
        },
        permission: Permission::Read,
    }
}

fn tool_actions(tool: &Tool) -> Vec<AgentAction> {
    match tool.name {
        "service_info" => Vec::new(),
        "session_inbox" => pickup_actions("session_inbox").into(),
        "session_list" => ["worker", "reviewer", "orchestrator"].map(|role|
            AgentAction { role, ..read_action("session_list") }).into(),
        "command_status" | "operation_get" | "operation_wait" => {
            ["worker", "reviewer", "orchestrator"]
                .into_iter()
                .map(|role| AgentAction {
                    role,
                    ..read_action("project_list")
                })
                .collect()
        }
        _ if tool.read_only => vec![read_action(tool.name)],
        _ => commands::agent_actions(tool.name),
    }
}

/// Capabilities required to observe the complete catalog for one role.
pub fn catalog_capabilities(role: &str) -> std::collections::BTreeSet<&'static str> {
    tools()
        .iter()
        .flat_map(tool_actions)
        .filter(|action| action.role == role)
        .map(|action| action.capability)
        .collect()
}

impl Registry {
    async fn catalog(&self, access: &str) -> Result<Vec<Value>, AuthError> {
        let mut catalog = Vec::new();
        let actions: Vec<_> = tools().iter().map(tool_actions).collect();
        let permitted = self
            .0
            .config
            .identity
            .agent_catalog_permissions(access, &actions)
            .await?;
        for (tool, permitted) in tools().iter().zip(permitted) {
            if permitted || tool.name == "service_info" {
                catalog.push(json!({
                    "name":tool.name,
                    "description":description(tool.name),
                    "inputSchema":tool.schema,
                    "annotations":{"readOnlyHint":tool.read_only,"openWorldHint":false},
                }));
            }
        }
        Ok(catalog)
    }

    async fn permitted_tool(&self, access: &str, tool: &Tool) -> Result<bool, AuthError> {
        if tool.name == "service_info" {
            return Ok(true);
        }
        Ok(self.0.config.identity.agent_catalog_permissions(access, &[tool_actions(tool)]).await?[0])
    }

    async fn call_tool(
        &self,
        access: &str,
        name: &str,
        params: &Value,
        raw: &str,
        inbox_budget: InboxBudget,
        output: &mut ToolOutput,
    ) -> Value {
        let Some(tool) = tools().iter().find(|entry| entry.name == name) else {
            return tool_result(
                true,
                json!({"error":{"code":"TOOL_UNAVAILABLE","details":{}}}),
            );
        };
        match self.permitted_tool(access, tool).await {
            Ok(true) => (),
            Ok(false) => {
                return tool_result(true, json!({"error":{"code":"FORBIDDEN","details":{}}}));
            }
            Err(error) => return tool_failure(error.into()),
        }
        let fields: BTreeMap<String, &RawValue> = match serde_json::from_str(raw) {
            Ok(fields) => fields,
            Err(_) => return tool_failure(Error::InvalidInput.into()),
        };
        let raw = fields.get("arguments").map_or("{}", |value| value.get());
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if !args.as_object().is_some_and(|args| {
            args.keys()
                .all(|key| tool.schema["properties"].get(key).is_some())
        }) {
            return tool_failure(Error::InvalidInput.into());
        }
        if tool.read_only {
            if matches!(tool.name, "history_list" | "session_inbox") {
                return match self.raw_read(access, tool.name, &args, inbox_budget).await {
                    Ok(data) => {
                        output.raw = Some(raw_tool_result(&data));
                        Value::Null
                    }
                    Err(error) => tool_failure(error),
                };
            }
            let result = match tool.name {
                "service_info" => self.service_info().await.map_err(ReadError::from),
                "command_status" | "operation_get" | "operation_wait" => {
                    let wait = if tool.name == "operation_wait" {
                        let seconds = args
                            .get("timeout_seconds")
                            .map_or(Some(45.0), Value::as_f64);
                        let Some(duration) =
                            seconds.and_then(|seconds| commands::wait_duration(seconds).ok())
                        else {
                            return tool_failure(Error::InvalidInput.into());
                        };
                        Some(duration)
                    } else {
                        None
                    };
                    let _slot = if wait.is_some() {
                        match self.0.wait_slots.try_acquire() {
                            Ok(slot) => Some(slot),
                            Err(_) => {
                                return tool_failure(ReadError::Rule(
                                    "OPERATION_WAIT_BUSY",
                                    json!({}),
                                ));
                            }
                        }
                    } else {
                        None
                    };
                    let locator = if tool.name == "command_status" {
                        args["command_id"]
                            .as_str()
                            .ok_or(Error::InvalidInput)
                            .and_then(str::parse)
                            .map(ReceiptLocator::Command)
                    } else {
                        args["operation_id"]
                            .as_str()
                            .and_then(|id| Uuid::parse_str(id).ok())
                            .map(ReceiptLocator::Operation)
                            .ok_or(Error::InvalidInput)
                    };
                    return match locator {
                        Ok(locator) => match self
                            .await_receipt(access, locator, args["project_id"].as_str(), wait)
                            .await
                        {
                            Ok((receipt, raw, finished, waiting_reason)) => {
                                output.receipt_id = Some(receipt.command_id.clone());
                                if let Some(raw) = raw {
                                    output.raw = Some(raw_tool_result(&raw));
                                    return Value::Null;
                                }
                                let (status, value) = commands::wire_receipt(
                                    receipt,
                                    false,
                                    finished,
                                    waiting_reason,
                                );
                                if commands::is_bulk_receipt(&value) {
                                    let raw = commands::bulk_wire(value, super::BOUNDED_RAW_BYTES / 4);
                                    output.raw = Some(raw_tool_result(&raw));
                                    return Value::Null;
                                }
                                tool_result(!status.is_success(), value)
                            }
                            Err(error) => tool_failure(error.into()),
                        },
                        Err(error) => tool_failure(error.into()),
                    };
                }
                _ => self.read_named(access, tool.name, &args).await,
            };
            return match result {
                Ok(data) => tool_result(false, data),
                Err(error) => tool_failure(error),
            };
        }
        let transport_id = params["_meta"].get("checklist/command-id").map(|value| {
            value.as_str().ok_or(Error::InvalidInput)?.parse::<CommandId>()
        }).transpose();
        let input = match transport_id.and_then(|id| {
            commands::Input::decode_with_id(tool.name, raw.as_bytes(), id, None)
        }) {
            Ok(input) => input,
            Err(error) => return tool_failure(error.into()),
        };
        let admission = params["_meta"]["checklist/command-admission"].as_str();
        let mutation = Mutation {
            command_id: &input.id,
            admission,
            signature: None,
        };
        if matches!(tool.name, "attachment_read" | "attachment_read_release") {
            let Some(project) = input.project.as_deref() else {
                return tool_failure(Error::InvalidInput.into());
            };
            let Some(services) = &self.0.config.objects else {
                return tool_failure(ReadError::Rule("TOOL_UNAVAILABLE", json!({})));
            };
            let objects = ObjectCommands::new(
                self.0.config.identity.clone(),
                self.0.config.pool.clone(),
                services.objects.clone(),
            );
            let command = if tool.name == "attachment_read" {
                AttachmentCommand::read(input.args)
            } else {
                AttachmentCommand::release(input.args)
            };
            let result = match command {
                Ok(command) => objects.attachment(access, project, command, mutation).await,
                Err(error) => Err(error),
            };
            return match result {
                Ok(data) => {
                    output.receipt_id = data["command_id"].as_str().map(str::to_owned);
                    tool_result(false, data)
                }
                Err(error) => {
                    let mut data = json!({"error":{
                        "code":error.code,"details":error.details,"http_status":error.status.as_u16()
                    }});
                    if let Some((id, outcome)) = error.command {
                        if outcome != "unknown" {
                            output.receipt_id = Some(id.clone());
                        }
                        data["command_id"] = json!(id);
                        data["command_outcome"] = json!(outcome);
                    }
                    tool_result(true, data)
                }
            };
        }
        match self
            .dispatch_command(access, tool.name, &input, mutation)
            .await
        {
            Ok(receipt) => {
                output.receipt_id = Some(receipt.command_id.clone());
                if tool.name == "message_send" {
                    match self
                        .message_wire(access, input.project.as_deref(), &receipt)
                        .await
                    {
                        Ok(Some(raw)) => {
                            output.raw = Some(raw_tool_result(&raw));
                            return Value::Null;
                        }
                        Ok(None) => (),
                        Err(error) => return tool_failure(error.into()),
                    }
                }
                let (status, value) = commands::wire_receipt(receipt, true, None, None);
                if commands::is_bulk_receipt(&value) {
                    let raw = commands::bulk_wire(value, super::BOUNDED_RAW_BYTES / 4);
                    output.raw = Some(raw_tool_result(&raw));
                    return Value::Null;
                }
                tool_result(!status.is_success(), value)
            }
            Err(error) if commands::admission_refusal(&error) => {
                tool_result(true, commands::admission_refusal_wire(&input.id))
            }
            Err(error) => tool_failure(error),
        }
    }

    async fn raw_read(
        &self,
        access: &str,
        method: &str,
        args: &Value,
        inbox_budget: InboxBudget,
    ) -> Result<String, ReadError> {
        let project = args["project_id"].as_str();
        if method == "session_inbox" {
            let CommunicationProjection::Raw(payload) = self
                .0
                .config
                .identity
                .communication_read_bounded(access, CommunicationRead::Inbox(project), Some(inbox_budget))
                .await?
            else {
                return Err(Error::Conflict.into());
            };
            return Ok(payload.get().into());
        }
        let mut fields = args.as_object().cloned().ok_or(Error::InvalidInput)?;
        fields.remove("project_id");
        let input: crate::activity::HistoryInput =
            serde_json::from_value(Value::Object(fields)).map_err(|_| Error::InvalidInput)?;
        let auth = ActivityAuthority::new(self.0.config.identity.clone(), access)?;
        let mut output = HistoryFrame(Vec::new());
        self.0
            .config
            .store
            .activity_history(
                &auth,
                &self.0.cursor,
                HistoryQuery {
                    project: project.ok_or(Error::InvalidInput)?,
                    subject: input.subject()?,
                    after: input.cursor.as_deref(),
                    limit: input.limit,
                },
                &mut output,
            )
            .await?;
        String::from_utf8(output.0).map_err(|_| Error::Conflict.into())
    }
}

struct HistoryFrame(Vec<u8>);

impl std::io::Write for HistoryFrame {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        // MCP includes both the raw value and its escaped compatibility copy.
        if self.0.len().saturating_add(bytes.len()) > super::BOUNDED_RAW_BYTES / 3 {
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn description(name: &str) -> &str {
    match name {
        "service_info" => "Read Checklist connection status.",
        "message_send" => {
            "Save a note in the scoped project. Supply a ticket, Triage, Epic or exact recipient session when relevant."
        }
        "message_mentions_prepare" => {
            "Resolve ordinary ticket-note tags in the current project and prepare the exact draft for pickup routing."
        }
        "codex_thread_start" => "Prepare one call to the agent's own codex_app.create_thread in its enrolled workspace.",
        "session_attach_task" => "Attach the calling verified session to an open ticket without claiming or assigning it.",
        "command_status" => "Read the durable receipt for the original command UUID.",
        "policy_preview" => "Validate project rules and preview their effect without writing.",
        "policy_propose" => "Save a project policy proposal with its preview digest.",
        "policy_apply" => "Apply revised project rules or an unchanged proposal at the current project revision.",
        "policy_acknowledge" => "Acknowledge the pending rules for your claim after a fresh checkpoint.",
        "session_list" => "List project sessions, optionally scoped to one ticket.",
        "session_update" => "Record an observation for your verified session at its current revision.",
        "operation_get" | "operation_wait" => {
            "Read the exact durable operation and its original result."
        }
        _ => name,
    }
}

fn tool_failure(error: ReadError) -> Value {
    let (code, details) = match error {
        ReadError::Auth(AuthError::Store(Error::ReceiptUnavailable { command_id, .. })) => {
            return tool_result(true, commands::unavailable_receipt(&command_id));
        }
        ReadError::Auth(error) => (error.code(), json!({})),
        ReadError::Rule(code, details) => (code, details),
    };
    tool_result(true, json!({"error":{"code":code,"details":details}}))
}

fn tool_result(error: bool, data: Value) -> Value {
    json!({"isError":error,"content":[{"type":"text","text":data.to_string()}],"structuredContent":data})
}

fn raw_tool_result(data: &str) -> String {
    let text = serde_json::to_string(data).expect("serialization of a string is infallible");
    format!(
        "{{\"isError\":false,\"content\":[{{\"type\":\"text\",\"text\":{text}}}],\"structuredContent\":{data}}}"
    )
}

#[cfg(test)]
mod integration_regressions {
    use super::*;

    #[test]
    fn policy_and_session_contract_pairs_are_registered() {
        let routes = super::super::deployment_routes().unwrap();
        let expected = [
            ("policy_preview", "POST", "/v1/commands/policy_preview", true),
            ("policy_propose", "POST", "/v1/commands/policy_propose", false),
            ("policy_apply", "POST", "/v1/commands/policy_apply", false),
            ("policy_acknowledge", "POST", "/v1/commands/policy_acknowledge", false),
            ("session_list", "GET", "/v1/projects/{project_id}/sessions", true),
            ("session_update", "POST", "/v1/commands/session_update", false),
        ];
        for (name, verb, path, read_only) in expected {
            assert!(routes.iter().any(|route| route.method == verb && route.path == path), "{verb} {path}");
            let tool = tools().iter().find(|tool| tool.name == name).expect(name);
            assert_eq!(tool.read_only, read_only, "{name}");
            assert!(tool_actions(tool).iter().any(|action| action.role == "worker"), "{name}");
        }
    }

    #[test]
    fn every_pickup_role_can_list_and_acknowledge_deliveries() {
        for role in ["worker", "reviewer", "orchestrator"] {
            let capabilities = catalog_capabilities(role);
            assert!(capabilities.contains("session_inbox"), "{role} inbox");
            assert!(capabilities.contains("message_ack"), "{role} acknowledgment");
        }
        assert!(!catalog_capabilities("assistant").contains("session_inbox"));
    }

    #[test]
    fn projection_refusal_keeps_the_proved_id_for_a_durable_size_rejection() {
        let id = Uuid::new_v4().to_string();
        let original = tool_failure(ReadError::Rule("RESULT_TOO_LARGE", json!({"source":"details"})));
        let refusal = projection_refusal(&original, Some(&id)).unwrap();
        let data = &refusal["structuredContent"];
        assert_eq!(data["command_id"], id);
        assert_eq!(data["error"]["code"], "RECEIPT_UNAVAILABLE");
        assert_eq!(data["error"]["details"], json!({}));
    }
}
