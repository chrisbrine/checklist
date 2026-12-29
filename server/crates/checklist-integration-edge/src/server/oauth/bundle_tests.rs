//! OAuth token bundle staging, least-privilege adapter isolation, and legacy parsing tests (`CL-1031`).
use axum::{
    Json, Router,
    http::{HeaderMap, HeaderValue, StatusCode},
    routing::{get, post},
};
use checklist_integration_core::{CredentialKind, SourceError};
use serde_json::json;
use time::{Duration, OffsetDateTime};

use super::tests::{allow_poll, offline_service, request, start};
use crate::credentials::{CredentialAad, OAuthTokenBundle};
use crate::error::EdgeError;
use crate::protocol::{
    ConsumeHandleRequest, EdgeCredentialInput, EdgeExecuteRequest, EdgeOperation,
    EdgeOperationResult, OAuthProgress, RefreshOAuthRequest, StageMethodKind,
    decode_ciphertext_b64, encode_ciphertext_b64,
};
use crate::server::EdgeService;
use crate::server::hardening_tests::build_edge_with_hosts;

pub(super) fn seal_oauth(
    svc: &EdgeService,
    provider: &str,
    conn_id: &str,
    plain: &str,
    host: &str,
    expires_at: Option<OffsetDateTime>,
) -> EdgeCredentialInput {
    let ct = svc
        .key_ring
        .encrypt(
            &CredentialAad {
                server_id: svc.server_id,
                store_incarnation: svc.store_incarnation,
                connection_id: conn_id,
                provider_id: provider,
            },
            plain.as_bytes(),
        )
        .expect("encrypt oauth payload");
    EdgeCredentialInput::Ciphertext {
        connection_id: conn_id.to_owned(),
        credential_kind: CredentialKind::OauthToken,
        ciphertext_b64: encode_ciphertext_b64(&ct.ciphertext),
        key_version: ct.key_version,
        host: host.to_owned(),
        account_hint: None,
        expires_at,
    }
}

pub(super) fn validate_req(provider: &str, credential: EdgeCredentialInput) -> EdgeExecuteRequest {
    EdgeExecuteRequest {
        correlation_id: "corr-oauth-val".into(),
        provider_id: provider.into(),
        scope_key: None,
        credential,
        operation: EdgeOperation::ValidateCredential,
    }
}

pub(super) fn refresh_req_from(provider: &str, cred: &EdgeCredentialInput) -> RefreshOAuthRequest {
    let EdgeCredentialInput::Ciphertext {
        connection_id,
        ciphertext_b64,
        key_version,
        host,
        ..
    } = cred
    else {
        panic!("expected ciphertext");
    };
    RefreshOAuthRequest {
        correlation_id: "corr-oauth-ref".into(),
        provider_id: provider.into(),
        connection_id: connection_id.clone(),
        ciphertext_b64: ciphertext_b64.clone(),
        key_version: *key_version,
        host: host.clone(),
    }
}

async fn finish_and_decrypt_oauth(
    service: &EdgeService,
    provider: &str,
    conn_id: &str,
) -> (Option<OffsetDateTime>, serde_json::Value) {
    let mut req = request(StageMethodKind::OauthStart, "start");
    req.provider_id = provider.into();
    let pending = service.stage_credential(req.clone()).await.unwrap();
    let OAuthProgress::Pending { poll_handle, .. } = pending.oauth.unwrap() else {
        panic!("expected {provider} pending");
    };
    req.method_kind = StageMethodKind::OauthPoll;
    req.secret_payload = poll_handle;
    allow_poll(service, &req.secret_payload);
    let staged = service.stage_credential(req).await.unwrap();
    let staged_json = serde_json::to_string(&staged).unwrap();
    assert!(!staged_json.contains("canary_1031") && !staged_json.contains("test-"));
    let mat = service
        .consume_handle(ConsumeHandleRequest {
            correlation_id: format!("c-{provider}"),
            caller_principal: "owner".into(),
            provider_id: provider.into(),
            connection_id: conn_id.into(),
            credential_handle: staged.credential_handle,
        })
        .unwrap();
    let ct = decode_ciphertext_b64(&mat.credential_ciphertext_b64).unwrap();
    let plain = service
        .key_ring
        .decrypt(
            &CredentialAad {
                server_id: service.server_id,
                store_incarnation: service.store_incarnation,
                connection_id: conn_id,
                provider_id: provider,
            },
            &ct,
        )
        .unwrap();
    (
        mat.expires_at,
        serde_json::from_str(plain.expose()).expect("bundle json"),
    )
}

