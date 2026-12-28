use super::*;
use checklist_integration_core::CredentialKind;
use serde_json::json;

fn request(method_kind: StageMethodKind, payload: &str) -> StageCredentialRequest {
    StageCredentialRequest {
        correlation_id: "offline".into(),
        caller_principal: "owner".into(),
        provider_id: "github".into(),
        method_kind,
        credential_kind: CredentialKind::OauthToken,
        secret_payload: payload.into(),
        host: None,
        account_hint: None,
        expires_at: None,
    }
}

fn requested() -> DeviceReply {
    serde_json::from_value(json!({
        "user_code":"ABCD-EFGH", "device_code":"private", "expires_in":600, "interval":5,
        "verification_uri":"https://untrusted.example"
    }))
    .unwrap()
}

#[test]
fn grant_is_single_use_bound_and_backed_off() {
    let store = DeviceFlows::default();
    let mut req = request(StageMethodKind::OauthStart, "start");
    let now = OffsetDateTime::now_utc();
    let grant = Grant::new(&req, "client".into(), requested(), now).unwrap();
    let progress = store.save(grant, now).unwrap();
    let wire = serde_json::to_value(&progress).unwrap();
    assert!(wire.get("device_code").is_none());
    assert_eq!(wire["status"], "pending");
    assert_eq!(wire["user_code"], "ABCD-EFGH");
    let handle = wire["poll_handle"].as_str().unwrap();
    assert!(!format!("{progress:?}").contains(handle));
    req.method_kind = StageMethodKind::OauthPoll;
    req.secret_payload = handle.into();
    req.caller_principal = "other".into();
    let later = now + Duration::seconds(5);
    assert!(matches!(store.take(&req, later).unwrap(), Poll::Expired));
    req.caller_principal = "owner".into();
    req.provider_id = "sentry".into();
    assert!(matches!(store.take(&req, later).unwrap(), Poll::Expired));
    req.provider_id = "github".into();
    assert!(matches!(store.take(&req, now).unwrap(), Poll::Wait(..)));
    assert!(matches!(store.take(&req, later).unwrap(), Poll::Ready(_)));
    assert!(matches!(store.take(&req, later).unwrap(), Poll::Expired));
}

#[test]
fn reject_expired_or_malformed_grants() {
    let now = OffsetDateTime::now_utc();
    let mut req = request(StageMethodKind::OauthStart, "start");
    let mut bad = requested();
    bad.user_code = "bad\ncode".into();
    assert!(Grant::new(&req, "client".into(), bad, now).is_err());
    let grant = Grant::new(&req, "client".into(), requested(), now).unwrap();
    req.secret_payload = grant.handle.clone();
    let store = DeviceFlows::default();
    store.save(grant, now).unwrap();
    assert!(matches!(
        store.take(&req, now + Duration::minutes(10)).unwrap(),
        Poll::Expired
    ));
}

use crate::egress::test_fixtures::{StaticDns, TestCa, spawn_tls};
use crate::{
    BridgeSecret, ConsumeHandleRequest, EdgeServiceParts, EgressConfig, EgressHttpClient,
    IntegrationKeyRing, RateLimitScheduler,
};
use axum::{Json, Router, http::StatusCode, routing::post};
use checklist_integration_core::IntegrationProviderRegistry;
use std::{collections::BTreeMap, sync::Arc};

async fn offline_service(router: Router) -> EdgeService {
    let hosts = ["github.com", "sentry.io"];
    let ca = TestCa::new("OAuth offline");
    let addr = spawn_tls(router, ca.server_tls_sans(&hosts).await).await;
    let mut config = EgressConfig {
        public_ca_pem: Some(ca.ca_pem),
        ..Default::default()
    };
    let ips = vec!["140.82.121.6".parse().unwrap()];
    config.dns_lookup = Some(Arc::new(StaticDns(HashMap::from(
        hosts.map(|h| (h.into(), ips.clone())),
    ))));
    let remap = Arc::new(HashMap::from(hosts.map(|h| (h.into(), addr))));
    let egress = EgressHttpClient::new_with_test_dial_remap(config, remap).unwrap();
    let registry = Arc::new(
        IntegrationProviderRegistry::builder()
            .register_manifest(checklist_integration_github::github_manifest())
            .unwrap()
            .register_manifest(checklist_integration_sentry::sentry_manifest())
            .unwrap()
            .build(),
    );
    let mut service = EdgeService::new(EdgeServiceParts {
        server_id: Uuid::new_v4(),
        store_incarnation: Uuid::new_v4(),
        key_ring: IntegrationKeyRing::from_single_key(1, [0x77; 32]).unwrap(),
        bridge_secret: BridgeSecret::from_bytes(vec![0x99; 32]).unwrap(),
        rate_limiter: Arc::new(RateLimitScheduler::from_registry(&registry)),
        registry,
        egress: Arc::new(egress),
        vault: None,
        app_flow_exchangers: BTreeMap::new(),
        internal_ca_pem: None,
    })
    .unwrap();
    service.oauth.clients =
        HashMap::from([("github", "test-gh".into()), ("sentry", "test-se".into())]);
    service
}

