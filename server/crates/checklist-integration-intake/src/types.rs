//! Staging and atomic commit types for external item intake (§4–§5).

use checklist_integration_core::{DownloadedAttachment, IntegrationReasonCode};
use checklist_integration_edge::ManagedAttachmentTarget;
use checklist_store_events::EventDraft;
use checklist_store_integrations::{AtomicIntakeInput, IntakeOutcome};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

/// One attachment skipped during intake with its structured §1.7 reason code.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SkippedAttachment {
    pub filename: String,
    pub reason_code: IntegrationReasonCode,
}

/// Prepared attachment destination returned by `AttachmentStager::prepare_download_target`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreparedDownloadTarget {
    pub attachment_id: String,
    pub target: ManagedAttachmentTarget,
}

/// Downloaded attachment metadata plus raw bytes when transferred over the bridge.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DownloadedAttachmentBytes {
    pub metadata: DownloadedAttachment,
    pub bytes: Option<Vec<u8>>,
}

/// Backing managed S3 object metadata for a staged attachment (§4.3).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct StagedObjectRef {
    pub object_id: Uuid,
    pub series_id: Uuid,
    pub bucket: String,
    pub object_key: String,
}

/// Managed attachment metadata staged outside PostgreSQL and committed with the Draft ticket.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct StagedAttachment {
    pub attachment_id: String,
    pub filename: String,
    pub media_type: String,
    pub size: u64,
    pub sha256: [u8; 32],
    pub is_snapshot: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object_ref: Option<StagedObjectRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_snapshot_summary: Option<Value>,
}

/// Complete intake payload staged outside any DB lock, ready for single-transaction commit.
#[derive(Clone, Debug)]
pub struct PreparedIntakeItem {
    pub project_id: String,
    pub provider_id: String,
    pub atomic_input: AtomicIntakeInput,
    pub extra_tag_names: Vec<String>,
    pub staged_attachments: Vec<StagedAttachment>,
    pub skipped_attachments: Vec<SkippedAttachment>,
}

/// Output of `commit_prepared_in_tx` before the caller flushes events and commits PostgreSQL.
pub struct IntakeTxCommit {
    pub outcome: IntakeOutcome,
    pub attachments_persisted: usize,
    pub events: Vec<EventDraft>,
}
