//! Media registration fragment. The public router and its MCP assembly are owned by 3I.

mod catalog;

pub use catalog::worker_tools;

use crate::{
    base::limits::{DOCUMENT_FRAME_BYTES, KIB, MIB, TRANSIENT_BYTES, decoded_json_charge},
    identity::{ProjectResponse, StrictJson, owner_headers},
};
use axum::{
    Router,
    body::to_bytes,
    extract::{Query, Request, State},
    http::{Extensions, HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use checklist_domain::{
    identity::identifier_valid,
    media_authoring::{canonical_query_filter, decode_query_filter},
};
use checklist_store::{
    Error,
    admission::{
        CommandId, Interruption, OperationState, Receipt, ReceiptBody, ReceiptOutcome, Terminal,
    },
    identity::{AuthError, IdentityService, Mutation},
    media_authoring::{Fault, METHODS, Method},
};
use serde_json::{Map, Value, json};
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone)]
struct Routes {
    service: Arc<IdentityService>,
    project: ProjectResponse,
}

/// Build the media routes for the ordinary ingress budget.
pub fn router(service: Arc<IdentityService>, project: ProjectResponse) -> Router {
    routes(service, project, false)
}

/// Mount owner inline capture at the existing document ingress.
pub fn document_router(service: Arc<IdentityService>, project: ProjectResponse) -> Router {
    routes(service, project, true)
}

fn document(method: Method) -> bool {
    matches!(method, Method::ItemCreate | Method::ItemUpdate)
}

fn routes(service: Arc<IdentityService>, project: ProjectResponse, documents: bool) -> Router {
    let mut router = Router::new();
    for method in METHODS
        .iter()
        .copied()
        .filter(|&method| document(method) == documents)
    {
        let namespace = if method.read() { "queries" } else { "commands" };
        let path = format!("/v1/{namespace}/{}", method.name());
        router = if method.read() {
            router.route(
                &path,
                get(move |State(routes): State<Routes>, request| read(routes, method, request)),
            )
        } else {
            router.route(
                &path,
                post(move |State(routes): State<Routes>, request| command(routes, method, request)),
            )
        };
    }
    router.with_state(Routes { service, project })
}

async fn read(routes: Routes, method: Method, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let result = async {
        let access = bearer(&parts.headers)?;
        let mut query = query(&parts, method)?;
        let project = project_id(query.remove("project_id"))?;
        let conditional = field(&parts.headers, "if-none-match")?;
        let request_has_cursor = query.contains_key("cursor");
        let view = routes
            .service
            .read_media(access, method, &project, &Value::Object(query))
            .await?;
        let no_reuse = request_has_cursor || view.data["next_cursor"].is_string();
        let unchanged = !no_reuse
            && conditional.is_some_and(|header| {
                header
                    .split(',')
                    .map(str::trim)
                    .any(|tag| tag.strip_prefix("W/").unwrap_or(tag) == view.etag)
            });
        let mut response = if unchanged {
            StatusCode::NOT_MODIFIED.into_response()
        } else {
            (routes.project)(&parts.extensions, &json!({"data":view.data}))
        };
        if !no_reuse && (unchanged || response.status().is_success()) {
            response.headers_mut().insert(
                header::ETAG,
                HeaderValue::from_str(&view.etag).map_err(|_| Error::Conflict)?,
            );
        }
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(if no_reuse {
                "no-store"
            } else {
                "private, no-cache"
            }),
        );
        Ok(response)
    }
    .await;
    result.unwrap_or_else(|err| fault(&routes, &parts.extensions, err, None))
}

