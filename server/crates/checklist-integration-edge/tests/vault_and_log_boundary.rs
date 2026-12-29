//! Integration tests for Fleet vault secret resolution strictly inside the edge
//! and zero-canary verification of the §8.4 log boundary.

#[path = "support/files_tls.rs"]
mod files_tls;
mod support;

use std::collections::BTreeMap;
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use axum::{
    Router,
    extract::Path,
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::get,
};
use checklist_integration_core::{CredentialKind, HostMode, IntegrationReasonCode};
use checklist_integration_edge::{
    ConsumeHandleRequest, EdgeClientError, EdgeCredentialInput, EdgeExecuteRequest, EdgeOperation,
    EdgeOperationResult, EgressConfig, EgressHttpClient, EgressRequest, FleetVaultClient,
    IntegrationEdgeClient, RateLimitScheduler, StageCredentialRequest, StageMethodKind,
    VaultClientConfig, VaultSecretResolver, build_subscriber, validate_vault_secret_name,
};
use serde_json::Value;
use tracing_subscriber::{EnvFilter, util::SubscriberInitExt};

use files_tls::{TempDirGuard, make_loopback_tls, write_mode_file};
use support::{EdgeHarnessOpts, build_fake_registry, sample_manifest, sample_scope, spawn_edge};

const CANARY_VAULT_SECRET: &str = "ghp_CANARY_VAULT_SECRET_998877665544";
const CANARY_VAULT_NAME: &str = "CANARY_VAULT_NAME_CHECKLIST";
const CANARY_RAW_TOKEN: &str = "sntrys_CANARY_RAW_TOKEN_4433221100";
const CANARY_MACHINE_TOKEN: &str = "fleet-machine-id-canary-token-778899";

