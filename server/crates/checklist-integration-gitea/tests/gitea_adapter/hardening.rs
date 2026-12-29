//! Regression tests for `CL-998` Gitea hardening (ETag/304, 0-comment skip, cross-port auth strip).
use std::collections::BTreeMap;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use axum::{
    Json, Router,
    extract::Query,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::IntoResponse,
    routing::get,
};
use checklist_integration_core::{
    AttachmentDownloadRequest, BoundedMemorySink, ChangedItemsRequest, CredentialKind,
    DEFAULT_MAX_RESPONSE_BYTES, EdgeRequestContext, ExternalAttachmentRef, ExternalScope,
    ExternalVisibility, IssueSource as _, LinkCursorState, LinkFilterConfig, ResolvedCredential,
};
use checklist_integration_gitea::{GiteaClientConfig, GiteaIssueSource};
use serde_json::json;
use time::OffsetDateTime;
use tokio::net::TcpListener;

fn ctx_and_cred(host: &str) -> (EdgeRequestContext, ResolvedCredential, ExternalScope) {
    let ctx = EdgeRequestContext {
        correlation_id: "gitea-harden".into(),
        host: host.into(),
        observed_at: OffsetDateTime::now_utc(),
        max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
    };
    let cred = ResolvedCredential::new(CredentialKind::BotToken, "demo-gitea-tok", host);
    let scope = ExternalScope {
        canonical_id: "acme/app".into(),
        display_name: "acme/app".into(),
        visibility: ExternalVisibility::Private,
        host: host.into(),
        metadata: BTreeMap::new(),
    };
    (ctx, cred, scope)
}

async fn spawn_router(app: Router) -> GiteaIssueSource {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    GiteaIssueSource::with_config(GiteaClientConfig {
        base_url_override: Some(base),
        ..Default::default()
    })
    .unwrap()
}

fn etag_router() -> Router {
    Router::new().route(
        "/api/v1/repos/acme/app/issues",
        get(|headers: HeaderMap| async move {
            let mut h = HeaderMap::new();
            h.insert(header::ETAG, HeaderValue::from_static("\"gitea-v1\""));
            if headers
                .get(header::IF_NONE_MATCH)
                .and_then(|v| v.to_str().ok())
                == Some("\"gitea-v1\"")
            {
                return (StatusCode::NOT_MODIFIED, h, "").into_response();
            }
            let body = json!([{
                "id": 7, "number": 7, "title": "ETag issue", "body": "desc",
                "state": "open", "html_url": "https://gitea.test/acme/app/issues/7",
                "comments": 0, "labels": [], "user": { "login": "alice" },
                "created_at": "2026-12-20T10:00:00Z", "updated_at": "2026-12-20T11:00:00Z"
            }]);
            (StatusCode::OK, h, Json(body)).into_response()
        }),
    )
}

#[tokio::test]
async fn conditional_etag_sends_if_none_match_and_handles_304() {
    let src = spawn_router(etag_router()).await;
    let (ctx, cred, scope) = ctx_and_cred("gitea.test");
    let page1 = src
        .list_changed_items(
            &ctx,
            &cred,
            ChangedItemsRequest {
                scope: &scope,
                cursor: &LinkCursorState::default(),
                filters: &LinkFilterConfig::default(),
                limit: 25,
            },
        )
        .await
        .expect("page 1");
    assert_eq!(page1.etag.as_deref(), Some("\"gitea-v1\""));
    assert!(!page1.not_modified && page1.items.len() == 1);

    let cursor2 = LinkCursorState {
        etag: page1.etag,
        ..Default::default()
    };
    let page2 = src
        .list_changed_items(
            &ctx,
            &cred,
            ChangedItemsRequest {
                scope: &scope,
                cursor: &cursor2,
                filters: &LinkFilterConfig::default(),
                limit: 25,
            },
        )
        .await
        .expect("304 page");
    assert!(page2.not_modified && page2.items.is_empty());
    assert_eq!(page2.etag.as_deref(), Some("\"gitea-v1\""));
}

fn zero_comment_and_redirect_router(ch: Arc<AtomicUsize>, aot: Arc<AtomicUsize>) -> Router {
    Router::new()
        .route(
            "/api/v1/repos/acme/app/issues/5",
            get(|| async {
                Json(json!({
                    "id": 5, "number": 5, "title": "No comments", "body": "body",
                    "state": "open", "html_url": "https://gitea.test/acme/app/issues/5",
                    "comments": 0, "labels": [], "user": { "login": "bob" },
                    "created_at": "2026-12-20T10:00:00Z", "updated_at": "2026-12-20T11:00:00Z"
                }))
            }),
        )
        .route(
            "/api/v1/repos/acme/app/issues/5/comments",
            get(move |Query(_): Query<BTreeMap<String, String>>| {
                ch.fetch_add(1, Ordering::SeqCst);
                async { Json(json!([])) }
            }),
        )
        .route(
            "/api/v1/repos/acme/app/issues/5/assets",
            get(|| async { Json(json!([])) }),
        )
        .route(
            "/api/v1/repos/acme/app/issues/5/timeline",
            get(|| async { Json(json!([])) }),
        )
        .route(
            "/att/start",
            get(|| async {
                let mut h = HeaderMap::new();
                h.insert(
                    header::LOCATION,
                    HeaderValue::from_static("https://gitea.test:8443/att/final"),
                );
                (StatusCode::FOUND, h).into_response()
            }),
        )
        .route(
            "/att/final",
            get(move |headers: HeaderMap| {
                let a = Arc::clone(&aot);
                async move {
                    let inc = usize::from(headers.contains_key(header::AUTHORIZATION));
                    a.fetch_add(inc, Ordering::SeqCst);
                    (StatusCode::OK, "payload-ok")
                }
            }),
        )
}

#[tokio::test]
async fn zero_comments_skips_comments_endpoint_and_cross_port_redirect_strips_auth() {
    let comment_hits = Arc::new(AtomicUsize::new(0));
    let auth_on_target = Arc::new(AtomicUsize::new(0));
    let src = spawn_router(zero_comment_and_redirect_router(
        Arc::clone(&comment_hits),
        Arc::clone(&auth_on_target),
    ))
    .await;
    let (ctx, cred, scope) = ctx_and_cred("gitea.test");
    let full = src
        .fetch_item_full(&ctx, &cred, &scope, "5")
        .await
        .expect("full");
    assert!(full.comments.is_empty());
    assert_eq!(comment_hits.load(Ordering::SeqCst), 0);

    let att = ExternalAttachmentRef {
        external_attachment_id: Some("a1".into()),
        filename: "note.txt".into(),
        media_type: Some("text/plain".into()),
        declared_bytes: Some(10),
        download_url: "https://gitea.test/att/start".into(),
        requires_provider_auth: true,
        skip_reason: None,
    };
    let mut sink = BoundedMemorySink::new("note.txt", 1024);
    let req = AttachmentDownloadRequest {
        scope: &scope,
        attachment: &att,
        max_bytes: 1024,
    };
    let dl = src
        .download_attachment(&ctx, &cred, req, &mut sink)
        .await
        .expect("download");
    assert_eq!(
        (sink.bytes(), dl.bytes_written),
        (b"payload-ok".as_slice(), 10)
    );
    assert_eq!(auth_on_target.load(Ordering::SeqCst), 0);
}
