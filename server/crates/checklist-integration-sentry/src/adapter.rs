//! `SentryIssueSource` implementing `checklist_integration_core::IssueSource`.

mod actions;
mod assemble;
mod attachments;
mod fetch;
mod intake;
mod resolve;
mod scopes;
mod validate;

use std::collections::BTreeMap;
use std::sync::RwLock;

use checklist_integration_core::{
    AttachmentDownloadRequest, AttachmentSink, ChangedItemsPage, ChangedItemsRequest,
    DownloadedAttachment, EdgeRequestContext, ExternalAction, ExternalActionReceipt, ExternalItem,
    ExternalScope, IntegrationProviderManifest, IssueSource, LinkMappingConfig, MappedDraftFields,
    NormalizedExternalState, ResolvedCredential, ScopePage, SourceError, SourceFuture,
    ValidatedAccount,
};
use reqwest::Client;

use crate::api::SentryOrganization;
use crate::config::SentryConfig;
use crate::http::SentryHttp;
use crate::http::errors::ErrorContext;
use crate::manifest::{SENTRY_DEFAULT_HOST, sentry_manifest};
use crate::mapping::map_sentry_item_to_draft;

const MAX_CACHED_REGIONS: usize = 256;

/// Sentry (`sentry.io`) API v0 adapter implementing `IssueSource` (`CL-753`).
pub struct SentryIssueSource {
    manifest: IntegrationProviderManifest,
    http: SentryHttp,
    region_cache: RwLock<BTreeMap<String, String>>,
}

impl Default for SentryIssueSource {
    fn default() -> Self {
        Self::new()
    }
}

impl SentryIssueSource {
    /// Construct a production `SentryIssueSource` targeting `sentry.io` and regional `*.sentry.io` hosts.
    pub fn new() -> Self {
        Self::with_config(SentryConfig::default())
    }

    /// Construct a `SentryIssueSource` with explicit transport configuration (timeouts or mock base URLs).
    pub fn with_config(config: SentryConfig) -> Self {
        let manifest = sentry_manifest();
        let http = SentryHttp::new(config, manifest.clone());
        Self {
            manifest,
            http,
            region_cache: RwLock::new(BTreeMap::new()),
        }
    }

    /// Construct a `SentryIssueSource` backed by a caller-supplied `reqwest::Client`
    /// (e.g. the edge's SSRF-guarded public CA client).
    pub fn with_client(config: SentryConfig, client: Client) -> Self {
        let manifest = sentry_manifest();
        let http = SentryHttp::with_client(config, client, manifest.clone());
        Self {
            manifest,
            http,
            region_cache: RwLock::new(BTreeMap::new()),
        }
    }

    pub(crate) fn cache_region(&self, org_slug: &str, region_host: &str) {
        let key = org_slug.trim().to_ascii_lowercase();
        let val = region_host.trim().to_ascii_lowercase();
        if key.is_empty() || val.is_empty() {
            return;
        }
        let Ok(mut guard) = self.region_cache.write() else {
            return;
        };
        if guard.len() >= MAX_CACHED_REGIONS && !guard.contains_key(&key) {
            guard.clear();
        }
        guard.insert(key, val);
    }

    pub(crate) fn cached_region(&self, org_slug: &str) -> Option<String> {
        let key = org_slug.trim().to_ascii_lowercase();
        self.region_cache
            .read()
            .ok()
            .and_then(|guard| guard.get(&key).cloned())
    }

    pub(crate) fn control_host(&self, ctx: &EdgeRequestContext) -> Result<String, SourceError> {
        let host = if ctx.host.trim().is_empty() {
            SENTRY_DEFAULT_HOST
        } else {
            ctx.host.trim()
        };
        self.http.validate_host(host)
    }

    pub(crate) async fn resolve_region_host(
        &self,
        ctx: &EdgeRequestContext,
        credential: &ResolvedCredential,
        scope_host: Option<&str>,
        org_slug: &str,
    ) -> Result<String, SourceError> {
        if let Some(explicit) = explicit_region_host(scope_host, ctx, credential) {
            return self.http.validate_host(&explicit);
        }
        if let Some(cached) = self.cached_region(org_slug) {
            return Ok(cached);
        }
        let (_, region_host) = self.discover_org(ctx, credential, Some(org_slug)).await?;
        Ok(region_host)
    }

    pub(crate) async fn discover_org(
        &self,
        ctx: &EdgeRequestContext,
        credential: &ResolvedCredential,
        preferred_slug: Option<&str>,
    ) -> Result<(SentryOrganization, String), SourceError> {
        let control = self.control_host(ctx)?;
        let resp = self
            .http
            .get_json::<Vec<SentryOrganization>>(
                ctx,
                credential,
                &control,
                "/api/0/organizations/",
                ErrorContext::Credential {
                    required_permission: "Organization: read",
                },
            )
            .await?;
        let org = select_organization(resp.value, preferred_slug).ok_or_else(|| {
            SourceError::PermissionMissing {
                missing_permissions: vec!["Organization: read".to_owned()],
                message: "Sentry token cannot access any organization".to_owned(),
            }
        })?;
        let region_host = match org
            .links
            .as_ref()
            .and_then(|links| links.region_url.as_deref())
            .filter(|url| !url.trim().is_empty())
        {
            Some(url) => self.http.extract_validated_region_host(url)?,
            None => SENTRY_DEFAULT_HOST.to_owned(),
        };
        self.cache_region(&org.slug, &region_host);
        Ok((org, region_host))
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
        && !segment.contains(['/', '\\', '?', '#'])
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

fn explicit_region_host(
    scope_host: Option<&str>,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
) -> Option<String> {
    [
        scope_host,
        Some(ctx.host.as_str()),
        Some(credential.host.as_str()),
    ]
    .into_iter()
    .flatten()
    .map(|candidate| candidate.trim().to_ascii_lowercase())
    .find(|host| !host.is_empty() && host != SENTRY_DEFAULT_HOST)
}

fn select_organization(
    orgs: Vec<SentryOrganization>,
    preferred_slug: Option<&str>,
) -> Option<SentryOrganization> {
    if let Some(target) = preferred_slug.map(str::trim).filter(|s| !s.is_empty())
        && let Some(matched) = orgs
            .iter()
            .find(|org| org.slug.eq_ignore_ascii_case(target))
            .cloned()
    {
        return Some(matched);
    }
    orgs.into_iter().next()
}
