use super::{Fault, Record, TerminalMediaNotes, array};
use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use serde_json::Value;
use sqlx::PgConnection;

pub(super) struct Warning<'a> {
    pub project: &'a str,
    pub round: &'a str,
    pub task: &'a str,
    pub trigger: Option<&'a str>,
    pub body: &'a str,
    pub fence: Option<&'a Value>,
}

pub(super) async fn dispatch_recipient(
    db: &mut PgConnection,
    notes: &impl TerminalMediaNotes,
    warning: Warning<'_>,
    events: &mut Vec<EventDraft>,
) -> Result<(), Fault> {
    let Warning {
        project,
        round,
        task,
        trigger,
        body,
        fence,
    } = warning;
    let id = Digest::canonical(&(round, trigger, task))
        .map_err(Error::from)?
        .to_string();
    let inserted = sqlx::query(
        "INSERT INTO checklist.internal_receipts
            (id,project_id,family,revision,subject_id,state,created_at,details)
         VALUES($1,$2,'media_terminal_warning_recipient',1,$3,'pending',clock_timestamp(),
                jsonb_build_object('task_id',$4::text))
         ON CONFLICT(id) DO NOTHING",
    )
    .bind(&id)
    .bind(project)
    .bind(round)
    .bind(task)
    .execute(&mut *db)
    .await?;
    if inserted.rows_affected() == 0 {
        return Ok(());
    }
    let retained: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.tickets WHERE project_id=$1 AND id=$2 AND NOT purged)",
    )
    .bind(project)
    .bind(task)
    .fetch_one(&mut *db)
    .await?;
    let message = if retained {
        let work = notes.append(db, project, task, body, fence).await?;
        events.extend(work.events);
        Some(work.outcome)
    } else {
        None
    };
    sqlx::query(
        "UPDATE checklist.internal_receipts SET state=$2,revision=revision+1,
           details=details::jsonb || jsonb_strip_nulls(jsonb_build_object('message_id',$3::text))
         WHERE id=$1",
    )
    .bind(id)
    .bind(if message.is_some() {
        "complete"
    } else {
        "retired"
    })
    .bind(message)
    .execute(db)
    .await?;
    Ok(())
}

pub(super) fn legacy_warnings(round: &Record) -> &[Value] {
    let warnings = array(&round.body["done_task_warnings"]);
    if warnings.is_empty() {
        std::slice::from_ref(&round.body["done_task_warning"])
    } else {
        warnings
    }
}
