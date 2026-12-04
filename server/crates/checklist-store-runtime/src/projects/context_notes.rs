use super::*;
use crate::admission::CommandOutcome;
use checklist_store_communication_service::communication::{Author, apply};
use serde_json::json;

pub(super) async fn send(
    db: &mut PgConnection,
    project: &str,
    actor: &Actor,
    tickets: &[String],
    events: &mut Vec<EventDraft>,
) -> Result<(), Fault> {
    for ticket in tickets {
        let work = apply(
            db,
            "message_send",
            project,
            &json!({
                "task_id":ticket,
                "body":"An agent changed the project brief or pinned decisions. Read the current project context before continuing.",
            }),
            Author::Worker(&actor.issuer),
        )
        .await?;
        match work.outcome {
            CommandOutcome::Complete(Terminal::Success(_)) => events.extend(work.events),
            CommandOutcome::Complete(Terminal::Failure { code, .. }) => {
                return Err(Fault::Rule(
                    "CONTEXT_CHANGE_UNAVAILABLE",
                    json!({"notice_error":code}),
                ));
            }
            CommandOutcome::Queue { .. } => return Err(Error::Conflict.into()),
        }
    }
    Ok(())
}
