//! Component HTTP and tool fragments for 3I to mount.

mod catalog;
#[cfg(test)]
mod query_filter_tests;
pub use catalog::worker_tools;

use crate::{
    base::{
        QueryJson,
        command_http::{ParsedWrite, Reply, parse_write_command},
        limits::{KIB, MIB},
        receipt::ReceiptKind,
    },
    identity::{ProjectResponse, bearer, owner_headers, single},
};
use axum::{
    Router,
    extract::{Request, State},
    http::{StatusCode, request::Parts},
    response::Response,
    routing::{get, post},
};
use checklist_api_base::headers::rule_status_code;
use checklist_store_admission::{
    CommandId, OperationState, Receipt, ReceiptBody, ReceiptOutcome, Terminal,
};
use checklist_store_core::Error;
use checklist_store_media_decisions::{Fault, METHODS, Method};
use checklist_store_projects::ReadError;
use checklist_store_runtime::{identity::Mutation, media_decisions::MediaDecisions};
use serde_json::{Map, Value, json};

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
    let reply = Reply::new(routes.response, &parts.extensions, ReceiptKind::Media);
    let mut command_id = None;
    let result = if method.read() {
        handle_read(&routes, &reply, method, &parts, &mut command_id).await
    } else {
        handle_write(&routes, &reply, method, (&parts, body), &mut command_id).await
    };
    result.unwrap_or_else(|fault| render_fault(&reply, fault, command_id))
}

async fn handle_read(
    routes: &Routes,
    reply: &Reply<'_>,
    method: Method,
    parts: &Parts,
    command_id: &mut Option<CommandId>,
) -> Result<Response, Fault> {
    let mut decoder = QueryJson::new(&parts.extensions);
    let access = bearer(&parts.headers)?;
    let header_id = single(&parts.headers, "checklist-command-id")?;
    *command_id = header_id.map(str::parse::<CommandId>).transpose()?;
    if command_id.is_some() {
        return Err(Error::InvalidInput.into());
    }
    let mut args = read_query(&parts.uri, method, &mut decoder).map_err(read_to_fault)?;
    let project = take_project(&mut args)?;
    let data = routes
        .service
        .read(access, method, &project, &Value::Object(args))
        .await?;
    Ok(reply.json(StatusCode::OK, &json!({ "data": data })))
}

async fn handle_write(
    routes: &Routes,
    reply: &Reply<'_>,
    method: Method,
    (parts, body): (&Parts, axum::body::Body),
    command_id: &mut Option<CommandId>,
) -> Result<Response, Fault> {
    let (access, project, wire_id, args) =
        match parse_write_command(reply, parts, body, (256 * KIB, 2 * MIB), command_id).await? {
            ParsedWrite::Ready(a, p, w, args) => (a, p, w, args),
            ParsedWrite::Refused(response) => return Ok(response),
        };
    let signature = owner_headers(&parts.headers)?;
    let receipt = routes
        .service
        .write(
            access,
            method,
            &project,
            &Value::Object(args),
            Mutation {
                command_id: &wire_id,
                admission: single(&parts.headers, "checklist-command-admission")?,
                signature: signature.as_ref(),
            },
        )
        .await?;
    let (receipt, waiting) =
        resolve_receipt(&routes.service, access, method, &project, receipt).await?;
    Ok(reply.project_receipt(receipt, true, waiting)?)
}

async fn resolve_receipt(
    service: &MediaDecisions,
    access: &str,
    method: Method,
    project: &str,
    mut receipt: Receipt,
) -> Result<(Receipt, Option<String>), Fault> {
    let command_id = receipt.command_id.clone();
    let mut waiting = None;
    match &mut receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(body)) => {
            resolve_success_body(service, access, method, project, &command_id, body).await?;
        }
        ReceiptOutcome::Operation(op) => match &mut op.state {
            OperationState::Running if method == Method::RoundDelete => {
                waiting = service
                    .deletion_waiting_reason(project, op.id)
                    .await?
                    .map(str::to_owned);
            }
            OperationState::Succeeded(body) => {
                resolve_success_body(service, access, method, project, &command_id, body).await?;
            }
            _ => {}
        },
        _ => {}
    }
    Ok((receipt, waiting))
}

async fn resolve_success_body(
    service: &MediaDecisions,
    access: &str,
    method: Method,
    project: &str,
    command_id: &str,
    body: &mut ReceiptBody,
) -> Result<(), Fault> {
    let taken = std::mem::replace(body, ReceiptBody::Inline(Value::Null));
    let mut data = match taken {
        ReceiptBody::Inline(data) => data,
        ReceiptBody::Payload(payload) => {
            service
                .receipt_payload(access, method, project, command_id, payload)
                .await?
        }
    };
    if method == Method::RoundDelete && data.get("deletion_receipt_projection").is_some() {
        data = service.deletion_result(project, data).await?;
    }
    *body = ReceiptBody::Inline(data);
    Ok(())
}

fn render_fault(reply: &Reply<'_>, fault: Fault, command_id: Option<CommandId>) -> Response {
    match fault {
        Fault::Auth(error) => reply.reject_auth(error, command_id, false, false),
        Fault::Rule(code, details) => reply.refuse(
            rule_status_code(code),
            (code, details),
            command_id,
            "unknown",
        ),
    }
}

fn read_to_fault(error: ReadError) -> Fault {
    match error {
        ReadError::Auth(error) => Fault::Auth(error),
        ReadError::Rule(code, details) => Fault::Rule(code, details),
    }
}

fn take_project(args: &mut Map<String, Value>) -> Result<String, Error> {
    match args.remove("project_id") {
        Some(Value::String(id)) => Ok(id),
        _ => Err(Error::InvalidInput),
    }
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
        if key == "filter" {
            parse_compound_filter(&mut compound, &value, decoder)?;
            continue;
        }
        let decoded = decode_query_field(&key, value, decoder)?;
        if map.insert(key, decoded).is_some() {
            return Err(Error::InvalidInput.into());
        }
    }
    apply_compound_filter(&mut map, method, compound)?;
    Ok(map)
}

fn parse_compound_filter(
    compound: &mut Option<Map<String, Value>>,
    value: &str,
    decoder: &mut QueryJson<'_>,
) -> Result<(), ReadError> {
    let parsed = decoder
        .compound(value)
        .map_err(crate::base::query_read_error)?;
    if compound.replace(parsed).is_some() {
        return Err(Error::InvalidInput.into());
    }
    Ok(())
}

fn decode_query_field(
    key: &str,
    value: String,
    decoder: &mut QueryJson<'_>,
) -> Result<Value, ReadError> {
    match key {
        "limit" => Ok(json!(
            value.parse::<u32>().map_err(|_| Error::InvalidInput)?
        )),
        "expanded" => Ok(json!(
            value.parse::<bool>().map_err(|_| Error::InvalidInput)?
        )),
        "examples" | "items" if value.len() <= 16_384 => decoder
            .decode(value.as_bytes())
            .map_err(crate::base::query_read_error),
        _ => Ok(json!(value)),
    }
}

fn apply_compound_filter(
    map: &mut Map<String, Value>,
    method: Method,
    compound: Option<Map<String, Value>>,
) -> Result<(), ReadError> {
    let Some(compound) = compound else {
        return Ok(());
    };
    let field = match method {
        Method::ApprovedExamples => "examples",
        Method::ReworkPreview => "items",
        _ => return Err(Error::InvalidInput.into()),
    };
    let value = compound_value(compound, field)?;
    if map.insert(field.into(), value).is_some() {
        return Err(Error::InvalidInput.into());
    }
    Ok(())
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