fn query(parts: &axum::http::request::Parts, method: Method) -> Result<Map<String, Value>, Fault> {
    let Query(raw): Query<Vec<(String, String)>> =
        Query::try_from_uri(&parts.uri).map_err(|_| Error::InvalidInput)?;
    let mut args = Map::new();
    for (key, value) in raw {
        if value.contains('\0') || value.len() > 65_536 {
            return Err(Error::InvalidInput.into());
        }
        if key == "state" && method == Method::RoundList {
            let states = args.entry(key).or_insert_with(|| json!([]));
            let states = states
                .as_array_mut()
                .expect("state values are repeated scalars");
            if states.len() == 5 {
                return Err(Error::InvalidInput.into());
            }
            states.push(json!(value));
            continue;
        }
        let decoded = match key.as_str() {
            "limit" | "offset" => json!(value.parse::<i64>().map_err(|_| Error::InvalidInput)?),
            "filter" if matches!(method, Method::ItemPage | Method::ItemCounts) => {
                let bytes = decode_query_filter(&value).ok_or(Error::InvalidInput)?;
                let StrictJson(value) =
                    serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?;
                if !value.is_object()
                    || canonical_query_filter(&value).as_deref() != Some(bytes.as_slice())
                {
                    return Err(Error::InvalidInput.into());
                }
                value
            }
            "filter" | "list" => return Err(Error::InvalidInput.into()),
            _ => json!(value),
        };
        if args.insert(key, decoded).is_some() {
            return Err(Error::InvalidInput.into());
        }
    }
    // The compound item query uses one filter object. Its optional list
    // configuration is separate from the predicates in the logical arguments.
    if let Some(Value::Object(filter)) = args.get_mut("filter")
        && let Some(list) = filter.remove("list")
    {
        if filter.is_empty() {
            args.remove("filter");
        }
        args.insert("list".into(), list);
    }
    Ok(args)
}

async fn command(routes: Routes, method: Method, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let mut command_id = None;
    let result = async {
        let access = bearer(&parts.headers)?;
        let from_header = field(&parts.headers, "checklist-command-id")?;
        command_id = from_header.map(str::parse::<CommandId>).transpose()?;
        if parts.uri.query().is_some() {
            return Err(Error::InvalidInput.into());
        }
        if field(&parts.headers, "content-encoding")?
            .is_some_and(|v| !v.eq_ignore_ascii_case("identity"))
        {
            return Ok(refuse(
                &routes,
                &parts.extensions,
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "UNSUPPORTED_ENCODING",
                json!({}),
                command_id,
                "unknown",
            ));
        }
        // A 256 KiB text slot can use six wire bytes per decoded byte,
        // and the document envelope also carries other slots and metadata.
        let (wire_limit, decoded_limit) = if document(method) {
            (DOCUMENT_FRAME_BYTES, TRANSIENT_BYTES - DOCUMENT_FRAME_BYTES)
        } else {
            (256 * KIB, 2 * MIB)
        };
        let bytes = match to_bytes(body, wire_limit).await {
            Ok(bytes) if decoded_json_charge(&bytes, decoded_limit).is_ok() => bytes,
            _ => {
                return Ok(refuse(
                    &routes,
                    &parts.extensions,
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "PAYLOAD_TOO_LARGE",
                    json!({}),
                    command_id,
                    "unknown",
                ));
            }
        };
        let StrictJson(mut args) =
            serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?;
        let args = args.as_object_mut().ok_or(Error::InvalidInput)?;
        let project = project_id(args.remove("project_id"))?;
        let from_body = args.remove("command_id");
        let from_body = from_body
            .as_ref()
            .map(|v| v.as_str().ok_or(Error::InvalidInput))
            .transpose()?;
        let body_id = from_body.map(str::parse::<CommandId>).transpose()?;
        if command_id.zip(body_id).is_some_and(|(a, b)| a != b) {
            command_id = None;
            return Err(Error::InvalidInput.into());
        }
        command_id = command_id.or(body_id);
        let wire = from_header.or(from_body).ok_or(Error::AdmissionRequired)?;
        if let Some(tag) = field(&parts.headers, "if-match")? {
            let revision = tag
                .strip_prefix('"')
                .and_then(|tag| tag.strip_suffix('"'))
                .and_then(|tag| tag.split_once('-'))
                .filter(|(_, digest)| {
                    digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
                })
                .and_then(|(revision, _)| revision.parse::<i64>().ok())
                .filter(|rev| *rev > 0)
                .ok_or(Error::InvalidInput)?;
            if args.contains_key("if_match")
                || args
                    .get("expected_revision")
                    .is_some_and(|val| val.as_i64() != Some(revision))
            {
                return Err(Error::InvalidInput.into());
            }
            args.insert("expected_revision".into(), json!(revision));
            args.insert("if_match".into(), json!(tag));
        } else if args.contains_key("if_match") {
            return Err(Error::InvalidInput.into());
        }
        let signature = owner_headers(&parts.headers)?;
        let receipt = routes
            .service
            .write_media(
                access,
                method,
                &project,
                &Value::Object(std::mem::take(args)),
                Mutation {
                    command_id: wire,
                    admission: field(&parts.headers, "checklist-command-admission")?,
                    signature: signature.as_ref(),
                },
            )
            .await?;
        command_reply(&routes, &parts.extensions, receipt)
    }
    .await;
    result.unwrap_or_else(|err| fault(&routes, &parts.extensions, err, command_id))
}

