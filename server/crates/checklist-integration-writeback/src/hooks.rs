//! Thin transactional hooks called by ratcheted store crates (`CL-749` Phase 2).
//!
//! Keeps orchestration logic inside `checklist-integration-writeback` so call sites in
//! `checklist-store-review-mutations` and `checklist-store-project-service` stay 1–2 lines
//! and fast-path immediately when a ticket has zero linked external items.

mod registry;

use checklist_store_integrations::list_ticket_external_items;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::WritebackError;
use crate::note::validate_external_note;
use crate::planner::{
    TicketTransitionTarget, WritebackEnqueueOutcome, WritebackTransitionInput,
    enqueue_writeback_for_transition,
};
use crate::projection::{ExternalItemCardView, load_ticket_external_cards};
use registry::registry_for_items;

/// One committed status transition observed in a ticket mutation transaction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StatusTransitionEvent<'a> {
    pub task_id: &'a str,
    pub revision: i64,
    pub from_status_id: &'a str,
    pub to_status_id: &'a str,
}

/// Validate an optional `external_note` field inside JSON command arguments (`work_submit`, `task_complete`).
pub fn parse_external_note_arg(args: &Value) -> Result<Option<String>, String> {
    match args.get("external_note") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => validate_external_note(raw)
            .map(Some)
            .map_err(|err| err.to_string()),
        Some(_) => Err("external_note must be a string".to_owned()),
    }
}

/// Extract a verified fixing commit SHA from `manifest.details["evidence"]["source_capture"]` if present.
pub fn extract_commit_sha(manifest_details: &Value) -> Option<String> {
    let capture = &manifest_details["evidence"]["source_capture"];
    for field in [
        "base_revision",
        "head_sha",
        "commit_sha",
        "git_head",
        "head",
        "base_sha",
    ] {
        if let Some(sha) = capture.get(field).and_then(Value::as_str).map(str::trim)
            && is_hex_commit_sha(sha)
        {
            return Some(sha.to_ascii_lowercase());
        }
    }
    None
}

/// Enqueue `Done { review_passed: true }` write-back inside the ticket completion transaction.
/// Short-circuits with zero extra queries when the ticket has no linked external items.
pub async fn enqueue_done_for_manifest(
    db: &mut PgConnection,
    project_id: &str,
    task_id: &str,
    transition_revision: i64,
    manifest_details: &Value,
    override_note: Option<&str>,
) -> Result<WritebackEnqueueOutcome, WritebackError> {
    let items = list_ticket_external_items(db, project_id, task_id).await?;
    if items.is_empty() {
        return Ok(WritebackEnqueueOutcome::default());
    }
    let incarnation = load_store_incarnation(db).await?;
    let registry = registry_for_items(&items);
    let manifest_note = manifest_details
        .get("external_note")
        .and_then(Value::as_str);
    let external_note = override_note.or(manifest_note);
    let commit_sha = extract_commit_sha(manifest_details);
    enqueue_writeback_for_transition(
        db,
        &registry,
        &WritebackTransitionInput {
            store_incarnation: incarnation,
            project_id,
            task_id,
            transition_revision,
            target: TicketTransitionTarget::Done {
                review_passed: true,
            },
            external_note,
            commit_sha: commit_sha.as_deref(),
        },
    )
    .await
}

/// Load DB-only `ExternalItemCardView` items for `review_context` (zero live provider calls).
pub async fn review_context_external_cards(
    db: &mut PgConnection,
    project_id: &str,
    task_id: &str,
) -> Result<Vec<ExternalItemCardView>, WritebackError> {
    let items = list_ticket_external_items(db, project_id, task_id).await?;
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let registry = registry_for_items(&items);
    load_ticket_external_cards(db, &registry, project_id, task_id, true).await
}

/// Enqueue `Canceled` or `Reopened` write-back inside the same PG transaction as `task_transition`,
/// `task_bulk_edit`, or `task_bulk_undo`.
pub async fn enqueue_for_status_transitions(
    db: &mut PgConnection,
    project_id: &str,
    transitions: &[StatusTransitionEvent<'_>],
) -> Result<usize, WritebackError> {
    if transitions.is_empty() {
        return Ok(0);
    }
    let mut incarnation = None;
    let mut affected = 0;
    for event in transitions {
        affected += process_status_event(db, project_id, event, &mut incarnation).await?;
    }
    Ok(affected)
}

async fn process_status_event(
    db: &mut PgConnection,
    project_id: &str,
    event: &StatusTransitionEvent<'_>,
    incarnation: &mut Option<Uuid>,
) -> Result<usize, WritebackError> {
    let items = list_ticket_external_items(db, project_id, event.task_id).await?;
    if items.is_empty() {
        return Ok(0);
    }
    let Some(target) =
        classify_status_transition(db, project_id, event.from_status_id, event.to_status_id)
            .await?
    else {
        return Ok(0);
    };
    let store_incarnation = match *incarnation {
        Some(id) => id,
        None => {
            let loaded = load_store_incarnation(db).await?;
            *incarnation = Some(loaded);
            loaded
        }
    };
    let registry = registry_for_items(&items);
    let outcome = enqueue_writeback_for_transition(
        db,
        &registry,
        &WritebackTransitionInput {
            store_incarnation,
            project_id,
            task_id: event.task_id,
            transition_revision: event.revision,
            target,
            external_note: None,
            commit_sha: None,
        },
    )
    .await?;
    Ok(outcome.enqueued.len() + outcome.skipped_receipts.len())
}

async fn classify_status_transition(
    db: &mut PgConnection,
    project_id: &str,
    from_status_id: &str,
    to_status_id: &str,
) -> Result<Option<TicketTransitionTarget>, WritebackError> {
    let to_cat = load_status_category(db, project_id, to_status_id).await?;
    if matches!(to_cat.as_deref(), Some("canceled" | "cancelled")) {
        return Ok(Some(TicketTransitionTarget::Canceled));
    }
    let from_cat = load_status_category(db, project_id, from_status_id).await?;
    let was_closed = matches!(from_cat.as_deref(), Some("done" | "canceled" | "cancelled"));
    let is_closed = matches!(to_cat.as_deref(), Some("done" | "canceled" | "cancelled"));
    Ok((was_closed && !is_closed).then_some(TicketTransitionTarget::Reopened))
}

async fn load_status_category(
    db: &mut PgConnection,
    project_id: &str,
    status_id: &str,
) -> Result<Option<String>, WritebackError> {
    Ok(sqlx::query_scalar(
        "SELECT category FROM checklist.statuses WHERE project_id = $1 AND id = $2",
    )
    .bind(project_id)
    .bind(status_id)
    .fetch_optional(db)
    .await?)
}

async fn load_store_incarnation(db: &mut PgConnection) -> Result<Uuid, WritebackError> {
    Ok(
        sqlx::query_scalar("SELECT incarnation FROM checklist.installation WHERE singleton")
            .fetch_one(db)
            .await?,
    )
}

fn is_hex_commit_sha(raw: &str) -> bool {
    (7..=64).contains(&raw.len()) && raw.bytes().all(|b| b.is_ascii_hexdigit())
}
