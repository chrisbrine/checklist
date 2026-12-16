use super::Gateway;
use axum::{
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::sync::Arc;
use tokio::time::Instant;

pub(crate) async fn dispatch(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let mut receipt = Receipt::new();
    let mut response = gateway
        .handle(&parts, body, &mut receipt)
        .await
        .unwrap_or_else(IntoResponse::into_response);
    response.headers_mut().extend(
        [
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
            (
                header::REFERRER_POLICY,
                HeaderValue::from_static("no-referrer"),
            ),
            (
                header::HeaderName::from_static("cross-origin-resource-policy"),
                HeaderValue::from_static("same-origin"),
            ),
            (header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY")),
        ]
        .into_iter()
        .filter(|(name, _)| *name != header::CACHE_CONTROL || !receipt.deferred),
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