#[derive(Clone, Default)]
struct LogCapture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogCapture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl LogCapture {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

async fn spawn_mock_vault(
    ca_and_tls: (axum_server::tls_rustls::RustlsConfig, Vec<u8>),
) -> (String, Vec<u8>) {
    let (tls, ca_pem) = ca_and_tls;
    let router = Router::new().route(
        "/v1/secrets/{name}",
        get(|Path(name): Path<String>, headers: HeaderMap| async move {
            let expected = format!("Bearer {CANARY_MACHINE_TOKEN}");
            let auth_ok = headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                == Some(expected.as_str());
            if !auth_ok {
                return (StatusCode::UNAUTHORIZED, "{}").into_response();
            }
            if name == CANARY_VAULT_NAME {
                let body = format!("{{\"value\":\"{CANARY_VAULT_SECRET}\"}}");
                (StatusCode::OK, body).into_response()
            } else {
                (StatusCode::NOT_FOUND, "{}").into_response()
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum_server::from_tcp_rustls(listener, tls)
            .unwrap()
            .serve(router.into_make_service())
            .await;
    });
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    (format!("https://127.0.0.1:{}", addr.port()), ca_pem)
}

fn build_vault_client(
    tmp: &TempDirGuard,
    base_url: String,
    ca_pem: &[u8],
) -> Arc<dyn VaultSecretResolver> {
    let token_path = tmp.path.join("vault-machine.token");
    write_mode_file(&token_path, CANARY_MACHINE_TOKEN.as_bytes(), 0o600);
    let ca_path = tmp.path.join("fleet-ca.pem");
    write_mode_file(&ca_path, ca_pem, 0o644);
    let client = FleetVaultClient::from_config(&VaultClientConfig {
        base_url,
        token_file: token_path,
        fleet_ca_file: Some(ca_path),
    })
    .expect("build fleet vault client");
    Arc::new(client)
}

#[tokio::test]
async fn vault_reference_resolves_in_edge_only_and_never_leaks_to_logs_or_replies() {
    let capture = LogCapture::default();
    let writer = capture.clone();
    build_subscriber(move || writer.clone(), EnvFilter::new("info")).init();

    assert!(validate_vault_secret_name(CANARY_VAULT_NAME).is_ok());
    assert!(validate_vault_secret_name(CANARY_VAULT_SECRET).is_err());

    let tmp = TempDirGuard::new("edge-vault");
    let (vault_url, vault_ca) = spawn_mock_vault(make_loopback_tls().await).await;
    let vault = build_vault_client(&tmp, vault_url, &vault_ca);
    let registry = build_fake_registry(
        "fakegit",
        "fake.example.test",
        CANARY_VAULT_SECRET,
        b"att-bytes".to_vec(),
    );
    let edge = spawn_edge(EdgeHarnessOpts {
        registry,
        vault: Some(vault),
        app_flow_exchangers: BTreeMap::new(),
        tls: None,
    })
    .await;

    let health = edge.client.health().await.expect("edge health");
    assert_eq!(health.server_id, edge.server_id);
    assert_eq!(health.store_incarnation, edge.store_incarnation);
    verify_vault_success(&edge.client).await;
    verify_vault_missing(&edge.client).await;
    exercise_rejected_token_and_http_errors(&edge.client, &edge.base_url).await;
    exercise_ssrf_and_foreign_log().await;
    verify_captured_logs(&capture.text());
}

async fn verify_vault_success(client: &IntegrationEdgeClient) {
    let ok_reply = client
        .execute(&EdgeExecuteRequest {
            correlation_id: "corr-vault-ok".to_owned(),
            provider_id: "fakegit".to_owned(),
            scope_key: Some(sample_scope("fake.example.test").canonical_id),
            credential: EdgeCredentialInput::VaultReference {
                vault_secret_name: CANARY_VAULT_NAME.to_owned(),
                host: "fake.example.test".to_owned(),
                account_hint: None,
            },
            operation: EdgeOperation::ValidateCredential,
        })
        .await
        .expect("vault reference validates cleanly");
    assert!(matches!(
        ok_reply.result,
        EdgeOperationResult::ValidateCredential(ref a) if a.account_display == "bot@acme"
    ));
    let ok_json = serde_json::to_string(&ok_reply).unwrap();
    assert!(!ok_json.contains(CANARY_VAULT_SECRET));
    assert!(!ok_json.contains(CANARY_VAULT_NAME));
    assert!(!ok_json.contains(CANARY_MACHINE_TOKEN));
}

async fn verify_vault_missing(client: &IntegrationEdgeClient) {
    let missing_err = client
        .execute(&EdgeExecuteRequest {
            correlation_id: "corr-vault-miss".to_owned(),
            provider_id: "fakegit".to_owned(),
            scope_key: None,
            credential: EdgeCredentialInput::VaultReference {
                vault_secret_name: "MISSING_VAULT_SECRET_KEY".to_owned(),
                host: "fake.example.test".to_owned(),
                account_hint: None,
            },
            operation: EdgeOperation::ValidateCredential,
        })
        .await
        .unwrap_err();
    assert!(matches!(
        missing_err,
        EdgeClientError::EdgeRefused {
            status: 503,
            reason_code: Some(IntegrationReasonCode::VaultUnavailable),
            ..
        }
    ));
    let rendered = format!("{missing_err} {missing_err:?}");
    assert!(!rendered.contains("MISSING_VAULT_SECRET_KEY"));
    assert!(!rendered.contains(CANARY_MACHINE_TOKEN));
}

async fn exercise_rejected_token_and_http_errors(client: &IntegrationEdgeClient, base_url: &str) {
    let staged = client
        .stage_credential(&StageCredentialRequest {
            correlation_id: "corr-canary-stage".to_owned(),
            caller_principal: "owner:mac-1".to_owned(),
            provider_id: "fakegit".to_owned(),
            method_kind: StageMethodKind::Token,
            credential_kind: CredentialKind::FineGrainedPat,
            secret_payload: CANARY_RAW_TOKEN.to_owned(),
            host: None,
            account_hint: None,
            expires_at: None,
            saved_oauth_client_id: None,
            saved_oauth_ciphertext: None,
        })
        .await
        .expect("stage canary token");
    let handle = staged.credential_handle.clone();
    let consumed = client
        .consume_handle(&ConsumeHandleRequest {
            correlation_id: "corr-canary-consume".to_owned(),
            caller_principal: "owner:mac-1".to_owned(),
            provider_id: "fakegit".to_owned(),
            connection_id: "conn-canary".to_owned(),
            credential_handle: handle.clone(),
        })
        .await
        .expect("consume canary handle");

    let val_err = client
        .execute(&EdgeExecuteRequest {
            correlation_id: "corr-canary-reject".to_owned(),
            provider_id: "fakegit".to_owned(),
            scope_key: None,
            credential: EdgeCredentialInput::Ciphertext {
                connection_id: "conn-canary".to_owned(),
                credential_kind: consumed.credential_kind,
                ciphertext_b64: consumed.credential_ciphertext_b64,
                key_version: consumed.credential_key_version,
                host: consumed.host,
                account_hint: None,
                expires_at: None,
            },
            operation: EdgeOperation::ValidateCredential,
        })
        .await
        .unwrap_err();
    let err_text = format!("{val_err} {val_err:?}");
    assert!(!err_text.contains(CANARY_RAW_TOKEN));
    assert!(!err_text.contains(&handle));

    let _ = reqwest::Client::new()
        .get(format!(
            "{base_url}/internal/integration-edge/health?secret={CANARY_RAW_TOKEN}"
        ))
        .send()
        .await;
}

async fn exercise_ssrf_and_foreign_log() {
    let egress = EgressHttpClient::new(EgressConfig::default()).unwrap();
    let manifest = sample_manifest("github", "api.github.com", HostMode::Fixed);
    let rl = RateLimitScheduler::default();
    let ssrf_req = EgressRequest::get(
        format!("https://169.254.169.254/latest?token={CANARY_RAW_TOKEN}"),
        "corr-ssrf-canary",
    );
    assert!(egress.execute(&manifest, ssrf_req, &rl).await.is_err());

    tracing::info!(
        target: "reqwest::connect",
        "foreign dependency log carrying {CANARY_RAW_TOKEN}"
    );
}

fn verify_captured_logs(raw_logs: &str) {
    for canary in [
        CANARY_VAULT_SECRET,
        CANARY_VAULT_NAME,
        CANARY_RAW_TOKEN,
        CANARY_MACHINE_TOKEN,
        "169.254.169.254",
        "ih_",
        "secret=",
    ] {
        assert!(
            !raw_logs.contains(canary),
            "log boundary leaked forbidden canary `{canary}` in:\n{raw_logs}"
        );
    }
    let lines: Vec<Value> = raw_logs
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("valid JSON audit line"))
        .collect();
    assert!(lines.len() >= 5, "expected audit log lines, got: {lines:?}");
    for line in &lines {
        let target = line["target"].as_str().unwrap_or("");
        assert!(
            target.starts_with("checklist_integration_edge::"),
            "foreign target leaked: {target}"
        );
        let fields = line["fields"].as_object().expect("fields object");
        for key in fields.keys() {
            assert!(
                matches!(
                    key.as_str(),
                    "message"
                        | "route"
                        | "operation"
                        | "provider_id"
                        | "status"
                        | "duration_ms"
                        | "bytes"
                        | "reason_code"
                        | "correlation_id"
                ),
                "unexpected non-allowlisted log field `{key}`"
            );
        }
    }
}
