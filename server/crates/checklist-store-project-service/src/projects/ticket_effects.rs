//! Ticket mutations with media retirement and Triage membership effects.
use checklist_store_events::EventDraft;
use checklist_store_projects::{Actor, CommandResult, Fault};
use checklist_store_tickets::mutations::{
    ChangeTriageMembership, Effects, TerminalTransition, TriageMembershipChange, TriageRestore,
};
pub(crate) use checklist_store_tickets::{get, raw, relation_list};
use checklist_store_triage::{TriageWrite, projection, row_revision};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(crate) async fn write(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> CommandResult {
    const TERMINAL: TerminalTransition = |db, project, task, actor, events| {
        Box::pin(finish_terminal_transition(db, project, task, actor, events))
    };
    const TRIAGE_MEMBERSHIP: ChangeTriageMembership = |db, project, task, change, actor, events| {
        Box::pin(change_triage_membership(
            db, project, task, change, actor, events,
        ))
    };
    let event_start = events.len();
    let mut effects = Effects { actor, events, terminal: TERMINAL, triage_membership: TRIAGE_MEMBERSHIP };
    let expected_triage_rev = if method == "task_create" { parse_expected_triage_revision(args)? } else { None };
    let mut data = checklist_store_tickets::mutations::write(db, project, method, args, &mut effects).await?;
    if data["preview"] != true {
        enqueue_writeback_transitions(db, project, &effects.events[event_start..]).await?;
    }
    if method == "task_create" && let Some(triage_arg) = args.get("triage_id").filter(|v| !v.is_null()) {
        let task_id = data["id"].as_str().ok_or(checklist_store_core::Error::Conflict)?.to_owned();
        let (epic_membership, links) = (data["epic_membership"].clone(), data["links"].clone());
        let membership = checklist_store_triage::add_new_task(
            db, project, actor, effects.events, (triage_arg, expected_triage_rev), &task_id,
        ).await?;
        data = get(db, project, &task_id).await?;
        data["triage_membership"] = membership;
        data["epic_membership"] = epic_membership;
        data["links"] = links;
    }
    Ok(data)
}

async fn enqueue_writeback_transitions(db: &mut PgConnection, project: &str, events: &[EventDraft]) -> Result<(), Fault> {
    let transitions: Vec<_> = events.iter().filter(|e| e.kind == "task_transitioned").filter_map(|e| {
        Some(checklist_integration_writeback::StatusTransitionEvent {
            task_id: e.entity_id.as_deref()?,
            revision: e.entity_revision?,
            from_status_id: e.payload["from_status_id"].as_str()?,
            to_status_id: e.payload["to_status_id"].as_str()?,
        })
    }).collect();
    if !transitions.is_empty() {
        checklist_integration_writeback::enqueue_for_status_transitions(db, project, &transitions)
            .await.map_err(|_| checklist_store_core::Error::Conflict)?;
    }
    Ok(())
}

fn parse_expected_triage_revision(args: &Value) -> Result<Option<i64>, Fault> {
    let Some(value) = args.get("expected_triage_revision").filter(|v| !v.is_null()) else { return Ok(None); };
    if args.get("triage_id").filter(|v| !v.is_null()).is_none() {
        return Err(Fault::Rule("INVALID_INPUT", json!({"field": "expected_triage_revision", "expected": "requires triage_id"})));
    }
    value.as_i64().filter(|&n| n >= 0).map(Some)
        .ok_or_else(|| Fault::Rule("INVALID_INPUT", json!({"field": "expected_triage_revision", "expected": "nonnegative integer"})))
}

async fn change_triage_membership(
    db: &mut PgConnection,
    project: &str,
    task: &Value,
    change: TriageMembershipChange<'_>,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<(), Fault> {
    let mut write = TriageWrite {
        project,
        actor,
        events: Vec::new(),
    };
    let triage = change.triage;
    let group = projection::group(db, project, triage).await?;
    let revision = row_revision(&group)?;
    let revision = match (&change.restore, group["archived"] == true) {
        (Some(TriageRestore::AutoArchived(expected)), true) => {
            reopen_bulk_archive(db, &mut write, &group, (triage, revision, *expected)).await?
        }
        (Some(TriageRestore::Open), true) => return Err(Fault::code("UNDO_TRIAGE_ARCHIVED")),
        _ => revision,
    };
    let args = json!({"triage_id":triage,"task_id":task["id"],"action":change.action,
        "expected_revision":revision,"expected_task_revision":task["revision"]});
    let restore_archived = matches!(change.restore, Some(TriageRestore::AlreadyArchived));
    write.bulk_membership(db, &args, restore_archived).await?;
    events.extend(write.events);
    Ok(())
}

async fn reopen_bulk_archive(
    db: &mut PgConnection,
    write: &mut TriageWrite<'_>,
    group: &Value,
    (triage, revision, expected): (&str, i64, i64),
) -> Result<i64, Fault> {
    if revision != expected || group["archive_reason"] != "empty_without_orchestrator" {
        return Err(Fault::code("UNDO_CONFLICT"));
    }
    write
        .edit(
            db,
            &json!({"triage_id":triage,"expected_revision":revision,"archived":false}),
        )
        .await?;
    Ok(revision + 1)
}

pub(crate) async fn finish_terminal_transition(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<(), Fault> {
    events
        .extend(checklist_store_media_decisions::terminate_ticket_media(db, project, task).await?);
    let (_, membership_events) = checklist_store_triage::reconcile_work(
        db,
        project,
        task,
        checklist_domain::triages::WorkEvent::Status,
        checklist_store_triage::WorkAttribution {
            principal: &actor.principal,
            session: actor
                .proof
                .is_none()
                .then_some((&actor.issuer, actor.generation)),
            owner_proof: actor.proof,
        },
    )
    .await?;
    events.extend(membership_events);
    Ok(())
}
