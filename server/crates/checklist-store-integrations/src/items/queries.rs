//! Lookup queries and shared insert builder for `checklist.external_items`.

use checklist_integration_core::{ExternalItemCounts, ExternalVisibility, NormalizedExternalState};
use checklist_store_projects::new_id;
use sqlx::PgConnection;
use time::OffsetDateTime;

use crate::codec::{enum_to_wire, normalize_host};
use crate::error::IntegrationStoreError;
use crate::items::LinkExistingTicketInput;
use crate::items::row::{
    ExternalItemRow, bind_observation_fields, decode_item_row, encode_observation,
    encode_optional_counts, item_columns,
};
use crate::types::{ExternalItemDisposition, ExternalItemIdentity, ExternalItemRecord};

/// Look up an exact external item generation using the unique identity index.
pub async fn lookup_external_item(
    db: &mut PgConnection,
    identity: &ExternalItemIdentity,
) -> Result<Option<ExternalItemRecord>, IntegrationStoreError> {
    fetch_external_item_by_identity(
        db,
        (
            &identity.provider_id,
            &identity.host,
            &identity.external_scope,
            &identity.external_id,
        ),
        Some(identity.regression_generation),
    )
    .await
}

/// Look up the latest regression generation of an external item by `(provider, host, scope, id)`.
pub async fn lookup_latest_external_item(
    db: &mut PgConnection,
    provider_id: &str,
    host: &str,
    external_scope: &str,
    external_id: &str,
) -> Result<Option<ExternalItemRecord>, IntegrationStoreError> {
    fetch_external_item_by_identity(db, (provider_id, host, external_scope, external_id), None)
        .await
}

async fn fetch_external_item_by_identity(
    db: &mut PgConnection,
    coords: (&str, &str, &str, &str),
    generation: Option<i32>,
) -> Result<Option<ExternalItemRecord>, IntegrationStoreError> {
    let (provider_id, host, external_scope, external_id) = coords;
    let row = sqlx::query_as::<_, ExternalItemRow>(concat!(
        "SELECT ",
        item_columns!(),
        " FROM checklist.external_items
          WHERE provider_id = $1 AND host = $2 AND external_scope = $3 AND external_id = $4
            AND ($5::integer IS NULL OR regression_generation = $5)
          ORDER BY regression_generation DESC LIMIT 1"
    ))
    .bind(provider_id)
    .bind(normalize_host(host))
    .bind(external_scope)
    .bind(external_id)
    .bind(generation)
    .fetch_optional(db)
    .await?;
    row.map(decode_item_row).transpose()
}

/// List external items associated with one ticket (`external_items_project_task_idx`).
pub async fn list_ticket_external_items(
    db: &mut PgConnection,
    project_id: &str,
    task_id: &str,
) -> Result<Vec<ExternalItemRecord>, IntegrationStoreError> {
    let rows = sqlx::query_as::<_, ExternalItemRow>(concat!(
        "SELECT ",
        item_columns!(),
        " FROM checklist.external_items
          WHERE project_id = $1 AND task_id = $2
          ORDER BY id"
    ))
    .bind(project_id)
    .bind(task_id)
    .fetch_all(db)
    .await?;
    rows.into_iter().map(decode_item_row).collect()
}

/// Shared insert parameters for `insert_external_item` (used by intake, skipped, and manual link).
pub(crate) struct InsertExternalItem<'a> {
    pub identity: &'a ExternalItemIdentity,
    pub external_key: &'a str,
    pub short_ref: &'a str,
    pub url: &'a str,
    pub project_id: &'a str,
    pub link_id: Option<&'a str>,
    pub task_id: Option<&'a str>,
    pub relation_kind: &'static str,
    pub disposition: ExternalItemDisposition,
    pub normalized_state: NormalizedExternalState,
    pub state_label: &'a str,
    pub visibility: ExternalVisibility,
    pub counts: Option<&'a ExternalItemCounts>,
    pub last_external_updated_at: Option<OffsetDateTime>,
    pub observed_at: OffsetDateTime,
    pub content_sha256: &'a [u8; 32],
    pub snapshot_attachment_id: Option<&'a str>,
}