async fn start(body: String) -> Json<serde_json::Value> {
    assert!(body.contains("client_id=test-"));
    assert!(
        body.contains("scope=repo+read%3Aorg")
            || body.contains("scope=org%3Aread+project%3Aread+event%3Aread+event%3Awrite")
    );
    Json(
        json!({"user_code":"ABCD-EFGH","device_code":"test/value+", "expires_in":600, "interval":5}),
    )
}

async fn approve(body: String) -> Json<serde_json::Value> {
    assert!(body.contains("device_code=test%2Fvalue%2B"));
    assert!(body.contains("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code"));
    let scope = if body.contains("test-gh") {
        "read:org,repo"
    } else {
        "org:read project:read event:read event:write"
    };
    Json(
        json!({"token_type":"Bearer","scope":scope, "access_token":"mock-access", "expires_in":3600, "refresh_token":"mock-refresh"}),
    )
}

fn allow_poll(service: &EdgeService, handle: &str) {
    service
        .oauth
        .grants
        .lock()
        .unwrap()
        .get_mut(handle)
        .unwrap()
        .next = OffsetDateTime::now_utc();
}

#[tokio::test]
async fn owner_can_supply_a_public_client_id_only_when_unconfigured() {
    let router = Router::new()
        .route("/login/device/code", post(start))
        .route("/oauth/device/code/", post(start));
    let mut service = offline_service(router).await;
    let mut req = request(StageMethodKind::OauthStart, "start:test-alternative");
    assert!(service.stage_credential(req.clone()).await.is_err());
    service.oauth.clients.clear();
    for invalid in [
        "start:",
        "start:bad id",
        "start:https://example.org",
        "start:ghp_invalid",
    ] {
        req.secret_payload = invalid.into();
        assert!(service.stage_credential(req.clone()).await.is_err());
    }
    for provider in ["github", "sentry"] {
        req.provider_id = provider.into();
        req.secret_payload = "start:test-alternative".into();
        let response = service.stage_credential(req.clone()).await.unwrap();
        assert!(matches!(
            response.oauth,
            Some(OAuthProgress::Pending { .. })
        ));
        assert!(response.credential_handle.is_empty());
        assert!(!service.oauth.clients.contains_key(provider));
    }
}

#[tokio::test]
async fn offline_grants_yield_only_bound_one_shot_handles() {
    let router = Router::new()
        .route("/login/device/code", post(start))
        .route("/login/oauth/access_token", post(approve))
        .route("/oauth/device/code/", post(start))
        .route("/oauth/token/", post(approve));
    let service = offline_service(router).await;
    for id in ["github", "sentry"] {
        verify_grant(&service, id).await;
    }
}

async fn verify_grant(service: &EdgeService, id: &str) {
    let mut req = request(StageMethodKind::OauthStart, "start");
    req.provider_id = id.to_string();
    let pending = service.stage_credential(req.clone()).await.unwrap();
    assert!(pending.credential_handle.is_empty());
    let OAuthProgress::Pending { poll_handle, .. } = pending.oauth.unwrap() else {
        panic!()
    };
    req.method_kind = StageMethodKind::OauthPoll;
    req.secret_payload = poll_handle;
    allow_poll(service, &req.secret_payload);
    let staged = service.stage_credential(req.clone()).await.unwrap();
    assert!(staged.oauth.is_none());
    let receipt = serde_json::to_string(&staged).unwrap();
    assert!(!receipt.contains("mock-") && !receipt.contains("test/value"));
    let mut consume = ConsumeHandleRequest {
        correlation_id: "offline".into(),
        caller_principal: "other".into(),
        provider_id: id.into(),
        connection_id: "new-account".into(),
        credential_handle: staged.credential_handle,
    };
    assert!(service.consume_handle(consume.clone()).is_err());
    consume.caller_principal = "owner".into();
    let material = service.consume_handle(consume.clone()).unwrap();
    assert_eq!(material.credential_kind, CredentialKind::OauthToken);
    assert!(material.expires_at.unwrap() > OffsetDateTime::now_utc());
    assert!(service.consume_handle(consume).is_err());
    assert_eq!(
        service.stage_credential(req).await.unwrap().oauth,
        Some(OAuthProgress::Expired)
    );
}

