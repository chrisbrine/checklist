//! Durable write-back outbox transactions for `checklist.integration_actions` (§2.1 #4, §6.1).
mod batch;
mod lease;
mod row;
use crate::{
    codec::{enum_to_wire, require_non_empty},
    error::IntegrationStoreError,
    pending::record_integration_work_mutation,
    types::{ActionOutboxState, ActionTriggerEvent, IntegrationActionRecord},
};
pub use batch::{ActionContextBatch, load_action_contexts};
use checklist_integration_core::{
    ActionReceiptState, ExternalActionKind, ExternalActionReceipt, IntegrationReasonCode,
    validate_public_safe_comment,
};
use checklist_store_projects::new_id;
pub use lease::{lease_due_actions, next_due_action_at, renew_action_leases};
use row::{action_columns, sync_item_close_from_receipt};
use sqlx::PgConnection;
/// Retry backoff intervals in seconds matching `docs/external-integrations.md` §6.1.
pub const RETRY_BACKOFF_SECONDS: [i64; 6] = [30, 120, 600, 1_800, 7_200, 21_600];
#[derive(Clone, Debug)]
pub struct EnqueueActionInput {
    pub idempotency_marker: String,
    pub max_attempts: i32,
    pub trigger_event: ActionTriggerEvent,
    pub action_kind: ExternalActionKind,
    pub comment_body: String,
    pub commit_sha: Option<String>,
    pub project_id: String,
    pub task_id: String,
    pub external_item_id: String,
    pub link_id: String,
    pub connection_id: String,
}
pub fn retry_backoff_seconds(attempt: i32) -> i64 {
    let idx = attempt
        .saturating_sub(1)
        .clamp(0, (RETRY_BACKOFF_SECONDS.len() - 1) as i32) as usize;
    RETRY_BACKOFF_SECONDS[idx]
}
pub async fn enqueue_action(
    db: &mut PgConnection,
    input: &EnqueueActionInput,
) -> Result<IntegrationActionRecord, IntegrationStoreError> {
    require_non_empty(&input.idempotency_marker, "idempotency_marker", 256)?;
    if input.max_attempts <= 0 {
        return Err(IntegrationStoreError::invalid("max_attempts must be > 0"));
    }
    if let Err(v) = validate_public_safe_comment(&input.comment_body) {
        return Err(IntegrationStoreError::invalid(format!(
            "unsafe comment: {v:?}"
        )));
    }
    let id = new_id();
    let inserted = sqlx::query_as::<_, IntegrationActionRecord>(concat!(
        "INSERT INTO checklist.integration_actions AS a (
             id, project_id, task_id, external_item_id, link_id, connection_id,
             trigger_event, action_kind, idempotency_marker, comment_body, commit_sha,
             state, attempts, max_attempts, due_at, created_at, updated_at
         ) VALUES (
             $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11,
             'pending', 0, $12, clock_timestamp(), clock_timestamp(), clock_timestamp()
         ) ON CONFLICT (idempotency_marker) DO NOTHING RETURNING ",
        action_columns!()
    ))
    .bind(&id)
    .bind(&input.project_id)
    .bind(&input.task_id)
    .bind(&input.external_item_id)
    .bind(&input.link_id)
    .bind(&input.connection_id)
    .bind(enum_to_wire(&input.trigger_event)?)
    .bind(enum_to_wire(&input.action_kind)?)
    .bind(&input.idempotency_marker)
    .bind(&input.comment_body)
    .bind(input.commit_sha.as_deref())
    .bind(input.max_attempts)
    .fetch_optional(&mut *db)
    .await?;
    if let Some(rec) = inserted {
        record_integration_work_mutation();
        return Ok(rec);
    }
    let existing = sqlx::query_as::<_, IntegrationActionRecord>(concat!(
        "SELECT ",
        action_columns!(),
        " FROM checklist.integration_actions a WHERE a.idempotency_marker = $1"
    ))
    .bind(&input.idempotency_marker)
    .fetch_one(db)
    .await?;
    if existing.state == ActionOutboxState::Pending {
        record_integration_work_mutation();
    }
    Ok(existing)
}
/// Record a transient attempt failure with backoff, finalize as `failed` when attempts
/// exhaust, or finalize as `canceled_disconnect` if the connection/link was revoked or removed.
pub async fn record_action_retry(
    db: &mut PgConnection,
    action_id: &str,
    lease_owner: &str,
    error_code: IntegrationReasonCode,
    retry_after_secs: Option<i64>,
) -> Result<IntegrationActionRecord, IntegrationStoreError> {
    let current: Option<(i32, i32, bool)> = sqlx::query_as(
        "SELECT a.attempts, a.max_attempts,
                (c.state = 'revoked' OR l.removed_at IS NOT NULL OR l.state = 'no_account')
         FROM checklist.integration_actions a
         JOIN checklist.integration_links l ON l.id = a.link_id
         JOIN checklist.integration_connections c ON c.id = a.connection_id
         WHERE a.id = $1 AND a.state = 'leased' AND a.lease_owner = $2
         FOR UPDATE OF a",
    )
    .bind(action_id)
    .bind(lease_owner)
    .fetch_optional(&mut *db)
    .await?;
    let (attempts, max_attempts, disconnected) = current.ok_or(IntegrationStoreError::NotFound)?;
    let terminal = disconnected || attempts >= max_attempts;
    let next_state = if disconnected {
        "canceled_disconnect"
    } else if attempts >= max_attempts {
        "failed"
    } else {
        "pending"
    };
    let delay = retry_after_secs
        .unwrap_or_else(|| retry_backoff_seconds(attempts))
        .clamp(1, 86_400) as f64;
    Ok(sqlx::query_as::<_, IntegrationActionRecord>(concat!(
        "UPDATE checklist.integration_actions AS a
         SET state = $4, lease_owner = NULL, lease_expires_at = NULL, last_error_code = $3,
             due_at = CASE WHEN $5 THEN due_at ELSE clock_timestamp() + make_interval(secs => $6) END,
             completed_at = CASE WHEN $5 THEN clock_timestamp() ELSE completed_at END,
             updated_at = clock_timestamp()
         WHERE a.id = $1 AND a.state = 'leased' AND a.lease_owner = $2
         RETURNING ",
        action_columns!()
    ))
    .bind(action_id).bind(lease_owner).bind(error_code.as_str()).bind(next_state).bind(terminal).bind(delay)
    .fetch_one(db)
    .await?)
}
pub async fn record_action_receipt(
    db: &mut PgConnection,
    action_id: &str,
    lease_owner: &str,
    receipt: &ExternalActionReceipt,
) -> Result<IntegrationActionRecord, IntegrationStoreError> {
    let next_state = match receipt.state {
        ActionReceiptState::Applied => ActionOutboxState::Applied,
        ActionReceiptState::Skipped => ActionOutboxState::Skipped,
        ActionReceiptState::Failed => ActionOutboxState::Failed,
        ActionReceiptState::Pending => {
            return Err(IntegrationStoreError::invalid("receipt cannot be pending"));
        }
    };
    let receipt_json = serde_json::to_value(receipt)
        .map_err(|_| IntegrationStoreError::invalid("invalid receipt"))?;
    let record = sqlx::query_as::<_, IntegrationActionRecord>(concat!(
        "UPDATE checklist.integration_actions AS a
         SET state = $3, lease_owner = NULL, lease_expires_at = NULL, last_error_code = $4,
             receipt_json = $5, completed_at = clock_timestamp(), updated_at = clock_timestamp()
         WHERE a.id = $1 AND a.state = 'leased' AND a.lease_owner = $2
         RETURNING ",
        action_columns!()
    ))
    .bind(action_id)
    .bind(lease_owner)
    .bind(enum_to_wire(&next_state)?)
    .bind(receipt.reason_code.map(|r| r.as_str()))
    .bind(receipt_json)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(IntegrationStoreError::NotFound)?;
    sync_item_close_from_receipt(db, &record).await?;
    Ok(record)
}
pub async fn list_ticket_actions(
    db: &mut PgConnection,
    project_id: &str,
    task_id: &str,
    limit: i64,
) -> Result<Vec<IntegrationActionRecord>, IntegrationStoreError> {
    Ok(sqlx::query_as::<_, IntegrationActionRecord>(concat!(
        "SELECT ",
        action_columns!(),
        " FROM checklist.integration_actions a WHERE a.project_id = $1 AND a.task_id = $2
          ORDER BY a.created_at DESC, a.id LIMIT $3"
    ))
    .bind(project_id)
    .bind(task_id)
    .bind(limit.clamp(1, 200))
    .fetch_all(db)
    .await?)
}
