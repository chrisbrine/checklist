//! Regression tests for nested semaphore deadlock (f-1), app-flow URL/install_url
//! validation and secret scrubbing (f-2), and post-acquire backoff recheck (a-2).

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::{
    Router,
    extract::Path,
    routing::{get, post},
};
use checklist_integration_core::{
    CredentialKind, ExternalAttachmentRef, ExternalScope, ExternalVisibility, FakeIssueSource,
    FakeSourceConfig, IntegrationProviderManifest, IntegrationProviderRegistry,
};
use time::OffsetDateTime;
use uuid::Uuid;

use super::{
    AppFlowExchangeContext, AppFlowExchanger, EdgeService, EdgeServiceParts, JsonAppFlowExchanger,
};
use crate::auth::BridgeSecret;
use crate::credentials::{CredentialAad, IntegrationKeyRing};
use crate::egress::test_fixtures::{TestCa, build_remapped_client, github_manifest, spawn_tls};
use crate::error::EdgeError;
use crate::protocol::{
    EdgeCredentialInput, EdgeExecuteRequest, EdgeOperation, EdgeOperationResult,
    ManagedAttachmentTarget, encode_ciphertext_b64,
};
use crate::rate_limit::RateLimitScheduler;

fn make_github_service(
    max_concurrent: u32,
    ca_pem: &[u8],
    addr: SocketAddr,
) -> (EdgeService, EdgeCredentialInput) {
    let mut manifest = github_manifest();
    manifest.rate_limit_hints.max_concurrent_requests = max_concurrent;
    manifest.capabilities.conditional_etag = true;
    let source = Arc::new(FakeIssueSource::new(manifest, FakeSourceConfig::default()));
    let registry = Arc::new(
        IntegrationProviderRegistry::builder()
            .register_source(source)
            .expect("register fake github")
            .build(),
    );
    let server_id = Uuid::new_v4();
    let store_incarnation = Uuid::new_v4();
    let key_ring = IntegrationKeyRing::from_single_key(1, [0x33u8; 32]).expect("key ring");
    let aad = CredentialAad {
        server_id,
        store_incarnation,
        connection_id: "conn-stream",
        provider_id: "github",
    };
    let enc = key_ring.encrypt(&aad, b"ghp_stream_secret").expect("seal");
    let cred = EdgeCredentialInput::Ciphertext {
        connection_id: "conn-stream".to_owned(),
        credential_kind: CredentialKind::FineGrainedPat,
        ciphertext_b64: encode_ciphertext_b64(&enc.ciphertext),
        key_version: enc.key_version,
        host: "api.github.com".to_owned(),
        account_hint: None,
        expires_at: None,
    };
    let rate_limiter = Arc::new(RateLimitScheduler::from_registry(&registry));
    let egress = Arc::new(build_remapped_client(ca_pem, addr, addr));
    let service = EdgeService::new(EdgeServiceParts {
        server_id,
        store_incarnation,
        key_ring,
        bridge_secret: BridgeSecret::from_bytes(vec![0x77u8; 32]).expect("bridge secret"),
        registry,
        egress,
        rate_limiter,
        vault: None,
        app_flow_exchangers: BTreeMap::new(),
        internal_ca_pem: None,
    })
    .expect("edge service");
    (service, cred)
}

fn egress_attachment_req(cred: &EdgeCredentialInput, port: u16, id: &str) -> EdgeExecuteRequest {
    EdgeExecuteRequest {
        correlation_id: format!("corr-att-{id}"),
        provider_id: "github".to_owned(),
        scope_key: Some("acme/repo".to_owned()),
        credential: cred.clone(),
        operation: EdgeOperation::DownloadAttachment {
            scope: ExternalScope {
                canonical_id: "acme/repo".to_owned(),
                display_name: "acme/repo".to_owned(),
                visibility: ExternalVisibility::Private,
                host: "api.github.com".to_owned(),
                metadata: BTreeMap::new(),
            },
            attachment: ExternalAttachmentRef {
                external_attachment_id: Some(id.to_owned()),
                filename: "clip.bin".to_owned(),
                media_type: Some("application/octet-stream".to_owned()),
                declared_bytes: Some(11),
                download_url: format!("https://objects.githubusercontent.com:{port}/file"),
                requires_provider_auth: false,
                skip_reason: None,
            },
            max_bytes: 1024,
            destination: ManagedAttachmentTarget::BoundedDigestOnly,
            use_egress_stream: true,
        },
    }
}