fn command_reply(routes: &Routes, ext: &Extensions, receipt: Receipt) -> Result<Response, Fault> {
    let id = receipt.command_id.parse::<CommandId>()?;
    let (terminal, operation_id) = match receipt.outcome {
        ReceiptOutcome::Terminal(terminal) => (terminal, None),
        ReceiptOutcome::Operation(op) => {
            let state = match op.state {
                OperationState::Queued => "queued",
                OperationState::Running => "running",
                OperationState::Succeeded(body) => {
                    return terminal_reply(routes, ext, id, Some(op.id), Terminal::Success(body));
                }
                OperationState::Failed(terminal) => {
                    return terminal_reply(routes, ext, id, Some(op.id), terminal);
                }
                OperationState::Interrupted(reason) => {
                    let code = match reason {
                        Interruption::Interrupted => "OPERATION_INTERRUPTED",
                        Interruption::Restored => "OPERATION_RESTORED",
                    };
                    let outcome = if op.outcome_unknown {
                        "unknown"
                    } else {
                        "rejected"
                    };
                    let data = json!({"operation_id":op.id,"recoverable":op.recoverable});
                    return Ok(refuse(
                        routes,
                        ext,
                        StatusCode::CONFLICT,
                        code,
                        data,
                        Some(id),
                        outcome,
                    ));
                }
            };
            let wire = json!({"command_id":receipt.command_id,"command_outcome":"accepted","operation_id":op.id,
                "data":{"id":op.id,"state":state,"revision":op.revision}});
            let mut response = reply(routes, ext, StatusCode::ACCEPTED, &wire);
            if response.status().is_success() {
                response.headers_mut().insert(
                    header::LOCATION,
                    HeaderValue::from_str(&format!("/v1/operations/{}", op.id))
                        .map_err(|_| Error::Conflict)?,
                );
            }
            return Ok(response);
        }
        _ => return Err(Error::Conflict.into()),
    };
    terminal_reply(routes, ext, id, operation_id, terminal)
}

fn terminal_reply(
    routes: &Routes,
    ext: &Extensions,
    id: CommandId,
    operation_id: Option<Uuid>,
    terminal: Terminal,
) -> Result<Response, Fault> {
    let (status, mut wire) = match terminal {
        Terminal::Success(ReceiptBody::Inline(value)) => (
            StatusCode::OK,
            json!({"command_id":id.as_uuid(),"command_outcome":"succeeded","data":value}),
        ),
        Terminal::Failure { code, body } => {
            let details = if let Some(ReceiptBody::Inline(details)) = body {
                details
            } else {
                json!({})
            };
            (
                status(&code),
                error_wire(&code, details, Some(id), "rejected"),
            )
        }
        Terminal::Success(ReceiptBody::Payload(_)) => return Err(Error::Conflict.into()),
    };
    if let Some(operation_id) = operation_id {
        wire["operation_id"] = json!(operation_id);
    }
    Ok(reply(routes, ext, status, &wire))
}

fn project_id(value: Option<Value>) -> Result<String, Error> {
    if let Some(Value::String(id)) = value
        && identifier_valid(&id)
    {
        return Ok(id);
    }
    Err(Error::InvalidInput)
}

