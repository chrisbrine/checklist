//! Stream ingress admission for SSE endpoints, non-SSE streamed reads, and browser media watch.

use super::super::framing::{FrameBudget, FrameKind, check_encoding, declared_length};
use super::authority::target_too_long;
use super::{Admission, RequestBody, bounded_response, guarded_stream, stream_path};
use axum::{
    Router,
    body::{Body, Bytes, HttpBody},
    extract::Request,
    http::{HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use checklist_api::base::{
    limits::{KIB, STREAM_OUTPUT_BYTES},
    stream::MEDIA_WATCH_OUTPUT_BYTES,
};
use std::sync::Arc;

const MEDIA_WATCH_BODY_BYTES: usize = 16 * KIB;

pub(in crate::base) fn stream_ingress(router: Router, budget: FrameBudget) -> Router {
    router.layer(middleware::from_fn(move |request: Request, next: Next| {
        admit_stream(request, next, budget.clone())
    }))
}
pub(in crate::base) fn media_watch_ingress(router: Router, budget: FrameBudget) -> Router {
    router.layer(middleware::from_fn(move |request: Request, next: Next| {
        admit_media_watch(request, next, budget.clone())
    }))
}
async fn admit_stream(mut request: Request, next: Next, budget: FrameBudget) -> Response {
    if request.method() != Method::GET {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    if target_too_long(&request) {
        return StatusCode::URI_TOO_LONG.into_response();
    }
    if let Err(error) = check_encoding(request.headers()) {
        return error.status().into_response();
    }
    let len = declared_length(request.headers())
        .ok()
        .flatten()
        .unwrap_or(0);
    if !request.body().is_end_stream() || len != 0 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let stream = stream_path(request.uri().path());
    request.extensions_mut().insert(budget.clone());
    if !stream {
        let Ok(slot) = budget.admit(FrameKind::Ordinary) else {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        };
        return bounded_response(
            next.run(request).await,
            Arc::new(Admission::Empty { _slot: slot }),
        )
        .await;
    }
    let Ok(permit) = budget.reserve(STREAM_OUTPUT_BYTES) else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    guard_ok(next.run(request).await, permit)
}
async fn admit_media_watch(request: Request, next: Next, budget: FrameBudget) -> Response {
    let status = if request.method() != Method::POST {
        Some(StatusCode::METHOD_NOT_ALLOWED)
    } else if target_too_long(&request) {
        Some(StatusCode::URI_TOO_LONG)
    } else {
        None
    };
    if let Some(status) = status {
        return close_header(status.into_response());
    }
    let (mut parts, body) = request.into_parts();
    let frame = match budget
        .receive(
            &parts.headers,
            body,
            FrameKind::Framed(MEDIA_WATCH_BODY_BYTES),
        )
        .await
    {
        Ok(frame) => Arc::new(frame),
        Err(error) => return close_header(error.status().into_response()),
    };
    let Ok(output_permit) = budget.reserve(MEDIA_WATCH_OUTPUT_BYTES) else {
        return close_header(StatusCode::TOO_MANY_REQUESTS.into_response());
    };
    parts.extensions.insert(frame.clone());
    parts.extensions.insert(budget);
    let body = Body::from(Bytes::from_owner(RequestBody(Arc::new(Admission::Json(
        frame,
    )))));
    let response = close_header(next.run(Request::from_parts(parts, body)).await);
    guard_ok(response, output_permit)
}
fn guard_ok(response: Response, permit: tokio::sync::OwnedSemaphorePermit) -> Response {
    if !response.status().is_success() {
        return response;
    }
    let (parts, body) = response.into_parts();
    Response::from_parts(parts, guarded_stream(body, Arc::new(permit)))
}
fn close_header(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
    response
}

#[cfg(test)]
mod tests {
    use super::super::super::framing::JsonFrame;
    use super::*;
    use axum::routing::{get, post};
    use checklist_api::base::limits::{ORDINARY_REQUESTS, TRANSIENT_BYTES};
    use tokio::sync::Notify;
    use tower::ServiceExt;

    async fn no_content() -> StatusCode {
        StatusCode::NO_CONTENT
    }

    async fn mock_watch_frame(
        (waiter, first): (Arc<Notify>, bool),
    ) -> Option<(Bytes, (Arc<Notify>, bool))> {
        if first {
            return Some((Bytes::from_static(b"ok\n"), (waiter, false)));
        }
        waiter.notified().await;
        None
    }

    async fn mock_watch_handler(waiter: Arc<Notify>, req: Request) -> Response {
        let (mut parts, body) = req.into_parts();
        let _ = axum::body::to_bytes(body, 16 * KIB).await;
        parts.extensions.remove::<Arc<JsonFrame>>();
        Response::new(checklist_api::base::stream::unfold_body(
            (waiter, true),
            mock_watch_frame,
        ))
    }

    #[tokio::test]
    async fn non_sse_stream_routes_enforce_ordinary_concurrency_cap() {
        let budget = FrameBudget::default();
        let held: Vec<_> = (0..ORDINARY_REQUESTS)
            .map(|_| budget.admit(FrameKind::Ordinary).unwrap())
            .collect();
        let app = stream_ingress(
            Router::new().route("/v1/agents", get(no_content)),
            budget.clone(),
        );
        let refused = app
            .clone()
            .oneshot(Request::get("/v1/agents").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);

        drop(held);
        let allowed = app
            .oneshot(Request::get("/v1/agents").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(allowed.status(), StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn media_watch_lane_drops_request_permits_and_never_uses_ordinary_slots() {
        let budget = FrameBudget::default();
        let all_ordinary: Vec<_> = (0..ORDINARY_REQUESTS)
            .map(|_| budget.admit(FrameKind::Ordinary).unwrap())
            .collect();
        let release_stream = Arc::new(Notify::new());
        let waiter = release_stream.clone();
        let app = media_watch_ingress(
            Router::new().route(
                "/v1/browser/media/authority",
                post(move |req: Request| mock_watch_handler(waiter.clone(), req)),
            ),
            budget.clone(),
        );

        let payload = format!(r#"{{"hold":"{}"}}"#, "a".repeat(2048));
        let req = Request::post("/v1/browser/media/authority")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(payload))
            .unwrap();
        let response = app.oneshot(req).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONNECTION], "close");
        // Request JsonFrame permits (~10 KiB) are already dropped; only 4 KiB output remains.
        let probe = budget
            .reserve(TRANSIENT_BYTES - MEDIA_WATCH_OUTPUT_BYTES)
            .expect("JsonFrame permits must be dropped before streaming");
        drop(probe);

        release_stream.notify_one();
        let bytes = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(&bytes[..], b"ok\n");
        assert!(
            budget.reserve(TRANSIENT_BYTES).is_err(),
            "output permit stays held until response bytes drop"
        );
        drop(bytes);
        let full = budget
            .reserve(TRANSIENT_BYTES)
            .expect("stream output permit must release once bytes drop");
        drop(full);
        drop(all_ordinary);
    }
}