#[tokio::test]
async fn cl1031_device_flow_preserves_refresh_bundle_and_long_term_expiry() {
    let gh_approve = |body: String| async move {
        assert!(body.contains("client_id=test-gh"));
        Json(json!({
            "token_type": "Bearer", "scope": "repo read:org",
            "access_token": "ghu_access_canary_1031", "expires_in": 28800,
            "refresh_token": "ghr_refresh_canary_1031", "refresh_token_expires_in": 15897600
        }))
    };
    let se_approve = |body: String| async move {
        assert!(body.contains("client_id=test-se"));
        Json(json!({
            "token_type": "Bearer", "scope": "org:read project:read event:read event:write",
            "access_token": "sntry_access_canary_1031", "expires_in": 2592000,
            "refresh_token": "sntry_refresh_canary_1031"
        }))
    };
    let router = Router::new()
        .route("/login/device/code", post(start))
        .route("/login/oauth/access_token", post(gh_approve))
        .route("/oauth/device/code/", post(start))
        .route("/oauth/token/", post(se_approve));
    let service = offline_service(router).await;
    let now = OffsetDateTime::now_utc();

    let (gh_exp, gh_val) = finish_and_decrypt_oauth(&service, "github", "conn-gh-1").await;
    assert!(gh_exp.expect("github refresh expiry") > now + Duration::days(150));
    assert_eq!(gh_val["access_token"], "ghu_access_canary_1031");
    assert_eq!(gh_val["refresh_token"], "ghr_refresh_canary_1031");
    assert_eq!(gh_val["client_id"], "test-gh");

    let (se_exp, se_val) = finish_and_decrypt_oauth(&service, "sentry", "conn-se-1").await;
    assert_eq!(se_exp, None);
    assert_eq!(se_val["access_token"], "sntry_access_canary_1031");
    assert_eq!(se_val["refresh_token"], "sntry_refresh_canary_1031");
    assert_eq!(se_val["client_id"], "test-se");
}

async fn github_user_8h_handler(
    headers: HeaderMap,
    exp_hdr: String,
) -> impl axum::response::IntoResponse {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert_eq!(auth, "Bearer ghu_only_access_secret");
    let mut out = HeaderMap::new();
    out.insert(
        "github-authentication-token-expiration",
        HeaderValue::from_str(&exp_hdr).unwrap(),
    );
    (StatusCode::OK, out, Json(json!({"login": "chrisbrine"})))
}

#[tokio::test]
async fn github_validate_keeps_refresh_expiry_despite_8h_header_and_least_privilege() {
    let now = OffsetDateTime::now_utc();
    let header_8h = (now + Duration::hours(8))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let refresh_6m = now + Duration::days(180);
    let router = Router::new()
        .route(
            "/user",
            get(move |headers: HeaderMap| github_user_8h_handler(headers, header_8h.clone())),
        )
        .route("/user/repos", get(|| async { Json(json!([])) }));
    let svc = build_edge_with_hosts(&["api.github.com"], router, true).await;
    let bundle = OAuthTokenBundle {
        access_token: "ghu_only_access_secret".into(),
        refresh_token: Some("ghr_private_refresh".into()),
        client_id: Some("gh-pub-client-1".into()),
        access_expires_at: Some(now + Duration::hours(8)),
        refresh_expires_at: Some(refresh_6m),
    };
    let dbg = format!("{bundle:?}");
    assert!(!dbg.contains("ghu_only_access_secret") && !dbg.contains("ghr_private_refresh"));
    let encoded = bundle.encode_json().unwrap();
    let cred = seal_oauth(
        &svc,
        "github",
        "conn-gh-val",
        &encoded,
        "api.github.com",
        Some(refresh_6m),
    );
    let reply = svc.execute(validate_req("github", cred)).await.unwrap();
    let EdgeOperationResult::ValidateCredential(acct) = reply.result else {
        panic!("expected ValidateCredential");
    };
    assert_eq!(acct.account_display, "@chrisbrine");
    assert_eq!(acct.expires_at, Some(refresh_6m));
}

#[tokio::test]
async fn legacy_raw_oauth_token_works_and_malformed_json_fails_closed() {
    let router = Router::new()
        .route(
            "/user",
            get(|| async { Json(json!({"login": "legacyuser"})) }),
        )
        .route("/user/repos", get(|| async { Json(json!([])) }));
    let svc = build_edge_with_hosts(&["api.github.com"], router, true).await;
    let now = OffsetDateTime::now_utc();

    let valid = seal_oauth(
        &svc,
        "github",
        "conn-leg-ok",
        "gho_legacy_valid_token",
        "api.github.com",
        Some(now + Duration::hours(2)),
    );
    let ok = svc.execute(validate_req("github", valid)).await.unwrap();
    assert!(matches!(
        ok.result,
        EdgeOperationResult::ValidateCredential(a) if a.account_display == "@legacyuser"
    ));

    let expired = seal_oauth(
        &svc,
        "github",
        "conn-leg-exp",
        "gho_legacy_expired",
        "api.github.com",
        Some(now - Duration::minutes(5)),
    );
    let exp_err = svc
        .execute(validate_req("github", expired))
        .await
        .unwrap_err();
    assert!(matches!(
        exp_err,
        EdgeError::Source(SourceError::CredentialExpired { .. })
    ));

    for bad_json in [
        "{not-json",
        r#"{"access_token":""}"#,
        r#"{"access_token":"ok","refresh_token":"bad space"}"#,
        r#"{"access_token":"ok","unknown":1}"#,
    ] {
        let cred = seal_oauth(&svc, "github", "conn-bad", bad_json, "api.github.com", None);
        assert_eq!(
            svc.execute(validate_req("github", cred)).await.unwrap_err(),
            EdgeError::CredentialDecryptFailed
        );
    }
}
