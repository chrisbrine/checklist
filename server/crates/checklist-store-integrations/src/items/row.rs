//! Row projection, decoding and error validation for `checklist.external_items`.

use checklist_integration_core::{ExternalItemCounts, IntegrationReasonCode};
use serde_json::Value;
use sqlx::FromRow;
use time::OffsetDateTime;

use crate::codec::enum_from_wire;
use crate::error::IntegrationStoreError;
use crate::types::{ExternalItemIdentity, ExternalItemRecord};

#[derive(FromRow)]
pub(crate) struct ExternalItemRow {
    id: String,
    provider_id: String,
    host: String,
    external_scope: String,
    external_id: String,
    regression_generation: i32,
    external_key: String,
    short_ref: String,
    url: String,
    project_id: String,
    link_id: Option<String>,
    task_id: Option<String>,
    relation_kind: String,
    disposition: String,
    normalized_state: String,
    state_label: String,
    visibility: String,
    counts: Option<Value>,
    first_retrieved_at: OffsetDateTime,
    last_external_updated_at: Option<OffsetDateTime>,
    observed_at: OffsetDateTime,
    content_sha256: Vec<u8>,
    snapshot_attachment_id: Option<String>,
    checklist_resolved_at: Option<OffsetDateTime>,
    checklist_closed_by_action_id: Option<String>,
    latest_activity_summary: Option<String>,
    last_error_code: Option<String>,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
}

macro_rules! item_columns {
    () => {
        "id::text, provider_id, host, external_scope, external_id, regression_generation,
         external_key, short_ref, url, project_id::text, link_id::text, task_id::text,
         relation_kind, disposition, normalized_state, state_label, visibility, counts,
         first_retrieved_at, last_external_updated_at, observed_at, content_sha256,
         snapshot_attachment_id::text, checklist_resolved_at,
         checklist_closed_by_action_id::text, latest_activity_summary, last_error_code,
         created_at, updated_at"
    };
}
pub(crate) use item_columns;

pub(crate) fn decode_item_row(
    row: ExternalItemRow,
) -> Result<ExternalItemRecord, IntegrationStoreError> {
    let content_sha256: [u8; 32] = row
        .content_sha256
        .try_into()
        .map_err(|_| IntegrationStoreError::conflict("invalid content_sha256 length"))?;
    let counts = row
        .counts
        .map(serde_json::from_value)
        .transpose()
        .map_err(|_| IntegrationStoreError::conflict("invalid counts jsonb"))?;
    let last_error_code = row
        .last_error_code
        .as_deref()
        .map(|code| enum_from_wire(code, "last_error_code"))
        .transpose()?;
    Ok(ExternalItemRecord {
        id: row.id,
        identity: ExternalItemIdentity {
            provider_id: row.provider_id,
            host: row.host,
            external_scope: row.external_scope,
            external_id: row.external_id,
            regression_generation: row.regression_generation,
        },
        external_key: row.external_key,
        short_ref: row.short_ref,
        url: row.url,
        project_id: row.project_id,
        link_id: row.link_id,
        task_id: row.task_id,
        relation_kind: enum_from_wire(&row.relation_kind, "relation_kind")?,
        disposition: enum_from_wire(&row.disposition, "disposition")?,
        normalized_state: enum_from_wire(&row.normalized_state, "normalized_state")?,
        state_label: row.state_label,
        visibility: enum_from_wire(&row.visibility, "visibility")?,
        counts,
        first_retrieved_at: row.first_retrieved_at,
        last_external_updated_at: row.last_external_updated_at,
        observed_at: row.observed_at,
        content_sha256,
        snapshot_attachment_id: row.snapshot_attachment_id,
        checklist_resolved_at: row.checklist_resolved_at,
        checklist_closed_by_action_id: row.checklist_closed_by_action_id,
        latest_activity_summary: row.latest_activity_summary,
        last_error_code,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

pub(super) fn validate_item_error_code(
    code: Option<IntegrationReasonCode>,
) -> Result<Option<&'static str>, IntegrationStoreError> {
    let Some(code) = code else {
        return Ok(None);
    };
    let valid = matches!(
        code,
        IntegrationReasonCode::ItemDeletedOrTransferred
            | IntegrationReasonCode::RateLimited
            | IntegrationReasonCode::ProviderUnreachable
            | IntegrationReasonCode::AttachmentAccessDenied
            | IntegrationReasonCode::AttachmentTooLarge
            | IntegrationReasonCode::AttachmentHostDisallowed
    );
    if !valid {
        return Err(IntegrationStoreError::invalid(
            "last_error_code is not an allowed item-level reason_code",
        ));
    }
    Ok(Some(code.as_str()))
}

pub(crate) fn encode_optional_counts(
    counts: Option<&ExternalItemCounts>,
) -> Result<Option<Value>, IntegrationStoreError> {
    counts
        .map(serde_json::to_value)
        .transpose()
        .map_err(|_| IntegrationStoreError::invalid("invalid counts"))
}

pub(crate) struct EncodedObservation<'q> {
    pub normalized_state: String,
    pub state_label: &'q str,
    pub visibility: String,
    pub counts: Option<Value>,
    pub last_external_updated_at: Option<OffsetDateTime>,
    pub observed_at: OffsetDateTime,
    pub content_sha256: &'q [u8],
}

macro_rules! encode_observation {
    ($input:expr) => {
        $crate::items::EncodedObservation {
            normalized_state: $crate::codec::enum_to_wire(&$input.normalized_state)?,
            state_label: &$input.state_label,
            visibility: $crate::codec::enum_to_wire(&$input.visibility)?,
            counts: $crate::items::encode_optional_counts($input.counts.as_ref())?,
            last_external_updated_at: $input.last_external_updated_at,
            observed_at: $input.observed_at,
            content_sha256: $input.content_sha256.as_slice(),
        }
    };
}
pub(crate) use encode_observation;

pub(crate) fn bind_observation_fields<'q>(
    query: sqlx::query::QueryAs<'q, sqlx::Postgres, ExternalItemRow, sqlx::postgres::PgArguments>,
    obs: EncodedObservation<'q>,
) -> sqlx::query::QueryAs<'q, sqlx::Postgres, ExternalItemRow, sqlx::postgres::PgArguments> {
    query
        .bind(obs.normalized_state)
        .bind(obs.state_label)
        .bind(obs.visibility)
        .bind(obs.counts)
        .bind(obs.last_external_updated_at)
        .bind(obs.observed_at)
        .bind(obs.content_sha256)
}
