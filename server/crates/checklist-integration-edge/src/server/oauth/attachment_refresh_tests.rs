//! Real `EdgeService` + `EgressHttpClient::stream_attachment` reactive 401 refresh tests (`CL-1031`).
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect},
    routing::{get, post},
};
use checklist_integration_core::IntegrationReasonCode;
use serde_json::json;

use super::attachment_refresh_fixture::{att_req, future_bundle, spawn_real_edge_client};
use super::bundle_tests::seal_oauth;
use crate::error::EdgeClientError;
use crate::protocol::{EdgeOperationResult, ManagedAttachmentTarget};

const SENTRY_BODY: &[u8] = b"sentry-rotated-attachment-bytes";
const GITHUB_BODY: &[u8] = b"github-rotated-attachment-bytes";

fn auth_gated_bytes(
    headers: &HeaderMap,
    want: &str,
    body: &'static [u8],
) -> axum::response::Response {
    if headers.get("authorization").and_then(|v| v.to_str().ok()) == Some(want) {
        (StatusCode::OK, body).into_response()
    } else {
        (StatusCode::UNAUTHORIZED, Json(json!({"detail": "expired"}))).into_response()
    }
}

async fn token_reply(
    body: String,
    want_rt: &str,
    hits: Arc<AtomicUsize>,
    reply: serde_json::Value,
) -> Json<serde_json::Value> {
    hits.fetch_add(1, Ordering::SeqCst);
    assert!(body.contains("grant_type=refresh_token") && body.contains(want_rt));
    Json(reply)
}

fn reactive_att_upstream(se_refs: Arc<AtomicUsize>, gh_refs: Arc<AtomicUsize>) -> Router {
    let se_json = json!({
        "token_type": "Bearer", "access_token": "sntry_att_fresh_2",
        "expires_in": 2592000, "refresh_token": "sntry_att_rt_2"
    });
    let gh_json = json!({
        "token_type": "bearer", "access_token": "ghu_att_fresh_2",
        "expires_in": 28800, "refresh_token": "ghr_att_rt_2",
        "refresh_token_expires_in": 15897600, "scope": "repo read:org"
    });
    Router::new()
        .route(
            "/api/0/projects/acme/web/events/ev1/attachments/att1/",
            get(|h: HeaderMap| async move {
                auth_gated_bytes(&h, "Bearer sntry_att_fresh_2", SENTRY_BODY)
            }),
        )
        .route(
            "/oauth/token/",
            post(move |b| {
                token_reply(
                    b,
                    "refresh_token=sntry_att_rt_1",
                    Arc::clone(&se_refs),
                    se_json.clone(),
                )
            }),
        )
        .route(
            "/repos/acme/app/releases/assets/9",
            get(|h: HeaderMap| async move {
                auth_gated_bytes(&h, "Bearer ghu_att_fresh_2", GITHUB_BODY)
            }),
        )
        .route(
            "/login/oauth/access_token",
            post(move |b| {
                token_reply(
                    b,
                    "refresh_token=ghr_att_rt_1",
                    Arc::clone(&gh_refs),
                    gh_json.clone(),
                )
            }),
        )
}

