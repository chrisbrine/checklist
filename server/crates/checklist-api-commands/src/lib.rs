//! HTTP `/v1/commands/*` and `/v1/operations/*` routes, command dispatch, and receipt waits.

mod dispatch;
mod receipt;
mod routes;
mod work;

pub use work::dispatch_work;

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Path, Request, State},
    http::StatusCode,
    response::Response,
    routing::{get, post},
};
use checklist_api::base::mcp::reconciliation::{
    ReconciliationContext, attach_http_error, audience_of, is_lock_contention,
    lock_contention_details, store_receipt_refusal_response,
};
use checklist_api::base::receipt::ReceiptKind;
use checklist_api::base::{
    framing::JsonFrame,
    limits::{ORDINARY_FRAME_BYTES, check_review_input, command_body_limit, command_decode_budget},
};
use checklist_api_registry_core::metrics::{RefusalSurface, command_span, server_metrics};
use checklist_api_registry_core::{
    AwaitedReceipt, Input, ReceiptWaitDeadline, RegistryCore, RegistryDispatch, auth_status_code,
    bearer, build_mutation, command_refusal_wire, mutation_headers, single,
};
use checklist_store_admission::Receipt;
use checklist_store_core::{AuthError, Error};
use checklist_store_projects::ReadError;
use checklist_store_runtime::identity::{Mutation, ReceiptLocator};
use futures_util::future::BoxFuture;
use routes::{command_status, operation, operation_wait};
use serde_json::json;
use std::{sync::Arc, time::Duration};
use tracing::Instrument as _;

#[derive(Clone)]
pub(crate) struct Commands(pub(crate) RegistryCore);

#[derive(Clone)]
pub(crate) struct CommandRoutes {
    pub(crate) core: RegistryCore,
    dispatch: Arc<dyn RegistryDispatch>,
}

pub fn router(core: RegistryCore, dispatch: Arc<dyn RegistryDispatch>) -> Router {
    Router::new()
        .route("/v1/commands/{method}", post(command).get(command_status))
        .route("/v1/operations/{operation_id}", get(operation))
        .route("/v1/operations/{operation_id}/wait", get(operation_wait))
        .with_state(CommandRoutes { core, dispatch })
}

pub fn dispatch_command<'a>(
    core: &'a RegistryCore,
    access: &'a str,
    method: &'a str,
    input: &'a Input,
    mutation: Mutation<'a>,
) -> BoxFuture<'a, Result<Receipt, ReadError>> {
    let commands = Commands(core.clone());
    Box::pin(async move {
        commands
            .dispatch_command(access, method, input, mutation)
            .await
    })
}

pub fn message_wire<'a>(
    core: &'a RegistryCore,
    access: &'a str,
    project: Option<&'a str>,
    receipt: &'a Receipt,
) -> BoxFuture<'a, Result<Option<String>, AuthError>> {
    let commands = Commands(core.clone());
    Box::pin(async move { commands.message_wire(access, project, receipt).await })
}

pub fn await_addressed<'a>(
    core: &'a RegistryCore,
    access: &'a str,
    locator: ReceiptLocator,
    project: Option<&'a str>,
    wait: Option<Duration>,
    transport: Option<&'a ReceiptWaitDeadline>,
) -> BoxFuture<'a, AwaitedReceipt> {
    let commands = Commands(core.clone());
    Box::pin(async move {
        commands
            .await_addressed(access, locator, project, wait, transport)
            .await
    })
}

fn retention_error(error: checklist_store_runtime::retention_records::RetentionError) -> ReadError {
    use checklist_store_runtime::retention_records::RetentionError as R;
    match error {
        R::Auth(error) => ReadError::Auth(error),
        R::Store(error) => ReadError::Auth(AuthError::Store(error)),
        R::Rule(code, details) => ReadError::Rule(code, details),
    }
}

