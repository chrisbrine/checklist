//! Deterministic in-process `EdgeItemFetcher` backed by `IntegrationProviderRegistry`
//! (`IssueSource` adapters such as `FakeIssueSource`).

use std::collections::BTreeMap;
use std::sync::Arc;

use checklist_domain::identity::Digest;
use checklist_integration_core::{
    ATTACHMENT_MAX_BYTES, AttachmentDownloadRequest, BoundedMemorySink, ChangedItemsPage,
    ChangedItemsRequest, DEFAULT_MAX_RESPONSE_BYTES, EdgeRequestContext, ExternalAttachmentRef,
    ExternalItem, IntegrationProviderRegistry, IssueSource, LinkCursorState, LinkFilterConfig,
    ResolvedCredential, SourceError,
};
use checklist_integration_edge::{EdgeCredentialInput, ManagedAttachmentTarget};
use ring::digest;

use crate::error::IntakeError;
use crate::fetcher::{EdgeItemFetcher, FetchLinkContext, IntakeFuture};
use crate::types::DownloadedAttachmentBytes;

type PreparedSourceCall = (Arc<dyn IssueSource>, ResolvedCredential, EdgeRequestContext);

/// Deterministic in-process `EdgeItemFetcher` backed by an `IntegrationProviderRegistry`
/// holding operational `IssueSource` adapters (such as `FakeIssueSource`).
pub struct IssueSourceFetcher {
    registry: Arc<IntegrationProviderRegistry>,
    credentials: BTreeMap<String, ResolvedCredential>,
}

impl IssueSourceFetcher {
    /// Construct an in-process fetcher mapping `connection_id` / `vault_secret_name` to credentials.
    pub fn new(
        registry: Arc<IntegrationProviderRegistry>,
        credentials: BTreeMap<String, ResolvedCredential>,
    ) -> Self {
        Self {
            registry,
            credentials,
        }
    }

    fn prepare_call(&self, ctx: FetchLinkContext<'_>) -> Result<PreparedSourceCall, IntakeError> {
        let source = self
            .registry
            .operational_source(ctx.provider_id)
            .map_err(|code| IntakeError::refusal(code, "provider unavailable"))?;
        let cred = self.resolve_credential(ctx.credential)?;
        let req_ctx = EdgeRequestContext {
            correlation_id: ctx.correlation_id.to_owned(),
            host: ctx.scope.host.clone(),
            observed_at: ctx.observed_at,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
        };
        Ok((source, cred, req_ctx))
    }

    fn resolve_credential(
        &self,
        input: &EdgeCredentialInput,
    ) -> Result<ResolvedCredential, IntakeError> {
        let key = match input {
            EdgeCredentialInput::Ciphertext { connection_id, .. } => connection_id.as_str(),
            EdgeCredentialInput::VaultReference {
                vault_secret_name, ..
            } => vault_secret_name.as_str(),
        };
        self.credentials.get(key).cloned().ok_or_else(|| {
            IntakeError::from_source_error(SourceError::CredentialRejected {
                message: format!("no local credential configured for {key}"),
            })
        })
    }
}

impl EdgeItemFetcher for IssueSourceFetcher {
    fn list_changed_items<'a>(
        &'a self,
        ctx: FetchLinkContext<'a>,
        cursor: &'a LinkCursorState,
        filters: &'a LinkFilterConfig,
        limit: u32,
    ) -> IntakeFuture<'a, Result<ChangedItemsPage, IntakeError>> {
        Box::pin(async move {
            let (source, cred, req_ctx) = self.prepare_call(ctx)?;
            let req = ChangedItemsRequest {
                scope: ctx.scope,
                cursor,
                filters,
                limit,
            };
            source
                .list_changed_items(&req_ctx, &cred, req)
                .await
                .map_err(IntakeError::from_source_error)
        })
    }

    fn fetch_item_full<'a>(
        &'a self,
        ctx: FetchLinkContext<'a>,
        external_id: &'a str,
    ) -> IntakeFuture<'a, Result<ExternalItem, IntakeError>> {
        Box::pin(async move {
            let (source, cred, req_ctx) = self.prepare_call(ctx)?;
            source
                .fetch_item_full(&req_ctx, &cred, ctx.scope, external_id)
                .await
                .map_err(IntakeError::from_source_error)
        })
    }

    fn download_attachment<'a>(
        &'a self,
        ctx: FetchLinkContext<'a>,
        attachment: &'a ExternalAttachmentRef,
        max_bytes: u64,
        destination: &'a ManagedAttachmentTarget,
    ) -> IntakeFuture<'a, Result<DownloadedAttachmentBytes, IntakeError>> {
        Box::pin(async move {
            let (source, cred, req_ctx) = self.prepare_call(ctx)?;
            let cap = max_bytes.min(ATTACHMENT_MAX_BYTES);
            let mut sink = BoundedMemorySink::new(attachment.filename.clone(), cap);
            let req = AttachmentDownloadRequest {
                scope: ctx.scope,
                attachment,
                max_bytes: cap,
            };
            let mut downloaded = source
                .download_attachment(&req_ctx, &cred, req, &mut sink)
                .await
                .map_err(IntakeError::from_source_error)?;
            let hash = digest::digest(&digest::SHA256, sink.bytes());
            let hex = Digest::from_slice(hash.as_ref())
                .map_err(|_| IntakeError::invalid("invalid SHA-256 digest"))?
                .to_string();
            downloaded.bytes_written = sink.bytes().len() as u64;
            downloaded.sha256_hex = Some(hex);
            let bytes = matches!(destination, ManagedAttachmentTarget::BridgeResponse)
                .then(|| sink.bytes().to_vec());
            Ok(DownloadedAttachmentBytes {
                metadata: downloaded,
                bytes,
            })
        })
    }
}
