//! Deterministic in-memory `IssueSource` implementation for offline conformance and adapter tests (§1.6).

mod config;
mod helpers;
mod query;

use std::sync::Mutex;

use crate::error::SourceError;
use crate::manifest::IntegrationProviderManifest;
use crate::model::{
    DownloadedAttachment, ExternalAction, ExternalActionReceipt, ExternalItem, ExternalScope,
};
use crate::source::{
    AttachmentDownloadRequest, AttachmentSink, ChangedItemsPage, ChangedItemsRequest,
    EdgeRequestContext, IssueSource, ResolvedCredential, ScopePage, SourceFuture, ValidatedAccount,
    WebhookHeaders, WebhookNudge,
};
use crate::text::MarkerStyle;

pub use config::{
    FakeAttachmentBehavior, FakeCredentialBehavior, FakeItemRecord, FakeSourceConfig,
};

struct FakeSourceState {
    config: FakeSourceConfig,
    action_seq: u64,
}

/// In-memory provider-neutral fake implementing `IssueSource` with zero network I/O (§1.1, §1.6).
pub struct FakeIssueSource {
    manifest: IntegrationProviderManifest,
    state: Mutex<FakeSourceState>,
}

impl FakeIssueSource {
    /// Construct a new deterministic `FakeIssueSource` with the given manifest and seed config.
    pub fn new(manifest: IntegrationProviderManifest, config: FakeSourceConfig) -> Self {
        Self {
            manifest,
            state: Mutex::new(FakeSourceState {
                config,
                action_seq: 0,
            }),
        }
    }

    fn marker_style(config: &FakeSourceConfig) -> MarkerStyle {
        if config.use_bracketed_marker {
            MarkerStyle::Bracketed
        } else {
            MarkerStyle::HtmlComment
        }
    }

    fn lock_state(&self) -> Result<std::sync::MutexGuard<'_, FakeSourceState>, SourceError> {
        self.state
            .lock()
            .map_err(|_| SourceError::ProviderUnreachable {
                status: None,
                message: "fake source lock poisoned".to_owned(),
            })
    }

    fn validate_credential_sync(
        &self,
        credential: &ResolvedCredential,
    ) -> Result<ValidatedAccount, SourceError> {
        let guard = self.lock_state()?;
        helpers::check_credential(&guard.config, credential)
    }

    fn list_scopes_sync(
        &self,
        credential: &ResolvedCredential,
        query_text: Option<&str>,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<ScopePage, SourceError> {
        let guard = self.lock_state()?;
        helpers::check_credential(&guard.config, credential)?;
        let offset = query::parse_offset(cursor)?;
        let page_size = query::clamp_limit(limit, self.manifest.rate_limit_hints.default_page_size);
        let needle = query_text.map(|q| q.trim().to_ascii_lowercase());
        let filtered: Vec<ExternalScope> = guard
            .config
            .scopes
            .iter()
            .filter(|scope| query::matches_scope_query(scope, needle.as_deref()))
            .cloned()
            .collect();
        Ok(query::paginate_scopes(filtered, offset, page_size))
    }

    fn list_changed_items_sync(
        &self,
        credential: &ResolvedCredential,
        request: ChangedItemsRequest<'_>,
    ) -> Result<ChangedItemsPage, SourceError> {
        let guard = self.lock_state()?;
        helpers::check_credential(&guard.config, credential)?;
        helpers::check_rate_limit(&guard.config, request.scope)?;
        let records = helpers::scope_records(&guard.config, request.scope)?;
        let etag = guard
            .config
            .scope_etags
            .get(&request.scope.canonical_id)
            .cloned();
        let etag_hit = self.manifest.capabilities.conditional_etag
            && etag.is_some()
            && request.cursor.etag == etag
            && request.cursor.opaque_cursor.is_none();
        if etag_hit {
            return Ok(ChangedItemsPage {
                items: Vec::new(),
                next_cursor: None,
                has_more: false,
                not_modified: true,
                etag,
                high_water_updated_at: request.cursor.since_timestamp,
            });
        }
        let offset = query::parse_offset(request.cursor.opaque_cursor.as_deref())?;
        let page_size = query::clamp_limit(
            request.limit,
            self.manifest.rate_limit_hints.default_page_size,
        );
        let summaries = query::collect_changed_summaries(
            records,
            self.manifest.category,
            request.cursor.effective_since(),
            request.filters,
        );
        Ok(query::paginate_items(summaries, offset, page_size, etag))
    }

    fn fetch_item_full_sync(
        &self,
        ctx: &EdgeRequestContext,
        credential: &ResolvedCredential,
        scope: &ExternalScope,
        external_id: &str,
    ) -> Result<ExternalItem, SourceError> {
        let guard = self.lock_state()?;
        helpers::check_credential(&guard.config, credential)?;
        helpers::check_rate_limit(&guard.config, scope)?;
        let record = helpers::find_record(&guard.config, scope, external_id)?;
        let mut item = record.item.clone();
        item.observed_at = ctx.observed_at;
        Ok(item)
    }

    fn resolve_download_payload(
        &self,
        ctx: &EdgeRequestContext,
        credential: &ResolvedCredential,
        request: AttachmentDownloadRequest<'_>,
    ) -> Result<Vec<u8>, SourceError> {
        let guard = self.lock_state()?;
        helpers::check_credential(&guard.config, credential)?;
        helpers::check_rate_limit(&guard.config, request.scope)?;
        helpers::resolve_attachment_bytes(&self.manifest, &guard.config, ctx, request)
    }

    fn apply_action_sync(
        &self,
        ctx: &EdgeRequestContext,
        credential: &ResolvedCredential,
        scope: &ExternalScope,
        external_id: &str,
        action: &ExternalAction,
    ) -> Result<ExternalActionReceipt, SourceError> {
        if !self.manifest.capabilities.supports_action(action.kind) {
            return Err(SourceError::ActionUnsupported("action_kind"));
        }
        let mut guard = self.lock_state()?;
        helpers::check_credential(&guard.config, credential)?;
        helpers::check_rate_limit(&guard.config, scope)?;
        let style = Self::marker_style(&guard.config);
        guard.action_seq += 1;
        let seq = guard.action_seq;
        let record = helpers::find_record_mut(&mut guard.config, scope, external_id)?;
        Ok(helpers::apply_record_action(
            &self.manifest,
            record,
            action,
            style,
            ctx.observed_at,
            seq,
        ))
    }
}

