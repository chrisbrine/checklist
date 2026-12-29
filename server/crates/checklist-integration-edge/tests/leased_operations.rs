//! Integration tests for staged credentials, app-flow code exchange, leased provider
//! operations, and managed attachment upload through `checklist-object-operations`.

mod support;

use std::collections::BTreeMap;
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};

use axum::{Router, body::Bytes, http::HeaderMap, routing::put};
use checklist_integration_core::{
    ActionReceiptState, CredentialKind, ExternalAction, ExternalActionKind, ExternalAttachmentRef,
    ExternalScope, LinkCursorState, LinkFilterConfig,
};
use checklist_integration_edge::{
    AppFlowExchangeContext, AppFlowExchangeResult, AppFlowExchanger, AppFlowFuture,
    ConsumeHandleRequest, EdgeCredentialInput, EdgeError, EdgeExecuteRequest, EdgeOperation,
    EdgeOperationResult, IntegrationEdgeClient, ManagedAttachmentTarget, SecretString,
    StageCredentialRequest, StageMethodKind, decode_ciphertext_b64,
};
use checklist_object_operations::backend::{CHECKSUM_HEADER, GRANT_HEADER, checksum};
use ring::digest;
use uuid::Uuid;

use support::{EdgeHarnessOpts, build_fake_registry, sample_scope, spawn_edge};

type CapturedUpload = Arc<Mutex<Option<(Vec<u8>, String, String)>>>;

struct FakeAppExchanger;

impl AppFlowExchanger for FakeAppExchanger {
    fn exchange<'a>(
        &'a self,
        ctx: &'a AppFlowExchangeContext<'a>,
    ) -> AppFlowFuture<'a, Result<AppFlowExchangeResult, EdgeError>> {
        let result = if ctx.code != "valid-manifest-code" {
            Err(EdgeError::AppFlowFailed("bad code"))
        } else {
            Ok(AppFlowExchangeResult {
                secret: SecretString::new("app_private_key_inside_edge_only".to_owned()),
                credential_kind: CredentialKind::GithubAppInstallation,
                host: "fake.example.test".to_owned(),
                account_display: Some("checklist-app".to_owned()),
                install_url: Some("https://fake.example.test/apps/checklist/install".to_owned()),
                expires_at: None,
            })
        };
        Box::pin(async move { result })
    }
}

#[tokio::test]
async fn staged_credential_and_all_leased_operations_roundtrip_with_managed_upload() {
    let payload_bytes = b"png-managed-attachment-bytes".to_vec();
    let registry = build_fake_registry(
        "fakegit",
        "fake.example.test",
        "tok_live_roundtrip",
        payload_bytes.clone(),
    );
    let mut exchangers: BTreeMap<String, Arc<dyn AppFlowExchanger>> = BTreeMap::new();
    exchangers.insert("fakegit".to_owned(), Arc::new(FakeAppExchanger));
    let edge = spawn_edge(EdgeHarnessOpts {
        registry,
        vault: None,
        app_flow_exchangers: exchangers,
        tls: None,
    })
    .await;

    let health = edge.client.health().await.expect("edge health");
    assert!(edge.base_url.starts_with("http://127.0.0.1:"));
    assert_eq!(health.server_id, edge.server_id);
    assert_eq!(health.store_incarnation, edge.store_incarnation);
    let cred = stage_and_consume_token(&edge.client, "tok_live_roundtrip", "conn-rt-1").await;
    verify_leased_source_ops(&edge.client, &cred, &payload_bytes).await;
    verify_app_flow_stage(&edge.client).await;
}

async fn stage_and_consume_token(
    client: &IntegrationEdgeClient,
    raw_token: &str,
    connection_id: &str,
) -> EdgeCredentialInput {
    let staged = client
        .stage_credential(&StageCredentialRequest {
            correlation_id: "corr-stage-1".into(),
            caller_principal: "owner:mac-1".into(),
            provider_id: "fakegit".into(),
            method_kind: StageMethodKind::Token,
            credential_kind: CredentialKind::FineGrainedPat,
            secret_payload: raw_token.into(),
            host: None,
            account_hint: None,
            expires_at: None,
            saved_oauth_client_id: None,
            saved_oauth_ciphertext: None,
        })
        .await
        .expect("stage token");
    let consumed = client
        .consume_handle(&ConsumeHandleRequest {
            correlation_id: "corr-consume-1".into(),
            caller_principal: "owner:mac-1".into(),
            provider_id: "fakegit".into(),
            connection_id: connection_id.into(),
            credential_handle: staged.credential_handle,
        })
        .await
        .expect("consume handle");
    let raw_ct = decode_ciphertext_b64(&consumed.credential_ciphertext_b64).unwrap();
    assert!(!String::from_utf8_lossy(&raw_ct).contains(raw_token));
    EdgeCredentialInput::Ciphertext {
        connection_id: connection_id.into(),
        credential_kind: consumed.credential_kind,
        ciphertext_b64: consumed.credential_ciphertext_b64,
        key_version: consumed.credential_key_version,
        host: consumed.host,
        account_hint: consumed.account_hint,
        expires_at: consumed.expires_at,
    }
}

