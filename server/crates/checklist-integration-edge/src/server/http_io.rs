//! Bridge request authentication, strict JSON admission, response serialization and §8.4 auditing.
use std::{
    future::Future,
    time::{Duration, Instant},
};

use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use checklist_domain::{json_input::JsonSyntax, metrics::ProviderLabel};
use checklist_integration_core::{DownloadedAttachment, IntegrationProviderManifest};
use reqwest::Client;
use serde::{Serialize, de::DeserializeOwned};
use time::OffsetDateTime;
use tracing::Instrument as _;

use crate::auth::{EDGE_SIGNATURE_HEADER, EDGE_TIMESTAMP_HEADER, SignedRequestParts};
use crate::client::{base_http_client_builder, parse_ca_pem_bundle};
use crate::error::EdgeError;
use crate::logging::{EdgeAuditRecord, EdgeOperationLabel, EdgeRouteLabel, emit_audit_log};
use crate::protocol::{
    ATTACHMENT_MEDIA_TYPE_HEADER, ATTACHMENT_SHA256_HEADER, EdgeErrorBody, EdgeErrorEnvelope,
};
use crate::server::{EdgeService, dispatch::ExecuteHttpReply};

const MAX_BRIDGE_REQUEST_BYTES: usize = 2 * 1024 * 1024;
const INTERNAL_UPLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const INTERNAL_UPLOAD_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy)]
pub(super) struct AuditMeta<'a> {
    pub(super) route: EdgeRouteLabel,
    pub(super) op: EdgeOperationLabel,
    pub(super) provider_id: &'a str,
    pub(super) correlation_id: &'a str,
    pub(super) started: Instant,
}
pub(super) fn unparsed_meta(route: EdgeRouteLabel, started: Instant) -> AuditMeta<'static> {
    AuditMeta {
        route,
        op: EdgeOperationLabel::None,
        provider_id: "none",
        correlation_id: "none",
        started,
    }
}
pub(super) struct PostRouteSpec<'a> {
    pub(super) route: EdgeRouteLabel,
    pub(super) expected_path: &'static str,
    pub(super) raw_path: &'a str,
    pub(super) headers: &'a HeaderMap,
    pub(super) body: &'a Bytes,
}
pub(super) trait BridgePostRequest: DeserializeOwned {
    fn audit_fields(&self) -> (EdgeOperationLabel, &str, &str);
}
pub(super) trait IntoBridgeReply {
    fn into_bridge_response(self, meta: AuditMeta<'_>) -> Response;
}
impl<T: Serialize> IntoBridgeReply for T {
    fn into_bridge_response(self, meta: AuditMeta<'_>) -> Response {
        let (resp, bytes) = serialize_json_response(StatusCode::OK, &self, None);
        emit_audit(meta, 200, bytes, "ok");
        resp
    }
}
impl IntoBridgeReply for ExecuteHttpReply {
    fn into_bridge_response(self, meta: AuditMeta<'_>) -> Response {
        match self {
            Self::Json(reply) => reply.into_bridge_response(meta),
            Self::Binary(dl, payload) => {
                emit_audit(meta, 200, dl.bytes_written, "ok");
                serialize_binary_attachment_response(&dl, payload)
            }
        }
    }
}
pub(super) async fn handle_authenticated_post<Req, Resp, ExecFn, Fut>(
    service: &EdgeService,
    spec: PostRouteSpec<'_>,
    execute: ExecFn,
) -> Response
where
    Req: BridgePostRequest,
    Resp: IntoBridgeReply,
    ExecFn: FnOnce(Req) -> Fut,
    Fut: Future<Output = Result<Resp, EdgeError>>,
{
    let started = Instant::now();
    let req: Req = match authenticate_and_decode(service, &spec) {
        Ok(req) => req,
        Err(err) => {
            return audit_error_response(service, "POST", unparsed_meta(spec.route, started), err);
        }
    };
    let (op, pid, cid) = req.audit_fields();
    let (pid, cid) = (pid.to_owned(), cid.to_owned());
    let span = tracing::info_span!(
        target: "checklist_integration_edge::http",
        "edge_request",
        route = spec.route.as_str(),
        operation = op.as_str(),
        provider = ProviderLabel::from_id(&pid).as_str(),
        correlation_id = crate::logging::sanitize_correlation_id(&cid),
        status = tracing::field::Empty,
    );
    let meta = AuditMeta {
        route: spec.route,
        op,
        provider_id: &pid,
        correlation_id: &cid,
        started,
    };
    let resp = match execute(req).instrument(span.clone()).await {
        Ok(reply) => {
            let resp = reply.into_bridge_response(meta);
            service.metrics().record_http(
                meta.route,
                "POST",
                resp.status().as_u16(),
                started.elapsed(),
            );
            resp
        }
        Err(err) => audit_error_response(service, "POST", meta, err),
    };
    span.record("status", resp.status().as_u16());
    resp
}
fn build_no_store_response(
    status: StatusCode,
    body: Vec<u8>,
    content_type: &'static str,
) -> Response {
    let mut response = (status, Body::from(body)).into_response();
    let h = response.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
fn serialize_binary_attachment_response(dl: &DownloadedAttachment, payload: Vec<u8>) -> Response {
    let mut response = build_no_store_response(StatusCode::OK, payload, "application/octet-stream");
    let h = response.headers_mut();
    for (name, opt) in [
        (ATTACHMENT_SHA256_HEADER, dl.sha256_hex.as_deref()),
        (ATTACHMENT_MEDIA_TYPE_HEADER, dl.media_type.as_deref()),
    ] {
        if let Some(val) = opt.and_then(|s| HeaderValue::from_str(s).ok()) {
            h.insert(HeaderName::from_static(name), val);
        }
    }
    response
}
fn authenticate_and_decode<T: DeserializeOwned>(
    svc: &EdgeService,
    spec: &PostRouteSpec<'_>,
) -> Result<T, EdgeError> {
    if spec.body.len() > MAX_BRIDGE_REQUEST_BYTES {
        return Err(EdgeError::BadRequest("bridge request exceeds size limit"));
    }
    let (m, raw, exp) = (&Method::POST, spec.raw_path, spec.expected_path);
    verify_exact_bridge_request(svc, m, raw, exp, spec.headers, spec.body)?;
    serde_json::from_slice::<JsonSyntax>(spec.body)
        .map_err(|_| EdgeError::BadRequest("malformed or forbidden JSON syntax"))?;
    serde_json::from_slice::<T>(spec.body)
        .map_err(|_| EdgeError::BadRequest("invalid edge request payload"))
}
pub(super) fn verify_exact_bridge_request(
    svc: &EdgeService,
    method: &Method,
    raw_path: &str,
    expected_path: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(), EdgeError> {
    if raw_path != expected_path || raw_path.contains('%') || raw_path.contains('?') {
        return Err(EdgeError::BadRequest("non-canonical request path"));
    }
    let hdr = |k: &str| headers.get(k).and_then(|v| v.to_str().ok());
    let parts = SignedRequestParts {
        method: method.as_str(),
        raw_path,
        timestamp_header: hdr(EDGE_TIMESTAMP_HEADER),
        signature_header: hdr(EDGE_SIGNATURE_HEADER),
        body,
    };
    svc.bridge_secret
        .verify_request(&parts, OffsetDateTime::now_utc())
}
pub(super) fn audit_error_response(
    service: &EdgeService,
    method: &str,
    meta: AuditMeta<'_>,
    err: EdgeError,
) -> Response {
    let info = crate::error_mapping::edge_meta(&err);
    let status = StatusCode::from_u16(info.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let retry_after_secs = err.retry_after_at().and_then(|ts| {
        let diff = (ts - OffsetDateTime::now_utc()).whole_seconds();
        (diff > 0).then_some(diff as u64)
    });
    let cid = crate::logging::sanitize_correlation_id(meta.correlation_id).to_owned();
    let envelope = EdgeErrorEnvelope {
        error: EdgeErrorBody {
            code: info.wire_code.to_owned(),
            reason_code: err.reason_code(),
            missing_permissions: err.missing_permissions(),
            retry_after_at: err.retry_after_at(),
            message: info.message.to_owned(),
            correlation_id: cid,
        },
    };
    let (resp, bytes) = serialize_json_response(status, &envelope, retry_after_secs);
    service
        .metrics()
        .record_http(meta.route, method, info.status, meta.started.elapsed());
    emit_audit(meta, info.status, bytes, info.log_reason);
    resp
}
pub(super) fn emit_audit(meta: AuditMeta<'_>, status: u16, bytes: u64, reason_code: &'static str) {
    emit_audit_log(&EdgeAuditRecord {
        route: meta.route,
        operation: meta.op,
        provider_id: meta.provider_id.to_owned(),
        status,
        duration_ms: meta.started.elapsed().as_millis() as u64,
        bytes,
        reason_code,
        correlation_id: meta.correlation_id.to_owned(),
    });
}
pub(super) fn serialize_json_response<T: Serialize>(
    status: StatusCode,
    payload: &T,
    retry_after_secs: Option<u64>,
) -> (Response, u64) {
    let encoded = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());
    let len = encoded.len() as u64;
    let mut response = build_no_store_response(status, encoded, "application/json");
    if let Some(val) = retry_after_secs.and_then(|s| HeaderValue::from_str(&s.to_string()).ok()) {
        response.headers_mut().insert(header::RETRY_AFTER, val);
    }
    (response, len)
}
pub(super) fn resolve_stage_host(
    manifest: &IntegrationProviderManifest,
    supplied: Option<&str>,
) -> Result<String, EdgeError> {
    let chosen = supplied
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .or(manifest.host.default_host.as_deref())
        .ok_or(EdgeError::BadRequest("provider host is required"))?
        .to_ascii_lowercase();
    if !manifest.host_allowed(&chosen, Some(&chosen)) {
        return Err(EdgeError::BadRequest("host not allowlisted for provider"));
    }
    Ok(chosen)
}
pub(super) fn build_internal_upload_client(ca_pem: Option<&[u8]>) -> Result<Client, EdgeError> {
    let mut b =
        base_http_client_builder(INTERNAL_UPLOAD_CONNECT_TIMEOUT).timeout(INTERNAL_UPLOAD_TIMEOUT);
    if let Some(pem) = ca_pem {
        let certs = parse_ca_pem_bundle(pem).ok_or(EdgeError::Internal("bad CA bundle"))?;
        b = b.tls_certs_only(certs);
    }
    b.build()
        .map_err(|_| EdgeError::Internal("upload client build failed"))
}
