//! Mock signed-bridge edge and in-memory CAS rotation store for OAuth refresh integration tests.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{
    Json, Router,
    body::Body,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use checklist_domain::identity::Digest;
use checklist_integration_core::{CredentialKind, IntegrationReasonCode, ValidatedAccount};
use checklist_integration_edge::{
    ATTACHMENT_MEDIA_TYPE_HEADER, ATTACHMENT_SHA256_HEADER, BridgeSecret, CredentialRotationStore,
    EdgeClientConfig, EdgeClientError, EdgeCredentialInput, EdgeErrorBody, EdgeErrorEnvelope,
    EdgeExecuteRequest, EdgeExecuteResponse, EdgeOperation, EdgeOperationResult,
    IntegrationEdgeClient, ManagedAttachmentTarget, ROUTE_EXECUTE, ROUTE_REFRESH_OAUTH,
    RefreshOAuthRequest, RefreshOAuthResponse, RotatedCiphertextUpdate, RotationFuture,
    StoredCiphertext, encode_ciphertext_b64,
};
use ring::digest;
use time::OffsetDateTime;

pub(super) const SECRET_BYTES_1: &[u8] = b"ct-v1-expiring-oauth-bundle";
pub(super) const SECRET_BYTES_2: &[u8] = b"ct-v2-rotated-oauth-bundle";
pub(super) const SECRET_BYTES_OWNER: &[u8] = b"ct-v3-owner-reconnected";
pub(super) const ATT_PAYLOAD: &[u8] = b"rotated-attachment-png-bytes";

pub(super) fn stored_ct(bytes: &[u8], kv: i16) -> StoredCiphertext {
    StoredCiphertext {
        ciphertext_b64: encode_ciphertext_b64(bytes),
        key_version: kv,
        expires_at: None,
    }
}

#[derive(Default)]
pub(super) struct MockStoreState {
    pub(super) current: Option<StoredCiphertext>,
    pub(super) persist_calls: usize,
    pub(super) force_cas_conflict_next: Option<Option<StoredCiphertext>>,
}

#[derive(Clone, Default)]
pub(super) struct MockRotationStore {
    pub(super) state: Arc<Mutex<MockStoreState>>,
}

impl MockRotationStore {
    pub(super) fn with_initial(bytes: &[u8]) -> Self {
        Self {
            state: Arc::new(Mutex::new(MockStoreState {
                current: Some(stored_ct(bytes, 1)),
                persist_calls: 0,
                force_cas_conflict_next: None,
            })),
        }
    }

    pub(super) fn persist_calls(&self) -> usize {
        self.state.lock().unwrap().persist_calls
    }
}

impl CredentialRotationStore for MockRotationStore {
    fn load_ciphertext<'a>(
        &'a self,
        _connection_id: &'a str,
    ) -> RotationFuture<'a, Result<Option<StoredCiphertext>, EdgeClientError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move { Ok(state.lock().unwrap().current.clone()) })
    }

    fn persist_rotated<'a>(
        &'a self,
        update: RotatedCiphertextUpdate,
    ) -> RotationFuture<'a, Result<bool, EdgeClientError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move { persist_cas_locked(&state, update) })
    }
}

fn persist_cas_locked(
    state: &Mutex<MockStoreState>,
    update: RotatedCiphertextUpdate,
) -> Result<bool, EdgeClientError> {
    let mut g = state.lock().unwrap();
    g.persist_calls += 1;
    if let Some(replacement) = g.force_cas_conflict_next.take() {
        g.current = replacement;
        return Ok(false);
    }
    let (exp, next) = update.decode_ciphertexts()?;
    let expected_b64 = encode_ciphertext_b64(&exp);
    let matches = g
        .current
        .as_ref()
        .is_some_and(|cur| cur.ciphertext_b64 == expected_b64);
    if !matches {
        return Ok(false);
    }
    g.current = Some(StoredCiphertext {
        ciphertext_b64: encode_ciphertext_b64(&next),
        key_version: update.new_key_version,
        expires_at: update.new_expires_at,
    });
    Ok(true)
}

#[derive(Clone)]
pub(super) struct MockEdgeCounters {
    pub(super) refresh_calls: Arc<AtomicUsize>,
    pub(super) execute_calls: Arc<AtomicUsize>,
    pub(super) always_require_refresh: bool,
    pub(super) valid_ct_b64: String,
    pub(super) rotated_ct_b64: String,
}

