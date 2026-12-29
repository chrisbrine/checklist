//! Regression tests for `CL-998` GitHub hardening (single-flight token cache, transient errors,
//! unbound App installation/JWT caching, 0-comment skip, cross-port attachment auth strip).
use std::collections::BTreeMap;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use axum::{
    Json, Router,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use checklist_integration_core::{
    AttachmentDownloadRequest, BoundedMemorySink, ChangedItemsRequest, CredentialKind,
    DEFAULT_MAX_RESPONSE_BYTES, EdgeRequestContext, ExternalAttachmentRef, ExternalScope,
    ExternalVisibility, IssueSource as _, LinkCursorState, LinkFilterConfig, ResolvedCredential,
    SourceError,
};
use checklist_integration_github::{GitHubClientConfig, GitHubIssueSource};
use serde_json::json;
use time::{Duration as TimeDuration, OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::net::TcpListener;

use crate::fixtures;

fn gh_ctx(now: OffsetDateTime) -> EdgeRequestContext {
    EdgeRequestContext {
        correlation_id: "gh-harden".into(),
        host: "api.github.com".into(),
        observed_at: now,
        max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
    }
}

fn gh_scope() -> ExternalScope {
    ExternalScope {
        canonical_id: "acme/app".into(),
        display_name: "acme/app".into(),
        visibility: ExternalVisibility::Private,
        host: "api.github.com".into(),
        metadata: BTreeMap::new(),
    }
}

fn app_cred(installation_id: Option<u64>) -> ResolvedCredential {
    let mut payload = json!({ "app_id": 77, "private_key_pem": fixtures::test_pkcs1_pem() });
    if let Some(id) = installation_id {
        payload["installation_id"] = json!(id);
    }
    ResolvedCredential::new(
        CredentialKind::GithubAppInstallation,
        payload.to_string(),
        "api.github.com",
    )
}

fn single_flight_router(mints: Arc<AtomicUsize>, mode: Arc<AtomicUsize>) -> Router {
    let expiry = (OffsetDateTime::now_utc() + TimeDuration::minutes(40))
        .format(&Rfc3339)
        .unwrap();
    Router::new()
        .route(
            "/app/installations/99",
            get(|| async {
                Json(json!({
                    "id": 99,
                    "account": { "login": "acme", "type": "Organization" },
                    "permissions": { "issues": "write", "metadata": "read" }
                }))
            }),
        )
        .route(
            "/app/installations/99/access_tokens",
            post(move || {
                let (m, exp) = (Arc::clone(&mints), expiry.clone());
                async move {
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    let n = m.fetch_add(1, Ordering::SeqCst) + 1;
                    let body = json!({
                        "token": format!("demo-inst-tok-{n}"),
                        "expires_at": exp,
                        "permissions": { "issues": "write", "metadata": "read" }
                    });
                    (StatusCode::CREATED, Json(body))
                }
            }),
        )
        .route(
            "/repos/acme/app/issues",
            get(move || {
                let st = mode.load(Ordering::SeqCst);
                async move { mock_issues_response(st) }
            }),
        )
}

fn mock_issues_response(st: usize) -> axum::response::Response {
    if st == 1 {
        let mut h = HeaderMap::new();
        h.insert("retry-after", HeaderValue::from_static("30"));
        return (StatusCode::TOO_MANY_REQUESTS, h, r#"{"message":"rl"}"#).into_response();
    }
    if st == 2 {
        return (StatusCode::UNAUTHORIZED, r#"{"message":"bad"}"#).into_response();
    }
    Json(json!([])).into_response()
}

#[tokio::test]
async fn app_token_single_flight_and_transient_error_preservation() {
    let (mints, mode) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = single_flight_router(Arc::clone(&mints), Arc::clone(&mode));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let src = Arc::new(
        GitHubIssueSource::with_config(GitHubClientConfig {
            api_base_url: base,
            ..Default::default()
        })
        .unwrap(),
    );
    let (cred, scope, now) = (
        Arc::new(app_cred(Some(99))),
        Arc::new(gh_scope()),
        OffsetDateTime::now_utc(),
    );

    let mut joins = Vec::with_capacity(6);
    for _ in 0..6 {
        joins.push(spawn_list_call(&src, &cred, &scope, now));
    }
    for j in joins {
        j.await.unwrap().expect("concurrent list");
    }
    assert_eq!(mints.load(Ordering::SeqCst), 1);

    assert_transient_vs_definitive_eviction(&src, &cred, &scope, now, &mode, &mints).await;
}

fn spawn_list_call(
    src: &Arc<GitHubIssueSource>,
    cred: &Arc<ResolvedCredential>,
    scope: &Arc<ExternalScope>,
    now: OffsetDateTime,
) -> tokio::task::JoinHandle<Result<checklist_integration_core::ChangedItemsPage, SourceError>> {
    let (s, c, sc) = (Arc::clone(src), Arc::clone(cred), Arc::clone(scope));
    tokio::spawn(async move {
        let req = ChangedItemsRequest {
            scope: &sc,
            cursor: &LinkCursorState::default(),
            filters: &LinkFilterConfig::default(),
            limit: 10,
        };
        s.list_changed_items(&gh_ctx(now), &c, req).await
    })
}

async fn assert_transient_vs_definitive_eviction(
    src: &GitHubIssueSource,
    cred: &ResolvedCredential,
    scope: &ExternalScope,
    now: OffsetDateTime,
    mode: &AtomicUsize,
    mints: &AtomicUsize,
) {
    let cursor = LinkCursorState::default();
    let filters = LinkFilterConfig::default();
    let list_req = || ChangedItemsRequest {
        scope,
        cursor: &cursor,
        filters: &filters,
        limit: 10,
    };
    mode.store(1, Ordering::SeqCst);
    assert!(matches!(
        src.list_changed_items(&gh_ctx(now), cred, list_req()).await,
        Err(SourceError::RateLimited { .. })
    ));
    mode.store(0, Ordering::SeqCst);
    src.list_changed_items(&gh_ctx(now), cred, list_req())
        .await
        .expect("reuses cached token");
    assert_eq!(mints.load(Ordering::SeqCst), 1);

    mode.store(2, Ordering::SeqCst);
    assert!(matches!(
        src.list_changed_items(&gh_ctx(now), cred, list_req()).await,
        Err(SourceError::CredentialRejected { .. })
    ));
    mode.store(0, Ordering::SeqCst);
    src.list_changed_items(&gh_ctx(now), cred, list_req())
        .await
        .expect("re-mints after 401");
    assert_eq!(mints.load(Ordering::SeqCst), 2);
}

fn unbound_and_redirect_router(ih: Arc<AtomicUsize>, ch: Arc<AtomicUsize>) -> Router {
    let expiry = (OffsetDateTime::now_utc() + TimeDuration::minutes(40))
        .format(&Rfc3339)
        .unwrap();
    unbound_install_routes(ih, expiry)
        .route(
            "/repos/acme/app/issues/3",
            get(|| async {
                Json(json!({
                    "id": 3, "number": 3, "title": "Zero comments", "body": "body",
                    "state": "open", "html_url": "https://github.com/acme/app/issues/3",
                    "comments": 0, "labels": [], "user": { "login": "alice", "type": "User" },
                    "created_at": "2026-12-20T10:00:00Z", "updated_at": "2026-12-20T11:00:00Z"
                }))
            }),
        )
        .route(
            "/repos/acme/app/issues/3/comments",
            get(move || {
                ch.fetch_add(1, Ordering::SeqCst);
                async { Json(json!([])) }
            }),
        )
        .route(
            "/repos/acme/app/issues/3/timeline",
            get(|| async { Json(json!([])) }),
        )
        .merge(cross_port_att_routes())
}

fn unbound_install_routes(ih: Arc<AtomicUsize>, expiry: String) -> Router {
    Router::new()
        .route(
            "/app/installations",
            get(move || {
                ih.fetch_add(1, Ordering::SeqCst);
                async {
                    Json(json!([{
                        "id": 55,
                        "account": { "login": "acme", "type": "Organization" },
                        "permissions": { "issues": "write", "metadata": "read" }
                    }]))
                }
            }),
        )
        .route(
            "/app/installations/55",
            get(|| async {
                Json(json!({
                    "id": 55,
                    "account": { "login": "acme", "type": "Organization" },
                    "permissions": { "issues": "write", "metadata": "read" }
                }))
            }),
        )
        .route(
            "/app/installations/55/access_tokens",
            post(move || {
                let exp = expiry.clone();
                async move {
                    let body = json!({
                        "token": "demo-unbound-tok",
                        "expires_at": exp,
                        "permissions": { "issues": "write", "metadata": "read" }
                    });
                    (StatusCode::CREATED, Json(body))
                }
            }),
        )
}

fn cross_port_att_routes() -> Router {
    Router::new()
        .route(
            "/att/github.com/start",
            get(|| async {
                (
                    StatusCode::FOUND,
                    [(header::LOCATION, "https://github.com:8443/final")],
                )
            }),
        )
        .route(
            "/att/github.com/final",
            get(|headers: HeaderMap| async move {
                if headers.contains_key(header::AUTHORIZATION) {
                    return (StatusCode::FORBIDDEN, "leaked-auth");
                }
                (StatusCode::OK, "gh-bytes")
            }),
        )
}

#[tokio::test]
async fn unbound_app_caches_installations_zero_comments_skips_fetch_and_cross_port_strips_auth() {
    let install_hits = Arc::new(AtomicUsize::new(0));
    let comment_hits = Arc::new(AtomicUsize::new(0));
    let app = unbound_and_redirect_router(Arc::clone(&install_hits), Arc::clone(&comment_hits));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let cfg = GitHubClientConfig {
        api_base_url: base.clone(),
        attachment_base_url: Some(format!("{base}/att")),
        ..Default::default()
    };
    let src = GitHubIssueSource::with_config(cfg).unwrap();
    let (cred, scope, ctx) = (
        app_cred(None),
        gh_scope(),
        gh_ctx(OffsetDateTime::now_utc()),
    );

    let full1 = src
        .fetch_item_full(&ctx, &cred, &scope, "3")
        .await
        .expect("full1");
    let full2 = src
        .fetch_item_full(&ctx, &cred, &scope, "3")
        .await
        .expect("full2");
    assert!(full1.comments.is_empty() && full2.comments.is_empty());
    assert_eq!(
        (
            comment_hits.load(Ordering::SeqCst),
            install_hits.load(Ordering::SeqCst)
        ),
        (0, 1)
    );

    assert_cross_port_download(&src, &ctx, &cred, &scope).await;
}

async fn assert_cross_port_download(
    src: &GitHubIssueSource,
    ctx: &EdgeRequestContext,
    cred: &ResolvedCredential,
    scope: &ExternalScope,
) {
    let att = ExternalAttachmentRef {
        external_attachment_id: None,
        filename: "log.txt".into(),
        media_type: None,
        declared_bytes: None,
        download_url: "https://github.com/start".into(),
        requires_provider_auth: true,
        skip_reason: None,
    };
    let mut sink = BoundedMemorySink::new("log.txt", 1024);
    let dl = src
        .download_attachment(
            ctx,
            cred,
            AttachmentDownloadRequest {
                scope,
                attachment: &att,
                max_bytes: 1024,
            },
            &mut sink,
        )
        .await
        .expect("download");
    assert_eq!(
        (dl.bytes_written, sink.bytes()),
        (8, b"gh-bytes".as_slice())
    );
}
