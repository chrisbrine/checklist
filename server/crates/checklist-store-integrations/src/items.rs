//! CRUD and observation updates for `checklist.external_items` (§2.1 #3, §4.5).

mod queries;
mod row;

use checklist_integration_core::{
    ExternalItemCounts, ExternalVisibility, IntegrationReasonCode, IntegrationRefusalCode,
    NormalizedExternalState,
};
use sqlx::PgConnection;
use time::OffsetDateTime;

use crate::codec::{require_non_empty, validate_provider_id};
use crate::error::{IntegrationStoreError, unique_violation_constraint};
use crate::types::{ExternalItemDisposition, ExternalItemIdentity, ExternalItemRecord};
pub(crate) use queries::{
    InsertExternalItem, build_insert_item, insert_external_item, reattach_external_item,
};
pub use queries::{list_ticket_external_items, lookup_external_item, lookup_latest_external_item};
use row::validate_item_error_code;
pub(crate) use row::{
    EncodedObservation, ExternalItemRow, bind_observation_fields, decode_item_row,
    encode_observation, encode_optional_counts, item_columns,
};

/// Input for recording a skipped item (`skipped_closed` or `skipped_only_new`).
#[derive(Clone, Debug)]
pub struct RecordSkippedItemInput {
    pub identity: ExternalItemIdentity,
    pub external_key: String,
    pub short_ref: String,
    pub url: String,
    pub project_id: String,
    pub link_id: Option<String>,
    pub disposition: ExternalItemDisposition,
    pub normalized_state: NormalizedExternalState,
    pub state_label: String,
    pub visibility: ExternalVisibility,
    pub counts: Option<ExternalItemCounts>,
    pub last_external_updated_at: Option<OffsetDateTime>,
    pub observed_at: OffsetDateTime,
    pub content_sha256: [u8; 32],
}

/// Input for manually linking an existing Checklist ticket to an external item (`external_item_link`).
#[derive(Clone, Debug)]
pub struct LinkExistingTicketInput {
    pub identity: ExternalItemIdentity,
    pub external_key: String,
    pub short_ref: String,
    pub url: String,
    pub project_id: String,
    pub link_id: Option<String>,
    pub task_id: String,
    pub normalized_state: NormalizedExternalState,
    pub state_label: String,
    pub visibility: ExternalVisibility,
    pub counts: Option<ExternalItemCounts>,
    pub last_external_updated_at: Option<OffsetDateTime>,
    pub observed_at: OffsetDateTime,
    pub content_sha256: [u8; 32],
}

/// Input for updating observed state, counts, activity summary and diagnostic error on an item.
#[derive(Clone, Debug)]
pub struct UpdateItemObservationInput {
    pub id: String,
    pub normalized_state: NormalizedExternalState,
    pub state_label: String,
    pub visibility: ExternalVisibility,
    pub counts: Option<ExternalItemCounts>,
    pub last_external_updated_at: Option<OffsetDateTime>,
    pub observed_at: OffsetDateTime,
    pub content_sha256: [u8; 32],
    pub latest_activity_summary: Option<String>,
    pub last_error_code: Option<IntegrationReasonCode>,
}

/// Record a skipped item (`skipped_closed` or `skipped_only_new`) without creating a ticket.
pub async fn record_skipped_item(
    db: &mut PgConnection,
    input: &RecordSkippedItemInput,
) -> Result<ExternalItemRecord, IntegrationStoreError> {
    if !matches!(
        input.disposition,
        ExternalItemDisposition::SkippedClosed | ExternalItemDisposition::SkippedOnlyNew
    ) {
        return Err(IntegrationStoreError::invalid(
            "record_skipped_item requires skipped_closed or skipped_only_new disposition",
        ));
    }
    validate_provider_id(&input.identity.provider_id)?;
    require_non_empty(&input.identity.external_id, "external_id", 512)?;
    if let Some(existing) = lookup_external_item(db, &input.identity).await? {
        return Ok(existing);
    }
    let place = (
        input.project_id.as_str(),
        input.link_id.as_deref(),
        None,
        "imported",
        input.disposition,
        None,
    );
    let params = build_insert_item!(input, &input.identity, place);
    let row = insert_external_item(db, &params).await??;
    decode_item_row(row)
}

/// Attach an existing live ticket to an external item (`external_item_link`, §7.2–§7.3).
/// Re-attaches an existing `unlinked`/`skipped_*` row with `task_id IS NULL` in place, while
/// refusing already-linked live items (`INTEGRATION_ITEM_ALREADY_LINKED`) and purged tombstones.
pub async fn link_existing_ticket(
    db: &mut PgConnection,
    input: &LinkExistingTicketInput,
) -> Result<ExternalItemRecord, IntegrationStoreError> {
    validate_provider_id(&input.identity.provider_id)?;
    require_non_empty(&input.task_id, "task_id", 512)?;
    if let Some(existing) = lookup_external_item(db, &input.identity).await? {
        return relink_existing_row(db, existing, input).await;
    }
    let place = (
        input.project_id.as_str(),
        input.link_id.as_deref(),
        Some(input.task_id.as_str()),
        "linked",
        ExternalItemDisposition::Linked,
        None,
    );
    let params = build_insert_item!(input, &input.identity, place);
    let res = insert_external_item(db, &params).await?;
    map_link_insert_result(res)
}

