//! Transactional persistence of enqueued and immediately-skipped outbox rows (§6.1).

use checklist_integration_core::{
    ActionAppliedVia, ActionReceiptState, ExternalActionKind, ExternalActionReceipt,
};
use checklist_store_integrations::{
    ActionOutboxState, ActionTriggerEvent, EnqueueActionInput, IntegrationActionRecord,
    enqueue_action, list_ticket_actions,
};
use sqlx::PgConnection;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::error::WritebackError;
use crate::planner::{
    DEFAULT_MAX_ATTEMPTS, PlannedItemAction, WritebackEnqueueOutcome, WritebackTransitionInput,
    action_kind_wire, trigger_wire,
};

pub(super) struct ActionTarget<'a> {
    pub link_id: &'a str,
    pub connection_id: &'a str,
    pub external_item_id: &'a str,
    pub marker: &'a str,
}

struct SkippedActionInput<'a> {
    project_id: &'a str,
    task_id: &'a str,
    target: &'a ActionTarget<'a>,
    trigger_event: ActionTriggerEvent,
    action_kind: ExternalActionKind,
    comment_body: &'a str,
    reason_text: &'a str,
}

pub(super) async fn record_disabled_provider_skip(
    db: &mut PgConnection,
    input: &WritebackTransitionInput<'_>,
    target: &ActionTarget<'_>,
    trigger: ActionTriggerEvent,
) -> Result<IntegrationActionRecord, WritebackError> {
    insert_skipped_action(
        db,
        &SkippedActionInput {
            project_id: input.project_id,
            task_id: input.task_id,
            target,
            trigger_event: trigger,
            action_kind: ExternalActionKind::Comment,
            comment_body: "Skipped.",
            reason_text: "Skipped write-back: integration provider is disabled.",
        },
    )
    .await
}

pub(super) async fn apply_planned_item(
    db: &mut PgConnection,
    target: &ActionTarget<'_>,
    plan: (
        ActionTriggerEvent,
        &WritebackTransitionInput<'_>,
        PlannedItemAction,
    ),
    outcome: &mut WritebackEnqueueOutcome,
) -> Result<(), WritebackError> {
    let (trigger, input, planned) = plan;
    match planned {
        PlannedItemAction::Enqueue {
            action_kind,
            comment_body,
            commit_sha,
        } => {
            let record = enqueue_planned(
                db,
                target,
                input,
                (trigger, action_kind, comment_body, commit_sha),
            )
            .await?;
            outcome.enqueued.push(record);
        }
        PlannedItemAction::RecordSkipped {
            action_kind,
            comment_body,
            reason_text,
        } => {
            let record = insert_skipped_action(
                db,
                &SkippedActionInput {
                    project_id: input.project_id,
                    task_id: input.task_id,
                    target,
                    trigger_event: trigger,
                    action_kind,
                    comment_body: &comment_body,
                    reason_text: &reason_text,
                },
            )
            .await?;
            outcome.skipped_receipts.push(record);
        }
        PlannedItemAction::SkipNoReceipt => outcome.skipped_by_config += 1,
    }
    Ok(())
}

async fn enqueue_planned(
    db: &mut PgConnection,
    target: &ActionTarget<'_>,
    input: &WritebackTransitionInput<'_>,
    details: (
        ActionTriggerEvent,
        ExternalActionKind,
        String,
        Option<String>,
    ),
) -> Result<IntegrationActionRecord, WritebackError> {
    let (trigger_event, action_kind, comment_body, commit_sha) = details;
    Ok(enqueue_action(
        db,
        &EnqueueActionInput {
            idempotency_marker: target.marker.to_owned(),
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            trigger_event,
            action_kind,
            comment_body,
            commit_sha,
            project_id: input.project_id.to_owned(),
            task_id: input.task_id.to_owned(),
            external_item_id: target.external_item_id.to_owned(),
            link_id: target.link_id.to_owned(),
            connection_id: target.connection_id.to_owned(),
        },
    )
    .await?)
}

async fn insert_skipped_action(
    db: &mut PgConnection,
    input: &SkippedActionInput<'_>,
) -> Result<IntegrationActionRecord, WritebackError> {
    let id = Uuid::new_v4().to_string();
    let now = OffsetDateTime::now_utc();
    let receipt = ExternalActionReceipt {
        state: ActionReceiptState::Skipped,
        applied_via: Some(ActionAppliedVia::AlreadyInState),
        text: input.reason_text.to_owned(),
        at: now,
        external_action_id: None,
        reason_code: None,
    };
    let receipt_json = serde_json::to_value(&receipt)
        .map_err(|_| WritebackError::InvalidTransition("failed to encode skipped receipt"))?;

    sqlx::query(
        "INSERT INTO checklist.integration_actions (
             id, project_id, task_id, external_item_id, link_id, connection_id,
             trigger_event, action_kind, idempotency_marker, comment_body, commit_sha,
             state, attempts, max_attempts, due_at, receipt_json,
             created_at, updated_at, completed_at
         ) VALUES (
             $1, $2, $3, $4, $5, $6,
             $7, $8, $9, $10, NULL,
             'skipped', 0, 1, clock_timestamp(), $11,
             clock_timestamp(), clock_timestamp(), clock_timestamp()
         ) ON CONFLICT (idempotency_marker) DO NOTHING",
    )
    .bind(&id)
    .bind(input.project_id)
    .bind(input.task_id)
    .bind(input.target.external_item_id)
    .bind(input.target.link_id)
    .bind(input.target.connection_id)
    .bind(trigger_wire(input.trigger_event))
    .bind(action_kind_wire(input.action_kind))
    .bind(input.target.marker)
    .bind(input.comment_body)
    .bind(receipt_json)
    .execute(&mut *db)
    .await?;

    let history = list_ticket_actions(db, input.project_id, input.task_id, 200).await?;
    if let Some(found) = history
        .into_iter()
        .find(|row| row.idempotency_marker == input.target.marker)
    {
        return Ok(found);
    }
    Ok(fallback_skipped_record(id, input, now, receipt))
}

fn fallback_skipped_record(
    id: String,
    input: &SkippedActionInput<'_>,
    now: OffsetDateTime,
    receipt: ExternalActionReceipt,
) -> IntegrationActionRecord {
    IntegrationActionRecord {
        id,
        project_id: input.project_id.to_owned(),
        task_id: input.task_id.to_owned(),
        external_item_id: input.target.external_item_id.to_owned(),
        link_id: input.target.link_id.to_owned(),
        connection_id: input.target.connection_id.to_owned(),
        trigger_event: input.trigger_event,
        action_kind: input.action_kind,
        idempotency_marker: input.target.marker.to_owned(),
        comment_body: input.comment_body.to_owned(),
        commit_sha: None,
        state: ActionOutboxState::Skipped,
        attempts: 0,
        max_attempts: 1,
        due_at: now,
        lease_owner: None,
        lease_expires_at: None,
        last_error_code: None,
        receipt: Some(receipt),
        created_at: now,
        updated_at: now,
        completed_at: Some(now),
    }
}
