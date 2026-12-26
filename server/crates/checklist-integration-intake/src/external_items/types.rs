//! Request, response, and snapshot-reader types for `external_item_{get,link,unlink}` (`CL-755`).

use checklist_integration_core::{
    ExternalActor, ExternalAttachmentRef, ExternalComment, ExternalItemCounts, ExternalItemRef,
    ExternalItemRelation, ExternalTimelineRef, ExternalVisibility, IntegrationReasonCode,
    NormalizedExternalState, ProjectedExternalState, ProviderCategory,
};
use checklist_store_integrations::{ExternalItemDisposition, ExternalItemRecord};
use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, serde::rfc3339, serde::rfc3339::option as opt_rfc3339};

use crate::attachments::MemoryAttachmentStager;
use crate::error::IntakeError;
use crate::fetcher::IntakeFuture;

/// Hard UTF-8 byte ceiling for text/snapshot content returned by `external_item_get` (§7.3).
pub const EXTERNAL_ITEM_GET_MAX_BYTES: usize = 65_536;

/// Optional managed-object reader for hydrating stored `external-snapshot.json` bytes.
pub trait SnapshotReader: Send + Sync {
    /// Load staged or persisted bytes for `attachment_id` in `project_id`.
    fn read_snapshot<'a>(
        &'a self,
        project_id: &'a str,
        attachment_id: &'a str,
    ) -> IntakeFuture<'a, Result<Option<Vec<u8>>, IntakeError>>;
}

impl SnapshotReader for MemoryAttachmentStager {
    fn read_snapshot<'a>(
        &'a self,
        _project_id: &'a str,
        attachment_id: &'a str,
    ) -> IntakeFuture<'a, Result<Option<Vec<u8>>, IntakeError>> {
        let found = self.get_bytes(attachment_id);
        Box::pin(async move { Ok(found) })
    }
}

/// Input selector for `external_item_get` (read-only query, §7.2–§7.3).
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ExternalItemGetRequest {
    pub project_id: String,
    #[serde(default)]
    pub external_item_id: Option<String>,
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub external_scope: Option<String>,
    #[serde(default)]
    pub external_id: Option<String>,
    #[serde(default)]
    pub external_key: Option<String>,
    #[serde(default)]
    pub refresh: bool,
    #[serde(default)]
    pub correlation_id: String,
}

/// Ticket-managed attachment reference returned alongside `external_item_get`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalItemAttachmentRefView {
    pub attachment_id: String,
    pub filename: String,
    pub media_type: String,
    pub size_bytes: i64,
    pub sha256_hex: String,
    pub availability: String,
    pub is_snapshot: bool,
}

/// Bounded live provider snapshot fetched via `checklist-integration-edge` (`refresh = true`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalItemLiveView {
    pub title: String,
    pub body_markdown: String,
    pub author: ExternalActor,
    pub assignees: Vec<ExternalActor>,
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub milestone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_type: Option<String>,
    #[serde(with = "rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "rfc3339")]
    pub updated_at: OffsetDateTime,
    #[serde(with = "rfc3339")]
    pub observed_at: OffsetDateTime,
    pub comments: Vec<ExternalComment>,
    pub timeline_refs: Vec<ExternalTimelineRef>,
    pub external_attachments: Vec<ExternalAttachmentRef>,
    pub raw_payload_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_payload_excerpt: Option<String>,
}

/// Shared project binding and provider coordinates flattened onto external item responses.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalItemCoordsView {
    pub project_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_id: Option<String>,
    pub provider_id: String,
    pub host: String,
    pub external_scope: String,
    pub external_id: String,
    pub external_key: String,
    pub short_ref: String,
    pub url: String,
}

