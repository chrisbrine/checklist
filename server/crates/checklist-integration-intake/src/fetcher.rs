//! Edge item-fetch abstraction and real `IntegrationEdgeClient` bridge (`CL-748`).

mod source_adapter;

use std::future::Future;
use std::pin::Pin;

use checklist_integration_core::{
    ATTACHMENT_MAX_BYTES, ChangedItemsPage, ExternalAttachmentRef, ExternalItem, ExternalScope,
    LinkCursorState, LinkFilterConfig,
};
use checklist_integration_edge::{
    EdgeCredentialInput, EdgeExecuteRequest, EdgeOperation, EdgeOperationResult,
    IntegrationEdgeClient, ManagedAttachmentTarget, encode_ciphertext_b64,
};
use checklist_store_integrations::{ConnectionRecord, CredentialStorage};
use time::OffsetDateTime;

use crate::error::IntakeError;
use crate::types::DownloadedAttachmentBytes;

pub use source_adapter::IssueSourceFetcher;

/// Dyn-compatible `Send` boxed future returned by async intake traits.
pub type IntakeFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Per-link request context passed to `EdgeItemFetcher` calls.
#[derive(Clone, Copy, Debug)]
pub struct FetchLinkContext<'a> {
    pub provider_id: &'a str,
    pub scope: &'a ExternalScope,
    pub credential: &'a EdgeCredentialInput,
    pub correlation_id: &'a str,
    pub observed_at: OffsetDateTime,
}

/// Provider-neutral item fetch & attachment download boundary backed by `checklist-integration-edge`
/// in production or `IssueSourceFetcher` + `FakeIssueSource` in deterministic tests.
pub trait EdgeItemFetcher: Send + Sync {
    /// Fetch one page of changed items for `ctx.scope`.
    fn list_changed_items<'a>(
        &'a self,
        ctx: FetchLinkContext<'a>,
        cursor: &'a LinkCursorState,
        filters: &'a LinkFilterConfig,
        limit: u32,
    ) -> IntakeFuture<'a, Result<ChangedItemsPage, IntakeError>>;

    /// Fetch complete normalized item data (body, comments, attachments, raw payloads).
    fn fetch_item_full<'a>(
        &'a self,
        ctx: FetchLinkContext<'a>,
        external_id: &'a str,
    ) -> IntakeFuture<'a, Result<ExternalItem, IntakeError>>;

    /// Stream one allowlisted attachment through the edge up to `max_bytes`.
    fn download_attachment<'a>(
        &'a self,
        ctx: FetchLinkContext<'a>,
        attachment: &'a ExternalAttachmentRef,
        max_bytes: u64,
        destination: &'a ManagedAttachmentTarget,
    ) -> IntakeFuture<'a, Result<DownloadedAttachmentBytes, IntakeError>>;
}

/// Build the opaque edge credential descriptor from stored connection metadata and storage.
pub fn build_edge_credential(
    conn: &ConnectionRecord,
    storage: &CredentialStorage,
) -> EdgeCredentialInput {
    match storage {
        CredentialStorage::Ciphertext {
            ciphertext,
            key_version,
        } => EdgeCredentialInput::Ciphertext {
            connection_id: conn.id.clone(),
            credential_kind: conn.credential_kind,
            ciphertext_b64: encode_ciphertext_b64(ciphertext),
            key_version: *key_version,
            host: conn.host.clone(),
            account_hint: Some(conn.account_display.clone()),
            expires_at: conn.expires_at,
        },
        CredentialStorage::VaultSecret { vault_secret_name } => {
            EdgeCredentialInput::VaultReference {
                vault_secret_name: vault_secret_name.clone(),
                host: conn.host.clone(),
                account_hint: Some(conn.account_display.clone()),
            }
        }
    }
}

/// Production `EdgeItemFetcher` backed by the private authenticated `IntegrationEdgeClient`.
#[derive(Clone)]
pub struct EdgeClientFetcher {
    client: IntegrationEdgeClient,
}

impl EdgeClientFetcher {
    /// Wrap an existing `IntegrationEdgeClient`.
    pub fn new(client: IntegrationEdgeClient) -> Self {
        Self { client }
    }

