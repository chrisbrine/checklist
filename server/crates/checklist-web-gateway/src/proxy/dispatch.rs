use super::{BAD_GATEWAY, Gateway};
use crate::{config::Config, sessions::Session, upstream};
use axum::{
    body::Body,
    extract::{Request, State},
    http::{HeaderName, HeaderValue, Method, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use checklist_domain::{
    gateway_metrics::{
        GATEWAY_SECURITY_HEADERS, GatewayRejection, GatewayUpstreamError, classify_owner_rejection,
        map_upstream_failure_status,
    },
    metrics::HttpMethod,
};
use std::sync::Arc;
use tokio::time::Instant;
use tracing::Instrument as _;

pub(super) fn typed_response(mime: &'static str, body: Body, stream: bool) -> Response {
    let mut response = Response::new(body);
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    if stream {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store, no-transform"),
        );
    }
    response
}

impl Gateway {
    pub(super) fn reject<T>(
        &self,
        r: GatewayRejection,
        res: Result<T, StatusCode>,
    ) -> Result<T, StatusCode> {
        res.inspect_err(|_| self.metrics.record_rejection(r))
    }
    pub(super) fn reject_status(&self, r: GatewayRejection, s: StatusCode) -> StatusCode {
        self.metrics.record_rejection(r);
        s
    }
    pub(super) fn upstream_err(&self, r: GatewayUpstreamError, s: StatusCode) -> StatusCode {
        self.metrics.record_upstream_error(r);
        s
    }
}

pub(super) fn classify_read_rejection(parts: &Parts, config: &Config) -> GatewayRejection {
    let h = |n: &str| parts.headers.get(n).map(HeaderValue::as_bytes);
    checklist_domain::gateway_metrics::classify_read_rejection(
        parts.method == Method::GET,
        &config.expected_browser_origin,
        h("origin"),
        h("x-checklist-verified-origin"),
        [
            h("sec-fetch-site"),
            h("sec-fetch-mode"),
            h("sec-fetch-dest"),
        ],
    )
}

pub(super) fn require_content(
    reply: &reqwest::Response,
    session: &Session,
    mime: &str,
) -> Result<(), StatusCode> {
    if !reply.status().is_success() {
        return Err(failure(session, reply.status()));
    }
    if reply.status() != StatusCode::OK || !upstream::content_type(reply.headers(), mime) {
        return Err(BAD_GATEWAY);
    }
    Ok(())
}

pub(super) fn failure(session: &Session, status: StatusCode) -> StatusCode {
    let (code, revoke) = map_upstream_failure_status(status.as_u16());
    if revoke {
        session.revoked.cancel();
    }
    StatusCode::from_u16(code).unwrap_or(BAD_GATEWAY)
}

pub(crate) async fn dispatch(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let method = HttpMethod::from_name(parts.method.as_str()).as_str();
    let mut receipt = Receipt::new();
    let span = tracing::info_span!(
        target: "checklist_web_gateway::http",
        "gateway_request",
        correlation_id = %receipt.correlation_id,
        method,
        route = tracing::field::Empty,
        caller = tracing::field::Empty,
        status = tracing::field::Empty,
    );
    let mut response = gateway
        .handle(&parts, body, &mut receipt)
        .instrument(span.clone())
        .await
        .unwrap_or_else(IntoResponse::into_response);
    let status = response.status();
    if let Some(reason) = classify_owner_rejection(receipt.route, receipt.caller, status.as_u16()) {
        gateway.metrics.record_rejection(reason);
    }
    span.record("route", receipt.route);
    span.record("caller", receipt.caller);
    span.record("status", status.as_u16());
    gateway.metrics.record_request(
        receipt.route,
        parts.method.as_str(),
        status.as_u16(),
        receipt.started.elapsed(),
    );
    response.headers_mut().extend(
        GATEWAY_SECURITY_HEADERS
            .into_iter()
            .filter(|(name, _)| *name != "cache-control" || !receipt.deferred)
            .map(|(n, v)| (HeaderName::from_static(n), HeaderValue::from_static(v))),
    );
    if !receipt.deferred {
        receipt.status = response.status();
        receipt.log();
    }
    response
}

#[derive(Clone)]
pub(crate) struct Receipt {
    correlation_id: uuid::Uuid,
    pub(super) route: &'static str,
    pub(super) caller: &'static str,
    pub(super) status: StatusCode,
    pub(crate) started: Instant,
    pub(crate) bytes: usize,
    pub(super) deferred: bool,
}

impl Receipt {
    pub(super) fn new() -> Self {
        Self {
            correlation_id: uuid::Uuid::new_v4(),
            route: "refused",
            caller: "unverified",
            status: StatusCode::OK,
            started: Instant::now(),
            bytes: 0,
            deferred: false,
        }
    }

    pub(crate) fn log(&self) {
        let elapsed_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        tracing::info!(
            route = self.route, caller = self.caller, status = self.status.as_u16(), elapsed_ms,
            bytes = self.bytes,
            correlation_id = %self.correlation_id,
        );
    }
}