impl IssueSource for FakeIssueSource {
    fn manifest(&self) -> &IntegrationProviderManifest {
        &self.manifest
    }

    fn validate_credential<'a>(
        &'a self,
        _ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
    ) -> SourceFuture<'a, Result<ValidatedAccount, SourceError>> {
        Box::pin(async move { self.validate_credential_sync(credential) })
    }

    fn list_scopes<'a>(
        &'a self,
        _ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        query: Option<&'a str>,
        cursor: Option<&'a str>,
        limit: u32,
    ) -> SourceFuture<'a, Result<ScopePage, SourceError>> {
        Box::pin(async move { self.list_scopes_sync(credential, query, cursor, limit) })
    }

    fn list_changed_items<'a>(
        &'a self,
        _ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        request: ChangedItemsRequest<'a>,
    ) -> SourceFuture<'a, Result<ChangedItemsPage, SourceError>> {
        Box::pin(async move { self.list_changed_items_sync(credential, request) })
    }

    fn fetch_item_full<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        scope: &'a ExternalScope,
        external_id: &'a str,
    ) -> SourceFuture<'a, Result<ExternalItem, SourceError>> {
        Box::pin(async move { self.fetch_item_full_sync(ctx, credential, scope, external_id) })
    }

    fn download_attachment<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        request: AttachmentDownloadRequest<'a>,
        sink: &'a mut dyn AttachmentSink,
    ) -> SourceFuture<'a, Result<DownloadedAttachment, SourceError>> {
        Box::pin(async move {
            let payload = self.resolve_download_payload(ctx, credential, request)?;
            helpers::stream_to_sink(&payload, request.attachment, request.max_bytes, sink).await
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
        Box::pin(async move { self.apply_action_sync(ctx, credential, scope, external_id, action) })
    }

    fn parse_webhook_nudge(
        &self,
        headers: &WebhookHeaders,
        body: &[u8],
        secret: &[u8],
    ) -> Result<WebhookNudge, SourceError> {
        if !self.manifest.capabilities.webhook_nudge {
            return Err(SourceError::ActionUnsupported("webhook_nudge"));
        }
        let expected = headers
            .get("x-webhook-signature")
            .ok_or(SourceError::WebhookSignatureInvalid)?;
        let expected_secret =
            std::str::from_utf8(secret).map_err(|_| SourceError::WebhookSignatureInvalid)?;
        if expected != expected_secret || body.is_empty() {
            return Err(SourceError::WebhookSignatureInvalid);
        }
        Ok(WebhookNudge {
            provider_id: self.manifest.id.clone(),
            external_scope: headers.get("x-webhook-scope").map(str::to_owned),
            event_kind: headers
                .get("x-webhook-event")
                .unwrap_or("issues")
                .to_owned(),
            delivery_id: headers.get("x-webhook-delivery").map(str::to_owned),
        })
    }
}
