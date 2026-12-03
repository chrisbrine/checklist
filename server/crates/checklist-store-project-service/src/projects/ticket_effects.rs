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
    checklist_store_tickets::mutations::write(db, project, method, args, &mut effects).await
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
