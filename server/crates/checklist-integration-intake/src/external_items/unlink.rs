//! Mutating `external_item_unlink` handler and shared ticket/key/actor helpers (`CL-755`).

use checklist_store_core::{Error as StoreError, lock_project_work};
use checklist_store_events::EventDraft;
use checklist_store_integrations::{
    ExternalItemDisposition, ExternalItemRecord, IntegrationStoreError, list_ticket_external_items,
    unlink_external_item,
};
use checklist_store_projects::{
    Actor, Fault,
    keys::{KeyKind, resolve_id},
    new_id,
};
use serde_json::json;
use sqlx::PgConnection;

use crate::error::IntakeError;
use crate::external_items::types::{ExternalItemUnlinkRequest, ExternalItemUnlinkResult};

const MAX_REASON_BYTES: usize = 1_000;

pub(super) async fn run_unlink_in_tx(
    db: &mut PgConnection,
    req: &ExternalItemUnlinkRequest,
) -> Result<(ExternalItemUnlinkResult, Vec<EventDraft>), IntakeError> {
    validate_unlink_request(req)?;
    lock_project_work(db, &req.project_id).await?;
    let task_id = resolve_task_id(db, &req.project_id, &req.task_id).await?;
    let revision = require_ticket(db, &req.project_id, &task_id, false).await?;
    let items = list_ticket_external_items(db, &req.project_id, &task_id).await?;
    let target = select_unlink_target(items, req)?;
    let previous_disposition = target.disposition;
    let updated = unlink_external_item(db, &req.project_id, &target.id).await?;
    let canceled = cancel_pending_item_actions(db, &req.project_id, &task_id, &target.id).await?;
    let events = unlink_history_events(
        req,
        &task_id,
        &updated,
        previous_disposition,
        revision,
        canceled,
    );
    Ok((
        ExternalItemUnlinkResult {
            external_item: updated.into(),
            previous_task_id: task_id,
            canceled_pending_actions: canceled,
        },
        events,
    ))
}

pub(super) async fn resolve_task_id(
    db: &mut PgConnection,
    project_id: &str,
    raw_task_id: &str,
) -> Result<String, IntakeError> {
    resolve_id(db, project_id, KeyKind::Task, "task_id", raw_task_id)
        .await
        .map_err(|fault| match fault {
            Fault::Store(StoreError::NotFound) | Fault::Rule("NOT_FOUND", _) => {
                IntegrationStoreError::NotFound.into()
            }
            Fault::Store(StoreError::InvalidInput) | Fault::Rule("INVALID_INPUT", _) => {
                IntakeError::invalid("invalid task_id")
            }
            Fault::Store(err) => IntakeError::Database(err),
            Fault::Rule(_, details) => IntakeError::invalid(details.to_string()),
        })
}

fn validate_unlink_request(req: &ExternalItemUnlinkRequest) -> Result<(), IntakeError> {
    if [
        req.project_id.as_str(),
        req.task_id.as_str(),
        req.actor.as_str(),
    ]
    .into_iter()
    .any(|v| v.trim().is_empty())
    {
        return Err(IntakeError::invalid(
            "project_id, task_id, and actor are required",
        ));
    }
    if req
        .reason
        .as_deref()
        .is_some_and(|r| r.len() > MAX_REASON_BYTES)
    {
        return Err(IntakeError::invalid("reason exceeds 1000 bytes"));
    }
    Ok(())
}

fn unlink_history_events(
    req: &ExternalItemUnlinkRequest,
    task_id: &str,
    updated: &ExternalItemRecord,
    previous_disposition: ExternalItemDisposition,
    revision: i64,
    canceled: u64,
) -> Vec<EventDraft> {
    let actor = caller_actor(&req.actor);
    let event_payload = json!({
        "origin": actor.origin(),
        "external_item_id": updated.id,
        "provider_id": updated.identity.provider_id,
        "external_key": updated.external_key,
        "previous_disposition": previous_disposition,
        "reason": req.reason,
        "canceled_pending_actions": canceled,
    });
    vec![
        actor.event(
            &req.project_id,
            (task_id, "ticket"),
            "external_item_unlinked",
            revision,
            event_payload.clone(),
        ),
        actor.event(
            &req.project_id,
            (&updated.id, "integration"),
            "external_item_unlinked",
            1,
            event_payload,
        ),
    ]
}

pub(super) async fn require_ticket(
    db: &mut PgConnection,
    project_id: &str,
    task_id: &str,
    reject_trashed: bool,
) -> Result<i64, IntakeError> {
    let row: Option<(i64, bool, bool)> = sqlx::query_as(
        "SELECT revision::bigint, trashed, purged
         FROM checklist.tickets
         WHERE project_id = $1 AND id = $2",
    )
    .bind(project_id)
    .bind(task_id)
    .fetch_optional(db)
    .await?;
    let Some((revision, trashed, purged)) = row else {
        return Err(IntegrationStoreError::NotFound.into());
    };
    if purged || (reject_trashed && trashed) {
        return Err(IntegrationStoreError::NotFound.into());
    }
    Ok(revision)
}

pub(super) fn caller_actor(actor: &str) -> Actor {
    Actor {
        principal: actor.to_owned(),
        issuer: actor.to_owned(),
        generation: 0,
        key_version: 0,
        proof: None,
        command_id: new_id(),
    }
}

fn select_unlink_target(
    items: Vec<ExternalItemRecord>,
    req: &ExternalItemUnlinkRequest,
) -> Result<ExternalItemRecord, IntakeError> {
    let matches: Vec<ExternalItemRecord> = items
        .into_iter()
        .filter(|item| {
            matches!(
                item.disposition,
                ExternalItemDisposition::Imported | ExternalItemDisposition::Linked
            ) && req
                .external_item_id
                .as_deref()
                .is_none_or(|id| item.id == id)
                && req
                    .provider_id
                    .as_deref()
                    .is_none_or(|p| item.identity.provider_id == p)
                && req
                    .external_key
                    .as_deref()
                    .is_none_or(|k| item.external_key.eq_ignore_ascii_case(k))
        })
        .collect();
    match matches.len() {
        0 => Err(IntegrationStoreError::NotFound.into()),
        1 => Ok(matches.into_iter().next().expect("checked len == 1")),
        _ => Err(IntakeError::invalid(
            "multiple external items match; specify external_item_id or external_key",
        )),
    }
}

async fn cancel_pending_item_actions(
    db: &mut PgConnection,
    project_id: &str,
    task_id: &str,
    external_item_id: &str,
) -> Result<u64, IntakeError> {
    let res = sqlx::query(
        "UPDATE checklist.integration_actions
         SET state = 'canceled_disconnect',
             completed_at = clock_timestamp(),
             updated_at = clock_timestamp()
         WHERE project_id = $1
           AND task_id = $2
           AND state IN ('pending', 'leased')
           AND state = 'pending'
           AND external_item_id = $3",
    )
    .bind(project_id)
    .bind(task_id)
    .bind(external_item_id)
    .execute(db)
    .await?;
    Ok(res.rows_affected())
}
