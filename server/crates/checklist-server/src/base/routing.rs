mod authority;
mod streams;
pub(super) use authority::authority_ingress;
use authority::target_too_long;
pub(super) use streams::{media_watch_ingress, stream_ingress};

use super::framing::{
    BudgetedOutput, FrameBudget, FrameKind, JsonFrame, check_encoding, declared_length,
};
use super::listener::{TransportOutput, finish_response};
use axum::{
    Router,
    body::{Body, Bytes, HttpBody},
    extract::{ConnectInfo, Request},
    http::{Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use checklist_api::{activity::StreamAuthority, base::limits::ORDINARY_OUTPUT_BYTES};
use checklist_api_identity::desktop_observations::HINTS_PATH;
use checklist_api_registry::registry::Registry;
use std::{future::poll_fn, pin::Pin, sync::Arc};
use tokio::sync::OwnedSemaphorePermit;

pub(super) fn application_ingress(router: Router, budget: FrameBudget, kind: FrameKind) -> Router {
    router.layer(middleware::from_fn(move |request: Request, next: Next| {
        admit_application(request, next, budget.clone(), kind)
    }))
}
fn guarded_stream<T: Send + Sync + 'static>(body: Body, guard: Arc<T>) -> Body {
    Body::from_stream(futures_util::StreamExt::map(
        body.into_data_stream(),
        move |frame| frame.map(|bytes| guarded_bytes(bytes, guard.clone())),
    ))
}
fn guarded_bytes<T: Send + Sync + 'static>(bytes: Bytes, _guard: Arc<T>) -> Bytes {
    Bytes::from_owner(GuardedBytes { bytes, _guard })
}
pub(super) fn client_egress(router: Router) -> Router {
    router.layer(middleware::from_fn(fence_response))
}
fn stream_path(path: &str) -> bool {
    matches!(path, "/v1/events" | "/mcp" | HINTS_PATH)
}

async fn fence_response(request: Request, next: Next) -> Response {
    let path = request.uri().path();
    let streaming = request.method() == Method::GET && stream_path(path);
    let proof_required = streaming
        || match *request.method() {
            Method::POST => path == "/mcp",
            Method::GET => path.starts_with("/v1/commands/") || path.starts_with("/v1/operations/"),
            _ => false,
        };
    let transport = request
        .extensions()
        .get::<ConnectInfo<TransportOutput>>()
        .cloned();
    if let Some(ConnectInfo(output)) = &transport {
        output.clear();
    }
    let mut response = next.run(request).await;
    let Some(authority) = response.extensions_mut().remove::<StreamAuthority>() else {
        let resp = if !proof_required || !response.status().is_success() {
            response
        } else {
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        };
        return finish_response(resp, false);
    };
    if !transport.is_some_and(|ConnectInfo(output)| output.install(authority, streaming)) {
        return finish_response(StatusCode::SERVICE_UNAVAILABLE.into_response(), false);
    }
    finish_response(response, streaming)
}

pub(super) fn client_allowlist(router: Router) -> Router {
    router.layer(middleware::from_fn(
        |request: Request, next: Next| async move {
            if let Err(error) = check_encoding(request.headers()) {
                return error.status().into_response();
            }
            if !Registry::client_route_allowed(request.method(), request.uri().path()) {
                return StatusCode::NOT_FOUND.into_response();
            }
            next.run(request).await
        },
    ))
}

struct GuardedBytes<T> {
    bytes: Bytes,
    _guard: Arc<T>,
}
impl<T> AsRef<[u8]> for GuardedBytes<T> {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}
enum Admission {
    Empty { _slot: OwnedSemaphorePermit },
    Json(Arc<JsonFrame>),
}
struct RequestBody(Arc<Admission>);
impl AsRef<[u8]> for RequestBody {
    fn as_ref(&self) -> &[u8] {
        match self.0.as_ref() {
            Admission::Empty { .. } => &[],
            Admission::Json(frame) => frame.as_bytes(),
        }
    }
}

async fn admit_application(
    request: Request,
    next: Next,
    budget: FrameBudget,
    kind: FrameKind,
) -> Response {
    if target_too_long(&request) {
        return StatusCode::URI_TOO_LONG.into_response();
    }
    if matches!(
        request.uri().path(),
        "/health/ready" | "/readyz" | "/metrics"
    ) || request.uri().path().starts_with("/profiling/")
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let (mut parts, body) = request.into_parts();
    let admission = async {
        check_encoding(&parts.headers)?;
        let length = declared_length(&parts.headers)?;
        if length.unwrap_or(0) == 0 && body.is_end_stream() {
            return Ok(Admission::Empty {
                _slot: budget.admit(kind)?,
            });
        }
        let frame = Arc::new(budget.receive(&parts.headers, body, kind).await?);
        parts.extensions.insert(frame.clone());
        Ok::<_, super::framing::FrameError>(Admission::Json(frame))
    };
    let admission = match admission.await {
        Ok(admission) => Arc::new(admission),
        Err(error) => return error.status().into_response(),
    };
    if let Some(ConnectInfo(output)) = parts.extensions.get::<ConnectInfo<TransportOutput>>() {
        parts.extensions.insert(output.receipt_wait.clone());
    }
    parts.extensions.insert(budget);
    let body = Body::from(Bytes::from_owner(RequestBody(admission.clone())));
    bounded_response(next.run(Request::from_parts(parts, body)).await, admission).await
}
async fn bounded_response(response: Response, admission: Arc<Admission>) -> Response {
    let (mut parts, mut body) = response.into_parts();
    if body.is_end_stream() {
        return Response::from_parts(parts, body);
    }
    if parts
        .extensions
        .remove::<checklist_api::base::BoundedRawOutput>()
        .is_some()
    {
        return Response::from_parts(parts, guarded_stream(body, admission));
    }
    if parts.extensions.remove::<BudgetedOutput>().is_some() {
        let Some(Ok(frame)) = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        return match frame.into_data() {
            Ok(bytes) if body.is_end_stream() && bytes.len() <= ORDINARY_OUTPUT_BYTES => {
                parts.headers.remove(header::TRANSFER_ENCODING);
                parts.headers.remove(header::CONTENT_LENGTH);
                Response::from_parts(parts, Body::from(guarded_bytes(bytes, admission)))
            }
            _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        };
    }
    if body.size_hint().lower() > ORDINARY_OUTPUT_BYTES as u64 {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}
pub(super) fn health_ingress(router: Router) -> Router {
    router.route_layer(middleware::from_fn(
        |request: Request, next: Next| async move {
            match check_health_request(&request) {
                Ok(()) => next.run(request).await,
                Err(status) => status.into_response(),
            }
        },
    ))
}
fn check_health_request(request: &Request) -> Result<(), StatusCode> {
    let headers = request.headers();
    if request.uri().query().is_some() || headers.contains_key(header::TRANSFER_ENCODING) {
        return Err(StatusCode::BAD_REQUEST);
    }
    check_encoding(headers).map_err(|e| e.status())?;
    let len = declared_length(headers)
        .map_err(|e| e.status())?
        .unwrap_or(0);
    (len == 0).then_some(()).ok_or(StatusCode::BAD_REQUEST)
}
