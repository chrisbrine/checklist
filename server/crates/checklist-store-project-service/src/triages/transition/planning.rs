use super::*;
use serde_json::Map;

pub(super) struct Snapshot {
    pub(super) triage: String,
    pub(super) members: Vec<MemberId>,
    pub(super) tasks: Vec<Value>,
}
type Completion<'a> = Option<(&'a dyn CompleteMember, &'a Map<String, Value>)>;
pub(super) struct MemberTransition<'a> {
    pub(super) target: &'a Value,
    pub(super) reason: &'a str,
    pub(super) completion: Completion<'a>,
    pub(super) snapshot: &'a [Value],
}
pub(super) struct Preview {
    pub(super) checked: Vec<Value>,
    pub(super) unchanged: Vec<Value>,
}
pub(super) async fn snapshot(
    work: &TriageWrite<'_>,
    db: &mut PgConnection,
    args: &Value,
    discovered: &[MemberId],
) -> Result<Snapshot, Fault> {
    let triage = group_id(args)?.to_owned();
    let members = discover(db, work.project, &triage).await?;
    if members != discovered {
        // The shared command runner aborts and retries the entire admission
        // transaction on 40001. No receipt survives a failed discovery.
        return Err(super::super::retry_discovery(db).await.into());
    }
    let group = projection::group(db, work.project, &triage).await?;
    revision(args, row_revision(&group)?)?;
    if members.len() > MAX_MEMBERS {
        return Err(Fault::code("CAPACITY_EXCEEDED"));
    }
    let expected = args
        .get("expected_member_revisions")
        .and_then(Value::as_object)
        .ok_or_else(|| checklist_store_projects::revision_required("expected_member_revisions", "Read the Triage members and pass their current revisions as expected_member_revisions."))?;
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
        let task = tickets::raw(db, work.project, &member.task).await?;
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
    Ok(Snapshot {
        triage,
        members,
        tasks,
    })
}
pub(super) fn completion<'a>(
    args: &'a Value,
    members: &[MemberId],
    category: &str,
    complete: Option<&'a dyn CompleteMember>,
) -> Result<Completion<'a>, Fault> {
    Ok(if !members.is_empty() && category == "done" {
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
    })
}
pub(super) async fn preview(
    work: &TriageWrite<'_>,
    db: &mut PgConnection,
    tasks: &[Value],
    plan: &MemberTransition<'_>,
) -> Result<Preview, Fault> {
    let mut blockers = Vec::new();
    let mut unchanged = Vec::new();
    let mut checked = Vec::new();
    for task in tasks {
        let input = member_input(task, plan)?;
        let mut savepoint = db.begin().await?;
        let result = apply_member(
            &mut savepoint,
            work.project,
            &input,
            work.actor,
            &mut Vec::new(),
            plan.completion.map(|(run, _)| run),
        )
        .await;
        savepoint.rollback().await?;
        match result {
            Ok(_) if plan.completion.is_none() && task["status_id"] == plan.target["id"] => {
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
                "blockers":blockers,"target_status_id":plan.target["id"],"member_snapshot":plan.snapshot
            }),
        ));
    }
    Ok(Preview { checked, unchanged })
}
fn member_input(task: &Value, plan: &MemberTransition<'_>) -> Result<Value, Fault> {
    let mut input = json!({"task_id":task["id"],"expected_revision":task["revision"],
            "target_status_id":plan.target["id"],"reason":plan.reason});
    if let Some((_, cursors)) = plan.completion {
        let task_id = task["id"].as_str().ok_or(Error::Conflict)?;
        input["direction_cursor"] = cursors
            .get(task_id)
            .cloned()
            .ok_or_else(|| Fault::code("DIRECTION_CURSOR_REQUIRED"))?;
        if let Some(manifest) = task.get("current_manifest_id") {
            input["current_manifest_id"] = manifest.clone();
        }
    }
    Ok(input)
}

pub(super) async fn apply_checked(
    work: &mut TriageWrite<'_>,
    db: &mut PgConnection,
    checked: Vec<Value>,
    completion: Completion<'_>,
) -> Result<Vec<Value>, Fault> {
    let mut changed = Vec::new();
    for input in checked {
        let task = apply_member(
            db,
            work.project,
            &input,
            work.actor,
            &mut work.events,
            completion.map(|(run, _)| run),
        )
        .await?;
        work.reconcile(db, &task, WorkEvent::Status).await?;
        changed.push(input["task_id"].clone());
    }
    Ok(changed)
}
