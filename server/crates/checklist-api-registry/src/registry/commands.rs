mod actions;
mod dispatch;
mod input;
mod receipt;

pub(super) use actions::{COMPATIBILITY_COMMANDS, PROJECT_COMMANDS, agent_actions};
pub(super) use checklist_api::base::receipt::{bulk_wire, is_bulk_receipt};
pub(super) use input::Input;
pub(super) use receipt::{
    addressed_error_body, decorate_addressed_receipt, inject_raw_reconciliation, media_error,
    wire_receipt,
};
use checklist_api::base::mcp::reconciliation::{
    ReconciliationContext, attach_http_error, audience_of, is_lock_contention,
    lock_contention_details, store_receipt_refusal_response,
};

use super::{Registry, bearer, single};
use axum::{
    Router, body::{Body, to_bytes}, extract::{Path, Query, Request, State},
    http::StatusCode, response::Response, routing::{get, post},
};
use checklist_api::base::limits::{check_review_input, command_body_limit};
use checklist_api::base::receipt::ReceiptKind;
use checklist_store_admission::Receipt;

/// The explained refusal for a receipt the store could not read.
pub(super) fn receipt_refusal(id: &str, cause: &Error) -> Response {
    checklist_api::base::store_receipt_response(id, cause, ReceiptKind::Command)
}
use checklist_store_core::{AuthError, Error};
use checklist_store_projects::ReadError;
use checklist_store_runtime::identity::{Mutation, ReceiptLocator};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

fn retention_error(error: checklist_store_runtime::retention_records::RetentionError) -> ReadError {
    use checklist_store_runtime::retention_records::RetentionError as R;
    match error {
        R::Auth(error) => ReadError::Auth(error),
        R::Store(error) => ReadError::Auth(AuthError::Store(error)),
        R::Rule(code, details) => ReadError::Rule(code, details),
    }
}

pub(super) fn router(registry: Registry) -> Router {
    Router::new()
        .route("/v1/commands/{method}", post(command).get(command_status))
        .route("/v1/operations/{operation_id}", get(operation))
        .route("/v1/operations/{operation_id}/wait", get(operation_wait))
        .with_state(registry)
}

