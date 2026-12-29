//! Unit tests for proactive/reactive GitHub & Sentry refresh rotation and error mapping (`CL-1031`).
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::{
    Json, Router,
    http::{HeaderMap, HeaderValue, StatusCode},
    response::IntoResponse,
    routing::{get, post},
};
use checklist_integration_core::{CredentialKind, SourceError};
use serde_json::json;
use time::{Duration, OffsetDateTime};

use super::bundle_tests::{refresh_req_from, seal_oauth, validate_req};
use crate::credentials::OAuthTokenBundle;
use crate::error::EdgeError;
use crate::protocol::{EdgeCredentialInput, EdgeOperationResult, RefreshOAuthResponse};
use crate::server::hardening_tests::build_edge_with_hosts;

fn rotated_cred(
    conn_id: &str,
    host: &str,
    refreshed: &RefreshOAuthResponse,
) -> EdgeCredentialInput {
    EdgeCredentialInput::Ciphertext {
        connection_id: conn_id.into(),
        credential_kind: CredentialKind::OauthToken,
        ciphertext_b64: refreshed.credential_ciphertext_b64.clone(),
        key_version: refreshed.credential_key_version,
        host: host.into(),
        account_hint: None,
        expires_at: refreshed.expires_at,
    }
}

fn expiring_gh_bundle(
    now: OffsetDateTime,
    refresh_exp: Option<OffsetDateTime>,
) -> OAuthTokenBundle {
    OAuthTokenBundle {
        access_token: "ghu_expiring_1".into(),
        refresh_token: Some("ghr_old_1".into()),
        client_id: Some("gh-pub-client".into()),
        access_expires_at: Some(now + Duration::seconds(180)),
        refresh_expires_at: refresh_exp,
    }
}

async fn gh_user_reply(headers: HeaderMap, hits: Arc<AtomicUsize>) -> axum::response::Response {
    hits.fetch_add(1, Ordering::SeqCst);
    let ok =
        headers.get("authorization").and_then(|v| v.to_str().ok()) == Some("Bearer ghu_rotated_2");
    if ok {
        (StatusCode::OK, Json(json!({"login": "chrisbrine"}))).into_response()
    } else {
        (StatusCode::UNAUTHORIZED, Json(json!({"message": "Bad"}))).into_response()
    }
}

fn github_refresh_router(hits: Arc<AtomicUsize>) -> Router {
    Router::new()
        .route(
            "/user",
            get(move |headers: HeaderMap| gh_user_reply(headers, Arc::clone(&hits))),
        )
        .route("/user/repos", get(|| async { Json(json!([])) }))
        .route(
            "/login/oauth/access_token",
            post(|body: String| async move {
                assert!(body.contains("client_id=gh-pub-client"));
                assert!(body.contains("grant_type=refresh_token"));
                assert!(
                    body.contains("refresh_token=ghr_old_1") && !body.contains("client_secret")
                );
                Json(json!({
                    "token_type": "bearer", "access_token": "ghu_rotated_2", "expires_in": 28800,
                    "refresh_token": "ghr_new_2", "refresh_token_expires_in": 15897600,
                    "scope": "repo read:org"
                }))
            }),
        )
}