#[tokio::test]
async fn download_attachment_egress_stream_does_not_deadlock_with_limit_one() {
    let ca = TestCa::new("Public Test CA");
    let router = Router::new().route("/file", get(|| async { "hello-world" }));
    let addr = spawn_tls(router, ca.server_tls("objects.githubusercontent.com").await).await;
    let (service, cred) = make_github_service(1, &ca.ca_pem, addr);

    let reply = tokio::time::timeout(
        Duration::from_secs(5),
        service.execute(egress_attachment_req(&cred, addr.port(), "one")),
    )
    .await
    .expect("must not deadlock when max_concurrent_requests == 1")
    .expect("egress attachment succeeds");
    assert!(matches!(
        reply.result,
        EdgeOperationResult::DownloadAttachment(d) if d.bytes_written == 11
    ));
}

#[tokio::test]
async fn download_attachment_egress_stream_concurrent_limit_two_avoids_abba_deadlock() {
    let ca = TestCa::new("Public Test CA");
    let router = Router::new().route(
        "/file",
        get(|| async {
            tokio::time::sleep(Duration::from_millis(40)).await;
            "hello-world"
        }),
    );
    let addr = spawn_tls(router, ca.server_tls("objects.githubusercontent.com").await).await;
    let (service, cred) = make_github_service(2, &ca.ca_pem, addr);
    let svc = Arc::new(service);

    let fut = async {
        tokio::join!(
            svc.execute(egress_attachment_req(&cred, addr.port(), "c1")),
            svc.execute(egress_attachment_req(&cred, addr.port(), "c2")),
        )
    };
    let (r1, r2) = tokio::time::timeout(Duration::from_secs(5), fut)
        .await
        .expect("2 concurrent egress attachment calls must not ABBA-deadlock");
    assert!(matches!(
        r1.expect("c1 ok").result,
        EdgeOperationResult::DownloadAttachment(d) if d.bytes_written == 11
    ));
    assert!(matches!(
        r2.expect("c2 ok").result,
        EdgeOperationResult::DownloadAttachment(d) if d.bytes_written == 11
    ));
}

async fn spawn_app_flow_server(ca: &TestCa) -> (SocketAddr, Arc<AtomicUsize>) {
    let evil_hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&evil_hits);
    let router = Router::new()
        .route(
            "/app-manifests/{code}/conversions",
            post(
                |Path(code): Path<String>, headers: axum::http::HeaderMap| async move {
                    if code == "bad-install-code" {
                        r#"{"id":1,"pem":"secret-pem-bad","client_secret":"cs_bad","webhook_secret":"wh_bad","slug":"bot","html_url":"https://evil.example.net/install"}"#
                    } else if code == "missing-id-code" {
                        r#"{"pem":"raw-pem-no-id","slug":"bot","html_url":"https://github.com/apps/bot"}"#
                    } else if code == "gh-app-code" {
                        let ok = headers.contains_key(axum::http::header::USER_AGENT)
                            && headers.contains_key(axum::http::header::ACCEPT)
                            && headers.contains_key("x-github-api-version");
                        assert!(ok, "GitHub app-flow request must send required headers");
                        r#"{"id":98765,"slug":"checklist-bot","name":"Checklist","pem":"-----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY-----","client_secret":"cs_123","webhook_secret":"wh_456","html_url":"https://github.com/apps/checklist-bot"}"#
                    } else {
                        r#"{"secret":"secret-tok-ok","slug":"checklist-bot","html_url":"https://api.github.com/apps/checklist/install"}"#
                    }
                },
            ),
        )
        .route(
            "/repos/org/repo/issues",
            post(move || {
                let hits = Arc::clone(&hits_clone);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    r#"{"pem":"hijacked"}"#
                }
            }),
        );
    let addr = spawn_tls(router, ca.server_tls("api.github.com").await).await;
    (addr, evil_hits)
}

