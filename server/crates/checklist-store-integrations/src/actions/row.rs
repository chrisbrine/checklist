//! Row projection, decoding and post-receipt item sync for `checklist.integration_actions`.

use checklist_integration_core::ExternalActionKind;
use serde_json::Value;
use sqlx::{FromRow, PgConnection};
use time::OffsetDateTime;

use crate::codec::enum_from_wire;
use crate::error::IntegrationStoreError;
use crate::items::record_item_checklist_close;
use crate::types::{ActionOutboxState, IntegrationActionRecord};

#[derive(FromRow)]
pub(super) struct ActionRow {
    id: String,
    project_id: String,
    task_id: String,
    external_item_id: String,
    link_id: String,
    connection_id: String,
    trigger_event: String,
    action_kind: String,
    idempotency_marker: String,
    comment_body: String,
    commit_sha: Option<String>,
    state: String,
    attempts: i32,
    max_attempts: i32,
    due_at: OffsetDateTime,
    lease_owner: Option<String>,
    lease_expires_at: Option<OffsetDateTime>,
    last_error_code: Option<String>,
    receipt_json: Option<Value>,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
    completed_at: Option<OffsetDateTime>,
}

macro_rules! action_columns {
    () => {
        "a.id::text, a.project_id::text, a.task_id::text, a.external_item_id::text,
         a.link_id::text, a.connection_id::text, a.trigger_event, a.action_kind,
         a.idempotency_marker, a.comment_body, a.commit_sha, a.state, a.attempts,
         a.max_attempts, a.due_at, a.lease_owner, a.lease_expires_at,
         a.last_error_code, a.receipt_json, a.created_at, a.updated_at, a.completed_at"
    };
}
pub(super) use action_columns;

pub(super) fn decode_action_row(
    row: ActionRow,
) -> Result<IntegrationActionRecord, IntegrationStoreError> {
    let last_error_code = row
        .last_error_code
        .as_deref()
        .map(|code| enum_from_wire(code, "last_error_code"))
        .transpose()?;
    let receipt = row
        .receipt_json
        .map(serde_json::from_value)
        .transpose()
        .map_err(|_| IntegrationStoreError::conflict("invalid receipt_json"))?;
    Ok(IntegrationActionRecord {
        id: row.id,
        project_id: row.project_id,
        task_id: row.task_id,
        external_item_id: row.external_item_id,
        link_id: row.link_id,
        connection_id: row.connection_id,
        trigger_event: enum_from_wire(&row.trigger_event, "trigger_event")?,
        action_kind: enum_from_wire(&row.action_kind, "action_kind")?,
        idempotency_marker: row.idempotency_marker,
        comment_body: row.comment_body,
        commit_sha: row.commit_sha,
        state: enum_from_wire(&row.state, "state")?,
        attempts: row.attempts,
        max_attempts: row.max_attempts,
        due_at: row.due_at,
        lease_owner: row.lease_owner,
        lease_expires_at: row.lease_expires_at,
        last_error_code,
        receipt,
        created_at: row.created_at,
        updated_at: row.updated_at,
        completed_at: row.completed_at,
    })
}

pub(super) async fn sync_item_close_from_receipt(
    db: &mut PgConnection,
    record: &IntegrationActionRecord,
) -> Result<(), IntegrationStoreError> {
    if record.state != ActionOutboxState::Applied {
        return Ok(());
    }
    match record.action_kind {
        ExternalActionKind::CloseCompleted | ExternalActionKind::CloseNotPlanned => {
            let _ =
                record_item_checklist_close(db, &record.external_item_id, Some(&record.id), false)
                    .await?;
        }
        ExternalActionKind::Resolve => {
            let _ =
                record_item_checklist_close(db, &record.external_item_id, Some(&record.id), true)
                    .await?;
        }
        ExternalActionKind::Reopen | ExternalActionKind::Unresolve => {
            let _ = record_item_checklist_close(db, &record.external_item_id, None, false).await?;
        }
        ExternalActionKind::Comment => {}
    }
    Ok(())
}
