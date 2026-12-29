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
pub const DEFAULT_MAX_RESPONSE_BYTES: u64 = 8 * 1024 * 1024;
pub const ATTACHMENT_MAX_BYTES: u64 = 25 * 1024 * 1024;
pub const TICKET_ATTACHMENTS_MAX_BYTES: u64 = 100 * 1024 * 1024;
pub const TICKET_MAX_ATTACHMENTS: usize = 20;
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
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopeDiscovery {
    pub organization: Option<String>,
    pub query: Option<String>,
    pub cursor: Option<String>,
    pub limit: u32,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopePage {
    pub scopes: Vec<ExternalScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub has_more: bool,
}
#[derive(Clone, Copy, Debug)]
pub struct ChangedItemsRequest<'a> {
    pub scope: &'a ExternalScope,
    pub cursor: &'a LinkCursorState,
    pub filters: &'a LinkFilterConfig,
    pub limit: u32,
}
#[derive(Clone, Copy, Debug)]
pub struct AttachmentDownloadRequest<'a> {
    pub scope: &'a ExternalScope,
    pub attachment: &'a ExternalAttachmentRef,
    pub max_bytes: u64,
}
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
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct WebhookHeaders {
    pub entries: BTreeMap<String, String>,
}
impl WebhookHeaders {
    pub fn insert(&mut self, name: impl AsRef<str>, value: impl Into<String>) {
        self.entries
            .insert(name.as_ref().to_ascii_lowercase(), value.into());
    }
    pub fn get(&self, name: &str) -> Option<&str> {
        self.entries
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WebhookNudge {
    pub provider_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_scope: Option<String>,
    pub event_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_id: Option<String>,
}
pub trait AttachmentSink: Send {
    fn write_chunk<'a>(&'a mut self, chunk: &'a [u8]) -> SourceFuture<'a, Result<(), SourceError>>;
    fn finish(&mut self) -> SourceFuture<'_, Result<(), SourceError>> {
        Box::pin(async { Ok(()) })
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundedMemorySink {
    filename: String,
    max_bytes: u64,
    bytes: Vec<u8>,
    finished: bool,
}
impl BoundedMemorySink {
    pub fn new(filename: impl Into<String>, max_bytes: u64) -> Self {
        Self {
            filename: filename.into(),
            max_bytes,
            bytes: Vec::new(),
            finished: false,
        }
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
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
    fn manifest(&self) -> &IntegrationProviderManifest;
    fn validate_credential<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
    ) -> SourceFuture<'a, Result<ValidatedAccount, SourceError>>;
    fn list_scopes<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        query: Option<&'a str>,
        cursor: Option<&'a str>,
        limit: u32,
    ) -> SourceFuture<'a, Result<ScopePage, SourceError>>;
    fn discover_scopes<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        request: &'a ScopeDiscovery,
    ) -> SourceFuture<'a, Result<ScopePage, SourceError>> {
        self.list_scopes(
            ctx,
            credential,
            None,
            request.cursor.as_deref(),
            request.limit,
        )
    }
    fn list_changed_items<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        request: ChangedItemsRequest<'a>,
    ) -> SourceFuture<'a, Result<ChangedItemsPage, SourceError>>;
    fn fetch_item_full<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        scope: &'a ExternalScope,
        external_id: &'a str,
    ) -> SourceFuture<'a, Result<ExternalItem, SourceError>>;
    fn download_attachment<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        request: AttachmentDownloadRequest<'a>,
        sink: &'a mut dyn AttachmentSink,
    ) -> SourceFuture<'a, Result<DownloadedAttachment, SourceError>>;
    fn apply_action<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        scope: &'a ExternalScope,
        external_id: &'a str,
        action: &'a ExternalAction,
    ) -> SourceFuture<'a, Result<ExternalActionReceipt, SourceError>>;
    fn parse_webhook_nudge(
        &self,
        _headers: &WebhookHeaders,
        _body: &[u8],
        _secret: &[u8],
    ) -> Result<WebhookNudge, SourceError> {
        Err(SourceError::ActionUnsupported("webhook_nudge"))
    }
    fn map_item_to_draft(
        &self,
        item: &ExternalItem,
        link: &LinkMappingConfig,
    ) -> MappedDraftFields {
        default_map_item_to_draft(item, link)
    }
}
