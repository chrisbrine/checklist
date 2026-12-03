//! HTTP and MCP registrar fragments for the shared 3I composition.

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
use checklist_domain::identity::identifier_valid;
use checklist_store_admission::{
    CommandId, Interruption, OperationState, Receipt, ReceiptBody, ReceiptOutcome, Terminal,
};
use checklist_store_core::{AuthError, Error};
use checklist_store_media_intake::{Fault, METHODS, Method, OriginalRead};
use checklist_store_runtime::{identity::Mutation, media_intake::MediaIntake};
use serde_json::{Map, Value, json};
use uuid::Uuid;

#[derive(Clone)]
struct Routes {
    service: MediaIntake,
    respond: ProjectResponse,
}

/// Mount the bounded command/query ingress.
pub fn router(service: MediaIntake, respond: ProjectResponse) -> Router {
    routes(service, respond, false)
}

/// Literal inputs use the shared document ingress. Media bytes use the 4A transfers.
pub fn document_router(service: MediaIntake, respond: ProjectResponse) -> Router {
    routes(service, respond, true)
}

fn routes(service: MediaIntake, respond: ProjectResponse, document: bool) -> Router {
    let mut router = Router::new();
    for method in METHODS
        .iter()
        .copied()
        .filter(|&method| (method == Method::Preview) == document)
    {
        let path = if method == Method::Get {
            format!("/v1/queries/{}", method.name())
        } else {
            format!("/v1/commands/{}", method.name())
        };
        router = if method == Method::Get {
            router.route(
                &path,
                get(move |State(routes): State<Routes>, request| handle(routes, method, request)),
            )
        } else {
            router.route(
                &path,
                post(move |State(routes): State<Routes>, request| handle(routes, method, request)),
            )
        };
    }
    if !document {
        router = router.route("/v1/commands/media_original_read", post(original_read));
    }
    router.with_state(Routes { service, respond })
}

