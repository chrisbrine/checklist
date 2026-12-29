//! Regression tests for `CL-998` Sentry hardening (fail-closed CA, pagination, comment pages, cache).
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::Query;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::IntoResponse;
use axum::{Json, Router, routing::get};
use checklist_integration_core as core;
use checklist_integration_sentry::{SentryConfig, SentryIssueSource};
use core::IssueSource as _;
use serde_json::{Value, json};
use time::OffsetDateTime;
use tokio::net::TcpListener;

fn sentry_ctx_cred_scope() -> (
    core::EdgeRequestContext,
    core::ResolvedCredential,
    core::ExternalScope,
) {
    let ctx = core::EdgeRequestContext {
        correlation_id: "sentry-harden".into(),
        host: "sentry.io".into(),
        observed_at: OffsetDateTime::now_utc(),
        max_response_bytes: core::DEFAULT_MAX_RESPONSE_BYTES,
    };
    let cred = core::ResolvedCredential::new(
        core::CredentialKind::InternalIntegrationToken,
        "demo-sentry-tok",
        "sentry.io",
    );
    let scope = core::ExternalScope {
        canonical_id: "acme/web".into(),
        display_name: "acme/web".into(),
        visibility: core::ExternalVisibility::Private,
        host: "sentry.io".into(),
        metadata: BTreeMap::new(),
    };
    (ctx, cred, scope)
}

async fn spawn_sentry(app: Router) -> SentryIssueSource {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    SentryIssueSource::with_config(SentryConfig {
        api_base_url: Some(base),
        ..Default::default()
    })
    .unwrap()
}

#[test]
fn sentry_http_new_fails_closed_on_invalid_ca_pem() {
    let cfg = SentryConfig {
        public_ca_pem: Some(b"not-a-valid-pem".to_vec()),
        ..SentryConfig::default()
    };
    let err = match SentryIssueSource::with_config(cfg) {
        Ok(_) => panic!("invalid CA PEM must fail closed"),
        Err(err) => err,
    };
    assert!(matches!(
        err,
        core::SourceError::InvalidInput {
            field: "public_ca_pem",
            ..
        }
    ));
}

fn pagination_and_cache_router(oh: Arc<AtomicUsize>, ch: Arc<AtomicUsize>) -> Router {
    Router::new()
        .route(
            "/api/0/organizations/",
            get(move || {
                oh.fetch_add(1, Ordering::SeqCst);
                async { Json(json!([{ "slug": "acme", "name": "Acme", "links": { "regionUrl": "https://us.sentry.io" } }])) }
            }),
        )
        .route(
            "/api/0/projects/acme/web/issues/",
            get(|Query(q): Query<BTreeMap<String, String>>| async move {
                if q.get("cursor").map(String::as_str) == Some("page2") {
                    return Json(json!([issue_json("30", "Issue C", 0)])).into_response();
                }
                let mut h = HeaderMap::new();
                h.insert(header::LINK, HeaderValue::from_static(
                    "<https://us.sentry.io/api/0/projects/acme/web/issues/?cursor=page2>; rel=\"next\"; results=\"true\"; cursor=\"page2\"",
                ));
                (StatusCode::OK, h, Json(json!([issue_json("10", "Issue A", 0), issue_json("20", "Issue B", 0)]))).into_response()
            }),
        )
        .route("/api/0/organizations/acme/issues/20/", get(|| async { Json(issue_json("20", "Issue B", 0)) }))
        .route(
            "/api/0/organizations/acme/issues/20/events/recommended/",
            get(|| async { Json(json!({ "eventID": "ev-1", "dateCreated": "2026-12-20T10:00:00Z" })) }),
        )
        .route(
            "/api/0/organizations/acme/issues/20/comments/",
            get(move || {
                ch.fetch_add(1, Ordering::SeqCst);
                async { Json(json!([])) }
            }),
        )
        .route("/api/0/projects/acme/web/events/ev-1/attachments/", get(|| async { Json(json!([])) }))
}

#[tokio::test]
async fn retrieved_ids_skips_seen_without_breaking_pagination_and_caches_region() {
    let (org_hits, comment_hits) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let src = spawn_sentry(pagination_and_cache_router(
        Arc::clone(&org_hits),
        Arc::clone(&comment_hits),
    ))
    .await;
    let (ctx, cred, scope) = sentry_ctx_cred_scope();
    let mut filters = core::LinkFilterConfig::default();
    filters.extra.insert("retrieved_ids".into(), json!(["10"]));
    let cursor = core::LinkCursorState::default();
    let req = core::ChangedItemsRequest {
        scope: &scope,
        cursor: &cursor,
        filters: &filters,
        limit: 25,
    };
    let page1 = src
        .list_changed_items(&ctx, &cred, req)
        .await
        .expect("page 1");
    assert_eq!(page1.items.len(), 1);
    assert_eq!(page1.items[0].external_id, "20");
    assert!(page1.has_more && page1.next_cursor.as_deref() == Some("page2"));

    let full = src
        .fetch_item_full(&ctx, &cred, &scope, "20")
        .await
        .expect("full");
    assert!(full.comments.is_empty());
    assert_eq!(
        (
            comment_hits.load(Ordering::SeqCst),
            org_hits.load(Ordering::SeqCst)
        ),
        (0, 1)
    );
}