macro_rules! build_insert_item {
    ($input:expr, $identity:expr, $place:expr) => {{
        let (project_id, link_id, task_id, relation_kind, disposition, snapshot_attachment_id) =
            $place;
        $crate::items::InsertExternalItem {
            identity: $identity,
            external_key: &$input.external_key,
            short_ref: &$input.short_ref,
            url: &$input.url,
            project_id,
            link_id,
            task_id,
            relation_kind,
            disposition,
            normalized_state: $input.normalized_state,
            state_label: &$input.state_label,
            visibility: $input.visibility,
            counts: $input.counts.as_ref(),
            last_external_updated_at: $input.last_external_updated_at,
            observed_at: $input.observed_at,
            content_sha256: &$input.content_sha256,
            snapshot_attachment_id,
        }
    }};
}
pub(crate) use build_insert_item;

pub(crate) async fn insert_external_item(
    db: &mut PgConnection,
    params: &InsertExternalItem<'_>,
) -> Result<Result<ExternalItemRow, sqlx::Error>, IntegrationStoreError> {
    let id = new_id();
    let counts = encode_optional_counts(params.counts)?;
    let res = sqlx::query_as::<_, ExternalItemRow>(concat!(
        "INSERT INTO checklist.external_items (
             id, provider_id, host, external_scope, external_id, regression_generation,
             external_key, short_ref, url, project_id, link_id, task_id,
             relation_kind, disposition, normalized_state, state_label, visibility, counts,
             first_retrieved_at, last_external_updated_at, observed_at, content_sha256,
             snapshot_attachment_id, created_at, updated_at
         ) VALUES (
             $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12,
             $13, $14, $15, $16, $17, $18, $19, $20, $19, $21, $22,
             clock_timestamp(), clock_timestamp()
         ) RETURNING ",
        item_columns!()
    ))
    .bind(&id)
    .bind(&params.identity.provider_id)
    .bind(normalize_host(&params.identity.host))
    .bind(&params.identity.external_scope)
    .bind(&params.identity.external_id)
    .bind(params.identity.regression_generation)
    .bind(params.external_key)
    .bind(params.short_ref)
    .bind(params.url)
    .bind(params.project_id)
    .bind(params.link_id)
    .bind(params.task_id)
    .bind(params.relation_kind)
    .bind(enum_to_wire(&params.disposition)?)
    .bind(enum_to_wire(&params.normalized_state)?)
    .bind(params.state_label)
    .bind(enum_to_wire(&params.visibility)?)
    .bind(counts)
    .bind(params.observed_at)
    .bind(params.last_external_updated_at)
    .bind(params.content_sha256.as_slice())
    .bind(params.snapshot_attachment_id)
    .fetch_one(db)
    .await;
    Ok(res)
}

/// Re-attach an existing `unlinked` / `skipped_closed` / `skipped_only_new` row in place.
pub(crate) async fn reattach_external_item(
    db: &mut PgConnection,
    item_id: &str,
    input: &LinkExistingTicketInput,
) -> Result<Result<Option<ExternalItemRow>, sqlx::Error>, IntegrationStoreError> {
    let query = sqlx::query_as::<_, ExternalItemRow>(concat!(
        "UPDATE checklist.external_items
         SET project_id = $2,
             link_id = COALESCE($3, link_id),
             task_id = $4,
             relation_kind = 'linked',
             disposition = 'linked',
             external_key = $5,
             short_ref = $6,
             url = $7,
             normalized_state = $8,
             state_label = $9,
             visibility = $10,
             counts = $11,
             last_external_updated_at = COALESCE($12, last_external_updated_at),
             observed_at = $13,
             content_sha256 = $14,
             last_error_code = NULL,
             updated_at = clock_timestamp()
         WHERE id = $1
           AND task_id IS NULL
           AND disposition IN ('unlinked', 'skipped_closed', 'skipped_only_new')
         RETURNING ",
        item_columns!()
    ))
    .bind(item_id)
    .bind(&input.project_id)
    .bind(input.link_id.as_deref())
    .bind(&input.task_id)
    .bind(&input.external_key)
    .bind(&input.short_ref)
    .bind(&input.url);
    let res = bind_observation_fields(query, encode_observation!(input))
        .fetch_optional(db)
        .await;
    Ok(res)
}
