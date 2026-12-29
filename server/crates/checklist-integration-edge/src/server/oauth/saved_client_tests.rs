//! Tests for durable saved OAuth device-flow client IDs and ciphertext fallback (`CL-1041`).

use super::tests::{allow_poll, offline_service, rejected_registration, request};
use super::*;
use crate::ConsumeHandleRequest;
use crate::credentials::{CredentialAad, OAuthTokenBundle};
use crate::protocol::SavedOAuthCiphertext;
use axum::{Json, Router, http::StatusCode, routing::post};
use serde_json::json;

fn saved_client_router(sentry_hex_id: String) -> Router {
    Router::new()
        .route("/login/device/code", post(gh_saved_start))
        .route("/login/oauth/access_token", post(gh_no_refresh_approve))
        .route(
            "/oauth/device/code/",
            post(move |body: String| sentry_saved_start(body, sentry_hex_id.clone())),
        )
}

async fn gh_saved_start(body: String) -> Json<serde_json::Value> {
    assert!(
        body.contains("client_id=Ov23liSavedApp01") || body.contains("client_id=Ov23liReplaced02")
    );
    Json(json!({
        "user_code": "ABCD-EFGH", "device_code": "dev-gh-1",
        "expires_in": 600, "interval": 5
    }))
}

async fn gh_no_refresh_approve() -> Json<serde_json::Value> {
    Json(json!({
        "token_type": "Bearer", "scope": "repo read:org",
        "access_token": "ghu_no_refresh_1041"
    }))
}

async fn sentry_saved_start(body: String, expected_hex: String) -> Json<serde_json::Value> {
    assert!(body.contains(&format!("client_id={expected_hex}")));
    Json(json!({
        "user_code": "SENT-RY99", "device_code": "dev-se-1",
        "expires_in": 600, "interval": 5
    }))
}

#[tokio::test]
async fn cl1041_saved_client_and_override_preserve_client_id_without_refresh() {
    let mut service = offline_service(saved_client_router("09abcdef".repeat(8))).await;
    service.oauth.clients.clear();

    let mut req = request(StageMethodKind::OauthStart, "start");
    req.saved_oauth_client_id = Some("Ov23liSavedApp01".into());
    let pending = service.stage_credential(req).await.unwrap();
    assert_eq!(pending.editable_client_id, None);
    let OAuthProgress::Pending { poll_handle, .. } = pending.oauth.unwrap() else {
        panic!("expected pending from saved client id");
    };
    let poll = request(StageMethodKind::OauthPoll, &poll_handle);
    allow_poll(&service, &poll_handle);
    let staged = service.stage_credential(poll).await.unwrap();
    let mat = service
        .consume_handle(ConsumeHandleRequest {
            correlation_id: "c-gh-1041".into(),
            caller_principal: "owner".into(),
            provider_id: "github".into(),
            connection_id: "conn-gh-1041".into(),
            credential_handle: staged.credential_handle,
        })
        .unwrap();
    assert_eq!(mat.oauth_client_id.as_deref(), Some("Ov23liSavedApp01"));
    assert_eq!(mat.expires_at, None);

    let mut override_req = request(StageMethodKind::OauthStart, "start:Ov23liReplaced02");
    override_req.saved_oauth_client_id = Some("Ov23liSavedApp01".into());
    assert!(matches!(
        service.stage_credential(override_req).await.unwrap().oauth,
        Some(OAuthProgress::Pending { .. })
    ));
}

