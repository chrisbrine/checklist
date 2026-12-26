//! Bridge request authentication, strict JSON admission, response serialization and §8.4 auditing.

use std::future::Future;
use std::time::{Duration, Instant};

use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use checklist_domain::json_input::JsonSyntax;
use checklist_integration_core::IntegrationProviderManifest;
use reqwest::Client;
use serde::Serialize;
use serde::de::DeserializeOwned;
use time::OffsetDateTime;

use crate::auth::{EDGE_SIGNATURE_HEADER, EDGE_TIMESTAMP_HEADER, SignedRequestParts};
use crate::client::{base_http_client_builder, parse_ca_pem_bundle};
use crate::error::EdgeError;
use crate::logging::{EdgeAuditRecord, EdgeOperationLabel, EdgeRouteLabel, emit_audit_log};
use crate::protocol::{EdgeErrorBody, EdgeErrorEnvelope};
use crate::server::EdgeService;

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

pub(super) async fn handle_authenticated_post<Req, Resp, MetaFn, ExecFn, Fut>(
    service: &EdgeService,
    spec: PostRouteSpec<'_>,
    extract_meta: MetaFn,
    execute: ExecFn,
) -> Response
where
    Req: DeserializeOwned,
    Resp: Serialize,
    MetaFn: FnOnce(&Req) -> (EdgeOperationLabel, String, String),
    ExecFn: FnOnce(Req) -> Fut,
    Fut: Future<Output = Result<Resp, EdgeError>>,
{
    let started = Instant::now();
    let req: Req = match authenticate_and_decode(service, &spec) {
        Ok(req) => req,
        Err(err) => return audit_error_response(unparsed_meta(spec.route, started), err),
    };
    let (op, provider_id, correlation_id) = extract_meta(&req);
    let meta = AuditMeta {
        route: spec.route,
        op,
        provider_id: &provider_id,
        correlation_id: &correlation_id,
        started,
    };
    finish_result(meta, execute(req).await)
}

fn finish_result<T: Serialize>(meta: AuditMeta<'_>, result: Result<T, EdgeError>) -> Response {
    match result {
        Ok(reply) => {
            let (resp, bytes) = serialize_json_response(StatusCode::OK, &reply, None);
            emit_audit(meta, 200, bytes, "ok");
            resp
        }
        Err(err) => audit_error_response(meta, err),
    }
}

fn authenticate_and_decode<T: DeserializeOwned>(
    service: &EdgeService,
    spec: &PostRouteSpec<'_>,
) -> Result<T, EdgeError> {
    if spec.body.len() > MAX_BRIDGE_REQUEST_BYTES {
        return Err(EdgeError::BadRequest("bridge request exceeds size limit"));
    }
    verify_exact_bridge_request(
        service,
        &Method::POST,
        spec.raw_path,
        spec.expected_path,
        spec.headers,
        spec.body,
    )?;
    serde_json::from_slice::<JsonSyntax>(spec.body)
        .map_err(|_| EdgeError::BadRequest("malformed or forbidden JSON syntax"))?;
    serde_json::from_slice::<T>(spec.body)
        .map_err(|_| EdgeError::BadRequest("invalid edge request payload"))
}

pub(super) fn verify_exact_bridge_request(
    service: &EdgeService,
    method: &Method,
    raw_path: &str,
    expected_path: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(), EdgeError> {
    if raw_path != expected_path || raw_path.contains('%') {
        return Err(EdgeError::BadRequest("non-canonical request path"));
    }
    let parts = SignedRequestParts {
        method: method.as_str(),
        raw_path,
        timestamp_header: headers
            .get(EDGE_TIMESTAMP_HEADER)
            .and_then(|v| v.to_str().ok()),
        signature_header: headers
            .get(EDGE_SIGNATURE_HEADER)
            .and_then(|v| v.to_str().ok()),
        body,
    };
    service
        .bridge_secret
        .verify_request(&parts, OffsetDateTime::now_utc())
}

pub(super) fn audit_error_response(meta: AuditMeta<'_>, err: EdgeError) -> Response {
    let info = crate::error_mapping::edge_meta(&err);
    let status = StatusCode::from_u16(info.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let retry_after_secs = err.retry_after_at().and_then(|ts| {
        let diff = (ts - OffsetDateTime::now_utc()).whole_seconds();
        (diff > 0).then_some(diff as u64)
    });
    let envelope = EdgeErrorEnvelope {
        error: EdgeErrorBody {
            code: info.wire_code.to_owned(),
            reason_code: err.reason_code(),
            missing_permissions: err.missing_permissions(),
            retry_after_at: err.retry_after_at(),
            message: info.message.to_owned(),
            correlation_id: crate::logging::sanitize_correlation_id(meta.correlation_id).to_owned(),
        },
    };
    let (resp, bytes) = serialize_json_response(status, &envelope, retry_after_secs);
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
    let mut response = (status, Body::from(encoded)).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Some(secs) = retry_after_secs
        && let Ok(val) = HeaderValue::from_str(&secs.to_string())
    {
        headers.insert(header::RETRY_AFTER, val);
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
        return Err(EdgeError::BadRequest(
            "supplied host is not allowlisted for provider",
        ));
    }
    Ok(chosen)
}

pub(super) fn build_internal_upload_client(ca_pem: Option<&[u8]>) -> Result<Client, EdgeError> {
    let mut builder =
        base_http_client_builder(INTERNAL_UPLOAD_CONNECT_TIMEOUT).timeout(INTERNAL_UPLOAD_TIMEOUT);
    if let Some(pem) = ca_pem {
        let certs = parse_ca_pem_bundle(pem)
            .map_err(|()| EdgeError::Internal("invalid internal CA bundle"))?;
        builder = builder.tls_certs_only(certs);
    }
    builder
        .build()
        .map_err(|_| EdgeError::Internal("failed to build internal upload client"))
}