async fn command(
    State(routes): State<CommandRoutes>,
    Path(method): Path<String>,
    request: Request,
) -> Response {
    let span = command_span(&method);
    let (parts, body) = request.into_parts();
    let (mut command_id, mut scope_info) = (None, (None::<String>, None::<&'static str>));
    let result = run_command(
        &routes.dispatch,
        &method,
        (&parts, body),
        &mut command_id,
        &mut scope_info,
    )
    .instrument(span.clone())
    .await;
    let res = command_response(
        &routes.core,
        &parts.extensions,
        (&method, scope_info),
        result,
        command_id,
    );
    span.record("status", res.status().as_u16());
    res
}

async fn run_command(
    dispatch: &Arc<dyn RegistryDispatch>,
    method: &str,
    (parts, body): (&axum::http::request::Parts, Body),
    command_id: &mut Option<String>,
    scope_info: &mut (Option<String>, Option<&'static str>),
) -> Result<(Receipt, Option<String>), ReadError> {
    let access = bearer(&parts.headers)?;
    scope_info.1 = audience_of(access);
    let input = decode_command_input(method, parts, body).await?;
    *command_id = Some(input.id.clone());
    scope_info.0 = input.project.clone();
    let (admission, signature) = mutation_headers(&parts.headers)?;
    let mutation = build_mutation(&input.id, admission, signature.as_ref());
    let receipt = dispatch
        .dispatch_command(access, method, &input, mutation)
        .await?;
    let raw = if method == "message_send" {
        dispatch
            .message_wire(access, input.project.as_deref(), &receipt)
            .await?
    } else {
        None
    };
    Ok((receipt, raw))
}

async fn decode_command_input(
    method: &str,
    parts: &axum::http::request::Parts,
    body: Body,
) -> Result<Input, ReadError> {
    let content = single(&parts.headers, "content-type")?
        .and_then(|v| v.split(';').next())
        .map(str::trim);
    if parts.uri.query().is_some() || content != Some("application/json") {
        return Err(Error::InvalidInput.into());
    }
    let limit = command_body_limit(method);
    if let Some(frame) = parts.extensions.get::<Arc<JsonFrame>>() {
        if frame.as_bytes().len() > limit
            || (limit == ORDINARY_FRAME_BYTES
                && frame.decoded_charge() > command_decode_budget(limit))
        {
            return Err(ReadError::Rule("PAYLOAD_TOO_LARGE", json!({})));
        }
        return Ok(Input::decode_frame(method, frame, &parts.headers)?);
    }
    let bytes = to_bytes(body, limit)
        .await
        .map_err(|_| ReadError::Rule("PAYLOAD_TOO_LARGE", json!({})))?;
    check_review_input(&bytes, limit)
        .map_err(|_| ReadError::Rule("PAYLOAD_TOO_LARGE", json!({})))?;
    Ok(Input::decode(method, &bytes, &parts.headers)?)
}

fn command_response(
    core: &RegistryCore,
    ext: &axum::http::Extensions,
    (method, (project, audience)): (&str, (Option<String>, Option<&'static str>)),
    result: Result<(Receipt, Option<String>), ReadError>,
    command_id: Option<String>,
) -> Response {
    match (result, command_id) {
        (Ok((receipt, Some(raw))), _) => {
            core.raw_receipt(ext, raw, (&receipt.command_id, ReceiptKind::Command))
        }
        (Ok((receipt, None)), _) => {
            let cmd = receipt.command_id.clone();
            let ctx = ReconciliationContext {
                method: Some(method),
                project_id: project.as_deref(),
                command_id: Some(&cmd),
                operation_id: None,
                audience,
            };
            core.receipt_with_ctx(ext, receipt, true, (None, None), (&ctx, None))
        }
        (Err(error), id) => command_error_response(
            core,
            ext,
            (method, project.as_deref(), id.as_deref(), audience),
            error,
        ),
    }
}

fn command_error_response(
    core: &RegistryCore,
    ext: &axum::http::Extensions,
    (method, project_id, id, audience): (&str, Option<&str>, Option<&str>, Option<&str>),
    error: ReadError,
) -> Response {
    let ctx = ReconciliationContext {
        method: Some(method),
        project_id,
        command_id: id,
        operation_id: None,
        audience,
    };
    if let Some(cmd_id) = id
        && let Some(mut wire) = command_refusal_wire(cmd_id, &error)
    {
        let code = wire["error"]["code"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        server_metrics().record_refusal(RefusalSurface::Command, &code);
        attach_http_error(&mut wire, &code, &ctx);
        return core.json(ext, &wire, StatusCode::CONFLICT);
    }
    refused_command_response(core, ext, error, &ctx)
}

fn refused_command_response(
    core: &RegistryCore,
    ext: &axum::http::Extensions,
    error: ReadError,
    ctx: &ReconciliationContext<'_>,
) -> Response {
    let (status, code, details, contention) = match error {
        ReadError::Auth(AuthError::Store(Error::ReceiptUnavailable { command_id, cause })) => {
            server_metrics().record_refusal(RefusalSurface::Command, "RECEIPT_UNAVAILABLE");
            return store_receipt_refusal_response(
                &command_id,
                (cause.code(), cause.sqlstate()),
                ctx,
            );
        }
        ReadError::Auth(error) => {
            let contention =
                matches!(&error, AuthError::Store(e) if is_lock_contention(e.sqlstate()));
            let details = if contention {
                lock_contention_details()
            } else {
                json!({})
            };
            (auth_status_code(&error), error.code(), details, contention)
        }
        ReadError::Rule(code, details) => (rule_status(code), code, details, false),
    };
    server_metrics().record_refusal(RefusalSurface::Command, code);
    let mut wire = json!({"error":{"code":code,"details":details}});
    if code == "STORE_UNAVAILABLE"
        && let Some(id) = ctx.command_id
    {
        wire["command_id"] = json!(id);
        wire["command_outcome"] = json!("unknown");
    }
    attach_http_error(&mut wire, code, ctx);
    let mut res = core.json(ext, &wire, status);
    if contention {
        res.headers_mut().insert(
            axum::http::header::RETRY_AFTER,
            axum::http::HeaderValue::from_static("1"),
        );
    }
    res
}

fn rule_status(code: &str) -> StatusCode {
    match code {
        "PROJECTION_BUSY" => StatusCode::TOO_MANY_REQUESTS,
        "INVALID_INPUT" => StatusCode::BAD_REQUEST,
        "FORBIDDEN" => StatusCode::FORBIDDEN,
        "NOT_FOUND" => StatusCode::NOT_FOUND,
        "PAYLOAD_TOO_LARGE" | "RESULT_TOO_LARGE" => StatusCode::PAYLOAD_TOO_LARGE,
        other if other.starts_with("INTEGRATION_") => {
            checklist_api_integrations::error::status_for_wire_code(other)
        }
        "HUMAN_CHANNEL_REQUIRED"
        | "OWNER_PROOF_REFUSED"
        | "POLICY_DENIED"
        | "REVISION_REQUIRED"
        | "REVISION_CONFLICT" => checklist_api_integrations::error::status_for_wire_code(code),
        _ => StatusCode::CONFLICT,
    }
}

#[cfg(test)]
mod query_rejection_tests;

#[cfg(test)]
mod review_size_tests {
    use super::{Input, command_body_limit};
    use axum::http::HeaderMap;
    use checklist_api::base::limits::ORDINARY_FRAME_BYTES;
    use serde_json::json;

    #[test]
    fn legacy_sized_review_documents_fit_the_admitted_frame() {
        let checks = vec![json!({"reason": "x".repeat(3_000), "result": "pass"}); 100];
        let body = serde_json::to_vec(&json!({
            "command_id": "00000000-0000-4000-8000-000000000001",
            "checks": checks,
        }))
        .unwrap();
        assert!(body.len() > 256 * 1024);
        for method in ["review_record", "review_draft_save", "batch_review_record"] {
            assert_eq!(command_body_limit(method), ORDINARY_FRAME_BYTES);
            assert!(body.len() < command_body_limit(method));
            assert!(Input::decode(method, &body, &HeaderMap::new()).is_ok());
        }
        assert_eq!(command_body_limit("work_submit"), 1024 * 1024);
    }
}
