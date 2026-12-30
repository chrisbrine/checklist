use super::Fault;
use checklist_store_admission::TransactionWork;
use checklist_store_core::{Error, lock_project_work};
use checklist_store_events::EventDraft;
use checklist_store_core::queues::{Job, enqueue_job};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::future::Future;

mod processing;

pub const JOB_KIND: &str = "media_terminal_warning";
pub const PAGE_SIZE: i64 = 8;

pub trait TerminalMediaNotes {
    fn current(
        &self,
        db: &mut PgConnection,
        project: &str,
        task: &str,
    ) -> impl Future<Output = Result<Option<Value>, Fault>> + Send;

    /// An absent or stale receiving grant means saved for pickup.
    fn append(
        &self,
        db: &mut PgConnection,
        project: &str,
        task: &str,
        body: &str,
        fence: Option<&Value>,
    ) -> impl Future<Output = Result<TransactionWork<String>, Fault>> + Send;
}

#[derive(Deserialize, Serialize)]
pub struct Trigger {
    task: String,
    key: String,
    reason: Option<String>,
    fence: Option<Value>,
    grant_revision: i64,
    after: String,
    round: Option<Progress>,
}

#[derive(Deserialize, Serialize)]
struct Progress {
    id: String,
    revision: i64,
    phase: Phase,
}

#[derive(Deserialize, Serialize)]
enum Phase {
    Named { after: String },
    Draft { after: String, pending: i64 },
    Manifest { ordinal: u64, pending: i64 },
    CloseManifest { ordinal: u64 },
    Recipients { after: String, body: String },
}

/// Run after the terminal status/disposition update and before Triage exit.
/// The project fence protects one immutable trigger and its pre-exit route.
pub async fn ticket_terminated(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    notes: &impl TerminalMediaNotes,
) -> Result<Vec<EventDraft>, Fault> {
    lock_project_work(db, project).await?;
    let status: Option<(String, String, i64, i64)> = sqlx::query_as(
        "SELECT t.key::text,CASE WHEN t.details->>'disposition'='superseded' THEN 'superseded'
                                ELSE s.category END,t.revision::bigint,
                COALESCE((SELECT revision FROM checklist.media_terminal_grant_epoch WHERE project_id=$1),0)
         FROM checklist.tickets t JOIN checklist.statuses s
           ON (s.project_id,s.id)=(t.project_id,t.status_id)
         WHERE t.project_id=$1 AND t.id=$2 AND NOT t.purged
           AND EXISTS (SELECT FROM checklist.media_terminal_links l WHERE l.project_id=$1
                       AND l.task_id=$2 AND l.unlinked_at IS NULL)",
    )
    .bind(project)
    .bind(task)
    .fetch_optional(&mut *db)
    .await?;
    let Some((key, status, revision, grant_revision)) = status else {
        return Ok(Vec::new());
    };
    let reason = match status.as_str() {
        "done" | "completed" => None,
        "canceled" | "cancelled" => Some("canceled".into()),
        "superseded" => Some("superseded".into()),
        _ => return Ok(Vec::new()),
    };
    let id = checklist_domain::identity::Digest::canonical(&(project, task, revision))
        .map_err(Error::from)?
        .to_string();
    let trigger = Trigger {
        task: task.into(),
        key,
        reason,
        fence: notes.current(db, project, task).await?,
        grant_revision,
        after: String::new(),
        round: None,
    };
    enqueue_trigger(db, project, task, &id, &trigger).await?;
    Ok(Vec::new())
}

async fn enqueue_trigger(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    id: &str,
    trigger: &Trigger,
) -> Result<(), Fault> {
    let inserted = sqlx::query(
        "INSERT INTO checklist.internal_receipts
            (id,project_id,family,revision,subject_id,state,created_at,details)
         VALUES($1,$2,'media_terminal_trigger',1,$3,'pending',clock_timestamp(),$4)
         ON CONFLICT(id) DO NOTHING",
    )
    .bind(id)
    .bind(project)
    .bind(task)
    .bind(json!(trigger))
    .execute(&mut *db)
    .await?;
    if inserted.rows_affected() == 1 {
        enqueue_job(
            db,
            &Job {
                kind: JOB_KIND,
                dedupe_key: id,
                project_id: Some(project),
                machine_id: None,
                target_id: id,
                target_generation: None,
            },
        )
        .await?;
        sqlx::query("SELECT pg_notify('checklist_jobs','')")
            .execute(db)
            .await?;
    }
    Ok(())
}
