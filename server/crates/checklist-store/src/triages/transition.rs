use super::{TriageWrite, group_id, projection, row_revision, touch};
use crate::{
    Error,
    events::EventDraft,
    projects::{Actor, CommandResult, Fault, id, revision, string},
    tickets,
};
use checklist_domain::triages::WorkEvent;
use serde_json::{Value, json};
use sqlx::{Acquire, PgConnection};
use std::collections::BTreeSet;

const MAX_MEMBERS: usize = 1000;

// The assembled review fragment supplies the same protected task_complete
// operation used for one ticket. It runs on the caller's savepoint.
pub(crate) trait CompleteMember: Send + Sync {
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
pub(crate) struct MemberId {
    task: String,
    interval: String,
}

pub(crate) async fn discover(
    db: &mut PgConnection,
    project: &str,
    triage: &str,
) -> Result<Vec<MemberId>, Error> {
    Ok(sqlx::query_as(
        "SELECT task_id::text AS task,id::text AS interval FROM checklist.triage_memberships
         WHERE project_id=$1 AND triage_id=$2 AND exited_at IS NULL
         ORDER BY joined_at,id LIMIT $3",
    )
    .bind(project)
    .bind(triage)
    .bind((MAX_MEMBERS + 1) as i64)
    .fetch_all(db)
    .await?)
}

impl TriageWrite<'_> {
    pub(crate) async fn transition(
        &mut self,
        db: &mut PgConnection,
        args: &Value,
        discovered: &[MemberId],
        complete: Option<&dyn CompleteMember>,
    ) -> Result<Value, Fault> {
        let triage = group_id(args)?;
        let members = discover(db, self.project, triage).await?;
        if members != discovered {
            // The shared command runner aborts and retries the entire admission
            // transaction on 40001. No receipt survives a failed discovery.
            return Err(super::retry_discovery(db).await.into());
        }
        let group = projection::group(db, self.project, triage).await?;
        revision(args, row_revision(&group)?)?;
        if members.len() > MAX_MEMBERS {
            return Err(Fault::code("CAPACITY_EXCEEDED"));
        }
        let expected = args
            .get("expected_member_revisions")
            .and_then(Value::as_object)
            .ok_or_else(|| Fault::code("REVISION_REQUIRED"))?;
        let current_ids: BTreeSet<_> = members.iter().map(|row| row.task.as_str()).collect();
        let supplied_ids: BTreeSet<_> = expected.keys().map(String::as_str).collect();
        if current_ids != supplied_ids {
            return Err(Fault::Rule(
                "REVISION_CONFLICT",
                json!({
                    "current_member_ids":members.iter().map(|row| &row.task).collect::<Vec<_>>(),
                    "missing_member_ids":current_ids.difference(&supplied_ids).collect::<Vec<_>>(),
                    "unexpected_member_ids":supplied_ids.difference(&current_ids).collect::<Vec<_>>()
                }),
            ));
        }
        let mut tasks = Vec::with_capacity(members.len());
        let mut conflicts = Vec::new();
        for member in &members {
            let task = tickets::raw(db, self.project, &member.task).await?;
            let wanted = expected[&member.task]
                .as_i64()
                .filter(|n| *n > 0)
                .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
            let revision = row_revision(&task)?;
            if revision != wanted {
                conflicts.push(
                    json!({"task_id":member.task,"key":task["key"],"title":task["title"],
                    "expected_revision":wanted,"current_revision":revision}),
                );
            }
            tasks.push(task);
        }
        if !conflicts.is_empty() {
            return Err(Fault::Rule(
                "REVISION_CONFLICT",
                json!({"blockers":conflicts}),
            ));
        }
        let target = status_target(db, self.project, args).await?;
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
        let completion = if !members.is_empty() && category == "done" {
            let cursors = args
                .get("expected_direction_cursors")
                .and_then(Value::as_object)
                .ok_or_else(|| Fault::code("DIRECTION_CURSOR_REQUIRED"))?;
            if cursors.len() != members.len()
                || members.iter().any(|m| {
                    cursors
                        .get(&m.task)
                        .and_then(Value::as_str)
                        .is_none_or(str::is_empty)
                })
            {
                return Err(Fault::code("DIRECTION_CURSOR_REQUIRED"));
            }
            Some((
                complete.ok_or_else(|| Fault::code("CONTEXT_CHANGE_UNAVAILABLE"))?,
                cursors,
            ))
        } else {
            None
        };
        let mut blockers = Vec::new();
        let mut changed = Vec::new();
        let mut unchanged = Vec::new();
        let mut checked = Vec::new();
        for task in &tasks {
            let mut input = json!({"task_id":task["id"],"expected_revision":task["revision"],
                "target_status_id":target["id"],"reason":reason});
            if let Some((_, cursors)) = completion {
                let task_id = task["id"].as_str().ok_or(Error::Conflict)?;
                input["direction_cursor"] = cursors
                    .get(task_id)
                    .cloned()
                    .ok_or_else(|| Fault::code("DIRECTION_CURSOR_REQUIRED"))?;
                if let Some(manifest) = task.get("current_manifest_id") {
                    input["current_manifest_id"] = manifest.clone();
                }
            }
            let mut savepoint = db.begin().await?;
            let result = apply_member(
                &mut savepoint,
                self.project,
                &input,
                self.actor,
                &mut Vec::new(),
                completion.map(|(run, _)| run),
            )
            .await;
            savepoint.rollback().await?;
            match result {
                Ok(_) if completion.is_none() && task["status_id"] == target["id"] => {
                    unchanged.push(task["id"].clone())
                }
                Ok(_) => checked.push(input),
                Err(Fault::Rule(code, details)) => blockers.push(json!({
                    "task_id":task["id"],"key":task["key"],"title":task["title"],
                    "code":code,"message":blocker_message(code),"details":details
                })),
                Err(error) => return Err(error),
            }
        }
        if !blockers.is_empty() {
            return Err(Fault::Rule(
                "TRIAGE_TRANSITION_BLOCKED",
                json!({
                    "blockers":blockers,"target_status_id":target["id"],"member_snapshot":snapshot
                }),
            ));
        }
        for input in checked {
            let task = apply_member(
                db,
                self.project,
                &input,
                self.actor,
                &mut self.events,
                completion.map(|(run, _)| run),
            )
            .await?;
            self.reconcile(db, &task, WorkEvent::Status).await?;
            changed.push(input["task_id"].clone());
        }
        let completed: &[Value] = if completion.is_some() { &changed } else { &[] };
        if !changed.is_empty() {
            let rev = if completion.is_some() {
                // Terminal reconciliation already revised the Triage per exit.
                row_revision(&projection::group(db, self.project, triage).await?)?
            } else {
                touch(db, self.project, triage).await?
            };
            let event = json!({
                "target_status_id":target["id"],"member_snapshot":snapshot,
                "changed_task_ids":changed,"completed_task_ids":completed
            });
            self.event(triage, "triage_status_applied", rev, event);
        }
        Ok(json!({
            "triage":projection::project_view(db,self.project,triage).await?,
            "member_snapshot":snapshot,"changed_task_ids":changed,"unchanged_task_ids":unchanged,
            "completed_task_ids":completed,"no_op":changed.is_empty(),
            "reason":if members.is_empty() { "empty_triage" } else if changed.is_empty() { "already_at_target" } else { "applied" }
        }))
    }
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
