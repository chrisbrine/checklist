//! Provider-neutral `IssueSource` trait and edge request/response contracts (§1.4).

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::error::SourceError;
use crate::manifest::{CredentialKind, IntegrationProviderManifest};
use crate::mapping::default_map_item_to_draft;
use crate::model::{
    DownloadedAttachment, ExternalAction, ExternalActionReceipt, ExternalAttachmentRef,
    ExternalItem, ExternalItemSummary, ExternalScope, LinkCursorState, LinkFilterConfig,
    LinkMappingConfig, MappedDraftFields,
};
use crate::time_serde;

/// Dyn-compatible `Send` boxed future returned by async `IssueSource` and `AttachmentSink` methods.
pub type SourceFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Default 8 MiB API JSON response cap enforced by `checklist-integration-edge` (§8.2).
pub const DEFAULT_MAX_RESPONSE_BYTES: u64 = 8 * 1024 * 1024;
/// Per-file attachment stream cap (25 MiB, §4.3, §8.2).
pub const ATTACHMENT_MAX_BYTES: u64 = 25 * 1024 * 1024;
/// Per-ticket downloaded attachment total cap (100 MiB, §4.3).
pub const TICKET_ATTACHMENTS_MAX_BYTES: u64 = 100 * 1024 * 1024;
/// Maximum number of downloaded attachments per ticket excluding `external-snapshot.json` (§4.3).
pub const TICKET_MAX_ATTACHMENTS: usize = 20;
/// Maximum UTF-8 byte size for `external-snapshot.json` (16 MiB, §4.3).
pub const SNAPSHOT_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// Per-request execution context supplied by `checklist-integration-edge` (§1.4).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EdgeRequestContext {
    pub correlation_id: String,
    pub host: String,
    #[serde(with = "time_serde")]
    pub observed_at: OffsetDateTime,
    pub max_response_bytes: u64,
}

/// Decrypted or vault-resolved credential held strictly in memory inside the edge (§1.4, §8.2).
#[derive(Clone, Eq, PartialEq)]
pub struct ResolvedCredential {
    pub kind: CredentialKind,
    secret: String,
    pub host: String,
    pub account_hint: Option<String>,
    pub expires_at: Option<OffsetDateTime>,
}

impl ResolvedCredential {
    /// Construct a credential whose secret is redacted in `Debug` output.
    pub fn new(kind: CredentialKind, secret: impl Into<String>, host: impl Into<String>) -> Self {
        Self {
            kind,
            secret: secret.into(),
            host: host.into(),
            account_hint: None,
            expires_at: None,
        }
    }

    /// Borrow the raw secret strictly inside an edge adapter request path.
    pub fn secret(&self) -> &str {
        &self.secret
    }
}

impl fmt::Debug for ResolvedCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedCredential")
            .field("kind", &self.kind)
            .field("secret", &"[REDACTED]")
            .field("host", &self.host)
            .field("account_hint", &self.account_hint)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Validated account identity and permissions reported by `validate_credential` (§1.4).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ValidatedAccount {
    pub account_display: String,
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_api_host: Option<String>,
    #[serde(default)]
    pub granted_scopes: Vec<String>,
    #[serde(default)]
    pub missing_permissions: Vec<String>,
    pub permission_summary: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time_serde::option"
    )]
    pub expires_at: Option<OffsetDateTime>,
}

/// Account memberships and reachable owners when organization is absent, otherwise its scopes.
/// Cursors are adapter-local. Only the API opens and seals client continuations.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopeDiscovery {
    pub organization: Option<String>,
    pub query: Option<String>,
    pub cursor: Option<String>,
    pub limit: u32,
}

/// Paginated list of external scopes visible to a credential (§1.4).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopePage {
    pub scopes: Vec<ExternalScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

/// Request arguments for `IssueSource::list_changed_items` (§1.4).
#[derive(Clone, Copy, Debug)]
pub struct ChangedItemsRequest<'a> {
    pub scope: &'a ExternalScope,
    pub cursor: &'a LinkCursorState,
    pub filters: &'a LinkFilterConfig,
    pub limit: u32,
}

/// Request arguments for `IssueSource::download_attachment` (§1.4).
#[derive(Clone, Copy, Debug)]
pub struct AttachmentDownloadRequest<'a> {
    pub scope: &'a ExternalScope,
    pub attachment: &'a ExternalAttachmentRef,
    pub max_bytes: u64,
}

/// Paginated list of changed items returned by `list_changed_items` (§1.4, §3.3).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChangedItemsPage {
    pub items: Vec<ExternalItemSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub has_more: bool,
    #[serde(default)]
    pub not_modified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time_serde::option"
    )]
    pub high_water_updated_at: Option<OffsetDateTime>,
}

/// HTTP headers delivered to `parse_webhook_nudge` with case-insensitive lookup.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct WebhookHeaders {
    pub entries: BTreeMap<String, String>,
}

impl WebhookHeaders {
    /// Insert a header normalized to lowercase ASCII.
    pub fn insert(&mut self, name: impl AsRef<str>, value: impl Into<String>) {
        self.entries
            .insert(name.as_ref().to_ascii_lowercase(), value.into());
    }

    /// Look up a header case-insensitively.
    pub fn get(&self, name: &str) -> Option<&str> {
        let lower = name.to_ascii_lowercase();
        self.entries.get(&lower).map(String::as_str)
    }
}

