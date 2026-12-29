//! Real `EdgeService` + in-memory CAS `CredentialRotationStore` fixture for attachment 401 tests.
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use checklist_integration_core::{ExternalAttachmentRef, ExternalScope, ExternalVisibility};
use time::{Duration, OffsetDateTime};

use crate::client::{EdgeClientConfig, IntegrationEdgeClient};
use crate::credentials::OAuthTokenBundle;
use crate::error::EdgeClientError;
use crate::protocol::{
    CredentialRotationStore, EdgeCredentialInput, EdgeExecuteRequest, EdgeOperation,
    ManagedAttachmentTarget, RotatedCiphertextUpdate, RotationFuture, StoredCiphertext,
    encode_ciphertext_b64,
};
use crate::server::EdgeService;
use crate::server::hardening_tests::build_edge_with_hosts;

#[derive(Clone, Default)]
pub(super) struct MemRotationStore {
    rows: Arc<Mutex<HashMap<String, StoredCiphertext>>>,
    pub(super) persists: Arc<AtomicUsize>,
}

impl MemRotationStore {
    pub(super) fn seed(&self, conn_id: &str, cred: &EdgeCredentialInput) {
        let EdgeCredentialInput::Ciphertext {
            ciphertext_b64,
            key_version,
            expires_at,
            ..
        } = cred
        else {
            panic!("expected ciphertext");
        };
        let ct = StoredCiphertext {
            ciphertext_b64: ciphertext_b64.clone(),
            key_version: *key_version,
            expires_at: *expires_at,
        };
        self.rows.lock().unwrap().insert(conn_id.to_owned(), ct);
    }
}

impl CredentialRotationStore for MemRotationStore {
    fn load_ciphertext<'a>(
        &'a self,
        connection_id: &'a str,
    ) -> RotationFuture<'a, Result<Option<StoredCiphertext>, EdgeClientError>> {
        let found = self.rows.lock().unwrap().get(connection_id).cloned();
        Box::pin(async move { Ok(found) })
    }

    fn persist_rotated<'a>(
        &'a self,
        update: RotatedCiphertextUpdate,
    ) -> RotationFuture<'a, Result<bool, EdgeClientError>> {
        let (rows, persists) = (Arc::clone(&self.rows), Arc::clone(&self.persists));
        Box::pin(async move { apply_mem_cas(&rows, &persists, update) })
    }
}

fn apply_mem_cas(
    rows: &Mutex<HashMap<String, StoredCiphertext>>,
    persists: &AtomicUsize,
    update: RotatedCiphertextUpdate,
) -> Result<bool, EdgeClientError> {
    let (expected, next) = update.decode_ciphertexts()?;
    let expected_b64 = encode_ciphertext_b64(&expected);
    let mut map = rows.lock().unwrap();
    if map
        .get(&update.connection_id)
        .is_none_or(|cur| cur.ciphertext_b64 != expected_b64)
    {
        return Ok(false);
    }
    persists.fetch_add(1, Ordering::SeqCst);
    map.insert(
        update.connection_id,
        StoredCiphertext {
            ciphertext_b64: encode_ciphertext_b64(&next),
            key_version: update.new_key_version,
            expires_at: update.new_expires_at,
        },
    );
    Ok(true)
}

pub(super) async fn spawn_real_edge_client(
    hosts: &[&str],
    upstream: Router,
) -> (Arc<EdgeService>, MemRotationStore, IntegrationEdgeClient) {
    let svc = Arc::new(build_edge_with_hosts(hosts, upstream, true).await);
    let secret = svc.bridge_secret.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = EdgeService::router(Arc::clone(&svc));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let store = MemRotationStore::default();
    let url = format!("http://127.0.0.1:{port}");
    let client = IntegrationEdgeClient::new(EdgeClientConfig::new(url, secret))
        .unwrap()
        .with_rotation_store(Arc::new(store.clone()));
    (svc, store, client)
}

pub(super) fn att_req(
    provider: &str,
    cred: EdgeCredentialInput,
    url: &str,
    requires_provider_auth: bool,
    target: (ManagedAttachmentTarget, bool),
) -> EdgeExecuteRequest {
    let host = if provider == "sentry" {
        "sentry.io"
    } else {
        "api.github.com"
    };
    EdgeExecuteRequest {
        correlation_id: format!("corr-att-{provider}"),
        provider_id: provider.into(),
        scope_key: Some("acme/app".into()),
        credential: cred,
        operation: EdgeOperation::DownloadAttachment {
            scope: ExternalScope {
                canonical_id: "acme/app".into(),
                display_name: "acme/app".into(),
                visibility: ExternalVisibility::Private,
                host: host.into(),
                metadata: BTreeMap::new(),
            },
            attachment: ExternalAttachmentRef {
                external_attachment_id: Some("att-1".into()),
                filename: "trace.bin".into(),
                media_type: Some("application/octet-stream".into()),
                declared_bytes: None,
                download_url: url.into(),
                requires_provider_auth,
                skip_reason: None,
            },
            max_bytes: 1024 * 1024,
            destination: target.0,
            use_egress_stream: target.1,
        },
    }
}

pub(super) fn future_bundle(access: &str, refresh: &str, client_id: &str) -> String {
    let now = OffsetDateTime::now_utc();
    OAuthTokenBundle {
        access_token: access.into(),
        refresh_token: Some(refresh.into()),
        client_id: Some(client_id.into()),
        access_expires_at: Some(now + Duration::days(10)),
        refresh_expires_at: Some(now + Duration::days(180)),
    }
    .encode_json()
    .unwrap()
    .to_string()
}
