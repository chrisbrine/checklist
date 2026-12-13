mod actions;
mod dispatch;
mod input;
mod receipt;

pub(super) use actions::{COMPATIBILITY_COMMANDS, PROJECT_COMMANDS, agent_actions};
pub(super) use checklist_api::base::receipt::{bulk_wire, is_bulk_receipt};
pub(super) use input::Input;
pub(super) use receipt::{media_error, wire_receipt};

use super::{Registry, bearer, single};
use axum::{
    Router,
    body::to_bytes,
    extract::{Path, Query, Request, State},
    http::StatusCode,
    response::Response,
    routing::{get, post},
};
use checklist_api::base::limits::{check_review_input, command_body_limit};
use checklist_api::base::receipt::ReceiptFault;

/// Classify why a committed command's receipt could not be projected.
pub(super) fn receipt_fault(cause: &Error) -> ReceiptFault {
    match cause {
        Error::Unauthorized | Error::OwnerProofRefused => ReceiptFault::AuthorityChanged,
        Error::Database(_) | Error::Migration(_) | Error::Fenced | Error::ContinuityUnproved => {
            ReceiptFault::ReadFailed
        }
        _ => ReceiptFault::Unreadable,
    }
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
        R::Store(error) => ReadError::Rule(error.code(), json!({})),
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

async fn command(
    State(registry): State<Registry>,
    Path(method): Path<String>,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let mut command_id = None;
    let result = async {
        let access = bearer(&parts.headers)?;
        if parts.uri.query().is_some()
            || single(&parts.headers, "content-type")?
                .and_then(|value| value.split(';').next())
                .map(str::trim)
                != Some("application/json")
        {
            return Err(Error::InvalidInput.into());
        }
        let limit = command_body_limit(&method);
        let bytes = to_bytes(body, limit)
            .await
            .map_err(|_| ReadError::Rule("PAYLOAD_TOO_LARGE", json!({})))?;
        check_review_input(&bytes, limit)
            .map_err(|_| ReadError::Rule("PAYLOAD_TOO_LARGE", json!({})))?;
        let input = Input::decode(&method, &bytes, &parts.headers)?;
        command_id = Some(input.id.clone());
        let signature = checklist_api::identity::owner_headers(&parts.headers)?;
        let mutation = Mutation {
            command_id: &input.id,
            admission: single(&parts.headers, "checklist-command-admission")?,
            signature: signature.as_ref(),
        };
        let receipt = registry
            .dispatch_command(access, &method, &input, mutation)
            .await?;
        let raw = if method == "message_send" {
            registry
                .message_wire(access, input.project.as_deref(), &receipt)
                .await?
        } else {
            None
        };
        Ok((receipt, raw))
    }
    .await;
    match (result, command_id) {
        (Ok((receipt, Some(raw))), _) => {
            registry.raw_receipt(&parts.extensions, raw, &receipt.command_id)
        }
        (Ok((receipt, None)), _) => {
            registry.receipt_response(&parts.extensions, receipt, true, None)
        }
        (Err(error), Some(id)) => match command_refusal_wire(&id, &error) {
            Some(wire) => registry.json(&parts.extensions, &wire, StatusCode::CONFLICT),
            None => registry.refused_read(&parts.extensions, error),
        },
        (Err(error), _) => registry.refused_read(&parts.extensions, error),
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

async fn command_status(
    State(registry): State<Registry>,
    Path(id): Path<String>,
    query: Result<Query<ReceiptScope>, axum::extract::rejection::QueryRejection>,
    request: Request,
) -> Response {
    let scope = match super::reads::typed_query(query) {
        Ok(value) => value,
        Err(error) => return registry.reject(request.extensions(), error.into()),
    };

    let parsed = id.parse().map(ReceiptLocator::Command);
    observe(registry, request, parsed, scope.project_id, None).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReceiptScope {
    project_id: Option<String>,
}

async fn operation(
    State(registry): State<Registry>,
    Path(id): Path<uuid::Uuid>,
    query: Result<Query<ReceiptScope>, axum::extract::rejection::QueryRejection>,
    request: Request,
) -> Response {
    let scope = match super::reads::typed_query(query) {
        Ok(value) => value,
        Err(error) => return registry.reject(request.extensions(), error.into()),
    };

    observe(
        registry,
        request,
        Ok(ReceiptLocator::Operation(id)),
        scope.project_id,
        None,
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wait {
    project_id: Option<String>,
    #[serde(default = "default_wait")]
    wait_seconds: f64,
}

fn default_wait() -> f64 {
    45.0
}

pub(super) fn wait_duration(seconds: f64) -> Result<Duration, Error> {
    if !seconds.is_finite() || seconds < 0.0 {
        return Err(Error::InvalidInput);
    }
    Ok(Duration::from_secs_f64(seconds.min(default_wait())))
}

async fn operation_wait(
    State(registry): State<Registry>,
    Path(id): Path<uuid::Uuid>,
    query: Result<Query<Wait>, axum::extract::rejection::QueryRejection>,
    request: Request,
) -> Response {
    let input = match super::reads::typed_query(query) {
        Ok(value) => value,
        Err(error) => return registry.reject(request.extensions(), error.into()),
    };

    let duration = match wait_duration(input.wait_seconds) {
        Ok(duration) => duration,
        Err(error) => return registry.reject(request.extensions(), error.into()),
    };
    observe(
        registry,
        request,
        Ok(ReceiptLocator::Operation(id)),
        input.project_id,
        Some(duration),
    )
    .await
}

async fn observe(
    registry: Registry,
    request: Request,
    locator: Result<ReceiptLocator, Error>,
    project: Option<String>,
    wait: Option<Duration>,
) -> Response {
    let (parts, _) = request.into_parts();
    let _permit = if wait.is_some() {
        match registry.0.wait_slots.try_acquire() {
            Ok(permit) => Some(permit),
            Err(_) => {
                return registry.fail(
                    &parts.extensions,
                    StatusCode::TOO_MANY_REQUESTS,
                    "OPERATION_WAIT_BUSY",
                    json!({}),
                );
            }
        }
    } else {
        None
    };
    let (result, authority) = match bearer(&parts.headers).and_then(|access| Ok((access, locator?)))
    {
        Ok((access, locator)) => {
            registry
                .await_receipt(
                    access,
                    locator,
                    project.as_deref(),
                    wait,
                    parts.extensions.get(),
                )
                .await
        }
        Err(error) => (Err(error), None),
    };
    let mut response = match result {
        Ok((receipt, Some(raw), _, _)) => {
            registry.raw_receipt(&parts.extensions, raw, &receipt.command_id)
        }
        Ok((receipt, None, finished, waiting_reason)) => {
            registry.receipt_with_wait(&parts.extensions, receipt, false, finished, waiting_reason)
        }
        Err(error) => registry.reject(&parts.extensions, error),
    };
    if let Some(authority) = authority {
        response.extensions_mut().insert(authority);
    }
    response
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
