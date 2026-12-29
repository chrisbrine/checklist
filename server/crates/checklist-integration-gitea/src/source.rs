//! `GiteaIssueSource` implementing `checklist_integration_core::IssueSource`.

mod discovery;

use std::sync::Arc;

use checklist_integration_core::source::ScopeDiscovery;
use checklist_integration_core::{
    AttachmentDownloadRequest, AttachmentSink, ChangedItemsPage, ChangedItemsRequest,
    DownloadedAttachment, EdgeRequestContext, ExternalAction, ExternalActionReceipt, ExternalItem,
    ExternalScope, IntegrationProviderManifest, IssueSource, OutboundHttp, ResolvedCredential,
    ScopePage, SourceError, SourceFuture, ValidatedAccount, WebhookHeaders, WebhookNudge,
};

use crate::actions::execute_gitea_action;
use crate::attachments::stream_gitea_attachment;
use crate::config::GiteaClientConfig;
use crate::http::GiteaTransport;
use crate::intake::{
    fetch_gitea_item_full, list_gitea_changed_items, list_gitea_scopes, validate_gitea_credential,
};
use crate::manifest::gitea_manifest;
use crate::webhook::verify_gitea_webhook_signature;

/// Gitea REST API `/api/v1` provider adapter implementing `IssueSource`.
pub struct GiteaIssueSource {
    transport: GiteaTransport,
}

impl GiteaIssueSource {
    /// Construct a `GiteaIssueSource` using default timeouts and configurable host routing.
    pub fn new() -> Result<Self, SourceError> {
        Self::with_config(GiteaClientConfig::default())
    }

    /// Construct a `GiteaIssueSource` with custom timeouts, optional Fleet CA PEM, or mock origin.
    pub fn with_config(config: GiteaClientConfig) -> Result<Self, SourceError> {
        let client = GiteaTransport::build_client(&config)?;
        let transport = GiteaTransport::new(config, client, gitea_manifest());
        Ok(Self { transport })
    }

    /// Construct a `GiteaIssueSource` backed by the edge's hardened `OutboundHttp` executor.
    pub fn with_outbound(config: GiteaClientConfig, outbound: Arc<dyn OutboundHttp>) -> Self {
        let transport = GiteaTransport::with_outbound(config, outbound, gitea_manifest());
        Self { transport }
    }
}

impl IssueSource for GiteaIssueSource {
    fn manifest(&self) -> &IntegrationProviderManifest {
        &self.transport.manifest
    }

    fn validate_credential<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
    ) -> SourceFuture<'a, Result<ValidatedAccount, SourceError>> {
        Box::pin(validate_gitea_credential(&self.transport, ctx, credential))
    }

    fn list_scopes<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        query: Option<&'a str>,
        cursor: Option<&'a str>,
        limit: u32,
    ) -> SourceFuture<'a, Result<ScopePage, SourceError>> {
        Box::pin(list_gitea_scopes(
            &self.transport,
            ctx,
            credential,
            query,
            cursor,
            limit,
        ))
    }

    fn discover_scopes<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        request: &'a ScopeDiscovery,
    ) -> SourceFuture<'a, Result<ScopePage, SourceError>> {
        Box::pin(async move { discovery::list(&self.transport, ctx, credential, request).await })
    }

    fn list_changed_items<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        request: ChangedItemsRequest<'a>,
    ) -> SourceFuture<'a, Result<ChangedItemsPage, SourceError>> {
        Box::pin(list_gitea_changed_items(
            &self.transport,
            ctx,
            credential,
            request,
        ))
    }

    fn fetch_item_full<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        scope: &'a ExternalScope,
        external_id: &'a str,
    ) -> SourceFuture<'a, Result<ExternalItem, SourceError>> {
        Box::pin(fetch_gitea_item_full(
            &self.transport,
            ctx,
            credential,
            scope,
            external_id,
        ))
    }

    fn download_attachment<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        request: AttachmentDownloadRequest<'a>,
        sink: &'a mut dyn AttachmentSink,
    ) -> SourceFuture<'a, Result<DownloadedAttachment, SourceError>> {
        Box::pin(async move {
            let host = self.transport.resolve_host(ctx, credential)?;
            stream_gitea_attachment(
                &self.transport,
                ctx,
                &host,
                credential.secret(),
                request,
                sink,
            )
            .await
        })
    }

    fn apply_action<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        scope: &'a ExternalScope,
        external_id: &'a str,
        action: &'a ExternalAction,
    ) -> SourceFuture<'a, Result<ExternalActionReceipt, SourceError>> {
        Box::pin(execute_gitea_action(
            &self.transport,
            ctx,
            credential,
            scope,
            external_id,
            action,
        ))
    }

    fn parse_webhook_nudge(
        &self,
        headers: &WebhookHeaders,
        body: &[u8],
        secret: &[u8],
    ) -> Result<WebhookNudge, SourceError> {
        verify_gitea_webhook_signature(headers, body, secret)
    }
}
