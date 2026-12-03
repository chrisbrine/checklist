//! Terminal ticket-media composition with protected communication notes.
use crate::{Fault as MediaFault, TerminalMediaNotes};
use checklist_store_admission::TransactionWork;
use checklist_store_communication::messages::terminal_notes;
use checklist_store_events::EventDraft;
use checklist_store_projects::Fault;
use serde_json::Value;
use sqlx::PgConnection;

pub async fn terminate_ticket_media(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Vec<EventDraft>, Fault> {
    crate::ticket_terminated(db, project, task, &TerminalNotes)
        .await
        .map_err(|fault| match fault {
            MediaFault::Auth(error) => Fault::Store(error.into()),
            MediaFault::Rule(code, details) => Fault::Rule(code, details),
        })
}

pub struct TerminalNotes;

impl TerminalMediaNotes for TerminalNotes {
    async fn current(
        &self,
        db: &mut PgConnection,
        project: &str,
        task: &str,
    ) -> Result<Option<Value>, MediaFault> {
        terminal_notes::current(db, project, task)
            .await
            .map_err(media_fault)
    }

    async fn append(
        &self,
        db: &mut PgConnection,
        project: &str,
        task: &str,
        body: &str,
        fence: Option<&Value>,
    ) -> Result<TransactionWork<String>, MediaFault> {
        terminal_notes::append(db, project, task, body, fence)
            .await
            .map_err(media_fault)
    }
}

fn media_fault(fault: Fault) -> MediaFault {
    match fault {
        Fault::Store(error) => MediaFault::Auth(error.into()),
        Fault::Rule(code, details) => MediaFault::Rule(code, details),
    }
}
