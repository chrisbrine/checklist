//! Ticket-level external item projection (`ExternalItemRef`, §1.5).

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::error::IntegrationReasonCode;
use crate::manifest::{IntegrationProviderManifest, ProviderCategory};
use crate::model::{ActionReceiptState, ExternalItem, ExternalItemCounts, ExternalVisibility};
use crate::time_serde;

/// Three-value projected external state used in `ExternalItemRef` and ticket filters (§1.5, §7.3).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectedExternalState {
    Open,
    Closed,
    Unknown,
}

/// How an external item relates to a Checklist ticket (§1.5).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalItemRelation {
    Imported,
    Linked,
}

/// Planned write-back descriptions shown while a ticket is open (§1.5).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalItemPlannedActions {
    pub on_done_text: String,
    pub on_cancel_text: String,
}

/// Latest outbox write-back receipt summary projected on a ticket card (§1.5).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalItemLastReceipt {
    pub state: ActionReceiptState,
    pub text: String,
    #[serde(with = "time_serde")]
    pub at: OffsetDateTime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<IntegrationReasonCode>,
}

/// Optional contextual fields supplied when projecting an `ExternalItem` to `ExternalItemRef`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExternalItemRefContext {
    pub relation: ExternalItemRelation,
    pub planned: Option<ExternalItemPlannedActions>,
    pub last_receipt: Option<ExternalItemLastReceipt>,
    pub latest_activity_summary: Option<String>,
}

/// Ticket projection used by `task_context`, Mac card and web card (§1.5).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalItemRef {
    pub provider_id: String,
    pub provider_name: String,
    pub category: ProviderCategory,
    pub external_key: String,
    pub short_ref: String,
    pub url: String,
    pub relation: ExternalItemRelation,
    pub normalized_state: ProjectedExternalState,
    pub state_label: String,
    #[serde(with = "time_serde")]
    pub observed_at: OffsetDateTime,
    pub visibility: ExternalVisibility,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counts: Option<ExternalItemCounts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planned: Option<ExternalItemPlannedActions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_receipt: Option<ExternalItemLastReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_activity_summary: Option<String>,
}

impl ExternalItemRef {
    /// Project a normalized `ExternalItem` and its provider manifest into `ExternalItemRef`.
    /// Projects `resolved` and `ignored` to `closed` while preserving `state_label`.
    pub fn from_item(
        item: &ExternalItem,
        manifest: &IntegrationProviderManifest,
        context: ExternalItemRefContext,
    ) -> Self {
        let state_label = if item.state_label.trim().is_empty() {
            manifest.state_label(item.normalized_state).to_owned()
        } else {
            item.state_label.clone()
        };
        Self {
            provider_id: item.provider_id.clone(),
            provider_name: manifest.display_name.clone(),
            category: manifest.category,
            external_key: item.external_key.clone(),
            short_ref: item.short_ref.clone(),
            url: item.url.clone(),
            relation: context.relation,
            normalized_state: item.normalized_state.project_ref_state(),
            state_label,
            observed_at: item.observed_at,
            visibility: item.visibility,
            counts: item.counts.clone(),
            planned: context.planned,
            last_receipt: context.last_receipt,
            latest_activity_summary: context.latest_activity_summary,
        }
    }
}
