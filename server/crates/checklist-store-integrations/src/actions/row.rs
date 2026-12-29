//! Row projection, decoding and post-receipt item sync for `checklist.integration_actions`.

use checklist_integration_core::ExternalActionKind;
use sqlx::{FromRow, PgConnection, postgres::PgRow};

use crate::codec::{col_enum, col_opt_enum, col_opt_json};
use crate::error::IntegrationStoreError;
use crate::items::record_item_checklist_close;
use crate::types::{ActionOutboxState, IntegrationActionRecord};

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

macro_rules! active_action_candidate {
    ($cond:literal) => {
        concat!(
            "SELECT a.id FROM checklist.integration_actions a
             JOIN checklist.integration_links l ON l.id = a.link_id
             JOIN checklist.integration_connections c ON c.id = a.connection_id
             WHERE ",
            $cond,
            " AND a.attempts < a.max_attempts
              AND l.state = 'active' AND l.removed_at IS NULL
              AND c.state = 'active'
             ORDER BY a.due_at, a.id
             LIMIT $3
             FOR UPDATE OF a SKIP LOCKED"
        )
    };
}
pub(super) use active_action_candidate;

#[derive(FromRow)]
struct ActionCore {
    id: String,
    project_id: String,
    task_id: String,
    external_item_id: String,
    link_id: String,
    connection_id: String,
    idempotency_marker: String,
    comment_body: String,
    commit_sha: Option<String>,
    attempts: i32,
    max_attempts: i32,
    due_at: time::OffsetDateTime,
    lease_owner: Option<String>,
    lease_expires_at: Option<time::OffsetDateTime>,
    created_at: time::OffsetDateTime,
    updated_at: time::OffsetDateTime,
    completed_at: Option<time::OffsetDateTime>,
}

impl<'r> FromRow<'r, PgRow> for IntegrationActionRecord {
    fn from_row(r: &'r PgRow) -> Result<Self, sqlx::Error> {
        let c = ActionCore::from_row(r)?;
        Ok(Self {
            id: c.id,
            project_id: c.project_id,
            task_id: c.task_id,
            external_item_id: c.external_item_id,
            link_id: c.link_id,
            connection_id: c.connection_id,
            trigger_event: col_enum(r, "trigger_event")?,
            action_kind: col_enum(r, "action_kind")?,
            idempotency_marker: c.idempotency_marker,
            comment_body: c.comment_body,
            commit_sha: c.commit_sha,
            state: col_enum(r, "state")?,
            attempts: c.attempts,
            max_attempts: c.max_attempts,
            due_at: c.due_at,
            lease_owner: c.lease_owner,
            lease_expires_at: c.lease_expires_at,
            last_error_code: col_opt_enum(r, "last_error_code")?,
            receipt: col_opt_json(r, "receipt_json")?,
            created_at: c.created_at,
            updated_at: c.updated_at,
            completed_at: c.completed_at,
        })
    }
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
