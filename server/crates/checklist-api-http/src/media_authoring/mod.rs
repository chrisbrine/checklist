//! Media registration fragment. The public router and its MCP assembly are owned by 3I.

mod catalog;
#[cfg(test)]
use axum::http::Extensions;
#[cfg(test)]
mod query_filter_tests;

pub use catalog::worker_tools;

use crate::{
    base::{
        QueryJson,
        command_http::{ParsedWrite, Reply, parse_write_command, take_project_id},
        limits::{DOCUMENT_FRAME_BYTES, KIB, MIB, TRANSIENT_BYTES},
        receipt::ReceiptKind,
    },
    identity::{ProjectResponse, bearer, owner_headers, single},
};
use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderMap, request::Parts},
    response::Response,
    routing::{get, post},
};
use checklist_api_base::{
    headers::{apply_if_match_revision, rule_status_code},
    http_reply::conditional_view_response,
};
use checklist_store_admission::{CommandId, Receipt};
use checklist_store_core::Error;
use checklist_store_media_authoring::{Fault, METHODS, Method};
use checklist_store_projects::ReadError;
use checklist_store_runtime::identity::{IdentityService, Mutation};
use serde_json::{Map, Value, json};
use std::sync::Arc;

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
        .filter(|&method| document(method) == documents && method != Method::BulkSelection)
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
    let reply = Reply::new(routes.project, &parts.extensions, ReceiptKind::Media);
    read_inner(&routes, method, &parts)
        .await
        .unwrap_or_else(|err| render_fault(&reply, err, None))
}

async fn read_inner(routes: &Routes, method: Method, parts: &Parts) -> Result<Response, Fault> {
    let access = bearer(&parts.headers)?;
    let mut decoder = QueryJson::new(&parts.extensions);
    let mut query = query(&parts.uri, method, &mut decoder).map_err(|error| match error {
        ReadError::Auth(error) => Fault::Auth(error),
        ReadError::Rule(code, details) => Fault::Rule(code, details),
    })?;
    let project = take_project_id(&mut query)?;
    let request_has_cursor = query.contains_key("cursor");
    let view = routes
        .service
        .read_media(access, method, &project, &Value::Object(query))
        .await?;
    let etag = (!request_has_cursor && !view.data["next_cursor"].is_string())
        .then_some(view.etag.as_str());
    Ok(conditional_view_response(
        routes.project,
        &parts.extensions,
        &parts.headers,
        &view.data,
        etag,
    )?)
}

fn query(
    uri: &axum::http::Uri,
    method: Method,
    decoder: &mut QueryJson<'_>,
) -> Result<Map<String, Value>, ReadError> {
    let raw = QueryJson::pairs(uri, true)?;
    let mut args = Map::new();
    for (key, value) in raw {
        if value.contains('\0') || value.len() > 65_536 {
            return Err(Error::InvalidInput.into());
        }
        if key == "state" && method == Method::RoundList {
            push_round_state(&mut args, value)?;
            continue;
        }
        let decoded = decode_query_value(&key, value, method, decoder)?;
        if args.insert(key, decoded).is_some() {
            return Err(Error::InvalidInput.into());
        }
    }
    crate::base::apply_item_filter(&mut args)?;
    Ok(args)
}

fn push_round_state(args: &mut Map<String, Value>, value: String) -> Result<(), Error> {
    let states = args
        .entry("state")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .expect("state values are repeated scalars");
    if states.len() == 5 {
        return Err(Error::InvalidInput);
    }
    states.push(json!(value));
    Ok(())
}

fn decode_query_value(
    key: &str,
    value: String,
    method: Method,
    decoder: &mut QueryJson<'_>,
) -> Result<Value, ReadError> {
    match key {
        "limit" | "offset" => Ok(json!(
            value.parse::<i64>().map_err(|_| Error::InvalidInput)?
        )),
        "filter" if matches!(method, Method::ItemPage | Method::ItemCounts) => Ok(Value::Object(
            decoder
                .compound(&value)
                .map_err(crate::base::query_read_error)?,
        )),
        "filter" | "list" => Err(Error::InvalidInput.into()),
        _ => Ok(json!(value)),
    }
}

async fn command(routes: Routes, method: Method, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let reply = Reply::new(routes.project, &parts.extensions, ReceiptKind::Media);
    let mut command_id = None;
    command_inner(&routes, &reply, method, (&parts, body), &mut command_id)
        .await
        .unwrap_or_else(|err| render_fault(&reply, err, command_id))
}

async fn command_inner(
    routes: &Routes,
    reply: &Reply<'_>,
    method: Method,
    (parts, body): (&Parts, axum::body::Body),
    command_id: &mut Option<CommandId>,
) -> Result<Response, Fault> {
    let limits = if document(method) {
        (DOCUMENT_FRAME_BYTES, TRANSIENT_BYTES - DOCUMENT_FRAME_BYTES)
    } else {
        (256 * KIB, 2 * MIB)
    };
    let (access, project, wire, mut args) =
        match parse_write_command(reply, parts, body, limits, command_id).await? {
            ParsedWrite::Ready(a, p, w, args) => (a, p, w, args),
            ParsedWrite::Refused(response) => return Ok(response),
        };
    apply_if_match_revision(&parts.headers, &mut args)?;
    let receipt = submit_media(routes, method, access, &parts.headers, &project, (&wire, args)).await?;
    Ok(reply.project_receipt(receipt, true, None)?)
}

async fn submit_media(
    routes: &Routes,
    method: Method,
    access: &str,
    headers: &HeaderMap,
    project: &str,
    (wire, args): (&str, Map<String, Value>),
) -> Result<Receipt, Fault> {
    let signature = owner_headers(headers)?;
    routes
        .service
        .write_media(
            access,
            method,
            project,
            &Value::Object(args),
            Mutation {
                command_id: wire,
                admission: single(headers, "checklist-command-admission")?,
                signature: signature.as_ref(),
            },
        )
        .await
}

fn render_fault(reply: &Reply<'_>, error: Fault, command_id: Option<CommandId>) -> Response {
    match error {
        Fault::Auth(error) => reply.reject_auth(error, command_id, false, false),
        Fault::Rule("CURSOR_RESET", _) => reply.refuse(
            axum::http::StatusCode::CONFLICT,
            (
                "CURSOR_RESET",
                json!({ "reason": "projection_invalidated" }),
            ),
            command_id,
            "unknown",
        ),
        Fault::Rule(code, details) => reply.refuse(
            rule_status_code(code),
            (code, details),
            command_id,
            "unknown",
        ),
    }
}
