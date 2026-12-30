//! Provider-neutral external issue integration framework (`docs/external-integrations.md` §1).
//!
//! Zero network I/O and zero SQL live in this crate. Real provider adapters
//! (`checklist-integration-github`, `checklist-integration-sentry`, `checklist-integration-gitea`)
//! implement `IssueSource`, register into `IntegrationProviderRegistry`, and qualify against
//! `conformance::ConformanceSuite`.

pub mod conformance;
pub mod edge_helpers;
pub mod error;
pub mod fake;
pub mod manifest;
pub mod mapping;
pub mod model;
mod provider_http;
pub mod registry;
pub mod source;
pub mod text;
mod time_serde;
pub mod transport;

pub use error::{
    IntegrationReasonCode, IntegrationRefusalCode, ReasonScope, RegistryValidationError,
    SourceError,
};
pub use fake::{
    FakeAttachmentBehavior, FakeCredentialBehavior, FakeIssueSource, FakeItemRecord,
    FakeSourceConfig,
};
pub use manifest::{
    ApiVersionPin, CredentialKind, DisplayNoun, HostMode, IntegrationProviderManifest,
    ProviderActionDescriptor, ProviderCapabilities, ProviderCapability, ProviderCategory,
    ProviderHostConfig, ProviderPermission, REGISTRY_VERSION, RateLimitHints, SettingsPageTemplate,
    SetupInputField, SetupInputKind, SetupMethodDescriptor, SetupMethodKind,
};
pub use mapping::default_map_item_to_draft;
pub use model::{
    ActionAppliedVia, ActionReceiptState, BugStarterFields, CURSOR_OVERLAP_SECONDS,
    DownloadedAttachment, ExternalAction, ExternalActionKind, ExternalActionReceipt, ExternalActor,
    ExternalAttachmentRef, ExternalComment, ExternalItem, ExternalItemCounts,
    ExternalItemLastReceipt, ExternalItemPlannedActions, ExternalItemRef, ExternalItemRefContext,
    ExternalItemRelation, ExternalItemSummary, ExternalScope, ExternalTimelineRef,
    ExternalVisibility, LinkCursorState, LinkFilterConfig, LinkMappingConfig, MappedDraftFields,
    NormalizedExternalState, ProjectedExternalState, ResolvePreference, StartMode, TicketKind,
    TicketPriority,
};
pub use provider_http::{OutboundAttachment, ProviderHttp};
pub use registry::{IntegrationProviderRegistry, IntegrationProviderRegistryBuilder};
pub use source::{
    ATTACHMENT_MAX_BYTES, AttachmentDownloadRequest, AttachmentSink, BoundedMemorySink,
    ChangedItemsPage, ChangedItemsRequest, DEFAULT_MAX_RESPONSE_BYTES, EdgeRequestContext,
    IssueSource, ResolvedCredential, SNAPSHOT_MAX_BYTES, ScopePage, SourceFuture,
    TICKET_ATTACHMENTS_MAX_BYTES, TICKET_MAX_ATTACHMENTS, ValidatedAccount, WebhookHeaders,
    WebhookNudge,
};
pub use text::{
    ACTIVITY_NOTE_MAX_BYTES, ACTIVITY_TRUNCATION_NOTICE, BRIEF_MAX_BYTES, BRIEF_TRUNCATION_NOTICE,
    EXTERNAL_NOTE_MAX_BYTES, MarkerStyle, PublicSafetyViolation, TITLE_MAX_BYTES,
    UNTRUSTED_BLOCK_END, UNTRUSTED_BLOCK_START, append_idempotency_marker, build_untrusted_block,
    contains_raw_credential, format_idempotency_marker, has_idempotency_marker,
    normalize_ticket_title, parse_idempotency_marker, parse_issue_form_sections,
    render_import_header, truncate_activity_note_16k, truncate_brief_64k, truncate_utf8_bytes,
    validate_public_safe_comment,
};
pub use transport::{OutboundHttp, OutboundHttpRequest, OutboundHttpResponse};
