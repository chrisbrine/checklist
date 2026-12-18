mod planning;
use super::{TriageWrite, group_id, projection, row_revision, touch};
use crate::projects::ticket_effects as tickets;
use checklist_domain::triages::WorkEvent;
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use checklist_store_projects::{Actor, CommandResult, Fault, id, revision, string};
use serde_json::{Value, json};
use sqlx::{Acquire, PgConnection};
use std::collections::BTreeSet;

const MAX_MEMBERS: usize = 1000;

// The assembled review fragment supplies the same protected task_complete
// operation used for one ticket. It runs on the caller's savepoint.
pub trait CompleteMember: Send + Sync {
    fn complete<'db>(
        &self,
        db: &'db mut PgConnection,
        project: &'db str,
        args: &'db Value,
        actor: &'db Actor,
        events: &'db mut Vec<EventDraft>,
    ) -> std::pin::Pin<Box<dyn Future<Output = CommandResult> + Send + 'db>>;
}

#[derive(PartialEq, sqlx::FromRow)]
pub struct MemberId {
    task: String,
    interval: String,
}

pub(crate) async fn discover(
    db: &mut PgConnection,
    project: &str,
    triage: &str,
) -> Result<Vec<MemberId>, Error> {
    Ok(sqlx::query_as(
        "SELECT m.task_id::text AS task,m.id::text AS interval
         FROM checklist.triage_memberships m JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
         WHERE m.project_id=$1 AND m.triage_id=$2 AND m.exited_at IS NULL AND NOT t.trashed AND NOT t.purged ORDER BY m.joined_at,m.id LIMIT $3",
    )
    .bind(project)
    .bind(triage)
    .bind((MAX_MEMBERS + 1) as i64)
    .fetch_all(db)
    .await?)
}

pub async fn transition(
    work: &mut TriageWrite<'_>,
    db: &mut PgConnection,
    args: &Value,
    discovered: &[MemberId],
    complete: Option<&dyn CompleteMember>,
) -> Result<Value, Fault> {
    let planning::Snapshot {
        triage,
        members,
        tasks,
    } = planning::snapshot(work, db, args, discovered).await?;
    let target = status_target(db, work.project, args).await?;
    let category = target["category"].as_str().ok_or(Error::Conflict)?;
    if target["retired"] == true || matches!(category, "active" | "review") {
        return Err(Fault::code("INVALID_TRANSITION"));
    }
    let reason = args
        .get("reason")
        .map(|v| string(v, 4000, true))
        .transpose()?
        .unwrap_or("Triage status action");
    let snapshot: Vec<_> = tasks.iter().map(|task| json!({
        "task_id":task["id"],"key":task["key"],"title":task["title"],"status_id":task["status_id"],
        "revision":task["revision"]
    })).collect();
    let completion = planning::completion(args, &members, category, complete)?;
    let plan = planning::MemberTransition {
        target: &target,
        reason,
        completion,
        snapshot: &snapshot,
    };
    let planning::Preview { checked, unchanged } =
        planning::preview(work, db, &tasks, &plan).await?;
    let changed = planning::apply_checked(work, db, checked, completion).await?;
    let completed: &[Value] = if completion.is_some() { &changed } else { &[] };
    if !changed.is_empty() {
        let rev = if completion.is_some() {
            // Terminal reconciliation already revised the Triage per exit.
            row_revision(&projection::group(db, work.project, &triage).await?)?
        } else {
            touch(db, work.project, &triage).await?
        };
        let event = json!({
            "target_status_id":target["id"],"member_snapshot":snapshot,
            "changed_task_ids":changed,"completed_task_ids":completed
        });
        work.event(&triage, "triage_status_applied", rev, event);
    }
    Ok(json!({
        "triage":projection::project_view(db,work.project,&triage).await?,
        "member_snapshot":snapshot,"changed_task_ids":changed,"unchanged_task_ids":unchanged,
        "completed_task_ids":completed,"no_op":changed.is_empty(),
        "reason":if members.is_empty() { "empty_triage" } else if changed.is_empty() { "already_at_target" } else { "applied" }
    }))
}

async fn apply_member(
    db: &mut PgConnection,
    project: &str,
    input: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
    complete: Option<&dyn CompleteMember>,
) -> CommandResult {
    if let Some(complete) = complete {
        complete.complete(db, project, input, actor, events).await
    } else {
        tickets::write(db, project, "task_transition", input, actor, events).await
    }
}

async fn status_target(db: &mut PgConnection, project: &str, args: &Value) -> Result<Value, Fault> {
    match (args.get("target_status_id"), args.get("action")) {
        (Some(status), None) => Ok(sqlx::query_scalar(
            "SELECT to_jsonb(s) FROM checklist.statuses s WHERE project_id=$1 AND id=$2",
        )
        .bind(project)
        .bind(id(status)?)
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)?),
        (None, Some(action)) => {
            let category = match action.as_str() {
                Some("complete") => "done",
                Some(action) => checklist_domain::tickets::action_category(action)
                    .ok_or_else(|| Fault::code("INVALID_TRANSITION"))?,
                None => return Err(Fault::code("INVALID_INPUT")),
            };
            Ok(sqlx::query_scalar(
                "SELECT to_jsonb(s) FROM checklist.statuses s WHERE project_id=$1 AND category=$2 AND NOT retired
                 ORDER BY storage_order LIMIT 1",
            ).bind(project).bind(category).fetch_optional(db).await?.ok_or(Error::NotFound)?)
        }
        _ => Err(Fault::code("INVALID_INPUT")),
    }
}

fn blocker_message(code: &'static str) -> &'static str {
    match code {
        "CLAIM_CONFLICT" => "Active work or verification must be released before changing status.",
        "SOURCE_EXECUTION_ACTIVE" => {
            "Verify that source execution stopped and recover it before changing status."
        }
        "TASK_SUPERSEDED" => "Reopen the superseded ticket before queueing it.",
        "INVALID_TRANSITION" => "The ticket cannot move to this status.",
        _ => code,
    }
}
