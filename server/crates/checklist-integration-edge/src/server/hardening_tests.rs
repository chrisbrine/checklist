//! Hardening regression tests for `CL-998` (rate-limit fail-fast, IPv6 SSRF, OAuth, sink, egress).
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv6Addr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::{
    Json, Router,
    http::{HeaderMap, HeaderValue, StatusCode},
    response::IntoResponse,
    routing::{get, post},
};
use checklist_integration_core::{
    AttachmentSink, CredentialKind, IntegrationProviderRegistry, SourceError,
};
use serde_json::json;
use time::{Duration as TimeDuration, OffsetDateTime};
use tokio::sync::Semaphore;
use uuid::Uuid;

use super::attachment::ManagedAttachmentSink;
use super::{EdgeService, EdgeServiceParts};
use crate::catalog::edge_provider_registry;
use crate::egress::test_fixtures::{StaticDns, TestCa, spawn_tls};
use crate::egress::{EgressConfig, EgressHttpClient, is_disallowed_ip};
use crate::error::EdgeError;
use crate::protocol::{
    EdgeCredentialInput, EdgeExecuteRequest, EdgeOperation, OAuthProgress, StageCredentialRequest,
    StageMethodKind,
};
use crate::{BridgeSecret, IntegrationKeyRing, RateLimitScheduler};

#[tokio::test]
async fn rate_limit_long_retry_after_fails_fast_without_sleeping() {
    let rl = RateLimitScheduler::default();
    let until = OffsetDateTime::now_utc() + TimeDuration::hours(1);
    rl.record_backoff("github", Some("acme/repo"), until);
    let started = Instant::now();
    let err = rl
        .acquire("github", Some("acme/repo"))
        .await
        .err()
        .expect("long backoff must fail fast");
    assert!(started.elapsed() < Duration::from_millis(500));
    assert!(matches!(
        err,
        EdgeError::Source(SourceError::RateLimited {
            retry_after_at: Some(_),
            ..
        })
    ));
}

#[tokio::test]
async fn rate_limit_nested_acquire_while_holding_permit_fails_fast_without_sleeping() {
    let rl = RateLimitScheduler::default();
    let started = Instant::now();
    let res = rl
        .with_permit("github", Some("acme/repo"), async {
            let soon = OffsetDateTime::now_utc() + TimeDuration::milliseconds(800);
            rl.record_backoff("github", Some("acme/repo"), soon);
            rl.acquire("github", Some("acme/repo")).await
        })
        .await
        .expect("outer permit acquired");
    assert!(started.elapsed() < Duration::from_millis(250));
    assert!(matches!(
        res,
        Err(EdgeError::Source(SourceError::RateLimited {
            retry_after_at: Some(_),
            ..
        }))
    ));
}

#[test]
fn ipv6_ssrf_blocks_ipv4_translated_and_rfc9637_doc_prefix() {
    let blocked = [
        "::ffff:0:7f00:1",
        "::ffff:0:0a00:1",
        "3fff::1",
        "3fff:0fff:ffff:ffff:ffff:ffff:ffff:ffff",
    ];
    for raw in blocked {
        let ip: IpAddr = IpAddr::V6(raw.parse::<Ipv6Addr>().expect("valid ipv6"));
        assert!(is_disallowed_ip(ip), "expected {raw} to be blocked");
    }
    for raw in ["3fff:1000::1", "2606:4700:4700::1111"] {
        let ip: IpAddr = IpAddr::V6(raw.parse::<Ipv6Addr>().expect("valid ipv6"));
        assert!(!is_disallowed_ip(ip), "expected {raw} to be allowed");
    }
}

#[tokio::test]
async fn managed_attachment_sink_bounds_buffer_capacity_and_budget() {
    let budget = Arc::new(Semaphore::new(4));
    let cap = 3 * 1024 * 1024u64;
    let mut sink = ManagedAttachmentSink::new("blob.bin", cap, true, Some(Arc::clone(&budget)));
    let chunk = vec![0x42u8; 32 * 1024];
    for _ in 0..80 {
        sink.write_chunk(&chunk).await.expect("write 32 KiB chunk");
        assert!(sink.buffer_capacity() <= cap as usize);
    }
    sink.finish().await.expect("finish");
    assert_eq!(budget.available_permits(), 1);
    drop(sink);
    assert_eq!(budget.available_permits(), 4);
}