#[tokio::test]
async fn authenticated_attachment_401_triggers_real_edge_reactive_refresh() {
    let (se_refs, gh_refs) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let hosts = ["sentry.io", "api.github.com", "github.com"];
    let router = reactive_att_upstream(Arc::clone(&se_refs), Arc::clone(&gh_refs));
    let (svc, store, client) = spawn_real_edge_client(&hosts, router).await;

    let se_plain = future_bundle("sntry_att_stale_1", "sntry_att_rt_1", "se-pub-att");
    let se_cred = seal_oauth(&svc, "sentry", "conn-se-att", &se_plain, "sentry.io", None);
    store.seed("conn-se-att", &se_cred);
    let se_url =
        "https://sentry.io/api/0/projects/acme/web/events/ev1/attachments/att1/?download=1";
    let se_req = att_req(
        "sentry",
        se_cred,
        se_url,
        true,
        (ManagedAttachmentTarget::BridgeResponse, false),
    );
    let (meta, bytes) = client
        .download_attachment_bytes(&se_req, 1024 * 1024)
        .await
        .unwrap();
    assert_eq!(
        (bytes.as_slice(), meta.bytes_written),
        (SENTRY_BODY, SENTRY_BODY.len() as u64)
    );
    assert_eq!(se_refs.load(Ordering::SeqCst), 1);

    let gh_plain = future_bundle("ghu_att_stale_1", "ghr_att_rt_1", "gh-pub-att");
    let gh_cred = seal_oauth(
        &svc,
        "github",
        "conn-gh-att",
        &gh_plain,
        "api.github.com",
        None,
    );
    store.seed("conn-gh-att", &gh_cred);
    let gh_url = "https://api.github.com/repos/acme/app/releases/assets/9";
    let gh_req = att_req(
        "github",
        gh_cred,
        gh_url,
        true,
        (ManagedAttachmentTarget::BoundedDigestOnly, true),
    );
    let gh_resp = client.execute(&gh_req).await.unwrap();
    assert!(matches!(
        gh_resp.result,
        EdgeOperationResult::DownloadAttachment(dl) if dl.bytes_written == GITHUB_BODY.len() as u64
    ));
    assert_eq!(
        (
            gh_refs.load(Ordering::SeqCst),
            store.persists.load(Ordering::SeqCst)
        ),
        (1, 2)
    );
}

fn denied_att_upstream(ref_hits: Arc<AtomicUsize>) -> Router {
    Router::new()
        .route(
            "/public-401.png",
            get(|h: HeaderMap| async move {
                assert!(h.get("authorization").is_none());
                StatusCode::UNAUTHORIZED
            }),
        )
        .route(
            "/redirect-att",
            get(|| async {
                Redirect::temporary("https://objects.githubusercontent.com/public-401.png")
            }),
        )
        .route("/forbidden-att", get(|| async { StatusCode::FORBIDDEN }))
        .route(
            "/login/oauth/access_token",
            post(move || {
                ref_hits.fetch_add(1, Ordering::SeqCst);
                async { StatusCode::INTERNAL_SERVER_ERROR }
            }),
        )
}

#[tokio::test]
async fn unauthenticated_and_cross_host_redirect_attachment_401_never_refreshes() {
    let ref_hits = Arc::new(AtomicUsize::new(0));
    let hosts = [
        "api.github.com",
        "objects.githubusercontent.com",
        "github.com",
    ];
    let router = denied_att_upstream(Arc::clone(&ref_hits));
    let (svc, store, client) = spawn_real_edge_client(&hosts, router).await;
    let plain = future_bundle("ghu_att_ok", "ghr_att_ok", "gh-pub-att");
    let cred = seal_oauth(
        &svc,
        "github",
        "conn-gh-no-ref",
        &plain,
        "api.github.com",
        None,
    );
    store.seed("conn-gh-no-ref", &cred);

    let cases = [
        (
            "https://objects.githubusercontent.com/public-401.png",
            false,
            false,
        ),
        ("https://api.github.com/redirect-att", true, true),
        ("https://api.github.com/forbidden-att", true, true),
    ];
    for (url, requires_auth, use_egress) in cases {
        let req = att_req(
            "github",
            cred.clone(),
            url,
            requires_auth,
            (ManagedAttachmentTarget::BridgeResponse, use_egress),
        );
        let err = client
            .download_attachment_bytes(&req, 1024 * 1024)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            EdgeClientError::EdgeRefused {
                reason_code: Some(IntegrationReasonCode::AttachmentAccessDenied),
                ..
            }
        ));
    }
    assert_eq!(
        (
            ref_hits.load(Ordering::SeqCst),
            store.persists.load(Ordering::SeqCst)
        ),
        (0, 0)
    );
}