fn build_exec_request(
    scope: &ExternalScope,
    cred: &EdgeCredentialInput,
    operation: EdgeOperation,
) -> EdgeExecuteRequest {
    EdgeExecuteRequest {
        correlation_id: "corr-op".to_owned(),
        provider_id: "fakegit".to_owned(),
        scope_key: Some(scope.canonical_id.clone()),
        credential: cred.clone(),
        operation,
    }
}

async fn verify_leased_source_ops(
    client: &IntegrationEdgeClient,
    cred: &EdgeCredentialInput,
    expected_att: &[u8],
) {
    let scope = sample_scope("fake.example.test");
    verify_validate_and_scopes(client, cred, &scope).await;
    verify_discovery(client, cred, &scope).await;
    verify_items_and_full_fetch(client, cred, &scope).await;
    verify_managed_attachment_upload(client, cred, &scope, expected_att).await;
    verify_apply_action_op(client, cred, &scope).await;
}

async fn verify_validate_and_scopes(
    client: &IntegrationEdgeClient,
    cred: &EdgeCredentialInput,
    scope: &ExternalScope,
) {
    let val = client
        .execute(&build_exec_request(
            scope,
            cred,
            EdgeOperation::ValidateCredential,
        ))
        .await
        .unwrap();
    assert!(
        matches!(val.result, EdgeOperationResult::ValidateCredential(a) if a.account_display == "bot@acme")
    );
    let scopes = client
        .execute(&build_exec_request(
            scope,
            cred,
            EdgeOperation::ListScopes {
                query: None,
                cursor: None,
                limit: 10,
            },
        ))
        .await
        .unwrap();
    assert!(matches!(scopes.result, EdgeOperationResult::ListScopes(p) if p.scopes.len() == 1));
}

async fn verify_discovery(
    client: &IntegrationEdgeClient,
    cred: &EdgeCredentialInput,
    scope: &ExternalScope,
) {
    use checklist_integration_core::source::ScopeDiscovery;
    for (owner, query, expected) in [
        (None, "acm", Some("acme")),
        (None, "sudoku", None),
        (Some("Acme"), "sudo", Some("acme/sudoku")),
        (Some("ac"), "", None),
    ] {
        let op = EdgeOperation::DiscoverScopes(ScopeDiscovery {
            organization: owner.map(str::to_owned),
            query: Some(query.to_owned()),
            cursor: None,
            limit: 10,
        });
        let response = client
            .execute(&build_exec_request(scope, cred, op))
            .await
            .unwrap();
        let EdgeOperationResult::ListScopes(page) = response.result else {
            panic!("wrong reply")
        };
        assert_eq!(
            page.scopes.first().map(|s| s.canonical_id.as_str()),
            expected
        );
        assert!(!page.has_more);
    }
}

async fn verify_items_and_full_fetch(
    client: &IntegrationEdgeClient,
    cred: &EdgeCredentialInput,
    scope: &ExternalScope,
) {
    let changed = client
        .execute(&build_exec_request(
            scope,
            cred,
            EdgeOperation::ListChangedItems {
                scope: scope.clone(),
                cursor: LinkCursorState::default(),
                filters: LinkFilterConfig::default(),
                limit: 10,
            },
        ))
        .await
        .unwrap();
    assert!(
        matches!(changed.result, EdgeOperationResult::ListChangedItems(p) if p.items.len() == 1)
    );
    let full = client
        .execute(&build_exec_request(
            scope,
            cred,
            EdgeOperation::FetchItemFull {
                scope: scope.clone(),
                external_id: "issue-42".to_owned(),
            },
        ))
        .await
        .unwrap();
    assert!(
        matches!(full.result, EdgeOperationResult::FetchItemFull(i) if i.external_key == "acme/sudoku#42")
    );
}

async fn verify_apply_action_op(
    client: &IntegrationEdgeClient,
    cred: &EdgeCredentialInput,
    scope: &ExternalScope,
) {
    let action = client
        .execute(&build_exec_request(
            scope,
            cred,
            EdgeOperation::ApplyAction {
                scope: scope.clone(),
                external_id: "issue-42".to_owned(),
                action: ExternalAction {
                    kind: ExternalActionKind::CloseCompleted,
                    idempotency_marker: "act-999".to_owned(),
                    comment_body: "Fixed.".to_owned(),
                    commit_sha: None,
                    resolve_preference: None,
                },
            },
        ))
        .await
        .unwrap();
    assert!(matches!(
        action.result,
        EdgeOperationResult::ApplyAction(r) if r.state == ActionReceiptState::Applied
    ));
}