#[tokio::test]
async fn cl1041_ciphertext_fallback_recovers_sentry_hex_client_and_fails_closed_on_wrong_aad() {
    let sentry_hex_id = "09abcdef".repeat(8);
    let mut service = offline_service(saved_client_router(sentry_hex_id.clone())).await;
    service.oauth.clients.clear();
    let bundle = OAuthTokenBundle {
        access_token: "sntry_access_old".into(),
        refresh_token: Some("sntry_refresh_old".into()),
        client_id: Some(sentry_hex_id),
        access_expires_at: None,
        refresh_expires_at: None,
    };
    let encoded = bundle.encode_json().unwrap();
    let encrypted = service
        .key_ring
        .encrypt(
            &CredentialAad {
                server_id: service.server_id,
                store_incarnation: service.store_incarnation,
                connection_id: "conn-se-legacy",
                provider_id: "sentry",
            },
            encoded.as_bytes(),
        )
        .unwrap();
    let ct_b64 = crate::protocol::encode_ciphertext_b64(&encrypted.ciphertext);
    let mut se_req = request(StageMethodKind::OauthStart, "start");
    se_req.provider_id = "sentry".into();
    se_req.saved_oauth_ciphertext = Some(SavedOAuthCiphertext {
        connection_id: "conn-se-legacy".into(),
        ciphertext_b64: ct_b64.clone(),
        key_version: encrypted.key_version,
    });
    assert!(matches!(
        service.stage_credential(se_req).await.unwrap().oauth,
        Some(OAuthProgress::Pending { .. })
    ));

    let mut wrong = request(StageMethodKind::OauthStart, "start");
    wrong.saved_oauth_ciphertext = Some(SavedOAuthCiphertext {
        connection_id: "conn-wrong-aad".into(),
        ciphertext_b64: ct_b64,
        key_version: encrypted.key_version,
    });
    assert_eq!(
        service.stage_credential(wrong).await.unwrap().oauth,
        Some(OAuthProgress::Unavailable)
    );
}

#[tokio::test]
async fn cl1041_saved_rejection_marks_editable_while_env_and_supplied_stay_unmarked() {
    let mut service = offline_service(rejected_registration(
        StatusCode::UNAUTHORIZED,
        "invalid_client",
    ))
    .await;
    let env_reply = service
        .stage_credential(request(StageMethodKind::OauthStart, "start"))
        .await
        .unwrap();
    assert_eq!(env_reply.oauth, Some(OAuthProgress::InvalidClient));
    assert_eq!(env_reply.editable_client_id, None);

    service.oauth.clients.clear();
    let supplied_reply = service
        .stage_credential(request(StageMethodKind::OauthStart, "start:Ov23liBadInput"))
        .await
        .unwrap();
    assert_eq!(supplied_reply.oauth, Some(OAuthProgress::InvalidClient));
    assert_eq!(supplied_reply.editable_client_id, None);

    let mut saved_req = request(StageMethodKind::OauthStart, "start");
    saved_req.saved_oauth_client_id = Some("Ov23liDeletedApp".into());
    let saved_reply = service.stage_credential(saved_req).await.unwrap();
    assert_eq!(saved_reply.oauth, Some(OAuthProgress::InvalidClient));
    assert_eq!(saved_reply.editable_client_id, Some(true));
}

#[tokio::test]
async fn cl1041_saved_poll_invalid_client_marks_editable_client_id() {
    let router = Router::new()
        .route("/oauth/device/code/", post(sentry_saved_poll_start))
        .route(
            "/oauth/token/",
            post(|| async {
                (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"error": "invalid_client"})),
                )
            }),
        );
    let mut service = offline_service(router).await;
    service.oauth.clients.clear();
    let mut req = request(StageMethodKind::OauthStart, "start");
    req.provider_id = "sentry".into();
    req.saved_oauth_client_id = Some("09abcdef".repeat(8));
    let pending = service.stage_credential(req.clone()).await.unwrap();
    let OAuthProgress::Pending { poll_handle, .. } = pending.oauth.unwrap() else {
        panic!("expected pending");
    };
    allow_poll(&service, &poll_handle);
    req.method_kind = StageMethodKind::OauthPoll;
    req.secret_payload = poll_handle;
    let poll_reply = service.stage_credential(req).await.unwrap();
    assert_eq!(poll_reply.oauth, Some(OAuthProgress::InvalidClient));
    assert_eq!(poll_reply.editable_client_id, Some(true));
}

async fn sentry_saved_poll_start() -> Json<serde_json::Value> {
    Json(json!({
        "user_code": "SENT-POLL", "device_code": "dev-se-poll",
        "expires_in": 600, "interval": 5
    }))
}