async fn command(State(registry): State<Registry>, Path(method): Path<String>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let (mut command_id, mut scope_info) = (None, (None::<String>, None::<&'static str>));
    let result = run_command(&registry, &method, (&parts, body), &mut command_id, &mut scope_info).await;
    command_response(&registry, &parts.extensions, (&method, scope_info), result, command_id)
}

async fn run_command(
    registry: &Registry, method: &str, (parts, body): (&axum::http::request::Parts, Body),
    command_id: &mut Option<String>, scope_info: &mut (Option<String>, Option<&'static str>),
) -> Result<(Receipt, Option<String>), ReadError> {
    let access = bearer(&parts.headers)?;
    scope_info.1 = audience_of(access);
    let input = decode_command_input(method, parts, body).await?;
    *command_id = Some(input.id.clone());
    scope_info.0 = input.project.clone();
    let signature = checklist_api_base::headers::owner_headers(&parts.headers)?;
    let mutation = Mutation {
        command_id: &input.id, admission: single(&parts.headers, "checklist-command-admission")?, signature: signature.as_ref(),
    };
    let receipt = registry.dispatch_command(access, method, &input, mutation).await?;
    let raw = if method == "message_send" { registry.message_wire(access, input.project.as_deref(), &receipt).await? } else { None };
    Ok((receipt, raw))
}

async fn decode_command_input(method: &str, parts: &axum::http::request::Parts, body: Body) -> Result<Input, ReadError> {
    let content = single(&parts.headers, "content-type")?.and_then(|v| v.split(';').next()).map(str::trim);
    if parts.uri.query().is_some() || content != Some("application/json") { return Err(Error::InvalidInput.into()); }
    let limit = command_body_limit(method);
    let bytes = to_bytes(body, limit).await.map_err(|_| ReadError::Rule("PAYLOAD_TOO_LARGE", json!({})))?;
    check_review_input(&bytes, limit).map_err(|_| ReadError::Rule("PAYLOAD_TOO_LARGE", json!({})))?;
    Ok(Input::decode(method, &bytes, &parts.headers)?)
}

fn command_response(
    registry: &Registry, ext: &axum::http::Extensions,
    (method, (project, audience)): (&str, (Option<String>, Option<&'static str>)),
    result: Result<(Receipt, Option<String>), ReadError>, command_id: Option<String>,
) -> Response {
    match (result, command_id) {
        (Ok((receipt, Some(raw))), _) => registry.raw_receipt(ext, raw, (&receipt.command_id, ReceiptKind::Command)),
        (Ok((receipt, None)), _) => {
            let cmd = receipt.command_id.clone();
            let ctx = ReconciliationContext { method: Some(method), project_id: project.as_deref(), command_id: Some(&cmd), operation_id: None, audience };
            registry.receipt_with_ctx(ext, receipt, true, (None, None), (&ctx, None))
        }
        (Err(error), id) => command_error_response(registry, ext, (method, project.as_deref(), id.as_deref(), audience), error),
    }
}

fn command_error_response(
    registry: &Registry, ext: &axum::http::Extensions,
    (method, project_id, id, audience): (&str, Option<&str>, Option<&str>, Option<&str>), error: ReadError,
) -> Response {
    let ctx = ReconciliationContext { method: Some(method), project_id, command_id: id, operation_id: None, audience };
    if let Some(cmd_id) = id && let Some(mut wire) = command_refusal_wire(cmd_id, &error) {
        let code = wire["error"]["code"].as_str().unwrap_or_default().to_owned();
        attach_http_error(&mut wire, &code, &ctx);
        return registry.json(ext, &wire, StatusCode::CONFLICT);
    }
    refused_command_response(registry, ext, error, &ctx)
}

fn refused_command_response(
    registry: &Registry, ext: &axum::http::Extensions, error: ReadError, ctx: &ReconciliationContext<'_>,
) -> Response {
    let (status, code, details, contention) = match error {
        ReadError::Auth(AuthError::Store(Error::ReceiptUnavailable { command_id, cause })) => {
            return store_receipt_refusal_response(&command_id, (cause.code(), cause.sqlstate()), ctx);
        }
        ReadError::Auth(error) => {
            let contention = matches!(&error, AuthError::Store(e) if is_lock_contention(e.sqlstate()));
            let details = if contention { lock_contention_details() } else { json!({}) };
            (super::auth_status_code(&error), error.code(), details, contention)
        }
        ReadError::Rule(code, details) => (rule_status(code), code, details, false),
    };
    let mut wire = json!({"error":{"code":code,"details":details}});
    if code == "STORE_UNAVAILABLE" && let Some(id) = ctx.command_id {
        wire["command_id"] = json!(id);
        wire["command_outcome"] = json!("unknown");
    }
    attach_http_error(&mut wire, code, ctx);
    let mut res = registry.json(ext, &wire, status);
    if contention { res.headers_mut().insert(axum::http::header::RETRY_AFTER, axum::http::HeaderValue::from_static("1")); }
    res
}

fn rule_status(code: &str) -> StatusCode {
    match code {
        "PROJECTION_BUSY" => StatusCode::TOO_MANY_REQUESTS,
        "INVALID_INPUT" => StatusCode::BAD_REQUEST,
        "FORBIDDEN" => StatusCode::FORBIDDEN,
        "NOT_FOUND" => StatusCode::NOT_FOUND,
        "PAYLOAD_TOO_LARGE" | "RESULT_TOO_LARGE" => StatusCode::PAYLOAD_TOO_LARGE,
        _ => StatusCode::CONFLICT,
    }
}
pub(super) fn admission_refusal(error: &ReadError) -> bool {
    matches!(error, ReadError::Auth(AuthError::Store(Error::AdmissionRequired)) | ReadError::Rule("COMMAND_ADMISSION_REQUIRED", _))
}
pub(super) fn command_refusal_wire(id: &str, error: &ReadError) -> Option<Value> {
    let (code, details) = if admission_refusal(error) {
        ("COMMAND_ADMISSION_REQUIRED", json!({"field":"command_id","next_step":"Omit command_id for a new command, or call command_status to check a prior command."}))
    } else if matches!(error, ReadError::Auth(AuthError::Store(Error::EffectRequiresReconciliation)) | ReadError::Rule("EFFECT_REQUIRES_RECONCILIATION", _)) {
        ("EFFECT_REQUIRES_RECONCILIATION", json!({"command_id":id,"next_step":"Call command_status or inspect the target record before retrying with this command_id."}))
    } else { return None; };
    Some(json!({"command_id":id,"command_outcome":"unknown","error":{"code":code,"details":details}}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReceiptScope { project_id: Option<String> }

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wait { project_id: Option<String>, #[serde(default = "default_wait")] wait_seconds: f64 }
fn default_wait() -> f64 { 45.0 }
pub(super) fn wait_duration(seconds: f64) -> Result<Duration, Error> {
    if !seconds.is_finite() || seconds < 0.0 { return Err(Error::InvalidInput); }
    Ok(Duration::from_secs_f64(seconds.min(default_wait())))
}

async fn command_status(
    State(registry): State<Registry>, Path(id): Path<String>,
    query: Result<Query<ReceiptScope>, axum::extract::rejection::QueryRejection>, request: Request,
) -> Response {
    let scope = match super::reads::typed_query(query) {
        Ok(value) => value,
        Err(error) => return registry.reject(request.extensions(), error.into()),
    };
    observe(registry, request, id.parse().map(ReceiptLocator::Command), scope.project_id, None).await
}

async fn operation(
    State(registry): State<Registry>, Path(id): Path<uuid::Uuid>,
    query: Result<Query<ReceiptScope>, axum::extract::rejection::QueryRejection>, request: Request,
) -> Response {
    let scope = match super::reads::typed_query(query) {
        Ok(value) => value,
        Err(error) => return registry.reject(request.extensions(), error.into()),
    };
    observe(registry, request, Ok(ReceiptLocator::Operation(id)), scope.project_id, None).await
}

async fn operation_wait(
    State(registry): State<Registry>, Path(id): Path<uuid::Uuid>,
    query: Result<Query<Wait>, axum::extract::rejection::QueryRejection>, request: Request,
) -> Response {
    let input = match super::reads::typed_query(query) {
        Ok(value) => value,
        Err(error) => return registry.reject(request.extensions(), error.into()),
    };
    let duration = match wait_duration(input.wait_seconds) {
        Ok(duration) => duration,
        Err(error) => return registry.reject(request.extensions(), error.into()),
    };
    observe(registry, request, Ok(ReceiptLocator::Operation(id)), input.project_id, Some(duration)).await
}

async fn observe(
    registry: Registry, request: Request, locator: Result<ReceiptLocator, Error>,
    project: Option<String>, wait: Option<Duration>,
) -> Response {
    let (parts, _) = request.into_parts();
    let _permit = match wait.map(|_| registry.0.wait_slots.try_acquire()) {
        Some(Ok(permit)) => Some(permit),
        Some(Err(_)) => return wait_busy_response(&registry, &parts, &locator, project.as_deref()),
        None => None,
    };
    let (awaited, audience) = match bearer(&parts.headers).and_then(|access| Ok((access, locator?))) {
        Ok((access, locator)) => (
            registry.await_addressed(access, locator, project.as_deref(), wait, parts.extensions.get()).await,
            audience_of(access),
        ),
        Err(error) => (receipt::AwaitedReceipt { result: Err(error), authority: None, address: None, attachment_recovery: None }, None),
    };
    let mut response = match awaited.result {
        Ok((receipt, Some(raw), _, _)) => {
            let raw = receipt::inject_raw_reconciliation(raw, awaited.address.as_ref(), audience);
            registry.raw_receipt(&parts.extensions, raw, (&receipt.command_id, ReceiptKind::Command))
        }
        Ok((receipt, None, finished, waiting_reason)) => {
            let op = awaited.address.as_ref().and_then(|a| a.operation_id).map(|id| id.to_string());
            let ctx = receipt::address_ctx(awaited.address.as_ref(), op.as_deref(), audience);
            registry.receipt_with_ctx(&parts.extensions, receipt, false, (finished, waiting_reason), (&ctx, awaited.attachment_recovery))
        }
        Err(error) => registry.reject_receipt(&parts.extensions, error, awaited.address.as_ref(), audience),
    };
    if let Some(authority) = awaited.authority { response.extensions_mut().insert(authority); }
    response
}

fn wait_busy_response(
    registry: &Registry, parts: &axum::http::request::Parts,
    locator: &Result<ReceiptLocator, Error>, project: Option<&str>,
) -> Response {
    let op = match locator { Ok(ReceiptLocator::Operation(id)) => Some(id.to_string()), _ => None };
    let audience = bearer(&parts.headers).ok().and_then(audience_of);
    let ctx = ReconciliationContext { method: None, project_id: project, command_id: None, operation_id: op.as_deref(), audience };
    let mut body = json!({"error":{"code":"OPERATION_WAIT_BUSY","details":{}}});
    attach_http_error(&mut body, "OPERATION_WAIT_BUSY", &ctx);
    registry.json(&parts.extensions, &body, StatusCode::TOO_MANY_REQUESTS)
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