/// Bounded output returned by `external_item_get` (zero notes or tickets created).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalItemGetResult {
    pub external_item_id: String,
    #[serde(flatten)]
    pub coords: ExternalItemCoordsView,
    pub provider_name: String,
    pub category: ProviderCategory,
    pub relation: ExternalItemRelation,
    pub disposition: ExternalItemDisposition,
    pub normalized_state: ProjectedExternalState,
    pub state_label: String,
    pub visibility: ExternalVisibility,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counts: Option<ExternalItemCounts>,
    #[serde(with = "rfc3339")]
    pub first_retrieved_at: OffsetDateTime,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_rfc3339")]
    pub last_external_updated_at: Option<OffsetDateTime>,
    #[serde(with = "rfc3339")]
    pub observed_at: OffsetDateTime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_activity_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error_code: Option<IntegrationReasonCode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_attachment_id: Option<String>,
    pub attachments: Vec<ExternalItemAttachmentRefView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_excerpt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<ExternalItemLiveView>,
    pub refreshed: bool,
    pub truncated: bool,
}

/// Input parameters for `external_item_link` (§7.2–§7.3).
#[derive(Clone, Debug, Deserialize)]
pub struct ExternalItemLinkRequest {
    pub project_id: String,
    pub task_id: String,
    pub provider_id: String,
    #[serde(default)]
    pub link_id: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub external_scope: Option<String>,
    pub external_id: String,
    #[serde(default)]
    pub external_key: Option<String>,
    #[serde(default)]
    pub short_ref: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub normalized_state: Option<NormalizedExternalState>,
    #[serde(default)]
    pub state_label: Option<String>,
    #[serde(default)]
    pub visibility: Option<ExternalVisibility>,
    #[serde(default)]
    pub counts: Option<ExternalItemCounts>,
    #[serde(default)]
    pub fetch_from_edge: bool,
    pub actor: String,
    #[serde(default)]
    pub correlation_id: String,
}

/// Serializable summary of a persisted `checklist.external_items` row returned by
/// `external_item_link` and `external_item_unlink`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalItemSummaryView {
    pub id: String,
    #[serde(flatten)]
    pub coords: ExternalItemCoordsView,
    pub regression_generation: i32,
    pub relation_kind: ExternalItemRelation,
    pub disposition: ExternalItemDisposition,
    pub normalized_state: NormalizedExternalState,
    pub state_label: String,
    pub visibility: ExternalVisibility,
    #[serde(with = "rfc3339")]
    pub observed_at: OffsetDateTime,
}

impl From<ExternalItemRecord> for ExternalItemSummaryView {
    fn from(r: ExternalItemRecord) -> Self {
        Self {
            id: r.id,
            coords: ExternalItemCoordsView {
                project_id: r.project_id,
                task_id: r.task_id,
                link_id: r.link_id,
                provider_id: r.identity.provider_id,
                host: r.identity.host,
                external_scope: r.identity.external_scope,
                external_id: r.identity.external_id,
                external_key: r.external_key,
                short_ref: r.short_ref,
                url: r.url,
            },
            regression_generation: r.identity.regression_generation,
            relation_kind: r.relation_kind,
            disposition: r.disposition,
            normalized_state: r.normalized_state,
            state_label: r.state_label,
            visibility: r.visibility,
            observed_at: r.observed_at,
        }
    }
}

/// Output returned by `external_item_link`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalItemLinkResult {
    pub external_item: ExternalItemSummaryView,
    pub external_ref: ExternalItemRef,
    pub host: String,
}

/// Input parameters for `external_item_unlink` (§7.2–§7.3).
#[derive(Clone, Debug, Deserialize)]
pub struct ExternalItemUnlinkRequest {
    pub project_id: String,
    pub task_id: String,
    #[serde(default)]
    pub external_item_id: Option<String>,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub external_key: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    pub actor: String,
}

/// Output returned by `external_item_unlink` (record preserved in `external_items`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalItemUnlinkResult {
    pub external_item: ExternalItemSummaryView,
    pub previous_task_id: String,
    pub canceled_pending_actions: u64,
}