pub(super) async fn spawn_mock_edge(counters: MockEdgeCounters) -> (String, BridgeSecret) {
    let exec_c = counters.clone();
    let ref_c = counters.clone();
    let router = Router::new()
        .route(
            ROUTE_EXECUTE,
            post(move |Json(req): Json<EdgeExecuteRequest>| {
                let c = exec_c.clone();
                async move { mock_execute_handler(c, req) }
            }),
        )
        .route(
            ROUTE_REFRESH_OAUTH,
            post(move |Json(_req): Json<RefreshOAuthRequest>| {
                let c = ref_c.clone();
                async move {
                    c.refresh_calls.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    Json(RefreshOAuthResponse {
                        credential_ciphertext_b64: c.rotated_ct_b64.clone(),
                        credential_key_version: 2,
                        expires_at: Some(OffsetDateTime::now_utc() + time::Duration::days(180)),
                        oauth_client_id: None,
                    })
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let secret = BridgeSecret::from_bytes(vec![0x77; 32]).unwrap();
    (format!("http://127.0.0.1:{}", addr.port()), secret)
}

pub(super) async fn setup_mock_client(
    always_require_refresh: bool,
    valid_ct: &[u8],
    initial_ct: &[u8],
) -> (
    MockEdgeCounters,
    MockRotationStore,
    IntegrationEdgeClient,
    String,
    BridgeSecret,
) {
    let counters = MockEdgeCounters {
        refresh_calls: Arc::new(AtomicUsize::new(0)),
        execute_calls: Arc::new(AtomicUsize::new(0)),
        always_require_refresh,
        valid_ct_b64: encode_ciphertext_b64(valid_ct),
        rotated_ct_b64: encode_ciphertext_b64(SECRET_BYTES_2),
    };
    let (base_url, secret) = spawn_mock_edge(counters.clone()).await;
    let store = MockRotationStore::with_initial(initial_ct);
    let client =
        IntegrationEdgeClient::new(EdgeClientConfig::new(base_url.clone(), secret.clone()))
            .unwrap()
            .with_rotation_store(Arc::new(store.clone()));
    (counters, store, client, base_url, secret)
}

fn mock_execute_handler(c: MockEdgeCounters, req: EdgeExecuteRequest) -> Response {
    c.execute_calls.fetch_add(1, Ordering::SeqCst);
    let EdgeCredentialInput::Ciphertext { ciphertext_b64, .. } = &req.credential else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if c.always_require_refresh || ciphertext_b64 != &c.valid_ct_b64 {
        let env = EdgeErrorEnvelope {
            error: EdgeErrorBody {
                code: "OAUTH_REFRESH_REQUIRED".into(),
                reason_code: Some(IntegrationReasonCode::CredentialExpired),
                missing_permissions: Vec::new(),
                retry_after_at: None,
                message: "oauth token refresh required".into(),
                correlation_id: req.correlation_id,
            },
        };
        return (StatusCode::CONFLICT, Json(env)).into_response();
    }
    if matches!(
        req.operation,
        EdgeOperation::DownloadAttachment {
            destination: ManagedAttachmentTarget::BridgeResponse,
            ..
        }
    ) {
        return attachment_ok_response();
    }
    let reply = EdgeExecuteResponse {
        correlation_id: req.correlation_id,
        provider_id: req.provider_id,
        result: EdgeOperationResult::ValidateCredential(ValidatedAccount {
            account_display: "@chrisbrine".into(),
            host: "api.github.com".into(),
            resolved_api_host: Some("api.github.com".into()),
            granted_scopes: vec!["repo".into(), "read:org".into()],
            missing_permissions: Vec::new(),
            permission_summary: "ok".into(),
            expires_at: None,
        }),
    };
    (StatusCode::OK, Json(reply)).into_response()
}

fn attachment_ok_response() -> Response {
    let sha = Digest::from_slice(digest::digest(&digest::SHA256, ATT_PAYLOAD).as_ref())
        .unwrap()
        .to_string();
    let mut resp = (StatusCode::OK, Body::from(ATT_PAYLOAD.to_vec())).into_response();
    resp.headers_mut().insert(
        header::HeaderName::from_static(ATTACHMENT_SHA256_HEADER),
        HeaderValue::from_str(&sha).unwrap(),
    );
    resp.headers_mut().insert(
        header::HeaderName::from_static(ATTACHMENT_MEDIA_TYPE_HEADER),
        HeaderValue::from_static("image/png"),
    );
    resp
}

pub(super) fn oauth_exec_req(
    conn_id: &str,
    ct: &[u8],
    operation: EdgeOperation,
) -> EdgeExecuteRequest {
    EdgeExecuteRequest {
        correlation_id: "corr-sf".into(),
        provider_id: "github".into(),
        scope_key: None,
        credential: EdgeCredentialInput::Ciphertext {
            connection_id: conn_id.into(),
            credential_kind: CredentialKind::OauthToken,
            ciphertext_b64: encode_ciphertext_b64(ct),
            key_version: 1,
            host: "api.github.com".into(),
            account_hint: None,
            expires_at: None,
        },
        operation,
    }
}

pub(super) struct AuditCapture {
    bytes: Arc<Mutex<Vec<u8>>>,
}

impl AuditCapture {
    pub(super) fn new() -> (Self, Arc<Mutex<Vec<u8>>>) {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                bytes: Arc::clone(&bytes),
            },
            bytes,
        )
    }

    pub(super) fn writer(&self) -> AuditSink {
        AuditSink(Arc::clone(&self.bytes))
    }
}

pub(super) struct AuditSink(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for AuditSink {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let mut locked = self.0.lock().expect("audit lock");
        locked.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
