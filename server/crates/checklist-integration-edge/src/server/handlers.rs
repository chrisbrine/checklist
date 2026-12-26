//! Authenticated axum route handlers for the private server<->edge bridge (§7.2).

use std::future::Future;
use std::sync::Arc;
use std::time::Instant;

use axum::{
    body::Bytes,
    extract::{OriginalUri, State},
    http::{HeaderMap, Method, StatusCode, Uri},
    response::Response,
};
use serde::Serialize;

use crate::error::EdgeError;
use crate::logging::{EdgeOperationLabel, EdgeRouteLabel};
use crate::protocol::{
    ConsumeHandleRequest, EdgeErrorBody, EdgeErrorEnvelope, EdgeExecuteRequest,
    ROUTE_CONSUME_HANDLE, ROUTE_EXECUTE, ROUTE_HEALTH, ROUTE_STAGE_CREDENTIAL,
    StageCredentialRequest, StageMethodKind,
};
use crate::server::EdgeService;
use crate::server::dispatch::operation_label;
use crate::server::http_io::{
    BridgePostRequest, PostRouteSpec, audit_error_response, emit_audit, handle_authenticated_post,
    serialize_json_response, unparsed_meta, verify_exact_bridge_request,
};

impl BridgePostRequest for StageCredentialRequest {
    fn audit_fields(&self) -> (EdgeOperationLabel, &str, &str) {
        let op = match self.method_kind {
            StageMethodKind::Token => EdgeOperationLabel::StageToken,
            StageMethodKind::AppFlowCode => EdgeOperationLabel::StageAppFlowCode,
        };
        (op, &self.provider_id, &self.correlation_id)
    }
}

impl BridgePostRequest for ConsumeHandleRequest {
    fn audit_fields(&self) -> (EdgeOperationLabel, &str, &str) {
        (
            EdgeOperationLabel::ConsumeHandle,
            &self.provider_id,
            &self.correlation_id,
        )
    }
}

impl BridgePostRequest for EdgeExecuteRequest {
    fn audit_fields(&self) -> (EdgeOperationLabel, &str, &str) {
        (
            operation_label(&self.operation),
            &self.provider_id,
            &self.correlation_id,
        )
    }
}

pub(crate) async fn handle_health_live() -> Response {
    serialize_json_response(
        StatusCode::OK,
        &serde_json::json!({ "status": "live" }),
        None,
    )
    .0
}

pub(crate) async fn handle_health_ready(State(svc): State<Arc<EdgeService>>) -> Response {
    let (st, lbl) = match svc.is_ready() {
        true => (StatusCode::OK, "ready"),
        false => (StatusCode::SERVICE_UNAVAILABLE, "draining"),
    };
    serialize_json_response(st, &serde_json::json!({ "status": lbl }), None).0
}

pub(crate) async fn handle_internal_health(
    State(svc): State<Arc<EdgeService>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    let meta = unparsed_meta(EdgeRouteLabel::Health, Instant::now());
    let target = request_target(&uri);
    if let Err(err) =
        verify_exact_bridge_request(&svc, &Method::GET, target, ROUTE_HEALTH, &headers, &[])
    {
        return audit_error_response(meta, err);
    }
    let body = svc.health();
    let st = if body.ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let (resp, bytes) = serialize_json_response(st, &body, None);
    emit_audit(meta, st.as_u16(), bytes, "ok");
    resp
}

pub(crate) async fn handle_stage_credential(
    State(svc): State<Arc<EdgeService>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let r = (EdgeRouteLabel::StageCredential, ROUTE_STAGE_CREDENTIAL);
    run_post(&svc, r, (&uri, &headers, &body), |q| {
        svc.stage_credential(q)
    })
    .await
}

pub(crate) async fn handle_consume_handle(
    State(svc): State<Arc<EdgeService>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let r = (EdgeRouteLabel::ConsumeHandle, ROUTE_CONSUME_HANDLE);
    run_post(&svc, r, (&uri, &headers, &body), |q| {
        std::future::ready(svc.consume_handle(q))
    })
    .await
}

pub(crate) async fn handle_execute(
    State(svc): State<Arc<EdgeService>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let r = (EdgeRouteLabel::Execute, ROUTE_EXECUTE);
    run_post(&svc, r, (&uri, &headers, &body), |q| svc.execute(q)).await
}

async fn run_post<Req, Resp, F, Fut>(
    svc: &EdgeService,
    route: (EdgeRouteLabel, &'static str),
    req: (&Uri, &HeaderMap, &Bytes),
    exec: F,
) -> Response
where
    Req: BridgePostRequest,
    Resp: Serialize,
    F: FnOnce(Req) -> Fut,
    Fut: Future<Output = Result<Resp, EdgeError>>,
{
    let spec = PostRouteSpec {
        route: route.0,
        expected_path: route.1,
        raw_path: request_target(req.0),
        headers: req.1,
        body: req.2,
    };
    handle_authenticated_post(svc, spec, exec).await
}

fn request_target(uri: &Uri) -> &str {
    uri.path_and_query().map_or(uri.path(), |pq| pq.as_str())
}

pub(crate) async fn handle_not_found() -> Response {
    emit_audit(
        unparsed_meta(EdgeRouteLabel::Unknown, Instant::now()),
        404,
        0,
        "route_not_found",
    );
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