async fn original_read(State(routes): State<Routes>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let result = async {
        let access = bearer(&parts.headers)?;
        if parts.uri.query().is_some()
            || singleton(&parts.headers, "content-encoding")?
                .is_some_and(|encoding| !encoding.eq_ignore_ascii_case("identity"))
        {
            return Err(Error::InvalidInput.into());
        }
        let bytes = to_bytes(body, 16 * KIB)
            .await
            .map_err(|_| Error::InvalidInput)?;
        let StrictJson(args) = serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?;
        let args: OriginalRead = serde_json::from_value(args).map_err(|_| Error::InvalidInput)?;
        routes.service.original_read(access, &args).await
    }
    .await;
    let mut response = match result {
        Ok(data) => reply(
            &routes,
            &parts.extensions,
            StatusCode::OK,
            &json!({"data":data,"request_id":Uuid::new_v4()}),
        ),
        Err(fault) => {
            let (code, status, details) = fault_status(fault);
            error(
                &routes,
                &parts.extensions,
                status,
                (code, details),
                None,
                "unknown",
            )
        }
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn bearer(headers: &HeaderMap) -> Result<&str, Fault> {
    singleton(headers, "authorization")?
        .and_then(|header| header.strip_prefix("Bearer "))
        .filter(|token| !token.is_empty() && !token.contains(char::is_whitespace))
        .ok_or_else(|| AuthError::Unauthenticated.into())
}

async fn handle(routes: Routes, method: Method, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let mut command_id = None;
    let result = async {
        let access = bearer(&parts.headers)?;
        let from_header = singleton(&parts.headers, "checklist-command-id")?;
        command_id = from_header.map(str::parse::<CommandId>).transpose()?;

        let mut args = if method == Method::Get {
            intake_query(&parts)?
        } else {
            match intake_body(method, &parts, body).await? {
                Ok(args) => args,
                Err((status, code)) => {
                    return Ok(error(
                        &routes,
                        &parts.extensions,
                        status,
                        (code, json!({})),
                        command_id,
                        "unknown",
                    ));
                }
            }
        };
        let project = args.remove("project_id").ok_or(Error::InvalidInput)?;
        let project = project
            .as_str()
            .filter(|id| identifier_valid(id))
            .ok_or(Error::InvalidInput)?;
        let from_body = args.remove("command_id");
        let from_body = from_body
            .as_ref()
            .map(|id| id.as_str().ok_or(Error::InvalidInput))
            .transpose()?;
        let body_id = from_body.map(str::parse::<CommandId>).transpose()?;
        if command_id.zip(body_id).is_some_and(|(a, b)| a != b) {
            command_id = None;
            return Err(Error::InvalidInput.into());
        }
        command_id = command_id.or(body_id);
        if matches!(method, Method::Get | Method::PublicationPreview) {
            return intake_read(&routes, method, &parts, access, project, (command_id, args)).await;
        }
        let receipt = submit_intake(
            &routes,
            method,
            access,
            &parts.headers,
            project,
            (from_header, from_body, args),
        )
        .await?;
        project_receipt(&routes, &parts.extensions, receipt)
    }
    .await;

    result.unwrap_or_else(|fault| intake_fault(&routes, &parts.extensions, fault, command_id))
}

fn intake_fault(
    routes: &Routes,
    ext: &Extensions,
    fault: Fault,
    command_id: Option<CommandId>,
) -> Response {
    if let Fault::Auth(AuthError::Store(Error::ReceiptUnavailable { command_id, .. })) = &fault {
        return crate::base::receipt_unavailable_response(command_id);
    }
    let (code, status, details) = fault_status(fault);
    error(routes, ext, status, (code, details), command_id, "unknown")
}

async fn submit_intake(
    routes: &Routes,
    method: Method,
    access: &str,
    headers: &HeaderMap,
    project: &str,
    (from_header, from_body, mut args): (Option<&str>, Option<&str>, Map<String, Value>),
) -> Result<Receipt, Fault> {
    crate::base::apply_media_revision(headers, &mut args)?;
    let command = from_header.or(from_body).ok_or(Error::AdmissionRequired)?;
    let signature = owner_headers(headers)?;
    let receipt = routes
        .service
        .write(
            access,
            method,
            project,
            &Value::Object(args),
            Mutation {
                command_id: command,
                admission: singleton(headers, "checklist-command-admission")?,
                signature: signature.as_ref(),
            },
        )
        .await?;
    routes
        .service
        .inline_receipt(access, method, project, receipt)
        .await
}

fn intake_query(parts: &axum::http::request::Parts) -> Result<Map<String, Value>, Fault> {
    let Query(pairs): Query<Vec<(String, String)>> =
        Query::try_from_uri(&parts.uri).map_err(|_| Error::InvalidInput)?;
    let mut args = Map::new();
    for (key, value) in pairs {
        let parsed = if key == "limit" {
            json!(value.parse::<u32>().map_err(|_| Error::InvalidInput)?)
        } else {
            json!(value)
        };
        if args.insert(key, parsed).is_some() {
            return Err(Error::InvalidInput.into());
        }
    }
    Ok(args)
}

async fn intake_body(
    method: Method,
    parts: &axum::http::request::Parts,
    body: axum::body::Body,
) -> Result<Result<Map<String, Value>, (StatusCode, &'static str)>, Fault> {
    if parts.uri.query().is_some() {
        return Err(Error::InvalidInput.into());
    }
    if singleton(&parts.headers, "content-encoding")?
        .is_some_and(|s| !s.eq_ignore_ascii_case("identity"))
    {
        return Ok(Err((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "UNSUPPORTED_ENCODING",
        )));
    }
    let (wire, decoded) = if method == Method::Preview {
        (DOCUMENT_FRAME_BYTES, TRANSIENT_BYTES - DOCUMENT_FRAME_BYTES)
    } else {
        (256 * KIB, 2 * MIB)
    };
    let too_large = (StatusCode::PAYLOAD_TOO_LARGE, "PAYLOAD_TOO_LARGE");
    let bytes = match to_bytes(body, wire).await {
        Ok(bytes) if decoded_json_charge(&bytes, decoded).is_ok() => bytes,
        _ => return Ok(Err(too_large)),
    };
    let StrictJson(Value::Object(args)) =
        serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?
    else {
        return Err(Error::InvalidInput.into());
    };
    Ok(Ok(args))
}

async fn intake_read(
    routes: &Routes,
    method: Method,
    parts: &axum::http::request::Parts,
    access: &str,
    project: &str,
    (command_id, args): (Option<CommandId>, Map<String, Value>),
) -> Result<Response, Fault> {
    if method == Method::Get && command_id.is_some() {
        return Err(Error::InvalidInput.into());
    }
    let is_page = args.contains_key("cursor");
    let view = routes
        .service
        .read(access, method, project, &Value::Object(args))
        .await?;
    let use_etag = method == Method::Get && !is_page && view.data["has_more"] == false;
    let unchanged = use_etag
        && singleton(&parts.headers, "if-none-match")?.is_some_and(|tags| {
            tags.split(',')
                .map(str::trim)
                .any(|tag| tag.strip_prefix("W/").unwrap_or(tag) == view.etag)
        });
    let mut response = if unchanged {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        reply(
            routes,
            &parts.extensions,
            StatusCode::OK,
            &json!({"data":view.data}),
        )
    };
    if use_etag && (unchanged || response.status().is_success()) {
        response.headers_mut().insert(
            header::ETAG,
            HeaderValue::from_str(&view.etag).map_err(|_| Error::Conflict)?,
        );
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-cache"),
        );
    } else {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    Ok(response)
}

fn fault_status(fault: Fault) -> (&'static str, StatusCode, Value) {
    match fault {
        Fault::Auth(AuthError::Unauthenticated) => {
            ("UNAUTHENTICATED", StatusCode::UNAUTHORIZED, json!({}))
        }
        Fault::Auth(AuthError::Store(error)) => (error.code(), status(error.code()), json!({})),
        Fault::Rule(code, details) => (code, status(code), details),
    }
}

fn project_receipt(routes: &Routes, ext: &Extensions, receipt: Receipt) -> Result<Response, Fault> {
    let id = receipt.command_id.parse::<CommandId>()?;
    let (terminal, operation) = match receipt.outcome {
        ReceiptOutcome::Terminal(outcome) => (outcome, None),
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
                    let details = json!({"operation_id":op.id,"recoverable":op.recoverable});
                    let outcome = if op.outcome_unknown {
                        "unknown"
                    } else {
                        "rejected"
                    };
                    return Ok(error(
                        routes,
                        ext,
                        status(code),
                        (code, details),
                        Some(id),
                        outcome,
                    ));
                }
            };
            let mut response = reply(
                routes,
                ext,
                StatusCode::ACCEPTED,
                &json!({
                    "command_id":id.as_uuid(),"command_outcome":"accepted","operation_id":op.id,
                    "data":{"id":op.id,"state":state,"revision":op.revision}
                }),
            );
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
    terminal_reply(routes, ext, id, operation, terminal)
}

fn terminal_reply(
    routes: &Routes,
    ext: &Extensions,
    id: CommandId,
    operation: Option<Uuid>,
    result: Terminal,
) -> Result<Response, Fault> {
    let (status_code, mut wire) = match result {
        Terminal::Success(ReceiptBody::Inline(data)) => (
            StatusCode::OK,
            json!({"command_id":id.as_uuid(),"command_outcome":"succeeded","data":data}),
        ),
        Terminal::Failure { code, body } => {
            let details = match body {
                Some(ReceiptBody::Inline(data)) => data,
                _ => json!({}),
            };
            (
                status(&code),
                error_wire(&code, details, Some(id), "rejected"),
            )
        }
        Terminal::Success(ReceiptBody::Payload(_)) => return Err(Error::Conflict.into()),
    };
    if let Some(operation) = operation {
        wire["operation_id"] = json!(operation);
    }
    Ok(reply(routes, ext, status_code, &wire))
}

fn singleton<'a>(headers: &'a HeaderMap, name: &'static str) -> Result<Option<&'a str>, Error> {
    let all = headers.get_all(name);
    let mut values = all.iter();
    let first = values
        .next()
        .map(|value| value.to_str().map_err(|_| Error::InvalidInput))
        .transpose()?;
    if values.next().is_some() {
        return Err(Error::InvalidInput);
    }
    Ok(first)
}

fn status(code: &str) -> StatusCode {
    match code {
        "INVALID_INPUT" => StatusCode::BAD_REQUEST,
        "REVISION_REQUIRED" => StatusCode::PRECONDITION_REQUIRED,
        "REVISION_CONFLICT" => StatusCode::PRECONDITION_FAILED,
        "NOT_FOUND" => StatusCode::NOT_FOUND,
        "FORBIDDEN" | "HUMAN_CHANNEL_REQUIRED" | "OWNER_PROOF_REFUSED" => StatusCode::FORBIDDEN,
        "COMMAND_RESULT_EXPIRED" | "ORIGINAL_CLEANED" => StatusCode::GONE,
        "RESULT_TOO_LARGE" | "CAPACITY_EXCEEDED" => StatusCode::PAYLOAD_TOO_LARGE,
        "STORE_UNAVAILABLE"
        | "STORE_FENCED"
        | "STORE_CONTINUITY_UNPROVED"
        | "OBJECT_STORE_UNAVAILABLE" => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::CONFLICT,
    }
}

fn error_wire(code: &str, details: Value, id: Option<CommandId>, outcome: &str) -> Value {
    let mut wire =
        json!({"error":{"code":code,"message":code,"details":details},"request_id":Uuid::new_v4()});
    if let Some(id) = id.filter(|_| code != "OWNER_PROOF_REFUSED") {
        wire["command_id"] = json!(id.as_uuid());
        wire["command_outcome"] = json!(outcome);
    }
    wire
}

fn error(
    routes: &Routes,
    ext: &Extensions,
    status: StatusCode,
    (code, details): (&str, Value),
    id: Option<CommandId>,
    outcome: &str,
) -> Response {
    reply(routes, ext, status, &error_wire(code, details, id, outcome))
}

fn reply(routes: &Routes, ext: &Extensions, status: StatusCode, data: &Value) -> Response {
    let mut response = (routes.respond)(ext, data);
    if response.status().is_success() {
        *response.status_mut() = status;
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