    fn build_request(ctx: FetchLinkContext<'_>, operation: EdgeOperation) -> EdgeExecuteRequest {
        EdgeExecuteRequest {
            correlation_id: ctx.correlation_id.to_owned(),
            provider_id: ctx.provider_id.to_owned(),
            scope_key: Some(ctx.scope.canonical_id.clone()),
            credential: ctx.credential.clone(),
            operation,
        }
    }

    async fn execute_op(
        &self,
        ctx: FetchLinkContext<'_>,
        operation: EdgeOperation,
    ) -> Result<EdgeOperationResult, IntakeError> {
        let req = Self::build_request(ctx, operation);
        let resp = self
            .client
            .execute(&req)
            .await
            .map_err(IntakeError::from_edge_client_error)?;
        Ok(resp.result)
    }

    async fn download_attachment_inner(
        &self,
        ctx: FetchLinkContext<'_>,
        attachment: &ExternalAttachmentRef,
        max_bytes: u64,
        destination: &ManagedAttachmentTarget,
    ) -> Result<DownloadedAttachmentBytes, IntakeError> {
        let cap = max_bytes.min(ATTACHMENT_MAX_BYTES);
        let op = EdgeOperation::DownloadAttachment {
            scope: ctx.scope.clone(),
            attachment: attachment.clone(),
            max_bytes: cap,
            destination: destination.clone(),
            use_egress_stream: false,
        };
        if matches!(destination, ManagedAttachmentTarget::BridgeResponse) {
            let req = Self::build_request(ctx, op);
            let (metadata, bytes) = self
                .client
                .download_attachment_bytes(&req, cap)
                .await
                .map_err(IntakeError::from_edge_client_error)?;
            return Ok(DownloadedAttachmentBytes {
                metadata,
                bytes: Some(bytes),
            });
        }
        match self.execute_op(ctx, op).await? {
            EdgeOperationResult::DownloadAttachment(metadata) => Ok(DownloadedAttachmentBytes {
                metadata,
                bytes: None,
            }),
            _ => Err(IntakeError::EdgeUnavailable(
                "edge returned unexpected response for download_attachment".to_owned(),
            )),
        }
    }
}

impl EdgeItemFetcher for EdgeClientFetcher {
    fn list_changed_items<'a>(
        &'a self,
        ctx: FetchLinkContext<'a>,
        cursor: &'a LinkCursorState,
        filters: &'a LinkFilterConfig,
        limit: u32,
    ) -> IntakeFuture<'a, Result<ChangedItemsPage, IntakeError>> {
        Box::pin(async move {
            let op = EdgeOperation::ListChangedItems {
                scope: ctx.scope.clone(),
                cursor: cursor.clone(),
                filters: filters.clone(),
                limit,
            };
            match self.execute_op(ctx, op).await? {
                EdgeOperationResult::ListChangedItems(page) => Ok(page),
                _ => Err(IntakeError::EdgeUnavailable(
                    "edge returned unexpected response for list_changed_items".to_owned(),
                )),
            }
        })
    }

    fn fetch_item_full<'a>(
        &'a self,
        ctx: FetchLinkContext<'a>,
        external_id: &'a str,
    ) -> IntakeFuture<'a, Result<ExternalItem, IntakeError>> {
        Box::pin(async move {
            let op = EdgeOperation::FetchItemFull {
                scope: ctx.scope.clone(),
                external_id: external_id.to_owned(),
            };
            match self.execute_op(ctx, op).await? {
                EdgeOperationResult::FetchItemFull(item) => Ok(*item),
                _ => Err(IntakeError::EdgeUnavailable(
                    "edge returned unexpected response for fetch_item_full".to_owned(),
                )),
            }
        })
    }

    fn download_attachment<'a>(
        &'a self,
        ctx: FetchLinkContext<'a>,
        attachment: &'a ExternalAttachmentRef,
        max_bytes: u64,
        destination: &'a ManagedAttachmentTarget,
    ) -> IntakeFuture<'a, Result<DownloadedAttachmentBytes, IntakeError>> {
        Box::pin(self.download_attachment_inner(ctx, attachment, max_bytes, destination))
    }
}
