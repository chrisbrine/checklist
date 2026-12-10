//! Ticket mutations with media retirement and Triage membership effects.
use checklist_store_events::EventDraft;
use checklist_store_projects::{Actor, CommandResult, Fault};
use checklist_store_tickets::mutations::{Effects, TerminalTransition};
pub(crate) use checklist_store_tickets::{get, raw, relation_list};
use serde_json::Value;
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
    let mut effects = Effects {
        actor,
        events,
        terminal: TERMINAL,
    };
    let mut data =
        checklist_store_tickets::mutations::write(db, project, method, args, &mut effects).await?;
    if method == "task_create"
        && let Some(triage_arg) = args.get("triage_id").filter(|value| !value.is_null())
    {
        let task_id = data["id"]
            .as_str()
            .ok_or(checklist_store_core::Error::Conflict)?
            .to_owned();
        let membership = checklist_store_triage::add_new_task(
            db,
            project,
            actor,
            effects.events,
            triage_arg,
            &task_id,
        )
        .await?;
        data = get(db, project, &task_id).await?;
        data["triage_membership"] = membership;
    }
    Ok(data)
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
