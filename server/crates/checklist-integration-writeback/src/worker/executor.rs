//! Edge execution abstraction and request builder for outbox actions (`CL-749`).

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;

use checklist_integration_core::{ExternalAction, ExternalActionReceipt, ExternalScope};
use checklist_integration_edge::{
    EdgeClientError, EdgeCredentialInput, EdgeExecuteRequest, EdgeOperation, EdgeOperationResult,
    IntegrationEdgeClient, encode_ciphertext_b64,
};
use checklist_store_integrations::{
    ConnectionRecord, CredentialStorage, ExternalItemRecord, IntegrationActionRecord,
    IntegrationLinkRecord,
};
use uuid::Uuid;

use crate::config::WriteBackConfig;

/// Boxed future returned by `EdgeActionExecutor::apply_action`.
pub type ExecutorFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Normalized request passed to an `EdgeActionExecutor` for one leased outbox row.
#[derive(Clone, Debug)]
pub struct EdgeActionRequest {
    pub correlation_id: String,
    pub provider_id: String,
    pub host: String,
    pub scope: ExternalScope,
    pub external_id: String,
    pub credential: EdgeCredentialInput,
    pub action: ExternalAction,
}

/// Abstraction over `IntegrationEdgeClient::execute(ApplyAction)` for production & deterministic tests.
pub trait EdgeActionExecutor: Send + Sync {
    fn apply_action<'a>(
        &'a self,
        request: EdgeActionRequest,
    ) -> ExecutorFuture<'a, Result<ExternalActionReceipt, EdgeClientError>>;
}

/// Production `EdgeActionExecutor` forwarding write-back actions over the private edge bridge.
#[derive(Clone)]
pub struct EdgeBridgeExecutor {
    client: IntegrationEdgeClient,
}

impl EdgeBridgeExecutor {
    pub fn new(client: IntegrationEdgeClient) -> Self {
        Self { client }
    }
}

impl EdgeActionExecutor for EdgeBridgeExecutor {
    fn apply_action<'a>(
        &'a self,
        request: EdgeActionRequest,
    ) -> ExecutorFuture<'a, Result<ExternalActionReceipt, EdgeClientError>> {
        Box::pin(async move {
            let wire_req = EdgeExecuteRequest {
                correlation_id: request.correlation_id,
                provider_id: request.provider_id,
                scope_key: Some(request.scope.canonical_id.clone()),
                credential: request.credential,
                operation: EdgeOperation::ApplyAction {
                    scope: request.scope,
                    external_id: request.external_id,
                    action: request.action,
                },
            };
            let response = self.client.execute(&wire_req).await?;
            match response.result {
                EdgeOperationResult::ApplyAction(receipt) => Ok(receipt),
                _ => Err(EdgeClientError::InvalidResponse),
            }
        })
    }
}

pub(super) fn build_edge_request(
    action: &IntegrationActionRecord,
    link: &IntegrationLinkRecord,
    connection: &ConnectionRecord,
    storage: CredentialStorage,
    item: &ExternalItemRecord,
) -> EdgeActionRequest {
    let config = WriteBackConfig::from_link_value(&link.write_back_config);
    let credential = match storage {
        CredentialStorage::Ciphertext {
            ciphertext,
            key_version,
        } => EdgeCredentialInput::Ciphertext {
            connection_id: connection.id.clone(),
            credential_kind: connection.credential_kind,
            ciphertext_b64: encode_ciphertext_b64(&ciphertext),
            key_version,
            host: connection.host.clone(),
            account_hint: Some(connection.account_display.clone()),
            expires_at: connection.expires_at,
        },
        CredentialStorage::VaultSecret { vault_secret_name } => {
            EdgeCredentialInput::VaultReference {
                vault_secret_name,
                host: connection.host.clone(),
                account_hint: Some(connection.account_display.clone()),
            }
        }
    };
    EdgeActionRequest {
        correlation_id: Uuid::new_v4().to_string(),
        provider_id: link.provider_id.clone(),
        host: link.host.clone(),
        scope: ExternalScope {
            canonical_id: link.external_scope.clone(),
            display_name: link.scope_display.clone(),
            visibility: link.visibility,
            host: link.host.clone(),
            metadata: BTreeMap::new(),
        },
        external_id: item.identity.external_id.clone(),
        credential,
        action: ExternalAction {
            kind: action.action_kind,
            idempotency_marker: action.idempotency_marker.clone(),
            comment_body: action.comment_body.clone(),
            commit_sha: action.commit_sha.clone(),
            resolve_preference: config.resolve_preference,
        },
    }
}
