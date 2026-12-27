//! Unit tests for `checklist-integration-edge`'s `build_edge_service`.

use std::net::{SocketAddr, TcpListener};
use std::{path::Path, path::PathBuf, time::Duration};

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::{Router, response::IntoResponse, routing::get};
use axum_server::tls_rustls::RustlsConfig;
use checklist_integration_core::{CredentialKind, IntegrationRefusalCode};
use checklist_integration_edge as edge;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use uuid::Uuid;

use super::build_edge_service;

struct TempDir(PathBuf);
impl TempDir {
    fn new(prefix: &str) -> Self {
        let p = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&p).expect("mkdir");
        Self(p)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct TestCa {
    issuer: CertifiedIssuer<'static, KeyPair>,
    ca_pem: Vec<u8>,
}

impl TestCa {
    fn new(cn: &str) -> Self {
        let mut p = CertificateParams::default();
        p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        p.distinguished_name.push(rcgen::DnType::CommonName, cn);
        let issuer = CertifiedIssuer::self_signed(p, KeyPair::generate().unwrap()).expect("ca");
        let ca_pem = issuer.pem().into_bytes();
        Self { issuer, ca_pem }
    }

    async fn server_tls(&self, dns: &str) -> RustlsConfig {
        let key = KeyPair::generate().expect("leaf key");
        let cert = CertificateParams::new(vec![dns.to_owned()])
            .unwrap()
            .signed_by(&key, &self.issuer)
            .expect("sign");
        RustlsConfig::from_pem(cert.pem().into_bytes(), key.serialize_pem().into_bytes())
            .await
            .expect("rustls")
    }
}

fn write_mode(path: &Path, bytes: &[u8], mode: u32) {
    std::fs::write(path, bytes).expect("write");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    }
}

fn make_cfg(
    dir: &Path,
    pub_ca: Option<&[u8]>,
    fleet_ca: Option<&[u8]>,
    pinned_gitea: Option<edge::PinnedGiteaTarget>,
) -> edge::EdgeConfig {
    let write_ca = |name, pem| {
        let p = dir.join(name);
        write_mode(&p, pem, 0o644);
        p
    };
    let (key, bridge) = (dir.join("integration.key"), dir.join("bridge.secret"));
    write_mode(&key, &[0x42u8; 32], 0o600);
    write_mode(&bridge, &[0x55u8; 32], 0o600);
    edge::EdgeConfig {
        listen: SocketAddr::from(([127, 0, 0, 1], 0)),
        server_id: Uuid::new_v4(),
        store_incarnation: Uuid::new_v4(),
        integration_key_file: key,
        bridge_secret_file: bridge,
        tls: None,
        public_ca_bundle_file: pub_ca.map(|p| write_ca("public-ca.pem", p)),
        fleet_ca_file: fleet_ca.map(|p| write_ca("fleet-ca.pem", p)),
        vault: None,
        pinned_gitea,
    }
}

fn stage_req(
    pid: &str,
    method_kind: edge::StageMethodKind,
    credential_kind: CredentialKind,
    host: Option<&str>,
    secret: &str,
) -> edge::StageCredentialRequest {
    edge::StageCredentialRequest {
        correlation_id: format!("corr-{pid}"),
        caller_principal: "owner:test".to_owned(),
        provider_id: pid.to_owned(),
        method_kind,
        credential_kind,
        secret_payload: secret.to_owned(),
        host: host.map(str::to_owned),
        account_hint: None,
        expires_at: None,
    }
}

async fn spawn_mock_gitea_tls(tls: RustlsConfig, expected_tok: &'static str) -> SocketAddr {
    let user_fn = move |headers: HeaderMap| async move {
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        if auth != Some(&format!("token {expected_tok}")) {
            return (StatusCode::UNAUTHORIZED, HeaderMap::new(), "{}").into_response();
        }
        let mut h = HeaderMap::new();
        h.insert(
            "x-oauth-scopes",
            HeaderValue::from_static("read:repository, write:issue"),
        );
        let body = r#"{"id":7,"login":"checklist-bot","full_name":"Bot","email":"b@fleet.test"}"#;
        (StatusCode::OK, h, body).into_response()
    };
    let app = Router::new().route("/api/v1/user", get(user_fn)).route(
        "/api/v1/user/repos",
        get(|| async { (StatusCode::OK, "[]") }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum_server::from_tcp_rustls(listener, tls)
            .expect("tls")
            .serve(app.into_make_service())
            .await;
    });
    tokio::time::sleep(Duration::from_millis(25)).await;
    addr
}

