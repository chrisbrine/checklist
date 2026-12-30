//! HTTP and MCP registrar fragments for the shared 3I composition.

mod catalog;
mod readers;
pub use catalog::worker_tools;
pub use readers::reader_paths;

use crate::{
    base::{
        command_http::{Reply, read_command_object, resolve_command_id, take_project_id},
        limits::{DOCUMENT_FRAME_BYTES, KIB, MIB, TRANSIENT_BYTES},
        receipt::ReceiptKind,
    },
    identity::{ProjectResponse, bearer, owner_headers, single},
};
use axum::{
    Router,
    extract::{Query, Request, State},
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
use checklist_store_media_intake::{Fault, METHODS, Method};
use checklist_store_runtime::{identity::Mutation, media_intake::MediaIntake};
use serde_json::{Map, Value, json};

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
        router = readers::mount(router);
    }
    router.with_state(Routes { service, respond })
}

async fn handle(routes: Routes, method: Method, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let reply = Reply::new(routes.respond, &parts.extensions, ReceiptKind::Media);
    let mut command_id = None;
    handle_inner(&routes, &reply, method, (&parts, body), &mut command_id)
        .await
        .unwrap_or_else(|fault| intake_fault(&reply, fault, command_id))
}

async fn handle_inner(
    routes: &Routes,
    reply: &Reply<'_>,
    method: Method,
    (parts, body): (&Parts, axum::body::Body),
    command_id: &mut Option<CommandId>,
) -> Result<Response, Fault> {
    let access = bearer(&parts.headers)?;
    let from_header = single(&parts.headers, "checklist-command-id")?;
    *command_id = from_header.map(str::parse::<CommandId>).transpose()?;
    let mut args = match decode_args(method, parts, body).await? {
        Ok(args) => args,
        Err((status, code)) => {
            return Ok(reply.refuse(status, (code, json!({})), *command_id, "unknown"));
        }
    };
    let project = take_project_id(&mut args)?;
    let wire_id = resolve_command_id(from_header, &mut args, command_id)?;
    if matches!(method, Method::Get | Method::PublicationPreview) {
        return intake_read(routes, method, parts, access, &project, (*command_id, args)).await;
    }
    let wire = wire_id.ok_or(Error::AdmissionRequired)?;
    let receipt = submit_intake(
        routes,
        method,
        access,
        &parts.headers,
        &project,
        (&wire, args),
    )
    .await?;
    Ok(reply.project_receipt(receipt, true, None)?)
}

async fn decode_args(
    method: Method,
    parts: &Parts,
    body: axum::body::Body,
) -> Result<Result<Map<String, Value>, (axum::http::StatusCode, &'static str)>, Fault> {
    if method == Method::Get {
        return Ok(Ok(intake_query(parts)?));
    }
    if parts.uri.query().is_some() {
        return Err(Error::InvalidInput.into());
    }
    let (wire, decoded) = if method == Method::Preview {
        (DOCUMENT_FRAME_BYTES, TRANSIENT_BYTES - DOCUMENT_FRAME_BYTES)
    } else {
        (256 * KIB, 2 * MIB)
    };
    Ok(read_command_object(&parts.headers, body, wire, decoded).await?)
}

fn intake_fault(reply: &Reply<'_>, fault: Fault, command_id: Option<CommandId>) -> Response {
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

async fn submit_intake(
    routes: &Routes,
    method: Method,
    access: &str,
    headers: &HeaderMap,
    project: &str,
    (command, mut args): (&str, Map<String, Value>),
) -> Result<Receipt, Fault> {
    apply_if_match_revision(headers, &mut args)?;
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
                admission: single(headers, "checklist-command-admission")?,
                signature: signature.as_ref(),
            },
        )
        .await?;
    routes
        .service
        .inline_receipt(access, method, project, receipt)
        .await
}

fn intake_query(parts: &Parts) -> Result<Map<String, Value>, Fault> {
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

async fn intake_read(
    routes: &Routes,
    method: Method,
    parts: &Parts,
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
    let etag = (method == Method::Get && !is_page && view.data["has_more"] == false)
        .then_some(view.etag.as_str());
    Ok(conditional_view_response(
        routes.respond,
        &parts.extensions,
        &parts.headers,
        &view.data,
        etag,
    )?)
}
