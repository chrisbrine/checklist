//! Raw-body ingress lane for signed webhooks (256 KiB cap, zero pre-HMAC JSON parse).

use super::framing::{self as fr, FrameBudget, FrameError as FErr};
use axum::body::{Body, Bytes, HttpBody as _};
use axum::http::{HeaderMap, StatusCode, header};
use axum::{Router, extract::Request, middleware, response::IntoResponse as _, response::Response};
use checklist_api::base::limits::{MAX_REQUEST_TARGET, ORDINARY_OUTPUT_BYTES, read_charged_body};
use std::{future::poll_fn, pin::Pin, time::Duration};
use tokio::{sync::OwnedSemaphorePermit as Permit, time::timeout};

struct Held<B, G>(B, G);
impl<B: AsRef<[u8]>, G> AsRef<[u8]> for Held<B, G> {
    fn as_ref(&self) -> &[u8] {
        self.0.as_ref()
    }
}

pub(super) fn webhook_ingress(router: Router, budget: FrameBudget) -> Router {
    router.layer(middleware::from_fn(move |r, n| admit(r, n, budget.clone())))
}

async fn admit(req: Request, next: middleware::Next, budget: FrameBudget) -> Response {
    if req.uri().path_and_query().map_or(0, |p| p.as_str().len()) > MAX_REQUEST_TARGET {
        return StatusCode::URI_TOO_LONG.into_response();
    }
    let (mut p, body) = req.into_parts();
    let (raw, slot) = match read_raw(&budget, &p.headers, body).await {
        Ok(ok) => ok,
        Err(err) => return err.status().into_response(),
    };
    p.extensions.insert(budget);
    let (mut p, mut body) = next.run(Request::from_parts(p, raw)).await.into_parts();
    if body.is_end_stream() {
        return Response::from_parts(p, body);
    }
    if p.extensions.remove::<fr::BudgetedOutput>().is_some()
        && let Some(Ok(f)) = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await
        && let Ok(b) = f.into_data()
        && body.is_end_stream()
        && b.len() <= ORDINARY_OUTPUT_BYTES
    {
        p.headers.remove(header::TRANSFER_ENCODING);
        p.headers.remove(header::CONTENT_LENGTH);
        return Response::from_parts(p, Body::from(Bytes::from_owner(Held(b, slot))));
    }
    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}

async fn read_raw(b: &FrameBudget, h: &HeaderMap, x: Body) -> Result<(Body, Permit), FErr> {
    fr::check_encoding(h)?;
    let len = fr::declared_length(h)?;
    if len.is_some_and(|n| n > 256 * 1024) {
        return Err(FErr::TooLarge);
    }
    let slot = b.admit(fr::FrameKind::Ordinary)?;
    if len.unwrap_or(0) == 0 && x.is_end_stream() {
        return Ok((Body::empty(), slot));
    }
    let cap = len.map_or(256 * 1024, |n| n as usize);
    let mut permit = b.reserve(cap)?;
    let read = read_charged_body(x, cap, len, |n| b.reserve(n).ok());
    let bytes = timeout(Duration::from_secs(10), read)
        .await
        .map_err(|_| FErr::Timeout)??;
    let permit = permit.split(bytes.capacity().max(1)).unwrap_or(permit);
    Ok((Body::from(Bytes::from_owner(Held(bytes, permit))), slot))
}

#[cfg(test)]
mod tests {
    use super::*;
    const WEBHOOK_RAW_BODY_LIMIT: usize = 256 * 1024;
    use axum::body::to_bytes;
    use axum::http::HeaderValue;
    use axum::routing::post;
    use ring::hmac;
    use serde_json::json;
    use tower::ServiceExt as _;

    const TEST_SECRET: &[u8] = b"webhook-ingress-test-secret";

    fn sign_hex(body: &[u8]) -> String {
        let key = hmac::Key::new(hmac::HMAC_SHA256, TEST_SECRET);
        let tag = hmac::sign(&key, body);
        let mut out = String::with_capacity(64);
        for byte in tag.as_ref() {
            out.push_str(&format!("{byte:02x}"));
        }
        out
    }

    async fn fake_gitea_handler(request: Request) -> Response {
        let (parts, body) = request.into_parts();
        let raw = to_bytes(body, WEBHOOK_RAW_BODY_LIMIT).await.unwrap();
        let budget = parts.extensions.get::<FrameBudget>().unwrap();
        let sig_ok = parts
            .headers
            .get("x-gitea-signature")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|hex| hex == sign_hex(&raw));
        let (status, payload) = if sig_ok {
            (StatusCode::ACCEPTED, json!({ "ok": true, "joined": false }))
        } else {
            (
                StatusCode::UNAUTHORIZED,
                json!({ "error": { "code": "INTEGRATION_WEBHOOK_SIGNATURE_INVALID" } }),
            )
        };
        let mut resp = budget.project_json(&payload).unwrap().into_response();
        *resp.status_mut() = status;
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        resp
    }

    async fn unbudgeted_handler() -> (StatusCode, &'static str) {
        (StatusCode::OK, "raw")
    }

    #[tokio::test]
    async fn raw_non_json_webhook_bytes_pass_hmac_without_pre_parse_and_enforce_limits() {
        let app = webhook_ingress(
            Router::new()
                .route(
                    "/v1/integrations/webhooks/gitea/{link_id}",
                    post(fake_gitea_handler),
                )
                .route("/unbudgeted", post(unbudgeted_handler)),
            FrameBudget::default(),
        );
        let raw_non_json = b"\xff\xfe not-json {{{";

        let valid_req = Request::builder()
            .method("POST")
            .uri("/v1/integrations/webhooks/gitea/link-1")
            .header("x-gitea-signature", sign_hex(raw_non_json))
            .body(Body::from(raw_non_json.as_slice()))
            .unwrap();
        let valid_resp = app.clone().oneshot(valid_req).await.unwrap();
        assert_eq!(valid_resp.status(), StatusCode::ACCEPTED);

        let bad_req = Request::builder()
            .method("POST")
            .uri("/v1/integrations/webhooks/gitea/link-1")
            .header("x-gitea-signature", "0".repeat(64))
            .body(Body::from(raw_non_json.as_slice()))
            .unwrap();
        let bad_resp = app.clone().oneshot(bad_req).await.unwrap();
        assert_eq!(bad_resp.status(), StatusCode::UNAUTHORIZED);

        let huge_req = Request::builder()
            .method("POST")
            .uri("/v1/integrations/webhooks/gitea/link-1")
            .body(Body::from(vec![b'x'; WEBHOOK_RAW_BODY_LIMIT + 1]))
            .unwrap();
        let huge_resp = app.clone().oneshot(huge_req).await.unwrap();
        assert_eq!(huge_resp.status(), StatusCode::PAYLOAD_TOO_LARGE);

        let unbudgeted_req = Request::builder()
            .method("POST")
            .uri("/unbudgeted")
            .body(Body::empty())
            .unwrap();
        let unbudgeted_resp = app.oneshot(unbudgeted_req).await.unwrap();
        assert_eq!(unbudgeted_resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }
}
