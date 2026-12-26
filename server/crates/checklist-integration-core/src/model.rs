//! Normalized provider-neutral data models (`docs/external-integrations.md` §1.5).

mod config;
mod projection;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;

use crate::error::IntegrationReasonCode;
use crate::time_serde;

pub use config::{
    BugStarterFields, CURSOR_OVERLAP_SECONDS, LinkCursorState, LinkFilterConfig, LinkMappingConfig,
    MappedDraftFields, StartMode, TicketKind, TicketPriority,
};
pub use projection::{
    ExternalItemLastReceipt, ExternalItemPlannedActions, ExternalItemRef, ExternalItemRefContext,
    ExternalItemRelation, ProjectedExternalState,
};

/// Canonical normalized state of an external item (§1.5).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NormalizedExternalState {
    Open,
    Closed,
    Resolved,
    Ignored,
    Unknown,
}

impl NormalizedExternalState {
    /// All five canonical normalized states.
    pub const ALL: [Self; 5] = [
        Self::Open,
        Self::Closed,
        Self::Resolved,
        Self::Ignored,
        Self::Unknown,
    ];

    /// Project stored state to the three-value ticket ref and filter state (§1.5, §7.3).
    /// `Resolved` and `Ignored` both project to `Closed` while `state_label` keeps provider wording.
    pub const fn project_ref_state(self) -> ProjectedExternalState {
        match self {
            Self::Open => ProjectedExternalState::Open,
            Self::Closed | Self::Resolved | Self::Ignored => ProjectedExternalState::Closed,
            Self::Unknown => ProjectedExternalState::Unknown,
        }
    }

    /// Plain-English default label when a manifest does not override wording.
    pub const fn default_label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Closed => "Closed",
            Self::Resolved => "Resolved",
            Self::Ignored => "Ignored",
            Self::Unknown => "Unknown",
        }
    }
}

/// Visibility of an external repository, project or item (§1.5, §7.6).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalVisibility {
    Public,
    Private,
    Unknown,
}

/// External repository, Sentry project or tracker container (§1.4, §2.1).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalScope {
    pub canonical_id: String,
    pub display_name: String,
    pub visibility: ExternalVisibility,
    pub host: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, Value>,
}

/// Author or assignee on an external provider (§1.5).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalActor {
    pub handle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default)]
    pub is_bot: bool,
}

/// Optional frequency/activity counts (e.g. Sentry events/users or issue comment counts, §1.5).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalItemCounts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub users: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time_serde::option"
    )]
    pub last_seen_at: Option<OffsetDateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comments: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reactions: Option<u64>,
}

/// Comment or note fetched from an external item (§1.5).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalComment {
    pub external_comment_id: String,
    pub author: ExternalActor,
    pub body_markdown: String,
    #[serde(with = "time_serde")]
    pub created_at: OffsetDateTime,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time_serde::option"
    )]
    pub updated_at: Option<OffsetDateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checklist_marker: Option<String>,
}

/// Cross-reference or timeline entry on an external item (§1.5).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalTimelineRef {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time_serde::option"
    )]
    pub at: Option<OffsetDateTime>,
}

/// Attachment reference discovered on an external item (§1.5).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalAttachmentRef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_attachment_id: Option<String>,
    pub filename: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared_bytes: Option<u64>,
    pub download_url: String,
    pub requires_provider_auth: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_reason: Option<IntegrationReasonCode>,
}

/// Summary returned after streaming attachment bytes to an `AttachmentSink` (§1.4).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DownloadedAttachment {
    pub filename: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    pub bytes_written: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256_hex: Option<String>,
}

/// Lightweight summary returned in paged incremental listing (`list_changed_items`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalItemSummary {
    pub external_id: String,
    pub external_key: String,
    pub short_ref: String,
    pub url: String,
    pub title: String,
    pub normalized_state: NormalizedExternalState,
    pub state_label: String,
    #[serde(with = "time_serde")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time_serde")]
    pub updated_at: OffsetDateTime,
    #[serde(default)]
    pub regression_of_resolved: bool,
}

/// Complete normalized external item fetched by `IssueSource::fetch_item_full` (§1.5).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalItem {
    pub provider_id: String,
    pub host: String,
    pub external_scope: String,
    pub external_id: String,
    pub external_key: String,
    pub short_ref: String,
    pub url: String,
    pub title: String,
    pub body_markdown: String,
    pub normalized_state: NormalizedExternalState,
    pub state_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_reason: Option<String>,
    pub visibility: ExternalVisibility,
    pub author: ExternalActor,
    #[serde(default)]
    pub assignees: Vec<ExternalActor>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub milestone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_type: Option<String>,
    #[serde(with = "time_serde")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time_serde")]
    pub updated_at: OffsetDateTime,
    #[serde(with = "time_serde")]
    pub observed_at: OffsetDateTime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counts: Option<ExternalItemCounts>,
    #[serde(default)]
    pub comments: Vec<ExternalComment>,
    #[serde(default)]
    pub timeline_refs: Vec<ExternalTimelineRef>,
    #[serde(default)]
    pub attachments: Vec<ExternalAttachmentRef>,
    #[serde(default)]
    pub regression_of_resolved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_hint: Option<TicketKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority_hint: Option<TicketPriority>,
    #[serde(default)]
    pub raw_payloads: BTreeMap<String, Value>,
}

/// Outbound write-back action kind (§1.5, §6.1).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalActionKind {
    Comment,
    CloseCompleted,
    CloseNotPlanned,
    Reopen,
    Resolve,
    Unresolve,
}

/// Resolution mode preference for error-monitor resolve actions (§1.5, §6.1).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolvePreference {
    InCommit,
    InNextRelease,
    Plain,
}

/// Outbound write-back action payload passed to `IssueSource::apply_action` (§1.5).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalAction {
    pub kind: ExternalActionKind,
    pub idempotency_marker: String,
    pub comment_body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve_preference: Option<ResolvePreference>,
}

/// Outcome state of an outbox write-back receipt (§1.5, §6.1).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionReceiptState {
    Pending,
    Applied,
    Skipped,
    Failed,
}

/// How `apply_action` achieved an applied or skipped outcome (§1.5).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionAppliedVia {
    Executed,
    AlreadyAppliedMarker,
    AlreadyInState,
    ItemGone,
}

/// Receipt returned by `IssueSource::apply_action` (§1.5).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalActionReceipt {
    pub state: ActionReceiptState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_via: Option<ActionAppliedVia>,
    pub text: String,
    #[serde(with = "time_serde")]
    pub at: OffsetDateTime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_action_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<IntegrationReasonCode>,
}