#[tokio::test]
async fn proactive_github_refresh_rotates_before_upstream_call() {
    let hits = Arc::new(AtomicUsize::new(0));
    let svc = build_edge_with_hosts(
        &["api.github.com", "github.com"],
        github_refresh_router(Arc::clone(&hits)),
        true,
    )
    .await;
    let now = OffsetDateTime::now_utc();
    let bundle = expiring_gh_bundle(now, Some(now + Duration::days(150)));
    let encoded = bundle.encode_json().unwrap();
    let cred = seal_oauth(
        &svc,
        "github",
        "conn-gh-pro",
        &encoded,
        "api.github.com",
        bundle.refresh_expires_at,
    );
    assert_eq!(
        svc.execute(validate_req("github", cred.clone()))
            .await
            .unwrap_err(),
        EdgeError::OAuthRefreshRequired
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    let ref_req = refresh_req_from("github", &cred);
    assert!(!format!("{ref_req:?}").contains("conn-gh-pro"));
    let gh_ref = svc.refresh_oauth(ref_req).await.unwrap();
    assert_eq!(gh_ref.oauth_client_id.as_deref(), Some("gh-pub-client"));
    assert!(gh_ref.expires_at.unwrap() > now + Duration::days(150));
    let gh_ok = svc
        .execute(validate_req(
            "github",
            rotated_cred("conn-gh-pro", "api.github.com", &gh_ref),
        ))
        .await
        .unwrap();
    assert!(matches!(
        gh_ok.result,
        EdgeOperationResult::ValidateCredential(a) if a.expires_at == gh_ref.expires_at
    ));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

fn sentry_refresh_router() -> Router {
    Router::new()
        .route(
            "/api/0/",
            get(|headers: HeaderMap| async move {
                let ok = headers.get("authorization").and_then(|v| v.to_str().ok())
                    == Some("Bearer sntry_rotated_2");
                if ok {
                    (StatusCode::OK, Json(json!({"auth": {"scopes": ["org:read","project:read","event:read","event:write"]}}))).into_response()
                } else {
                    (StatusCode::UNAUTHORIZED, Json(json!({"detail": "Invalid token"}))).into_response()
                }
            }),
        )
        .route(
            "/api/0/organizations/",
            get(|| async { Json(json!([{"slug": "emu-wtf", "name": "Emu"}])) }),
        )
        .route(
            "/oauth/token/",
            post(|body: String| async move {
                assert!(body.contains("client_id=se-pub-client"));
                assert!(body.contains("grant_type=refresh_token"));
                assert!(body.contains("refresh_token=sntry_rt_1") && !body.contains("client_secret"));
                Json(json!({
                    "token_type": "Bearer", "access_token": "sntry_rotated_2",
                    "expires_in": 2592000, "refresh_token": "sntry_rt_2"
                }))
            }),
        )
}

#[tokio::test]
async fn reactive_sentry_refresh_on_401_accepts_omitted_scope() {
    let svc = build_edge_with_hosts(&["sentry.io"], sentry_refresh_router(), true).await;
    let now = OffsetDateTime::now_utc();
    let bundle = OAuthTokenBundle {
        access_token: "sntry_stale_1".into(),
        refresh_token: Some("sntry_rt_1".into()),
        client_id: Some("se-pub-client".into()),
        access_expires_at: Some(now + Duration::days(10)),
        refresh_expires_at: None,
    };
    let encoded = bundle.encode_json().unwrap();
    let cred = seal_oauth(&svc, "sentry", "conn-se-re", &encoded, "sentry.io", None);
    assert_eq!(
        svc.execute(validate_req("sentry", cred.clone()))
            .await
            .unwrap_err(),
        EdgeError::OAuthRefreshRequired
    );
    let se_ref = svc
        .refresh_oauth(refresh_req_from("sentry", &cred))
        .await
        .unwrap();
    assert_eq!(se_ref.expires_at, None);
    let se_ok = svc
        .execute(validate_req(
            "sentry",
            rotated_cred("conn-se-re", "sentry.io", &se_ref),
        ))
        .await
        .unwrap();
    assert!(matches!(
        se_ok.result,
        EdgeOperationResult::ValidateCredential(a) if a.expires_at.is_none()
    ));
}

async fn run_refresh_case(tag: &str, router: Router) -> EdgeError {
    let svc = build_edge_with_hosts(&["github.com"], router, false).await;
    let now = OffsetDateTime::now_utc();
    let bundle = expiring_gh_bundle(now, Some(now + Duration::days(30)));
    let encoded = bundle.encode_json().unwrap();
    let cred = seal_oauth(
        &svc,
        "github",
        &format!("conn-{tag}"),
        &encoded,
        "api.github.com",
        bundle.refresh_expires_at,
    );
    svc.refresh_oauth(refresh_req_from("github", &cred))
        .await
        .unwrap_err()
}

fn json_refresh_reply(status: StatusCode, payload: serde_json::Value) -> axum::response::Response {
    let mut hdrs = HeaderMap::new();
    if status == StatusCode::TOO_MANY_REQUESTS {
        hdrs.insert("retry-after", HeaderValue::from_static("60"));
    }
    (status, hdrs, Json(payload)).into_response()
}

async fn run_json_case(tag: &str, status: StatusCode, payload: serde_json::Value) -> EdgeError {
    let router = Router::new().route(
        "/login/oauth/access_token",
        post(move || {
            let p = payload.clone();
            async move { json_refresh_reply(status, p) }
        }),
    );
    run_refresh_case(tag, router).await
}

#[tokio::test]
async fn refresh_classifies_provider_error_and_transient_responses() {
    let err_cases = [
        ("bad_rt", StatusCode::OK, "bad_refresh_token", true),
        ("inv_grant", StatusCode::BAD_REQUEST, "invalid_grant", true),
        ("denied", StatusCode::BAD_REQUEST, "access_denied", false),
    ];
    for (tag, st, code, expect_expired) in err_cases {
        let err = run_json_case(tag, st, json!({"error": code})).await;
        let ok = matches!(
            (expect_expired, &err),
            (
                true,
                EdgeError::Source(SourceError::CredentialExpired { .. })
            ) | (
                false,
                EdgeError::Source(SourceError::CredentialRejected { .. })
            )
        );
        assert!(ok, "unexpected error for {tag}: {err:?}");
    }
    let rl = run_json_case(
        "rl",
        StatusCode::TOO_MANY_REQUESTS,
        json!({"error": "slow_down"}),
    )
    .await;
    assert!(matches!(
        rl,
        EdgeError::Source(SourceError::RateLimited {
            retry_after_at: Some(_),
            ..
        })
    ));
    let srv = run_json_case(
        "srv",
        StatusCode::SERVICE_UNAVAILABLE,
        json!({"error": "down"}),
    )
    .await;
    assert!(matches!(
        srv,
        EdgeError::Source(SourceError::ProviderUnreachable { .. })
    ));
}

#[tokio::test]
async fn refresh_rejects_scope_downgrade_and_redirects() {
    let downgrade = run_json_case(
        "downgrade",
        StatusCode::OK,
        json!({"token_type":"Bearer","access_token":"a2","expires_in":28800,"scope":"read:org"}),
    )
    .await;
    assert!(matches!(
        downgrade,
        EdgeError::Source(SourceError::CredentialRejected { .. })
    ));

    let redir_router = Router::new().route(
        "/login/oauth/access_token",
        post(|| async { axum::response::Redirect::temporary("https://github.com/elsewhere") }),
    );
    assert!(matches!(
        run_refresh_case("redir", redir_router).await,
        EdgeError::Source(SourceError::ProviderUnreachable { .. })
    ));
}