fn comment_page2_and_redirect_router(
    posted: Arc<AtomicUsize>,
    auth_hits: Arc<AtomicUsize>,
) -> Router {
    Router::new()
        .route(
            "/api/0/organizations/",
            get(|| async {
                Json(json!([{ "slug": "acme", "name": "Acme", "links": { "regionUrl": "https://us.sentry.io" } }]))
            }),
        )
        .route(
            "/api/0/organizations/acme/issues/55/comments/",
            get(|Query(q): Query<BTreeMap<String, String>>| async move {
                if q.get("cursor").map(String::as_str) == Some("cpage2") {
                    let marked = core::append_idempotency_marker(
                        "Fixed",
                        "marker-998",
                        core::MarkerStyle::Bracketed,
                    );
                    return Json(json!([{ "id": "note-p2", "data": { "text": marked } }]))
                        .into_response();
                }
                let mut h = HeaderMap::new();
                h.insert(header::LINK, HeaderValue::from_static(
                    "<https://us.sentry.io/api/0/organizations/acme/issues/55/comments/?cursor=cpage2>; rel=\"next\"; results=\"true\"; cursor=\"cpage2\"",
                ));
                (StatusCode::OK, h, Json(json!([{ "id": "note-p1", "data": { "text": "unrelated" } }]))).into_response()
            })
            .post(move || {
                posted.fetch_add(1, Ordering::SeqCst);
                async { Json(json!({ "id": "dup", "data": { "text": "dup" } })) }
            }),
        )
        .route(
            "/att/start",
            get(|| async {
                let mut h = HeaderMap::new();
                h.insert(header::LOCATION, HeaderValue::from_static("https://us.sentry.io:8443/att/final"));
                (StatusCode::FOUND, h).into_response()
            }),
        )
        .route(
            "/att/final",
            get(move |headers: HeaderMap| {
                let a = Arc::clone(&auth_hits);
                async move {
                    let inc = usize::from(headers.contains_key(header::AUTHORIZATION));
                    a.fetch_add(inc, Ordering::SeqCst);
                    (StatusCode::OK, "sentry-bytes")
                }
            }),
        )
}

#[tokio::test]
async fn apply_action_finds_marker_on_comment_page_two_and_cross_port_redirect_strips_auth() {
    let (posted, auth_hits) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let src = spawn_sentry(comment_page2_and_redirect_router(
        Arc::clone(&posted),
        Arc::clone(&auth_hits),
    ))
    .await;
    let (ctx, cred, scope) = sentry_ctx_cred_scope();
    let action = core::ExternalAction {
        kind: core::ExternalActionKind::Comment,
        comment_body: "Fixed in commit".into(),
        idempotency_marker: "marker-998".into(),
        commit_sha: None,
        resolve_preference: None,
    };
    let receipt = src
        .apply_action(&ctx, &cred, &scope, "55", &action)
        .await
        .expect("receipt");
    assert_eq!(
        receipt.applied_via,
        Some(core::ActionAppliedVia::AlreadyAppliedMarker)
    );
    assert_eq!(receipt.external_action_id.as_deref(), Some("note-p2"));
    assert_eq!(posted.load(Ordering::SeqCst), 0);

    let att = core::ExternalAttachmentRef {
        external_attachment_id: Some("att-1".into()),
        filename: "dump.txt".into(),
        media_type: Some("text/plain".into()),
        declared_bytes: Some(12),
        download_url: "https://us.sentry.io/att/start".into(),
        requires_provider_auth: true,
        skip_reason: None,
    };
    let mut sink = core::BoundedMemorySink::new("dump.txt", 1024);
    let req = core::AttachmentDownloadRequest {
        scope: &scope,
        attachment: &att,
        max_bytes: 1024,
    };
    src.download_attachment(&ctx, &cred, req, &mut sink)
        .await
        .expect("download");
    assert_eq!(sink.bytes(), b"sentry-bytes");
    assert_eq!(auth_hits.load(Ordering::SeqCst), 0);
}

fn issue_json(id: &str, title: &str, num_comments: u64) -> Value {
    json!({
        "id": id,
        "shortId": format!("WEB-{id}"),
        "title": title,
        "status": "unresolved",
        "permalink": format!("https://acme.sentry.io/issues/{id}/"),
        "count": "12",
        "userCount": 3,
        "numComments": num_comments,
        "firstSeen": "2026-12-20T10:00:00Z",
        "lastSeen": "2026-12-20T11:00:00Z"
    })
}
