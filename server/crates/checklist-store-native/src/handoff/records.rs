//! Ticket and immutable handoff record storage.
use super::{ATTEMPT, Work};
use checklist_domain::{identity::Digest, tickets::closing};
use checklist_store_admission::{CommandOutcome, ReceiptBody, Terminal, TransactionWork};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

/// Add the fallback to an already authorized exact ticket projection in the same
/// snapshot, after the decoded base record has been read from the cache.
pub async fn project_ticket(
    db: &mut PgConnection,
    project: &str,
    ticket: &mut Value,
) -> Result<(), Error> {
    ticket
        .as_object_mut()
        .ok_or(Error::Conflict)?
        .remove("codex_handoff");
    if ["archived", "trashed", "purged"]
        .iter()
        .any(|flag| ticket[*flag] == true)
        || ticket["status_category"].as_str().is_none_or(closing)
    {
        return Ok(());
    }
    let task = ticket["id"].as_str().ok_or(Error::Conflict)?;
    if let Some(attempt) = latest_attempt(db, project, task)
        .await?
        .filter(Attempt::fallback)
    {
        ticket["codex_handoff"] = json!({
            "state":attempt.state,"attempt_id":attempt.details["attempt_id"],
            "owner_send_receipt":attempt.details["owner_send_receipt"],
        });
    }
    Ok(())
}

/// A work_checkpoint context is the compact task_context projection, so its
/// ticket carries the same fallback after a failed native start.
pub async fn project_checkpoint(
    db: &mut PgConnection,
    method: &str,
    reply: &mut Value,
) -> Result<(), Error> {
    let Some(context) = reply
        .get_mut("context")
        .filter(|_| method == "work_checkpoint")
    else {
        return Ok(());
    };
    let project = context["project_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    match context.get_mut("task") {
        Some(ticket) => project_ticket(db, &project, ticket).await,
        None => Ok(()),
    }
}

pub(super) struct Ticket {
    pub(super) key: String,
    pub(super) revision: i64,
    pub(super) open: bool,
}

pub(super) async fn lock_ticket(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Ticket, Error> {
    let (key, revision, visible, category): (String, i64, bool, Option<String>) = sqlx::query_as(
        "SELECT t.key::text,t.revision::bigint,
             NOT (p.archived OR t.archived OR t.trashed),s.category
         FROM checklist.tickets t JOIN checklist.projects p ON p.id=t.project_id
         LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         WHERE t.project_id=$1 AND t.id=$2 AND NOT t.purged FOR SHARE OF p,t",
    )
    .bind(project)
    .bind(task)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)?;
    Ok(Ticket {
        key,
        revision,
        open: visible
            && category
                .as_deref()
                .is_some_and(|category| !closing(category)),
    })
}

pub(super) struct Attempt {
    pub(super) state: String,
    pub(super) details: Value,
}

impl Attempt {
    pub(super) fn fallback(&self) -> bool {
        matches!(self.state.as_str(), "unavailable" | "refused" | "failed")
    }
}

pub(super) async fn latest_attempt(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Option<Attempt>, Error> {
    let row: Option<(String, Value)> = sqlx::query_as(
        "SELECT a.state,a.details::jsonb FROM checklist.workflow_records c
         JOIN checklist.workflow_records a ON a.id=c.parent_id
            AND a.project_id=c.project_id AND a.task_id=c.task_id AND a.family=$4
         JOIN checklist.projects p ON p.id=c.project_id AND NOT p.archived
         WHERE c.project_id=$1 AND c.task_id=$2 AND c.id=$3 AND c.family='codex_handoff_current'",
    )
    .bind(project)
    .bind(task)
    .bind(current_key(project, task)?)
    .bind(ATTEMPT)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|(state, details)| Attempt { state, details }))
}

pub(super) async fn select_attempt(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    id: Uuid,
) -> Result<(), Error> {
    // Use the selected row under the project fence even if wall time moves backward.
    let updated = sqlx::query(
        "INSERT INTO checklist.workflow_records AS c
         (id,project_id,task_id,family,revision,parent_id,state,created_at,details)
         VALUES ($1,$2,$3,'codex_handoff_current',1,$4,'current',clock_timestamp(),'{}')
         ON CONFLICT(id) DO UPDATE SET parent_id=excluded.parent_id,revision=c.revision+1
         WHERE c.project_id=excluded.project_id AND c.task_id=excluded.task_id AND c.family=excluded.family",
    )
    .bind(current_key(project, task)?)
    .bind(project)
    .bind(task)
    .bind(attempt_key(id))
    .execute(db)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

fn current_key(project: &str, task: &str) -> Result<String, Error> {
    let digest = Digest::canonical(&(project, task))?;
    Ok(format!("codex-handoff-current:{digest}"))
}

pub(super) struct Record<'a> {
    pub(super) id: &'a str,
    pub(super) family: &'a str,
    pub(super) state: &'a str,
    pub(super) actor: &'a str,
    pub(super) details: &'a Value,
}

pub(super) async fn insert_record(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    record: Record<'_>,
) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO checklist.workflow_records
         (id,project_id,task_id,family,revision,state,actor,created_at,details)
         VALUES ($1,$2,$3,$4,1,$5,$6,clock_timestamp(),$7)",
    )
    .bind(record.id)
    .bind(project)
    .bind(task)
    .bind(record.family)
    .bind(record.state)
    .bind(record.actor)
    .bind(record.details)
    .execute(db)
    .await?;
    Ok(())
}

pub(super) fn attempt_key(id: Uuid) -> String {
    format!("codex-handoff-attempt:{id}")
}

pub(super) fn preparation_key(id: Uuid) -> String {
    format!("codex-handoff-preparation:{id}")
}

pub async fn resolve_handoff_task(
    db: &mut sqlx::PgConnection,
    project: &str,
    raw: &str,
) -> Result<Result<String, Work>, Error> {
    if !checklist_domain::identity::identifier_valid(raw) {
        return Ok(Err(task_lookup_failure("INVALID_INPUT")));
    }
    let rows: Vec<(String, bool)> = sqlx::query_as(
        "SELECT id, purged FROM checklist.tickets WHERE project_id=$1 AND (id=$2 OR key=$2) ORDER BY (id=$2) DESC LIMIT 2",
    )
    .bind(project)
    .bind(raw)
    .fetch_all(db)
    .await?;
    let code = if rows.is_empty() {
        Some("NOT_FOUND")
    } else if rows.len() > 1 && rows[0].0 != raw {
        Some("CONFLICT")
    } else if rows[0].1 {
        Some("NOT_FOUND")
    } else {
        None
    };
    if let Some(code) = code {
        return Ok(Err(task_lookup_failure(code)));
    }
    Ok(Ok(rows[0].0.clone()))
}

fn task_lookup_failure(code: &str) -> Work {
    TransactionWork::new(CommandOutcome::Complete(Terminal::Failure {
        code: code.into(),
        body: Some(ReceiptBody::Inline(json!({"field": "task_id"}))),
    }))
}