#[tokio::test]
async fn backoff_denial_and_unconfigured_do_not_stage() {
    let router = Router::new()
        .route("/login/device/code", post(start))
        .route(
            "/login/oauth/access_token",
            post(|| async { (StatusCode::BAD_REQUEST, Json(json!({"error":"slow_down"}))) }),
        );
    let mut service = offline_service(router).await;
    let mut req = request(StageMethodKind::OauthStart, "start");
    let pending = service.stage_credential(req.clone()).await.unwrap();
    let OAuthProgress::Pending { poll_handle, .. } = pending.oauth.unwrap() else {
        panic!()
    };
    req.method_kind = StageMethodKind::OauthPoll;
    req.secret_payload = poll_handle;
    allow_poll(&service, &req.secret_payload);
    let retry = service.stage_credential(req.clone()).await.unwrap();
    assert!(matches!(
        retry.oauth,
        Some(OAuthProgress::Pending { interval: 10, .. })
    ));
    let grant = service
        .oauth
        .grants
        .lock()
        .unwrap()
        .remove(&req.secret_payload)
        .unwrap();
    let denied = service
        .finish_grant(
            service.binding("owner".into(), "github".into()),
            grant,
            "api.github.com".into(),
            serde_json::from_value(json!({"error":"access_denied"})).unwrap(),
            OffsetDateTime::now_utc(),
        )
        .unwrap();
    assert_eq!(denied.oauth, Some(OAuthProgress::Denied));
    assert!(denied.credential_handle.is_empty());
    service.oauth.clients.clear();
    let missing = service
        .stage_credential(request(StageMethodKind::OauthStart, "start"))
        .await
        .unwrap();
    assert_eq!(missing.oauth, Some(OAuthProgress::Unavailable));
}

#[tokio::test]
async fn provider_redirects_and_host_overrides_are_rejected() {
    let redirect = || async { axum::response::Redirect::temporary("https://github.com/other") };
    let router = Router::new()
        .route("/login/device/code", post(redirect))
        .route("/other", post(start));
    let service = offline_service(router).await;
    let mut req = request(StageMethodKind::OauthStart, "start");
    assert!(service.stage_credential(req.clone()).await.is_err());
    req.host = Some("github.com".into());
    assert!(matches!(
        service.stage_credential(req).await,
        Err(EdgeError::BadRequest(_))
    ));
}

#[test]
fn require_bearer_permissions_and_known_sentry_expiry() {
    let now = OffsetDateTime::now_utc();
    for (id, scope) in [
        ("github", "read:org"),
        ("github", "repo"),
        ("sentry", "org:read project:read event:write"),
    ] {
        let mut reply: TokenReply = serde_json::from_value(
            json!({"scope":scope,"access_token":"test","token_type":"bearer"}),
        )
        .unwrap();
        assert!(reply.credential(id, "host".into(), now).is_err());
    }
}

#[tokio::test]
async fn device_setup_failures_are_safe_and_never_create_grants() {
    for (status, error, expected) in [
        (
            StatusCode::BAD_REQUEST,
            "device_flow_disabled",
            "device_flow_disabled",
        ),
        (
            StatusCode::BAD_REQUEST,
            "incorrect_client_credentials",
            "invalid_client",
        ),
        (StatusCode::UNAUTHORIZED, "invalid_client", "invalid_client"),
        (
            StatusCode::OK,
            "device_flow_disabled",
            "device_flow_disabled",
        ),
        (
            StatusCode::BAD_REQUEST,
            "unknown_provider_text",
            "registration_rejected",
        ),
    ] {
        let mut service = offline_service(rejected_registration(status, error)).await;
        service.oauth.clients.clear();
        let req = request(StageMethodKind::OauthStart, "start:test-registration");
        let response = service.stage_credential(req).await.unwrap();
        assert!(response.credential_handle.is_empty());
        assert_eq!(
            serde_json::to_value(response.oauth).unwrap(),
            json!({"status":expected})
        );
        assert!(service.oauth.grants.lock().unwrap().is_empty());
    }
}

fn rejected_registration(status: StatusCode, error: &'static str) -> Router {
    Router::new().route("/login/device/code", post(move || async move {
        let body = json!({
            "error": error, "error_description": "private", "error_uri": "https://wrong.invalid",
            "user_code": "ABCD-WXYZ", "device_code": "hidden", "expires_in": 300
        });
        (status, Json(body))
    }))
}

#[tokio::test]
async fn sentry_confidential_client_refusal_during_poll_does_not_issue_a_handle() {
    let router = Router::new()
        .route("/oauth/device/code/", post(start))
        .route(
            "/oauth/token/",
            post(|| async {
                (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"error":"invalid_client"})),
                )
            }),
        );
    let service = offline_service(router).await;
    let mut req = request(StageMethodKind::OauthStart, "start");
    req.provider_id = "sentry".into();
    let pending = service.stage_credential(req.clone()).await.unwrap();
    let OAuthProgress::Pending { poll_handle, .. } = pending.oauth.unwrap() else {
        panic!()
    };
    allow_poll(&service, &poll_handle);
    req.method_kind = StageMethodKind::OauthPoll;
    req.secret_payload = poll_handle;
    let result = service.stage_credential(req).await.unwrap();
    assert_eq!(result.oauth, Some(OAuthProgress::InvalidClient));
    assert!(result.credential_handle.is_empty());
    assert!(service.oauth.grants.lock().unwrap().is_empty());
}
