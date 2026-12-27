//! Domain types for external activity detection, note posting and service outcomes (`CL-750`).

use std::collections::BTreeSet;

use checklist_integration_core::{
    ExternalComment, ExternalItem, ExternalItemCounts, NormalizedExternalState,
};
use checklist_store_integrations::{
    ExternalItemRecord, IntegrationActionRecord, IntegrationLinkRecord,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

/// Prior external state loaded from `external-snapshot.json` (or supplied by caller)
/// so change detection can accurately diff comments and labels (§6.3).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriorExternalSnapshot {
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub comment_ids: BTreeSet<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_opt_rfc3339",
        deserialize_with = "deserialize_opt_rfc3339"
    )]
    pub updated_at: Option<OffsetDateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalized_state: Option<NormalizedExternalState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counts: Option<ExternalItemCounts>,
}

fn serialize_opt_rfc3339<S: Serializer>(
    value: &Option<OffsetDateTime>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match value {
        Some(ts) => {
            serializer.serialize_some(&ts.format(&Rfc3339).map_err(serde::ser::Error::custom)?)
        }
        None => serializer.serialize_none(),
    }
}

fn deserialize_opt_rfc3339<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<OffsetDateTime>, D::Error> {
    Option::<String>::deserialize(deserializer)?
        .map(|raw| OffsetDateTime::parse(&raw, &Rfc3339).map_err(serde::de::Error::custom))
        .transpose()
}

/// Inputs for pure external activity change detection (`detect_external_activity_changes`).
pub struct ActivityDetectionInput<'a> {
    pub record: &'a ExternalItemRecord,
    pub link: &'a IntegrationLinkRecord,
    pub ticket_is_open: bool,
    pub fetched: &'a ExternalItem,
    pub prior_snapshot: Option<&'a PriorExternalSnapshot>,
    pub recorded_actions: &'a [IntegrationActionRecord],
}

/// External state transition made outside Checklist (§6.3).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StateChange {
    pub from: NormalizedExternalState,
    pub to: NormalizedExternalState,
    pub from_label: String,
    pub to_label: String,
    pub state_reason: Option<String>,
    pub regressed: bool,
}

/// Added and removed labels compared against the prior snapshot (§6.3).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LabelChanges {
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

/// One metric jump (`previous -> current`) that crossed the Sentry significance threshold.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CountDelta {
    pub previous: u64,
    pub current: u64,
}

impl CountDelta {
    /// Absolute increase (`current - previous`).
    pub const fn increase(self) -> u64 {
        self.current.saturating_sub(self.previous)
    }
}

/// Significant Sentry event and/or user count jump (§6.3).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CountJump {
    pub events: Option<CountDelta>,
    pub users: Option<CountDelta>,
}

/// Complete set of reportable external changes detected for one linked open item (§6.3).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExternalActivityChanges {
    pub provider_id: String,
    pub external_item_id: String,
    pub external_key: String,
    pub short_ref: String,
    pub url: String,
    pub updated_at: OffsetDateTime,
    pub observed_at: OffsetDateTime,
    pub new_comments: Vec<ExternalComment>,
    pub state_change: Option<StateChange>,
    pub label_changes: Option<LabelChanges>,
    pub count_jump: Option<CountJump>,
}

impl ExternalActivityChanges {
    /// True when no reportable change is present.
    pub fn is_empty(&self) -> bool {
        self.new_comments.is_empty()
            && self.state_change.is_none()
            && self.label_changes.is_none()
            && self.count_jump.is_none()
    }
}

/// Reason a linked item produced zero activity note during a check run (§6.3).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ActivitySkipReason {
    TicketClosed,
    ActivityNotesDisabled,
    ItemUnlinkedOrInactive,
    Unchanged,
    NoReportableChanges,
}

/// One delivery row queued for a live ticket handler or Triage orchestrator.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActivityDeliveryRecord {
    pub delivery_id: String,
    pub recipient_session_id: String,
    pub recipient_generation: i64,
    pub recipient_role: String,
    pub recipient_attempt_id: Option<String>,
}

/// Details of the single bounded activity note posted for an open ticket in a check run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PostedActivityNote {
    pub message_id: String,
    pub project_id: String,
    pub task_id: String,
    pub author: String,
    pub origin: String,
    pub body: String,
    pub summary: String,
    pub delivery_status: String,
    pub deliveries: Vec<ActivityDeliveryRecord>,
    pub truncated: bool,
    pub snapshot_attachment_ids: Vec<String>,
    pub updated_items: Vec<ExternalItemRecord>,
}

/// Result of processing external activity for one item or ticket during a check run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ActivityOutcome {
    Posted(Box<PostedActivityNote>),
    Skipped {
        reason: ActivitySkipReason,
        updated_items: Vec<ExternalItemRecord>,
    },
}

/// Single-item input passed to `IntegrationActivityService::process_item`.
#[derive(Clone, Debug)]
pub struct ProcessItemActivityRequest {
    pub provider_display_name: String,
    pub link: IntegrationLinkRecord,
    pub record: ExternalItemRecord,
    pub fetched: ExternalItem,
    pub prior_snapshot: Option<PriorExternalSnapshot>,
    pub check_run_id: Option<String>,
}

/// One changed item entry inside a multi-item ticket batch (`ProcessTicketActivityRequest`).
#[derive(Clone, Debug)]
pub struct TicketActivityItemInput {
    pub provider_display_name: String,
    pub link: IntegrationLinkRecord,
    pub record: ExternalItemRecord,
    pub fetched: ExternalItem,
    pub prior_snapshot: Option<PriorExternalSnapshot>,
}

/// Multi-item input ensuring at most one bounded activity note per open ticket per check run.
#[derive(Clone, Debug)]
pub struct ProcessTicketActivityRequest {
    pub project_id: String,
    pub task_id: String,
    pub check_run_id: Option<String>,
    pub items: Vec<TicketActivityItemInput>,
}