async fn spawn_upload_receiver(route_path: &str) -> (SocketAddr, CapturedUpload) {
    let captured: CapturedUpload = Arc::new(Mutex::new(None));
    let cap_clone = Arc::clone(&captured);
    let receiver = Router::new().route(
        route_path,
        put(move |headers: HeaderMap, body: Bytes| {
            let cap = Arc::clone(&cap_clone);
            async move {
                let sum = headers
                    .get(CHECKSUM_HEADER)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                let grant = headers
                    .get(GRANT_HEADER)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                *cap.lock().unwrap() = Some((body.to_vec(), sum, grant));
                axum::http::StatusCode::OK
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum_server::from_tcp(listener)
            .unwrap()
            .serve(receiver.into_make_service())
            .await;
    });
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    (addr, captured)
}

fn screenshot_download_request(
    cred: &EdgeCredentialInput,
    scope: &ExternalScope,
    corr_id: &str,
    att_id: &str,
    declared_len: usize,
    destination: ManagedAttachmentTarget,
) -> EdgeExecuteRequest {
    EdgeExecuteRequest {
        correlation_id: corr_id.to_owned(),
        provider_id: "fakegit".to_owned(),
        scope_key: Some(scope.canonical_id.clone()),
        credential: cred.clone(),
        operation: EdgeOperation::DownloadAttachment {
            scope: scope.clone(),
            attachment: ExternalAttachmentRef {
                external_attachment_id: Some(att_id.to_owned()),
                filename: "screenshot.png".to_owned(),
                media_type: Some("image/png".to_owned()),
                declared_bytes: Some(declared_len as u64),
                download_url: "https://files.fake.example.test/att/screenshot.png".to_owned(),
                requires_provider_auth: true,
                skip_reason: None,
            },
            max_bytes: 1024 * 1024,
            destination,
            use_egress_stream: false,
        },
    }
}

async fn verify_managed_attachment_upload(
    client: &IntegrationEdgeClient,
    cred: &EdgeCredentialInput,
    scope: &ExternalScope,
    expected_att: &[u8],
) {
    let upload_id = Uuid::new_v4();
    let key = format!("staging/{upload_id}/screenshot.png");
    let route_path = format!("/checklist-managed/{key}");
    let (addr, captured) = spawn_upload_receiver(&route_path).await;
    let grant_id = Uuid::new_v4().to_string();
    let dest = ManagedAttachmentTarget::PresignedUpload {
        upload_url: format!("http://127.0.0.1:{}{route_path}", addr.port()),
        headers: BTreeMap::from([(GRANT_HEADER.to_owned(), grant_id.clone())]),
        bucket: Some("checklist-managed".to_owned()),
        key: Some(key),
    };
    let req =
        screenshot_download_request(cred, scope, "corr-att", "att-1", expected_att.len(), dest);
    let att_resp = client
        .execute(&req)
        .await
        .expect("managed attachment upload succeeds");
    assert!(matches!(
        att_resp.result,
        EdgeOperationResult::DownloadAttachment(d) if d.bytes_written == expected_att.len() as u64
    ));
    let expected_sha: [u8; 32] = digest::digest(&digest::SHA256, expected_att)
        .as_ref()
        .try_into()
        .unwrap();
    let (got_bytes, got_sum, got_grant) = captured.lock().unwrap().clone().expect("PUT received");
    assert_eq!(got_bytes, expected_att);
    assert_eq!(got_sum, checksum(&expected_sha));
    assert_eq!(got_grant, grant_id);

    let bridge_req = screenshot_download_request(
        cred,
        scope,
        "corr-att-bridge",
        "att-bridge-1",
        expected_att.len(),
        ManagedAttachmentTarget::BridgeResponse,
    );
    let (meta, bytes) = client
        .download_attachment_bytes(&bridge_req, 1024 * 1024)
        .await
        .expect("bridge attachment download succeeds");
    assert_eq!(bytes, expected_att);
    assert_eq!(meta.bytes_written, expected_att.len() as u64);
    assert!(meta.sha256_hex.as_deref().is_some_and(|h| h.len() == 64));
}

async fn verify_app_flow_stage(client: &IntegrationEdgeClient) {
    let reply = client
        .stage_credential(&StageCredentialRequest {
            correlation_id: "corr-app-flow".to_owned(),
            caller_principal: "owner:mac-1".to_owned(),
            provider_id: "fakegit".to_owned(),
            method_kind: StageMethodKind::AppFlowCode,
            credential_kind: CredentialKind::GithubAppInstallation,
            secret_payload: "valid-manifest-code".to_owned(),
            host: None,
            account_hint: None,
            expires_at: None,
            saved_oauth_client_id: None,
            saved_oauth_ciphertext: None,
        })
        .await
        .expect("app-flow code exchange stages handle");
    assert_eq!(reply.account_display.as_deref(), Some("checklist-app"));
    assert!(reply.credential_handle.starts_with("ih_"));
    assert!(!reply.credential_handle.contains("app_private_key"));
}