async fn run_app_flow(
    exchanger: &JsonAppFlowExchanger,
    manifest: &IntegrationProviderManifest,
    egress: &crate::egress::EgressHttpClient,
    rl: &RateLimitScheduler,
    code: &str,
) -> Result<super::AppFlowExchangeResult, EdgeError> {
    let ctx = AppFlowExchangeContext {
        manifest,
        code,
        configured_host: None,
        correlation_id: "corr-af",
        egress,
        rate_limiter: rl,
    };
    exchanger.exchange(&ctx).await
}

#[tokio::test]
async fn json_app_flow_exchanger_blocks_code_traversal_and_unallowlisted_install_url() {
    let ca = TestCa::new("Public Test CA");
    let (addr, evil_hits) = spawn_app_flow_server(&ca).await;
    let egress = build_remapped_client(&ca.ca_pem, addr, addr);
    let manifest: IntegrationProviderManifest = github_manifest();
    let rl = RateLimitScheduler::default();
    let exchanger = JsonAppFlowExchanger::new(
        format!(
            "https://api.github.com:{}/app-manifests/{{code}}/conversions",
            addr.port()
        ),
        CredentialKind::GithubAppInstallation,
        "api.github.com",
    );

    for bad_code in [
        "../../repos/org/repo/issues#",
        "abc/def",
        "abc?x=1",
        "..",
        ".",
        "abc%2fdef",
        "",
    ] {
        let res = run_app_flow(&exchanger, &manifest, &egress, &rl, bad_code).await;
        assert!(matches!(res, Err(EdgeError::BadRequest(_))));
    }
    assert_eq!(evil_hits.load(Ordering::SeqCst), 0);

    let bad_url = run_app_flow(&exchanger, &manifest, &egress, &rl, "bad-install-code").await;
    assert!(matches!(bad_url, Err(EdgeError::AppFlowFailed(_))));

    let real_gh = checklist_integration_github::github_manifest();
    let missing_id = run_app_flow(&exchanger, &real_gh, &egress, &rl, "missing-id-code").await;
    assert!(matches!(missing_id, Err(EdgeError::AppFlowFailed(_))));

    let app = run_app_flow(&exchanger, &real_gh, &egress, &rl, "gh-app-code")
        .await
        .expect("real GitHub App manifest conversion succeeds");
    assert!(!app.secret.expose().contains("cs_123"));
    assert!(!app.secret.expose().contains("wh_456"));
    let cred: checklist_integration_github::GitHubAppCredential =
        serde_json::from_str(app.secret.expose()).expect("valid GitHubAppCredential JSON");
    assert_eq!(cred.app_id, 98765);
    assert_eq!(cred.app_slug.as_deref(), Some("checklist-bot"));
    assert!(cred.private_key_pem.contains("BEGIN RSA PRIVATE KEY"));
    assert_eq!(
        app.install_url.as_deref(),
        Some("https://github.com/apps/checklist-bot/installations/new")
    );

    let generic = JsonAppFlowExchanger::new(
        format!(
            "https://api.github.com:{}/app-manifests/{{code}}/conversions",
            addr.port()
        ),
        CredentialKind::FineGrainedPat,
        "api.github.com",
    );
    let ok = run_app_flow(&generic, &manifest, &egress, &rl, "valid_code-123.abc")
        .await
        .expect("generic token app flow");
    assert_eq!(ok.secret.expose(), "secret-tok-ok");
}

