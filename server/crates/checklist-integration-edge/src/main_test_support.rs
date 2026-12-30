//! Shared temp-dir, TLS CA, config, and mock Gitea helpers for `main_tests`.

use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::{Router, response::IntoResponse, routing::get};
use axum_server::tls_rustls::RustlsConfig;
use checklist_integration_core::CredentialKind;
use checklist_integration_edge as edge;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use uuid::Uuid;

pub(crate) struct TempDir(pub(crate) PathBuf);
impl TempDir {
    pub(crate) fn new(prefix: &str) -> Self {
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

pub(crate) struct TestCa {
    issuer: CertifiedIssuer<'static, KeyPair>,
    pub(crate) ca_pem: Vec<u8>,
}

impl TestCa {
    pub(crate) fn new(cn: &str) -> Self {
        let mut p = CertificateParams::default();
        p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        p.distinguished_name.push(rcgen::DnType::CommonName, cn);
        let issuer = CertifiedIssuer::self_signed(p, KeyPair::generate().unwrap()).expect("ca");
        let ca_pem = issuer.pem().into_bytes();
        Self { issuer, ca_pem }
    }

    pub(crate) async fn server_tls(&self, dns: &[&str]) -> RustlsConfig {
        let key = KeyPair::generate().expect("leaf key");
        let names = dns.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let cert = CertificateParams::new(names)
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

pub(crate) fn make_cfg(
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
        operator_listen: None,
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

pub(crate) fn stage_req(
    pid: &str,
    mk: edge::StageMethodKind,
    ck: CredentialKind,
    host: Option<&str>,
    secret: &str,
) -> edge::StageCredentialRequest {
    edge::StageCredentialRequest {
        correlation_id: format!("corr-{pid}"),
        caller_principal: "owner:test".to_owned(),
        provider_id: pid.to_owned(),
        method_kind: mk,
        credential_kind: ck,
        secret_payload: secret.to_owned(),
        host: host.map(str::to_owned),
        account_hint: None,
        expires_at: None,
        saved_oauth_client_id: None,
        saved_oauth_ciphertext: None,
    }
}

fn mock_gitea_user(headers: &HeaderMap, tok: &str) -> axum::response::Response {
    let got = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    if got != Some(&format!("token {tok}")) {
        return (StatusCode::UNAUTHORIZED, HeaderMap::new(), "{}").into_response();
    }
    let mut h = HeaderMap::new();
    h.insert(
        "x-oauth-scopes",
        HeaderValue::from_static("read:repository, write:issue"),
    );
    let body = r#"{"id":7,"login":"checklist-bot","full_name":"Bot","email":"b@fleet.test"}"#;
    (StatusCode::OK, h, body).into_response()
}

pub(crate) async fn spawn_mock_gitea(
    tls: RustlsConfig,
    tok: &'static str,
) -> (SocketAddr, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let h_ref = Arc::clone(&hits);
    let user_fn = move |hdrs: HeaderMap| {
        h_ref.fetch_add(1, Ordering::SeqCst);
        async move { mock_gitea_user(&hdrs, tok) }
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
    (addr, hits)
}

pub(crate) async fn validate_gitea(
    svc: &edge::EdgeService,
    cid: &str,
    host: &str,
    tok: &str,
) -> Result<edge::EdgeExecuteResponse, edge::EdgeError> {
    let req = stage_req(
        "gitea",
        edge::StageMethodKind::Token,
        CredentialKind::BotToken,
        Some(host),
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