async fn relink_existing_row(
    db: &mut PgConnection,
    existing: ExternalItemRecord,
    input: &LinkExistingTicketInput,
) -> Result<ExternalItemRecord, IntegrationStoreError> {
    if existing.disposition == ExternalItemDisposition::TombstonePurged {
        return Err(IntegrationStoreError::conflict(
            "cannot relink a purged tombstone external item",
        ));
    }
    let relinkable = existing.task_id.is_none()
        && matches!(
            existing.disposition,
            ExternalItemDisposition::Unlinked
                | ExternalItemDisposition::SkippedClosed
                | ExternalItemDisposition::SkippedOnlyNew
        );
    if !relinkable {
        return Err(IntegrationStoreError::refusal(
            IntegrationRefusalCode::IntegrationItemAlreadyLinked,
            "external item is already linked to a live ticket",
        ));
    }
    match reattach_external_item(db, &existing.id, input).await? {
        Ok(Some(row)) => decode_item_row(row),
        Ok(None) => Err(IntegrationStoreError::refusal(
            IntegrationRefusalCode::IntegrationItemAlreadyLinked,
            "external item is already linked to a live ticket",
        )),
        Err(err) => map_link_insert_result(Err(err)),
    }
}

fn map_link_insert_result(
    res: Result<ExternalItemRow, sqlx::Error>,
) -> Result<ExternalItemRecord, IntegrationStoreError> {
    match res {
        Ok(row) => decode_item_row(row),
        Err(err)
            if matches!(
                unique_violation_constraint(&err),
                Some("external_items_active_ticket_uidx")
                    | Some("external_items_identity_generation_uidx")
            ) =>
        {
            Err(IntegrationStoreError::refusal(
                IntegrationRefusalCode::IntegrationItemAlreadyLinked,
                "external item is already linked or recorded",
            ))
        }
        Err(err) => Err(err.into()),
    }
}

/// Update observed external state, counts, activity summary and item-level error (§2.1 #3, §4.5).
pub async fn update_item_observation(
    db: &mut PgConnection,
    input: &UpdateItemObservationInput,
) -> Result<ExternalItemRecord, IntegrationStoreError> {
    let error_code = validate_item_error_code(input.last_error_code)?;
    let query = sqlx::query_as::<_, ExternalItemRow>(concat!(
        "UPDATE checklist.external_items
         SET normalized_state = $2,
             state_label = $3,
             visibility = $4,
             counts = $5,
             last_external_updated_at = COALESCE($6, last_external_updated_at),
             observed_at = $7,
             content_sha256 = $8,
             latest_activity_summary = COALESCE($9, latest_activity_summary),
             last_error_code = $10,
             updated_at = clock_timestamp()
         WHERE id = $1 AND disposition <> 'tombstone_purged'
         RETURNING ",
        item_columns!()
    ))
    .bind(&input.id);
    let row = bind_observation_fields(query, encode_observation!(input))
        .bind(input.latest_activity_summary.as_deref())
        .bind(error_code)
        .fetch_optional(db)
        .await?
        .ok_or(IntegrationStoreError::NotFound)?;
    decode_item_row(row)
}

/// Detach an external item from its ticket while retaining the `external_items` record (§7.3).
pub async fn unlink_external_item(
    db: &mut PgConnection,
    project_id: &str,
    external_item_id: &str,
) -> Result<ExternalItemRecord, IntegrationStoreError> {
    let row = sqlx::query_as::<_, ExternalItemRow>(concat!(
        "UPDATE checklist.external_items
         SET disposition = 'unlinked',
             task_id = NULL,
             updated_at = clock_timestamp()
         WHERE id = $1 AND project_id = $2
           AND disposition IN ('imported', 'linked')
         RETURNING ",
        item_columns!()
    ))
    .bind(external_item_id)
    .bind(project_id)
    .fetch_optional(db)
    .await?
    .ok_or(IntegrationStoreError::NotFound)?;
    decode_item_row(row)
}

/// Allocate the next regression generation when a Checklist-resolved item regresses (§4.5).
pub async fn allocate_regression_generation(
    db: &mut PgConnection,
    resolved_item_id: &str,
) -> Result<(i32, Option<String>), IntegrationStoreError> {
    let row: Option<(i32, Option<String>)> = sqlx::query_as(
        "UPDATE checklist.external_items
         SET disposition = 'resolved_then_regressed',
             updated_at = clock_timestamp()
         WHERE id = $1
           AND disposition IN ('imported', 'linked')
           AND checklist_resolved_at IS NOT NULL
         RETURNING regression_generation + 1, task_id::text",
    )
    .bind(resolved_item_id)
    .fetch_optional(db)
    .await?;
    row.ok_or_else(|| {
        IntegrationStoreError::conflict(
            "cannot allocate regression generation for an item not resolved by Checklist",
        )
    })
}

/// Record which Checklist outbox action closed or resolved an external item (§6.1).
pub async fn record_item_checklist_close(
    db: &mut PgConnection,
    external_item_id: &str,
    action_id: Option<&str>,
    mark_resolved: bool,
) -> Result<ExternalItemRecord, IntegrationStoreError> {
    let row = sqlx::query_as::<_, ExternalItemRow>(concat!(
        "UPDATE checklist.external_items
         SET checklist_closed_by_action_id = $2,
             checklist_resolved_at = CASE
                 WHEN $3 THEN COALESCE(checklist_resolved_at, clock_timestamp())
                 WHEN $2 IS NULL THEN NULL
                 ELSE checklist_resolved_at
             END,
             updated_at = clock_timestamp()
         WHERE id = $1 AND disposition <> 'tombstone_purged'
         RETURNING ",
        item_columns!()
    ))
    .bind(external_item_id)
    .bind(action_id)
    .bind(mark_resolved)
    .fetch_optional(db)
    .await?
    .ok_or(IntegrationStoreError::NotFound)?;
    decode_item_row(row)
}
