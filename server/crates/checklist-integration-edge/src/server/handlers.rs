//! Authenticated axum route handlers for the private server<->edge bridge (§7.2).

use std::sync::Arc;
use std::time::Instant;

use axum::{
    body::Bytes,
    extract::{OriginalUri, State},
    http::{HeaderMap, Method, StatusCode},
    response::Response,
};

use crate::logging::{EdgeOperationLabel, EdgeRouteLabel};
use crate::protocol::{
    ConsumeHandleRequest, EdgeErrorBody, EdgeErrorEnvelope, EdgeExecuteRequest,
    ROUTE_CONSUME_HANDLE, ROUTE_EXECUTE, ROUTE_HEALTH, ROUTE_STAGE_CREDENTIAL,
    StageCredentialRequest, StageMethodKind,
};
use crate::server::EdgeService;
use crate::server::dispatch::operation_label;
use crate::server::http_io::{
    PostRouteSpec, audit_error_response, emit_audit, handle_authenticated_post,
    serialize_json_response, unparsed_meta, verify_exact_bridge_request,
};

pub(crate) async fn handle_health_live() -> Response {
    serialize_json_response(
        StatusCode::OK,
        &serde_json::json!({ "status": "live" }),
        None,
    )
    .0
}

pub(crate) async fn handle_health_ready(State(service): State<Arc<EdgeService>>) -> Response {
    let (status, label) = if service.is_ready() {
        (StatusCode::OK, "ready")
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "draining")
    };
    serialize_json_response(status, &serde_json::json!({ "status": label }), None).0
}

pub(crate) async fn handle_internal_health(
    State(service): State<Arc<EdgeService>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    let meta = unparsed_meta(EdgeRouteLabel::Health, Instant::now());
    if let Err(err) = verify_exact_bridge_request(
        &service,
        &Method::GET,
        uri.path(),
        ROUTE_HEALTH,
        &headers,
        &[],
    ) {
        return audit_error_response(meta, err);
    }
    let body = service.health();
    let status = if body.ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let (resp, bytes) = serialize_json_response(status, &body, None);
    emit_audit(meta, status.as_u16(), bytes, "ok");
    resp
}

pub(crate) async fn handle_stage_credential(
    State(service): State<Arc<EdgeService>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let spec = post_spec(
        EdgeRouteLabel::StageCredential,
        ROUTE_STAGE_CREDENTIAL,
        uri.path(),
        &headers,
        &body,
    );
    handle_authenticated_post(&service, spec, stage_meta, |r| service.stage_credential(r)).await
}

fn stage_meta(req: &StageCredentialRequest) -> (EdgeOperationLabel, String, String) {
    let op = match req.method_kind {
        StageMethodKind::Token => EdgeOperationLabel::StageToken,
        StageMethodKind::AppFlowCode => EdgeOperationLabel::StageAppFlowCode,
    };
    (op, req.provider_id.clone(), req.correlation_id.clone())
}

pub(crate) async fn handle_consume_handle(
    State(service): State<Arc<EdgeService>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let spec = post_spec(
        EdgeRouteLabel::ConsumeHandle,
        ROUTE_CONSUME_HANDLE,
        uri.path(),
        &headers,
        &body,
    );
    let meta = |r: &ConsumeHandleRequest| {
        (
            EdgeOperationLabel::ConsumeHandle,
            r.provider_id.clone(),
            r.correlation_id.clone(),
        )
    };
    handle_authenticated_post(&service, spec, meta, |r| {
        std::future::ready(service.consume_handle(r))
    })
    .await
}

pub(crate) async fn handle_execute(
    State(service): State<Arc<EdgeService>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let spec = post_spec(
        EdgeRouteLabel::Execute,
        ROUTE_EXECUTE,
        uri.path(),
        &headers,
        &body,
    );
    let meta = |r: &EdgeExecuteRequest| {
        (
            operation_label(&r.operation),
            r.provider_id.clone(),
            r.correlation_id.clone(),
        )
    };
    handle_authenticated_post(&service, spec, meta, |r| service.execute(r)).await
}

fn post_spec<'a>(
    route: EdgeRouteLabel,
    expected_path: &'static str,
    raw_path: &'a str,
    headers: &'a HeaderMap,
    body: &'a Bytes,
) -> PostRouteSpec<'a> {
    PostRouteSpec {
        route,
        expected_path,
        raw_path,
        headers,
        body,
    }
}

pub(crate) async fn handle_not_found() -> Response {
    let meta = unparsed_meta(EdgeRouteLabel::Unknown, Instant::now());
    emit_audit(meta, 404, 0, "route_not_found");
    let envelope = EdgeErrorEnvelope {
        error: EdgeErrorBody {
            code: "NOT_FOUND".to_owned(),
            reason_code: None,
            missing_permissions: Vec::new(),
            retry_after_at: None,
            message: "unknown integration edge route".to_owned(),
            correlation_id: "none".to_owned(),
        },
    };
    serialize_json_response(StatusCode::NOT_FOUND, &envelope, None).0
}
