//! `SentryIssueSource` implementing `checklist_integration_core::IssueSource`.

mod actions;
mod assemble;
mod attachments;
mod fetch;
mod intake;
mod organizations;
mod region_cache;
mod resolve;
mod scopes;
mod validate;

use std::sync::Arc;

use checklist_integration_core::source::ScopeDiscovery;
use checklist_integration_core::{
    AttachmentDownloadRequest, AttachmentSink, ChangedItemsPage, ChangedItemsRequest,
    DownloadedAttachment, EdgeRequestContext, ExternalAction, ExternalActionReceipt, ExternalItem,
    ExternalScope, IntegrationProviderManifest, IssueSource, LinkMappingConfig, MappedDraftFields,
    NormalizedExternalState, OutboundHttp, ResolvedCredential, ScopePage, SourceError,
    SourceFuture, ValidatedAccount,
};

use crate::config::SentryConfig;
use crate::http::SentryHttp;
use crate::manifest::sentry_manifest;
use crate::mapping::map_sentry_item_to_draft;
use region_cache::RegionHostCache;

/// Sentry (`sentry.io`) API v0 adapter implementing `IssueSource` (`CL-753`).
pub struct SentryIssueSource {
    manifest: IntegrationProviderManifest,
    http: SentryHttp,
    region_cache: RegionHostCache,
}

impl SentryIssueSource {
    /// Construct a production `SentryIssueSource` targeting `sentry.io` and regional `*.sentry.io` hosts.
    pub fn new() -> Result<Self, SourceError> {
        Self::with_config(SentryConfig::default())
    }

    /// Construct a `SentryIssueSource` with explicit transport configuration (timeouts or mock base URLs).
    pub fn with_config(config: SentryConfig) -> Result<Self, SourceError> {
        let manifest = sentry_manifest();
        let http = SentryHttp::new(config, manifest.clone())?;
        Ok(Self {
            manifest,
            http,
            region_cache: RegionHostCache::default(),
        })
    }

    /// Use the edge's hardened `OutboundHttp` executor (`EgressHttpClient`).
    pub fn with_outbound(config: SentryConfig, outbound: Arc<dyn OutboundHttp>) -> Self {
        let manifest = sentry_manifest();
        let http = SentryHttp::with_outbound(config, outbound, manifest.clone());
        Self {
            manifest,
            http,
            region_cache: RegionHostCache::default(),
        }
    }

    pub(crate) async fn resolve_region_host(
        &self,
        ctx: &EdgeRequestContext,
        credential: &ResolvedCredential,
        _scope_host: Option<&str>,
        org_slug: &str,
    ) -> Result<String, SourceError> {
        if let Some(cached) = self.region_cache.get(credential.secret(), org_slug) {
            return Ok(cached);
        }
        let host = organizations::find(self, ctx, credential, org_slug)
            .await?
            .host;
        self.region_cache
            .insert(credential.secret(), org_slug, host.clone());
        Ok(host)
    }

    pub(crate) fn evict_region_on_error<T>(
        &self,
        credential: &ResolvedCredential,
        org_slug: &str,
        res: &Result<T, SourceError>,
    ) {
        self.region_cache
            .evict_on_error(credential.secret(), org_slug, res);
    }
}

impl IssueSource for SentryIssueSource {
    fn manifest(&self) -> &IntegrationProviderManifest {
        &self.manifest
    }

    fn validate_credential<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
    ) -> SourceFuture<'a, Result<ValidatedAccount, SourceError>> {
        Box::pin(validate::validate_credential(self, ctx, credential))
    }

    fn list_scopes<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        query: Option<&'a str>,
        cursor: Option<&'a str>,
        limit: u32,
    ) -> SourceFuture<'a, Result<ScopePage, SourceError>> {
        Box::pin(scopes::list_scopes(
            self, ctx, credential, query, cursor, limit,
        ))
    }

    fn discover_scopes<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        request: &'a ScopeDiscovery,
    ) -> SourceFuture<'a, Result<ScopePage, SourceError>> {
        Box::pin(scopes::discover(self, ctx, credential, request))
    }

    fn list_changed_items<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        request: ChangedItemsRequest<'a>,
    ) -> SourceFuture<'a, Result<ChangedItemsPage, SourceError>> {
        Box::pin(intake::list_changed_items(self, ctx, credential, request))
    }

    fn fetch_item_full<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        scope: &'a ExternalScope,
        external_id: &'a str,
    ) -> SourceFuture<'a, Result<ExternalItem, SourceError>> {
        Box::pin(fetch::fetch_item_full(
            self,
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
        Box::pin(attachments::download_attachment(
            self, ctx, credential, request, sink,
        ))
    }

    fn apply_action<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        scope: &'a ExternalScope,
        external_id: &'a str,
        action: &'a ExternalAction,
    ) -> SourceFuture<'a, Result<ExternalActionReceipt, SourceError>> {
        Box::pin(actions::apply_action(
            self,
            ctx,
            credential,
            scope,
            external_id,
            action,
        ))
    }

    fn map_item_to_draft(
        &self,
        item: &ExternalItem,
        link: &LinkMappingConfig,
    ) -> MappedDraftFields {
        map_sentry_item_to_draft(item, link)
    }
}

pub(crate) fn parse_scope_slugs(canonical_id: &str) -> Result<(String, String), SourceError> {
    let trimmed = canonical_id.trim();
    let Some((org, project)) = trimmed.split_once('/') else {
        return Err(SourceError::InvalidInput {
            field: "external_scope",
            message: format!("expected Sentry scope 'org/project', got '{canonical_id}'"),
        });
    };
    if !is_safe_slug(org) || !is_safe_slug(project) {
        return Err(SourceError::InvalidInput {
            field: "external_scope",
            message: format!("invalid Sentry org/project slug in '{canonical_id}'"),
        });
    }
    Ok((org.to_owned(), project.to_owned()))
}

pub(crate) fn is_safe_slug(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && !segment.contains(['%', '/', '\\', '?', '#'])
        && !segment.chars().any(|c| c.is_whitespace() || c.is_control())
}

pub(crate) fn map_sentry_state(
    status: &str,
    manifest: &IntegrationProviderManifest,
) -> (NormalizedExternalState, String) {
    let normalized = match status.trim().to_ascii_lowercase().as_str() {
        "unresolved" => NormalizedExternalState::Open,
        "resolved" => NormalizedExternalState::Resolved,
        "ignored" | "archived" => NormalizedExternalState::Ignored,
        _ => NormalizedExternalState::Unknown,
    };
    let label = manifest.state_label(normalized).to_owned();
    (normalized, label)
}
