//! Integration tests for single-flight OAuth refresh concurrency, `download_attachment_bytes`
//! rotation, CAS conflicts, loop guard, and audit log zero-canary verification (`CL-1031`).

#[path = "oauth_refresh/mock_edge.rs"]
mod mock_edge;
mod support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use checklist_integration_core::{ExternalAttachmentRef, IntegrationReasonCode};
use checklist_integration_edge::{
    EdgeClientConfig, EdgeClientError, EdgeExecuteResponse, EdgeOperation, EdgeOperationResult,
    IntegrationEdgeClient, ManagedAttachmentTarget, RefreshOAuthRequest, build_subscriber,
    encode_ciphertext_b64,
};
use tracing_subscriber::EnvFilter;

use mock_edge::{
    ATT_PAYLOAD, AuditCapture, MockRotationStore, SECRET_BYTES_1, SECRET_BYTES_2,
    SECRET_BYTES_OWNER, oauth_exec_req, setup_mock_client, stored_ct,
};
use support::{EdgeHarnessOpts, build_fake_registry, sample_scope, spawn_edge};

fn spawn_validate(
    client: IntegrationEdgeClient,
    conn_id: &'static str,
) -> tokio::task::JoinHandle<Result<EdgeExecuteResponse, EdgeClientError>> {
    let req = oauth_exec_req(conn_id, SECRET_BYTES_1, EdgeOperation::ValidateCredential);
    tokio::spawn(async move { client.execute(&req).await })
}

#[tokio::test]
async fn ten_parallel_execute_calls_single_flight_refresh_once_and_all_succeed() {
    let (counters, store, client, _, _) =
        setup_mock_client(false, SECRET_BYTES_2, SECRET_BYTES_1).await;

    let handles: Vec<_> = (0..10)
        .map(|_| spawn_validate(client.clone(), "conn-concurrent-10"))
        .collect();
    for h in handles {
        let resp = h
            .await
            .unwrap()
            .expect("parallel call succeeds after refresh");
        assert!(matches!(
            resp.result,
            EdgeOperationResult::ValidateCredential(_)
        ));
    }
    assert_eq!(counters.refresh_calls.load(Ordering::SeqCst), 1);
    assert_eq!(store.persist_calls(), 1);
}

#[tokio::test]
async fn download_attachment_bytes_triggers_single_flight_refresh_and_succeeds() {
    let (counters, store, client, _, _) =
        setup_mock_client(false, SECRET_BYTES_2, SECRET_BYTES_1).await;

    let req = oauth_exec_req(
        "conn-att-refresh",
        SECRET_BYTES_1,
        EdgeOperation::DownloadAttachment {
            scope: sample_scope("api.github.com"),
            attachment: ExternalAttachmentRef {
                external_attachment_id: Some("att-1".into()),
                filename: "clip.png".into(),
                media_type: Some("image/png".into()),
                declared_bytes: Some(ATT_PAYLOAD.len() as u64),
                download_url: "https://objects.githubusercontent.com/clip.png".into(),
                requires_provider_auth: true,
                skip_reason: None,
            },
            max_bytes: 1024 * 1024,
            destination: ManagedAttachmentTarget::BridgeResponse,
            use_egress_stream: false,
        },
    );
    let (meta, bytes) = client
        .download_attachment_bytes(&req, 1024 * 1024)
        .await
        .expect("attachment download succeeds after refresh");
    assert_eq!(bytes, ATT_PAYLOAD);
    assert_eq!(meta.bytes_written, ATT_PAYLOAD.len() as u64);
    assert_eq!(counters.refresh_calls.load(Ordering::SeqCst), 1);
    assert_eq!(store.persist_calls(), 1);
}

