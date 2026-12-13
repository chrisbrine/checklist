//! Component HTTP and tool fragments for 3I to mount.

mod catalog;
#[cfg(test)]
mod query_filter_tests;
pub use catalog::worker_tools;

use crate::{
    base::{QueryJson, limits::decoded_json_charge},
    identity::{ProjectResponse, StrictJson, owner_headers},
};
use axum::{
    Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use checklist_store_admission::{
    CommandId, Interruption, OperationState, Receipt, ReceiptBody, ReceiptOutcome, Terminal,
};
use checklist_store_core::{AuthError, Error};
use checklist_store_media_decisions::{Fault, METHODS, Method};
use checklist_store_projects::ReadError;
use checklist_store_runtime::{identity::Mutation, media_decisions::MediaDecisions};
use serde_json::{Map, Value, json};
use uuid::Uuid;

#[derive(Clone)]
struct Routes {
    service: MediaDecisions,
    response: ProjectResponse,
}

pub fn router(service: MediaDecisions, response: ProjectResponse) -> Router {
    let mut router = Router::new();
    for method in METHODS.iter().copied() {
        let path = format!(
            "/v1/{}/{}",
            if method.read() { "queries" } else { "commands" },
            method.name()
        );
        let handle = move |State(routes): State<Routes>, request| route(routes, method, request);
        router = if method.read() {
            router.route(&path, get(handle))
        } else {
            router.route(&path, post(handle))
        };
    }
    router.with_state(Routes { service, response })
}

async fn route(routes: Routes, method: Method, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let mut command_id = None;
    let result = async {
        let mut decoder = QueryJson::new(&parts.extensions);
        let access = bearer(&parts.headers)?;
        let header_id = field(&parts.headers, "checklist-command-id")?;
        command_id = header_id.map(str::parse::<CommandId>).transpose()?;
        let mut args = if method.read() {
            if command_id.is_some() {
                return Err(Error::InvalidInput.into());
            }
            read_query(&parts.uri, method, &mut decoder).map_err(|error| match error {
                ReadError::Auth(error) => Fault::Auth(error),
                ReadError::Rule(code, details) => Fault::Rule(code, details),
            })?
        } else {
            command_body(&parts, body).await?
        };
        let project = args.remove("project_id").ok_or(Error::InvalidInput)?;
        let project = project.as_str().ok_or(Error::InvalidInput)?;
        if method.read() {
            let data = routes
                .service
                .read(access, method, project, &Value::Object(args))
                .await?;
            return Ok((StatusCode::OK, json!({"data":data}), None));
        }
        let from_body = args.remove("command_id");
        let body_id = from_body
            .as_ref()
            .map(|v| v.as_str().ok_or(Error::InvalidInput))
            .transpose()?;
        let parsed = body_id.map(str::parse::<CommandId>).transpose()?;
        if command_id.zip(parsed).is_some_and(|(a, b)| a != b) {
            return Err(Error::InvalidInput.into());
        }
        command_id = command_id.or(parsed);
        let wire_id = header_id.or(body_id).ok_or(Error::AdmissionRequired)?;
        let signature = owner_headers(&parts.headers)?;
        let receipt = routes
            .service
            .write(
                access,
                method,
                project,
                &Value::Object(args),
                Mutation {
                    command_id: wire_id,
                    admission: field(&parts.headers, "checklist-command-admission")?,
                    signature: signature.as_ref(),
                },
            )
            .await?;
        wire_receipt(&routes.service, access, method, project, receipt).await
    }
    .await;
    project_result(&routes, &parts, result, command_id)
}

fn bearer(headers: &HeaderMap) -> Result<&str, AuthError> {
    field(headers, "authorization")?
        .and_then(|header| header.split_once(' '))
        .filter(|(scheme, value)| {
            scheme.eq_ignore_ascii_case("bearer")
                && !value.is_empty()
                && value.len() <= 128
                && !value.contains(char::is_whitespace)
        })
        .map(|(_, token)| token)
        .ok_or(AuthError::Unauthenticated)
}

type WireReply = (StatusCode, Value, Option<Uuid>);

fn project_result(
    routes: &Routes,
    parts: &axum::http::request::Parts,
    result: Result<WireReply, Fault>,
    command_id: Option<CommandId>,
) -> Response {
    let (status, wire, location) = match result {
        Ok(result) => result,
        Err(fault) => {
            if let Fault::Auth(AuthError::Store(Error::ReceiptUnavailable { command_id, cause })) =
                &fault
            {
                return crate::base::media_receipt_response(command_id, cause);
            }
            let (code, details) = match fault {
                Fault::Rule(code, details) => (code, details),
                Fault::Auth(AuthError::Unauthenticated) => ("UNAUTHENTICATED", json!({})),
                Fault::Auth(AuthError::Store(error)) => (error.code(), json!({})),
            };
            (
                status(code),
                error(code, details, command_id, "unknown"),
                None,
            )
        }
    };
    let mut response = (routes.response)(&parts.extensions, &wire);
    if response.status().is_success() {
        *response.status_mut() = status;
        if let Some(id) = location {
            let Ok(location) = HeaderValue::from_str(&format!("/v1/operations/{id}")) else {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            };
            response.headers_mut().insert(header::LOCATION, location);
        }
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn read_query(
    uri: &axum::http::Uri,
    method: Method,
    decoder: &mut QueryJson<'_>,
) -> Result<Map<String, Value>, ReadError> {
    let pairs = QueryJson::pairs(uri, false)?;
    let mut map = Map::new();
    let mut compound = None;
    for (key, value) in pairs {
        let value = match key.as_str() {
            "filter" if compound.is_none() => {
                compound = Some(decoder.compound(&value)?);
                continue;
            }
            "filter" => return Err(Error::InvalidInput.into()),
            "limit" => json!(value.parse::<u32>().map_err(|_| Error::InvalidInput)?),
            "expanded" => json!(value.parse::<bool>().map_err(|_| Error::InvalidInput)?),
            "examples" | "items" if value.len() <= 16384 => decoder.decode(value.as_bytes())?,
            _ => json!(value),
        };
        if map.insert(key, value).is_some() {
            return Err(Error::InvalidInput.into());
        }
    }
    if let Some(compound) = compound {
        let field = match method {
            Method::ApprovedExamples => "examples",
            Method::ReworkPreview => "items",
            _ => return Err(Error::InvalidInput.into()),
        };
        let value = compound_value(compound, field)?;
        if map.insert(field.into(), value).is_some() {
            return Err(Error::InvalidInput.into());
        }
    }
    Ok(map)
}

fn compound_value(mut fields: Map<String, Value>, field: &str) -> Result<Value, Error> {
    let value = fields.remove(field).ok_or(Error::InvalidInput)?;
    let valid = if field == "examples" {
        value.is_object()
    } else {
        value
            .as_array()
            .is_some_and(|items| items.iter().all(Value::is_object))
    };
    if !valid || !fields.is_empty() {
        return Err(Error::InvalidInput);
    }
    Ok(value)
}

async fn command_body(
    parts: &axum::http::request::Parts,
    body: axum::body::Body,
) -> Result<Map<String, Value>, Fault> {
    if parts.uri.query().is_some() {
        return Err(Error::InvalidInput.into());
    }
    if field(&parts.headers, "content-encoding")?
        .is_some_and(|s| !s.eq_ignore_ascii_case("identity"))
    {
        return Err(Fault::Rule("UNSUPPORTED_ENCODING", json!({})));
    }
    let bytes = to_bytes(body, 262144)
        .await
        .map_err(|_| Fault::Rule("PAYLOAD_TOO_LARGE", json!({})))?;
    decoded_json_charge(&bytes, 2 * 1024 * 1024)
        .map_err(|_| Fault::Rule("PAYLOAD_TOO_LARGE", json!({})))?;
    let StrictJson(Value::Object(map)) =
        serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?
    else {
        return Err(Error::InvalidInput.into());
    };
    Ok(map)
}

async fn wire_receipt(
    service: &MediaDecisions,
    access: &str,
    method: Method,
    project: &str,
    receipt: Receipt,
) -> Result<WireReply, Fault> {
    let id = receipt.command_id.parse::<CommandId>()?;
    let (terminal, operation) = match receipt.outcome {
        ReceiptOutcome::Terminal(terminal) => (terminal, None),
        ReceiptOutcome::Operation(op) => match op.state {
            OperationState::Queued | OperationState::Running => {
                return pending_receipt(service, method, project, id, op).await;
            }
            OperationState::Succeeded(body) => (Terminal::Success(body), Some(op.id)),
            OperationState::Failed(terminal) => (terminal, Some(op.id)),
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
                return Ok((
                    status(code),
                    error(
                        code,
                        json!({"operation_id":op.id,"recoverable":op.recoverable}),
                        Some(id),
                        outcome,
                    ),
                    None,
                ));
            }
        },
        _ => return Err(Error::Conflict.into()),
    };
    let (status, mut reply) = terminal_reply(
        service,
        access,
        method,
        project,
        &receipt.command_id,
        terminal,
    )
    .await?;
    if let Some(operation) = operation {
        reply["operation_id"] = json!(operation);
    }
    Ok((status, reply, None))
}

async fn pending_receipt(
    service: &MediaDecisions,
    method: Method,
    project: &str,
    id: CommandId,
    op: checklist_store_admission::Operation,
) -> Result<WireReply, Fault> {
    let state = if op.state == OperationState::Queued {
        "queued"
    } else {
        "running"
    };
    let mut data = json!({"id":op.id,"state":state,"revision":op.revision});
    if method == Method::RoundDelete
        && state == "running"
        && let Some(reason) = service.deletion_waiting_reason(project, op.id).await?
    {
        data["waiting_reason"] = json!(reason);
    }
    Ok((
        StatusCode::ACCEPTED,
        json!({"command_id":id.as_uuid(),"command_outcome":"accepted",
        "operation_id":op.id,"data":data}),
        Some(op.id),
    ))
}

async fn terminal_reply(
    service: &MediaDecisions,
    access: &str,
    method: Method,
    project: &str,
    command_id: &str,
    terminal: Terminal,
) -> Result<(StatusCode, Value), Fault> {
    let id = command_id.parse::<CommandId>()?;
    Ok(match terminal {
        Terminal::Success(body) => {
            let data = match body {
                ReceiptBody::Inline(data) => data,
                ReceiptBody::Payload(payload) => {
                    service
                        .receipt_payload(access, method, project, command_id, payload)
                        .await?
                }
            };
            let data = if method == Method::RoundDelete
                && data.get("deletion_receipt_projection").is_some()
            {
                service.deletion_result(project, data).await?
            } else {
                data
            };
            (
                StatusCode::OK,
                json!({"command_id":id.as_uuid(),"command_outcome":"succeeded","data":data}),
            )
        }
        Terminal::Failure { code, body } => {
            let details = match body {
                Some(ReceiptBody::Inline(v)) => v,
                _ => json!({}),
            };
            (status(&code), error(&code, details, Some(id), "rejected"))
        }
    })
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

fn status(code: &str) -> StatusCode {
    match code {
        "PROJECTION_BUSY" => StatusCode::TOO_MANY_REQUESTS,
        "INVALID_INPUT" => StatusCode::BAD_REQUEST,
        "UNAUTHENTICATED" => StatusCode::UNAUTHORIZED,
        "FORBIDDEN" | "HUMAN_CHANNEL_REQUIRED" | "OWNER_PROOF_REFUSED" => StatusCode::FORBIDDEN,
        "NOT_FOUND" => StatusCode::NOT_FOUND,
        "COMMAND_RESULT_EXPIRED" => StatusCode::GONE,
        "REVISION_CONFLICT" => StatusCode::PRECONDITION_FAILED,
        "REVISION_REQUIRED" => StatusCode::PRECONDITION_REQUIRED,
        "STORE_UNAVAILABLE" | "STORE_FENCED" | "STORE_CONTINUITY_UNPROVED" => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        "PAYLOAD_TOO_LARGE" | "RESULT_TOO_LARGE" => StatusCode::PAYLOAD_TOO_LARGE,
        "UNSUPPORTED_ENCODING" => StatusCode::UNSUPPORTED_MEDIA_TYPE,
        _ => StatusCode::CONFLICT,
    }
}

fn error(code: &str, details: Value, id: Option<CommandId>, outcome: &str) -> Value {
    let mut result =
        json!({"error":{"code":code,"message":code,"details":details},"request_id":Uuid::new_v4()});
    if let Some(id) = id.filter(|_| code != "OWNER_PROOF_REFUSED") {
        result["command_id"] = json!(id.as_uuid());
        result["command_outcome"] = json!(outcome);
    }
    result
}