fn field<'a>(headers: &'a HeaderMap, name: &'static str) -> Result<Option<&'a str>, Error> {
    let all = headers.get_all(name);
    let mut values = all.iter();
    let first = values
        .next()
        .map(|v| v.to_str().map_err(|_| Error::InvalidInput))
        .transpose()?;
    if values.next().is_some() {
        return Err(Error::InvalidInput);
    }
    Ok(first)
}

fn bearer(headers: &HeaderMap) -> Result<&str, AuthError> {
    field(headers, "authorization")?
        .and_then(|header| header.strip_prefix("Bearer "))
        .filter(|token| !token.is_empty() && !token.contains(char::is_whitespace))
        .ok_or(AuthError::Unauthenticated)
}

fn status(code: &str) -> StatusCode {
    match code {
        "INVALID_INPUT" => StatusCode::BAD_REQUEST,
        "REVISION_REQUIRED" => StatusCode::PRECONDITION_REQUIRED,
        "COMMAND_ADMISSION_REQUIRED" => StatusCode::CONFLICT,
        "REVISION_CONFLICT" => StatusCode::PRECONDITION_FAILED,
        "NOT_FOUND" => StatusCode::NOT_FOUND,
        "FORBIDDEN" | "HUMAN_CHANNEL_REQUIRED" | "OWNER_PROOF_REFUSED" | "POLICY_DENIED" => {
            StatusCode::FORBIDDEN
        }
        "COMMAND_RESULT_EXPIRED" => StatusCode::GONE,
        "RESULT_TOO_LARGE" => StatusCode::PAYLOAD_TOO_LARGE,
        "STORE_UNAVAILABLE" | "STORE_FENCED" | "STORE_CONTINUITY_UNPROVED" => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        _ => StatusCode::CONFLICT,
    }
}

fn fault(
    routes: &Routes,
    ext: &Extensions,
    error: Fault,
    command_id: Option<CommandId>,
) -> Response {
    match error {
        Fault::Auth(AuthError::Store(Error::ReceiptUnavailable { command_id, .. })) => {
            crate::registry::receipt_unavailable_response(&command_id)
        }
        Fault::Auth(AuthError::Unauthenticated) => refuse(
            routes,
            ext,
            StatusCode::UNAUTHORIZED,
            "UNAUTHENTICATED",
            json!({}),
            command_id,
            "unknown",
        ),
        Fault::Auth(AuthError::Store(error)) => refuse(
            routes,
            ext,
            status(error.code()),
            error.code(),
            json!({}),
            command_id,
            "unknown",
        ),
        Fault::Rule("CURSOR_RESET", _) => refuse(
            routes,
            ext,
            StatusCode::CONFLICT,
            "CURSOR_RESET",
            json!({"reason":"projection_invalidated"}),
            command_id,
            "unknown",
        ),
        Fault::Rule(code, details) => refuse(
            routes,
            ext,
            status(code),
            code,
            details,
            command_id,
            "unknown",
        ),
    }
}

fn refuse(
    routes: &Routes,
    ext: &Extensions,
    status: StatusCode,
    code: &str,
    details: Value,
    command_id: Option<CommandId>,
    outcome: &str,
) -> Response {
    reply(
        routes,
        ext,
        status,
        &error_wire(code, details, command_id, outcome),
    )
}

fn error_wire(code: &str, details: Value, command_id: Option<CommandId>, outcome: &str) -> Value {
    let mut wire =
        json!({"error":{"code":code,"message":code,"details":details},"request_id":Uuid::new_v4()});
    if let Some(id) = command_id.filter(|_| code != "OWNER_PROOF_REFUSED") {
        wire["command_id"] = json!(id.as_uuid());
        wire["command_outcome"] = json!(outcome);
    }
    wire
}

fn reply(routes: &Routes, ext: &Extensions, status: StatusCode, wire: &Value) -> Response {
    let mut response = (routes.project)(ext, wire);
    if response.status().is_success() {
        *response.status_mut() = status;
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