async fn validate_gitea(
    svc: &edge::EdgeService,
    cid: &str,
    tok: &str,
) -> Result<edge::EdgeExecuteResponse, edge::EdgeError> {
    let req = stage_req(
        "gitea",
        edge::StageMethodKind::Token,
        CredentialKind::BotToken,
        Some("gitea.fleet.test"),
        tok,
    );
    let staged = svc.stage_credential(req).await?;
    let c = svc.consume_handle(edge::ConsumeHandleRequest {
        correlation_id: format!("consume-{cid}"),
        caller_principal: "owner:test".to_owned(),
        provider_id: "gitea".to_owned(),
        connection_id: cid.to_owned(),
        credential_handle: staged.credential_handle,
    })?;
    svc.execute(edge::EdgeExecuteRequest {
        correlation_id: format!("validate-{cid}"),
        provider_id: "gitea".to_owned(),
        scope_key: None,
        credential: edge::EdgeCredentialInput::Ciphertext {
            connection_id: cid.to_owned(),
            credential_kind: c.credential_kind,
            ciphertext_b64: c.credential_ciphertext_b64,
            key_version: c.credential_key_version,
            host: c.host,
            account_hint: c.account_hint,
            expires_at: c.expires_at,
        },
        operation: edge::EdgeOperation::ValidateCredential,
    })
    .await
}

#[tokio::test]
async fn build_edge_service_registers_all_providers_and_stages_tokens() {
    let dir = TempDir::new("cl937-reg");
    let (pub_ca, fleet_ca) = (TestCa::new("Pub CA"), TestCa::new("Fleet CA"));
    let cfg = make_cfg(&dir.0, Some(&pub_ca.ca_pem), Some(&fleet_ca.ca_pem), None);
    let svc = build_edge_service(&cfg).expect("build_edge_service");
    assert!(svc.health().ready);
    assert_eq!(
        svc.health().registered_providers,
        vec!["gitea", "github", "sentry"]
    );
    for (pid, kind, host, tok) in [
        (
            "gitea",
            CredentialKind::BotToken,
            Some("git.nalgrove.home.arpa"),
            "gt_tok",
        ),
        (
            "github",
            CredentialKind::FineGrainedPat,
            None,
            "github_pat_tok",
        ),
        (
            "sentry",
            CredentialKind::InternalIntegrationToken,
            None,
            "sntrys_tok",
        ),
    ] {
        let req = stage_req(pid, edge::StageMethodKind::Token, kind, host, tok);
        assert!(
            svc.stage_credential(req)
                .await
                .expect("stage")
                .credential_handle
                .starts_with("ih_")
        );
    }
    let bad = stage_req(
        "linear",
        edge::StageMethodKind::Token,
        CredentialKind::BotToken,
        Some("api.linear.app"),
        "t",
    );
    assert_eq!(
        svc.stage_credential(bad).await.expect_err("unknown"),
        edge::EdgeError::Refusal(IntegrationRefusalCode::IntegrationProviderUnknown)
    );
}

#[tokio::test]
async fn build_edge_service_registers_github_app_flow_exchanger() {
    let dir = TempDir::new("cl937-appflow");
    let svc = build_edge_service(&make_cfg(&dir.0, None, None, None)).expect("build");
    let gh = stage_req(
        "github",
        edge::StageMethodKind::AppFlowCode,
        CredentialKind::GithubAppInstallation,
        None,
        "../bad",
    );
    assert!(matches!(
        svc.stage_credential(gh).await,
        Err(edge::EdgeError::BadRequest(_))
    ));
    let gt = stage_req(
        "gitea",
        edge::StageMethodKind::AppFlowCode,
        CredentialKind::BotToken,
        Some("git.nalgrove.home.arpa"),
        "ok",
    );
    assert_eq!(
        svc.stage_credential(gt).await.unwrap_err(),
        edge::EdgeError::AppFlowUnsupported
    );
}

#[tokio::test]
async fn build_edge_service_gitea_validates_credential_over_fleet_ca_and_pinned_target() {
    let dir = TempDir::new("cl937-gitea-tls");
    let fleet_ca = TestCa::new("Fleet Gitea CA");
    let addr = spawn_mock_gitea_tls(fleet_ca.server_tls("gitea.fleet.test").await, "gt_live").await;
    let pin = edge::PinnedGiteaTarget {
        host: "gitea.fleet.test".to_owned(),
        ip: addr.ip(),
        port: addr.port(),
    };
    let svc = build_edge_service(&make_cfg(
        &dir.0,
        None,
        Some(&fleet_ca.ca_pem),
        Some(pin.clone()),
    ))
    .expect("build");
    let exec = validate_gitea(&svc, "conn-1", "gt_live")
        .await
        .expect("validate");
    match exec.result {
        edge::EdgeOperationResult::ValidateCredential(acct) => {
            assert_eq!(acct.account_display, "@checklist-bot");
            assert_eq!(acct.host, "gitea.fleet.test");
            assert!(acct.granted_scopes.iter().any(|s| s == "read:repository"));
        }
        other => panic!("unexpected result: {other:?}"),
    }
    let bad_dir = TempDir::new("cl937-gitea-bad-ca");
    let wrong_ca = TestCa::new("Other CA");
    let bad_svc = build_edge_service(&make_cfg(
        &bad_dir.0,
        None,
        Some(&wrong_ca.ca_pem),
        Some(pin),
    ))
    .expect("build");
    assert!(matches!(
        validate_gitea(&bad_svc, "conn-2", "gt_live").await,
        Err(edge::EdgeError::Source(_))
    ));
}

#[test]
fn build_edge_service_rejects_invalid_ca_pem_bundle() {
    let dir = TempDir::new("cl937-bad-pem");
    assert!(build_edge_service(&make_cfg(&dir.0, Some(b"not a pem"), None, None)).is_err());
}