#[tokio::test]
async fn oauth_device_poll_preserves_grant_on_transient_503_and_429() {
    let poll_calls = Arc::new(AtomicUsize::new(0));
    let pc = Arc::clone(&poll_calls);
    let router = Router::new()
        .route(
            "/login/device/code",
            post(|| async {
                Json(json!({
                    "user_code": "ABCD-EFGH",
                    "device_code": "dev-code-1",
                    "expires_in": 600,
                    "interval": 1
                }))
            }),
        )
        .route(
            "/login/oauth/access_token",
            post(move || oauth_poll_response(pc.fetch_add(1, Ordering::SeqCst))),
        );
    let svc = build_edge_with_hosts(&["github.com"], router, false).await;
    let start_req = stage_req(StageMethodKind::OauthStart, "start:demo-client-1");
    let started = svc.stage_credential(start_req).await.expect("oauth start");
    let OAuthProgress::Pending { poll_handle, .. } = started.oauth.expect("pending") else {
        panic!("expected pending");
    };
    let poll_req = stage_req(StageMethodKind::OauthPoll, &poll_handle);
    for _ in 0..2 {
        tokio::time::sleep(Duration::from_millis(1050)).await;
        assert!(matches!(
            svc.stage_credential(poll_req.clone()).await,
            Err(EdgeError::AppFlowFailed(_))
        ));
    }
    tokio::time::sleep(Duration::from_millis(1050)).await;
    let done = svc.stage_credential(poll_req).await.expect("poll succeeds");
    assert!(done.credential_handle.starts_with("ih_"));
    assert_eq!(poll_calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn edge_egress_executor_routes_adapters_and_fails_fast_on_long_retry_after() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = Arc::clone(&hits);
    let router = Router::new().route(
        "/user",
        get(move || {
            h.fetch_add(1, Ordering::SeqCst);
            rate_limited_user_response()
        }),
    );
    let svc = build_edge_with_hosts(&["api.github.com"], router, true).await;
    let req = github_validate_req(&svc);
    let err1 = svc.execute(req.clone()).await.unwrap_err();
    assert!(matches!(
        err1,
        EdgeError::Source(SourceError::RateLimited {
            retry_after_at: Some(_),
            ..
        })
    ));
    let before = Instant::now();
    let err2 = svc.execute(req).await.unwrap_err();
    assert!(before.elapsed() < Duration::from_millis(500));
    assert!(matches!(
        err2,
        EdgeError::Source(SourceError::RateLimited {
            retry_after_at: Some(_),
            ..
        })
    ));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

fn github_validate_req(svc: &EdgeService) -> EdgeExecuteRequest {
    let ct = svc
        .key_ring
        .encrypt(
            &crate::CredentialAad {
                server_id: svc.server_id,
                store_incarnation: svc.store_incarnation,
                connection_id: "conn-1",
                provider_id: "github",
            },
            b"demo-pat-token",
        )
        .expect("encrypt");
    EdgeExecuteRequest {
        correlation_id: "corr-rl-1".into(),
        provider_id: "github".into(),
        scope_key: None,
        credential: EdgeCredentialInput::Ciphertext {
            connection_id: "conn-1".into(),
            credential_kind: CredentialKind::FineGrainedPat,
            ciphertext_b64: crate::encode_ciphertext_b64(&ct.ciphertext),
            key_version: ct.key_version,
            host: "api.github.com".into(),
            account_hint: None,
            expires_at: None,
        },
        operation: EdgeOperation::ValidateCredential,
    }
}

async fn oauth_poll_response(n: usize) -> axum::response::Response {
    if n == 0 {
        return (StatusCode::SERVICE_UNAVAILABLE, "retry").into_response();
    }
    if n == 1 {
        return (StatusCode::TOO_MANY_REQUESTS, "slow").into_response();
    }
    Json(json!({
        "token_type": "Bearer",
        "scope": "repo read:org",
        "access_token": "oauth-demo-token",
        "expires_in": 3600
    }))
    .into_response()
}

async fn rate_limited_user_response() -> axum::response::Response {
    let mut hdrs = HeaderMap::new();
    hdrs.insert("retry-after", HeaderValue::from_static("3600"));
    (StatusCode::TOO_MANY_REQUESTS, hdrs, r#"{"message":"rl"}"#).into_response()
}

fn stage_req(method_kind: StageMethodKind, payload: &str) -> StageCredentialRequest {
    StageCredentialRequest {
        correlation_id: "corr-oauth".into(),
        caller_principal: "owner:test".into(),
        provider_id: "github".into(),
        method_kind,
        credential_kind: CredentialKind::OauthToken,
        secret_payload: payload.into(),
        host: None,
        account_hint: None,
        expires_at: None,
    }
}

pub(super) async fn build_edge_with_hosts(
    hosts: &[&str],
    router: Router,
    operational: bool,
) -> EdgeService {
    let ca = TestCa::new("Hardening Test CA");
    let addr = spawn_tls(router, ca.server_tls_sans(hosts).await).await;
    let ip: IpAddr = "140.82.121.6".parse().unwrap();
    let dns = HashMap::from_iter(hosts.iter().map(|h| ((*h).to_owned(), vec![ip])));
    let remap = HashMap::from_iter(hosts.iter().map(|h| ((*h).to_owned(), addr)));
    let egress = EgressHttpClient::new_with_test_dial_remap(
        EgressConfig {
            public_ca_pem: Some(ca.ca_pem),
            dns_lookup: Some(Arc::new(StaticDns(dns))),
            ..Default::default()
        },
        Arc::new(remap),
    )
    .expect("build egress");
    let reg = if operational {
        edge_provider_registry(&egress, None).expect("edge registry")
    } else {
        IntegrationProviderRegistry::builder()
            .register_manifest(checklist_integration_github::github_manifest())
            .unwrap()
            .register_manifest(checklist_integration_sentry::sentry_manifest())
            .unwrap()
            .build()
    };
    let registry = Arc::new(reg);
    EdgeService::new(EdgeServiceParts {
        server_id: Uuid::new_v4(),
        store_incarnation: Uuid::new_v4(),
        key_ring: IntegrationKeyRing::from_single_key(1, [0x44; 32]).unwrap(),
        bridge_secret: BridgeSecret::from_bytes(vec![0x55; 32]).unwrap(),
        rate_limiter: Arc::new(RateLimitScheduler::from_registry(&registry)),
        registry,
        egress: Arc::new(egress),
        vault: None,
        app_flow_exchangers: BTreeMap::new(),
        internal_ca_pem: None,
    })
    .expect("edge service")
}
