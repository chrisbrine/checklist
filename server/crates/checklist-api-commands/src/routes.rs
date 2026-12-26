use crate::{CommandRoutes, Commands};
use axum::{
    extract::{Path, Query, Request, State},
    http::StatusCode,
    response::Response,
};
use checklist_api::base::mcp::reconciliation::{
    ReconciliationContext, attach_http_error, audience_of,
};
use checklist_api::base::receipt::ReceiptKind;
use checklist_api_registry_core::{
    AwaitedReceipt, RegistryCore, address_ctx, bearer, inject_raw_reconciliation, wait_duration,
};
use checklist_store_core::Error;
use checklist_store_runtime::identity::ReceiptLocator;
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReceiptScope {
    project_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Wait {
    project_id: Option<String>,
    #[serde(default = "default_wait")]
    wait_seconds: f64,
}

fn default_wait() -> f64 {
    45.0
}

pub(crate) async fn command_status(
    State(routes): State<CommandRoutes>,
    Path(id): Path<String>,
    query: Result<Query<ReceiptScope>, axum::extract::rejection::QueryRejection>,
    request: Request,
) -> Response {
    observe_scoped(
        routes,
        query,
        request,
        id.parse().map(ReceiptLocator::Command),
    )
    .await
}

pub(crate) async fn operation(
    State(routes): State<CommandRoutes>,
    Path(id): Path<uuid::Uuid>,
    query: Result<Query<ReceiptScope>, axum::extract::rejection::QueryRejection>,
    request: Request,
) -> Response {
    observe_scoped(routes, query, request, Ok(ReceiptLocator::Operation(id))).await
}

async fn observe_scoped(
    routes: CommandRoutes,
    query: Result<Query<ReceiptScope>, axum::extract::rejection::QueryRejection>,
    request: Request,
    locator: Result<ReceiptLocator, Error>,
) -> Response {
    let scope = match routes.core.parse_query(request.extensions(), query) {
        Ok(value) => value,
        Err(response) => return response,
    };
    observe(
        Commands(routes.core),
        request,
        locator,
        scope.project_id,
        None,
    )
    .await
}

pub(crate) async fn operation_wait(
    State(routes): State<CommandRoutes>,
    Path(id): Path<uuid::Uuid>,
    query: Result<Query<Wait>, axum::extract::rejection::QueryRejection>,
    request: Request,
) -> Response {
    let input = match routes.core.parse_query(request.extensions(), query) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let duration = match wait_duration(input.wait_seconds) {
        Ok(duration) => duration,
        Err(error) => return routes.core.reject(request.extensions(), error.into()),
    };
    observe(
        Commands(routes.core),
        request,
        Ok(ReceiptLocator::Operation(id)),
        input.project_id,
        Some(duration),
    )
    .await
}

async fn observe(
    commands: Commands,
    request: Request,
    locator: Result<ReceiptLocator, Error>,
    project: Option<String>,
    wait: Option<Duration>,
) -> Response {
    let (parts, _) = request.into_parts();
    let _permit = match wait.map(|_| commands.0.wait_slots().try_acquire()) {
        Some(Ok(permit)) => Some(permit),
        Some(Err(_)) => {
            return wait_busy_response(&commands.0, &parts, &locator, project.as_deref());
        }
        None => None,
    };
    let (awaited, audience) = match bearer(&parts.headers).and_then(|access| Ok((access, locator?)))
    {
        Ok((access, locator)) => (
            commands
                .await_addressed(
                    access,
                    locator,
                    project.as_deref(),
                    wait,
                    parts.extensions.get(),
                )
                .await,
            audience_of(access),
        ),
        Err(error) => (
            AwaitedReceipt {
                result: Err(error),
                authority: None,
                address: None,
                attachment_recovery: None,
            },
            None,
        ),
    };
    render_awaited_receipt(&commands.0, &parts.extensions, awaited, audience)
}

fn render_awaited_receipt(
    core: &RegistryCore,
    extensions: &axum::http::Extensions,
    awaited: AwaitedReceipt,
    audience: Option<&'static str>,
) -> Response {
    let mut response = match awaited.result {
        Ok((receipt, Some(raw), _, _)) => {
            let raw = inject_raw_reconciliation(raw, awaited.address.as_ref(), audience);
            core.raw_receipt(extensions, raw, (&receipt.command_id, ReceiptKind::Command))
        }
        Ok((receipt, None, finished, waiting_reason)) => {
            let op = awaited
                .address
                .as_ref()
                .and_then(|a| a.operation_id)
                .map(|id| id.to_string());
            let ctx = address_ctx(awaited.address.as_ref(), op.as_deref(), audience);
            core.receipt_with_ctx(
                extensions,
                receipt,
                false,
                (finished, waiting_reason),
                (&ctx, awaited.attachment_recovery),
            )
        }
        Err(error) => core.reject_receipt(extensions, error, awaited.address.as_ref(), audience),
    };
    if let Some(authority) = awaited.authority {
        response.extensions_mut().insert(authority);
    }
    response
}

fn wait_busy_response(
    core: &RegistryCore,
    parts: &axum::http::request::Parts,
    locator: &Result<ReceiptLocator, Error>,
    project: Option<&str>,
) -> Response {
    let op = match locator {
        Ok(ReceiptLocator::Operation(id)) => Some(id.to_string()),
        _ => None,
    };
    let audience = bearer(&parts.headers).ok().and_then(audience_of);
    let ctx = ReconciliationContext {
        method: None,
        project_id: project,
        command_id: None,
        operation_id: op.as_deref(),
        audience,
    };
    let mut body = json!({"error":{"code":"OPERATION_WAIT_BUSY","details":{}}});
    attach_http_error(&mut body, "OPERATION_WAIT_BUSY", &ctx);
    core.json(&parts.extensions, &body, StatusCode::TOO_MANY_REQUESTS)
}