#[tokio::test]
async fn strict_single_retry_guard_and_no_store_fail_without_looping() {
    let (loop_counters, _, client, url, secret) =
        setup_mock_client(true, SECRET_BYTES_2, SECRET_BYTES_1).await;
    let req = oauth_exec_req(
        "conn-loop",
        SECRET_BYTES_1,
        EdgeOperation::ValidateCredential,
    );
    let err = client.execute(&req).await.unwrap_err();
    assert!(matches!(
        err,
        EdgeClientError::EdgeRefused {
            status: 422,
            reason_code: Some(IntegrationReasonCode::CredentialExpired),
            ..
        }
    ));
    assert_eq!(loop_counters.refresh_calls.load(Ordering::SeqCst), 1);
    assert_eq!(loop_counters.execute_calls.load(Ordering::SeqCst), 2);

    let no_store = IntegrationEdgeClient::new(EdgeClientConfig::new(url, secret)).unwrap();
    let err2 = no_store.execute(&req).await.unwrap_err();
    assert!(matches!(
        err2,
        EdgeClientError::EdgeRefused {
            status: 422,
            reason_code: Some(IntegrationReasonCode::CredentialExpired),
            ..
        }
    ));
    assert_eq!(loop_counters.refresh_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn cas_conflict_reloads_owner_reconnect_or_rejects_revoked() {
    let (_, cas_store, cas_client, cas_url, cas_secret) =
        setup_mock_client(false, SECRET_BYTES_OWNER, SECRET_BYTES_1).await;
    cas_store.state.lock().unwrap().force_cas_conflict_next =
        Some(Some(stored_ct(SECRET_BYTES_OWNER, 2)));
    let cas_req = oauth_exec_req(
        "conn-cas-owner",
        SECRET_BYTES_1,
        EdgeOperation::ValidateCredential,
    );
    assert!(cas_client.execute(&cas_req).await.is_ok());

    let rev_store = MockRotationStore::with_initial(SECRET_BYTES_1);
    rev_store.state.lock().unwrap().force_cas_conflict_next = Some(None);
    let rev_client = IntegrationEdgeClient::new(EdgeClientConfig::new(cas_url, cas_secret))
        .unwrap()
        .with_rotation_store(Arc::new(rev_store));
    let rev_req = oauth_exec_req(
        "conn-cas-rev",
        SECRET_BYTES_1,
        EdgeOperation::ValidateCredential,
    );
    assert!(matches!(
        rev_client.execute(&rev_req).await.unwrap_err(),
        EdgeClientError::EdgeRefused {
            reason_code: Some(IntegrationReasonCode::CredentialRejected),
            ..
        }
    ));
}

#[tokio::test]
async fn refresh_oauth_bridge_route_audits_allowlisted_labels_and_leaks_zero_secrets() {
    let (capture, logs) = AuditCapture::new();
    let sub = build_subscriber(move || capture.writer(), EnvFilter::new("info"));
    let _guard = tracing::subscriber::set_default(sub);

    let edge = spawn_edge(EdgeHarnessOpts {
        registry: build_fake_registry("fakegit", "fake.example.test", "tok", b"x".to_vec()),
        vault: None,
        app_flow_exchangers: BTreeMap::new(),
        tls: None,
    })
    .await;
    let h = edge.client.health().await.unwrap();
    assert_eq!(
        (
            edge.base_url.starts_with("http://"),
            h.server_id,
            h.store_incarnation
        ),
        (true, edge.server_id, edge.store_incarnation)
    );

    let err = edge
        .client
        .refresh_oauth(&RefreshOAuthRequest {
            correlation_id: "corr-audit-ref".into(),
            provider_id: "fakegit".into(),
            connection_id: "conn-audit".into(),
            ciphertext_b64: encode_ciphertext_b64(b"CANARY_CT_SECRET_1031"),
            key_version: 1,
            host: "fake.example.test".into(),
        })
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        EdgeClientError::EdgeRefused { status: 400, .. }
    ));
    let raw = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
    assert!(raw.contains("\"route\":\"refresh_oauth\""), "logs: {raw}");
    assert!(
        raw.contains("\"operation\":\"refresh_oauth\""),
        "logs: {raw}"
    );
    assert!(!raw.contains("CANARY_CT_SECRET_1031"));
}