/// Verified webhook nudge signaling that Checklist should start or join a check (§1.4, §8.3).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WebhookNudge {
    pub provider_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_scope: Option<String>,
    pub event_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_id: Option<String>,
}

/// Bounded streaming sink receiving downloaded attachment bytes (§1.4).
pub trait AttachmentSink: Send {
    /// Append one downloaded byte chunk to the sink.
    fn write_chunk<'a>(&'a mut self, chunk: &'a [u8]) -> SourceFuture<'a, Result<(), SourceError>>;

    /// Finalize the stream after the last chunk is written.
    fn finish(&mut self) -> SourceFuture<'_, Result<(), SourceError>> {
        Box::pin(async { Ok(()) })
    }
}

/// In-memory `AttachmentSink` enforcing a hard `max_bytes` ceiling.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundedMemorySink {
    filename: String,
    max_bytes: u64,
    bytes: Vec<u8>,
    finished: bool,
}

impl BoundedMemorySink {
    /// Create a bounded in-memory sink for `filename` capped at `max_bytes`.
    pub fn new(filename: impl Into<String>, max_bytes: u64) -> Self {
        Self {
            filename: filename.into(),
            max_bytes,
            bytes: Vec::new(),
            finished: false,
        }
    }

    /// Accumulated bytes written so far.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// True once `finish` completed.
    pub const fn is_finished(&self) -> bool {
        self.finished
    }

    fn push_chunk(&mut self, chunk: &[u8]) -> Result<(), SourceError> {
        let observed = (self.bytes.len() as u64).saturating_add(chunk.len() as u64);
        if observed > self.max_bytes {
            return Err(SourceError::AttachmentTooLarge {
                filename: self.filename.clone(),
                max_bytes: self.max_bytes,
                observed_bytes: Some(observed),
            });
        }
        self.bytes.extend_from_slice(chunk);
        Ok(())
    }
}

impl AttachmentSink for BoundedMemorySink {
    fn write_chunk<'a>(&'a mut self, chunk: &'a [u8]) -> SourceFuture<'a, Result<(), SourceError>> {
        Box::pin(async move { self.push_chunk(chunk) })
    }

    fn finish(&mut self) -> SourceFuture<'_, Result<(), SourceError>> {
        Box::pin(async move {
            self.finished = true;
            Ok(())
        })
    }
}

/// Provider-neutral contract implemented by every external issue adapter (§1.4).
pub trait IssueSource: Send + Sync {
    /// Immutable validated manifest describing this provider.
    fn manifest(&self) -> &IntegrationProviderManifest;

    /// Validate a credential and report account display identity, scopes and missing permissions.
    fn validate_credential<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
    ) -> SourceFuture<'a, Result<ValidatedAccount, SourceError>>;

    /// List external scopes visible to `credential` (paginated, optional search query).
    fn list_scopes<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        query: Option<&'a str>,
        cursor: Option<&'a str>,
        limit: u32,
    ) -> SourceFuture<'a, Result<ScopePage, SourceError>>;

    /// Supply a bounded page for edge projection. By default use authenticated repositories
    /// without global search. The edge restricts rows to exact owners before returning them.
    fn discover_scopes<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        request: &'a ScopeDiscovery,
    ) -> SourceFuture<'a, Result<ScopePage, SourceError>> {
        let cursor = request.cursor.as_deref();
        self.list_scopes(ctx, credential, None, cursor, request.limit)
    }

    /// List items changed since `request.cursor` (paged, bounded, excluding PRs on code hosts).
    fn list_changed_items<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        request: ChangedItemsRequest<'a>,
    ) -> SourceFuture<'a, Result<ChangedItemsPage, SourceError>>;

    /// Fetch one external item in full (metadata, comments, timeline, attachments, raw payloads).
    fn fetch_item_full<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        scope: &'a ExternalScope,
        external_id: &'a str,
    ) -> SourceFuture<'a, Result<ExternalItem, SourceError>>;

    /// Stream one allowlisted attachment into `sink` bounded by `request.max_bytes`.
    fn download_attachment<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        request: AttachmentDownloadRequest<'a>,
        sink: &'a mut dyn AttachmentSink,
    ) -> SourceFuture<'a, Result<DownloadedAttachment, SourceError>>;

    /// Apply a write-back action idempotently using `action.idempotency_marker`.
    fn apply_action<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        scope: &'a ExternalScope,
        external_id: &'a str,
        action: &'a ExternalAction,
    ) -> SourceFuture<'a, Result<ExternalActionReceipt, SourceError>>;

    /// Verify and parse an optional webhook nudge. Default returns `ActionUnsupported`.
    fn parse_webhook_nudge(
        &self,
        _headers: &WebhookHeaders,
        _body: &[u8],
        _secret: &[u8],
    ) -> Result<WebhookNudge, SourceError> {
        Err(SourceError::ActionUnsupported("webhook_nudge"))
    }

    /// Map a normalized `ExternalItem` into Draft ticket fields (overridable per provider).
    fn map_item_to_draft(
        &self,
        item: &ExternalItem,
        link: &LinkMappingConfig,
    ) -> MappedDraftFields {
        default_map_item_to_draft(item, link)
    }
}