#[tokio::test]
async fn rate_limiter_rechecks_backoff_after_waking_from_semaphore() {
    let mut manifest = github_manifest();
    manifest.rate_limit_hints.max_concurrent_requests = 1;
    manifest.capabilities.conditional_etag = true;
    let source = Arc::new(FakeIssueSource::new(manifest, FakeSourceConfig::default()));
    let registry = IntegrationProviderRegistry::builder()
        .register_source(source)
        .expect("reg")
        .build();
    let sched = Arc::new(RateLimitScheduler::from_registry(&registry));
    let holder = sched.acquire("github", None).await.expect("first permit");
    let sched2 = Arc::clone(&sched);
    let started = Instant::now();
    let waiter = tokio::spawn(async move {
        let _p = sched2.acquire("github", None).await.expect("second permit");
        started.elapsed()
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    sched.record_backoff(
        "github",
        None,
        OffsetDateTime::now_utc() + time::Duration::milliseconds(400),
    );
    drop(holder);
    let waited = waiter.await.expect("join waiter");
    assert!(
        waited >= Duration::from_millis(350),
        "waiter should observe backoff recorded before permit release (waited {waited:?})"
    );
}

fn build_webhook_edge_service() -> EdgeService {
    let mut gh = github_manifest();
    gh.capabilities.conditional_etag = true;
    gh.capabilities.webhook_nudge = false;
    let mut gt = github_manifest();
    gt.id = "gitea".into();
    gt.capabilities.conditional_etag = true;
    gt.capabilities.webhook_nudge = true;
    let reg = IntegrationProviderRegistry::builder()
        .register_source(Arc::new(FakeIssueSource::new(
            gh,
            FakeSourceConfig::default(),
        )))
        .unwrap()
        .register_source(Arc::new(FakeIssueSource::new(
            gt,
            FakeSourceConfig::default(),
        )))
        .unwrap()
        .build();
    EdgeService::new(super::EdgeServiceParts {
        server_id: Uuid::new_v4(),
        store_incarnation: Uuid::new_v4(),
        key_ring: IntegrationKeyRing::from_single_key(1, [42u8; 32]).unwrap(),
        bridge_secret: BridgeSecret::from_bytes(vec![9u8; 32]).unwrap(),
        registry: Arc::new(reg),
        egress: Arc::new(
            crate::egress::EgressHttpClient::new(crate::egress::EgressConfig::default()).unwrap(),
        ),
        rate_limiter: Arc::new(RateLimitScheduler::default()),
        vault: None,
        app_flow_exchangers: BTreeMap::new(),
        internal_ca_pem: None,
    })
    .unwrap()
}

#[test]
fn webhook_secret_provision_and_verify_enforces_capability_aad_and_redaction() {
    use crate::protocol::{
        ProvisionWebhookSecretRequest, VerifyWebhookNudgeRequest, encode_ciphertext_b64,
    };
    use checklist_integration_core::{IntegrationRefusalCode, SourceError, WebhookHeaders};

    let svc = build_webhook_edge_service();
    let unsup = svc.provision_webhook_secret(ProvisionWebhookSecretRequest {
        correlation_id: "c1".into(),
        provider_id: "github".into(),
        link_id: "link-1".into(),
    });
    assert_eq!(
        unsup.unwrap_err(),
        EdgeError::Refusal(IntegrationRefusalCode::IntegrationActionUnsupported)
    );

    let prov = svc
        .provision_webhook_secret(ProvisionWebhookSecretRequest {
            correlation_id: "c2".into(),
            provider_id: "gitea".into(),
            link_id: "link-gt-1".into(),
        })
        .unwrap();
    assert!(prov.webhook_secret.starts_with("whsec_"));
    assert!(!format!("{prov:?}").contains(&prov.webhook_secret));

    let body = encode_ciphertext_b64(br#"{"action":"opened"}"#);
    let mut headers = WebhookHeaders::default();
    headers.insert("x-webhook-signature", prov.webhook_secret.clone());
    headers.insert("x-webhook-event", "issues");
    let verify = |cid: &str, link_id: &str, hdrs: WebhookHeaders| {
        svc.verify_webhook_nudge(VerifyWebhookNudgeRequest {
            correlation_id: cid.into(),
            provider_id: "gitea".into(),
            link_id: link_id.into(),
            webhook_secret_ciphertext_b64: prov.webhook_secret_ciphertext_b64.clone(),
            headers: hdrs,
            raw_body_b64: body.clone(),
        })
    };
    assert!(verify("c3", "link-gt-1", headers.clone()).unwrap().verified);
    assert!(matches!(
        verify("c4", "link-other", headers),
        Err(EdgeError::Source(SourceError::WebhookSignatureInvalid))
    ));
    let mut bad_headers = WebhookHeaders::default();
    bad_headers.insert("x-webhook-signature", "whsec_wrong");
    assert!(matches!(
        verify("c5", "link-gt-1", bad_headers),
        Err(EdgeError::Source(SourceError::WebhookSignatureInvalid))
    ));
}
