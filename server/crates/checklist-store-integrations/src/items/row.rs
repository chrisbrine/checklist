//! Row projection, decoding and error validation for `checklist.external_items`.

use checklist_integration_core::{ExternalItemCounts, IntegrationReasonCode};
use serde_json::Value;
use sqlx::{FromRow, postgres::PgRow};
use time::OffsetDateTime;

use crate::codec::{col_enum, col_opt_enum, col_opt_json};
use crate::error::IntegrationStoreError;
use crate::types::{ExternalItemIdentity, ExternalItemRecord};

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

#[derive(FromRow)]
struct ItemCore {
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
    state_label: String,
    first_retrieved_at: OffsetDateTime,
    last_external_updated_at: Option<OffsetDateTime>,
    observed_at: OffsetDateTime,
    content_sha256: Vec<u8>,
    snapshot_attachment_id: Option<String>,
    checklist_resolved_at: Option<OffsetDateTime>,
    checklist_closed_by_action_id: Option<String>,
    latest_activity_summary: Option<String>,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
}

impl<'r> FromRow<'r, PgRow> for ExternalItemRecord {
    fn from_row(r: &'r PgRow) -> Result<Self, sqlx::Error> {
        let c = ItemCore::from_row(r)?;
        let content_sha256: [u8; 32] =
            c.content_sha256
                .try_into()
                .map_err(|_| sqlx::Error::ColumnDecode {
                    index: "content_sha256".to_owned(),
                    source: "invalid sha256 length".into(),
                })?;
        Ok(Self {
            id: c.id,
            identity: ExternalItemIdentity {
                provider_id: c.provider_id,
                host: c.host,
                external_scope: c.external_scope,
                external_id: c.external_id,
                regression_generation: c.regression_generation,
            },
            external_key: c.external_key,
            short_ref: c.short_ref,
            url: c.url,
            project_id: c.project_id,
            link_id: c.link_id,
            task_id: c.task_id,
            relation_kind: col_enum(r, "relation_kind")?,
            disposition: col_enum(r, "disposition")?,
            normalized_state: col_enum(r, "normalized_state")?,
            state_label: c.state_label,
            visibility: col_enum(r, "visibility")?,
            counts: col_opt_json(r, "counts")?,
            first_retrieved_at: c.first_retrieved_at,
            last_external_updated_at: c.last_external_updated_at,
            observed_at: c.observed_at,
            content_sha256,
            snapshot_attachment_id: c.snapshot_attachment_id,
            checklist_resolved_at: c.checklist_resolved_at,
            checklist_closed_by_action_id: c.checklist_closed_by_action_id,
            latest_activity_summary: c.latest_activity_summary,
            last_error_code: col_opt_enum(r, "last_error_code")?,
            created_at: c.created_at,
            updated_at: c.updated_at,
        })
    }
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
    query: sqlx::query::QueryAs<
        'q,
        sqlx::Postgres,
        ExternalItemRecord,
        sqlx::postgres::PgArguments,
    >,
    obs: EncodedObservation<'q>,
) -> sqlx::query::QueryAs<'q, sqlx::Postgres, ExternalItemRecord, sqlx::postgres::PgArguments> {
    query
        .bind(obs.normalized_state)
        .bind(obs.state_label)
        .bind(obs.visibility)
        .bind(obs.counts)
        .bind(obs.last_external_updated_at)
        .bind(obs.observed_at)
        .bind(obs.content_sha256)
}
