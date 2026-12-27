use super::*;
mod undo;
pub(super) use undo::prepare as prepare_undo;
pub(super) async fn perform(
    db: &mut PgConnection, p: &str, input: &Value, task: &Value,
    mutation: &Mutation<'_>, effects: &mut Effects<'_>,
) -> Result<i64, Fault> {
    let Mutation { change, .. } = *mutation;
    revision(input, task["revision"].as_i64().ok_or(Error::Conflict)?)?;
    let task_id = id(&task["id"])?;
    if crate::has_work(task) { return Err(Fault::code("CLAIM_CONFLICT")); }
    if !matches!(change["kind"].as_str(), Some("status" | "archive" | "assignee")) {
        retirement_safe(db, p, task).await?;
    }
    let kind = change["kind"].as_str().ok_or(Error::InvalidInput)?;
    if kind == "triage" { return triage::apply(db, p, task, mutation, effects).await; }
    let (mut call, mut compensation) = (input.clone(), change.clone());
    if let Some(restore_manifest) = undo::prepare(db, (p, task_id), task, mutation, &mut call, &mut compensation).await? {
        return transition(db, p, task, &call, Some(restore_manifest.as_deref()), effects).await;
    }
    dispatch(db, p, task, (&mut call, &compensation, mutation, kind), effects).await
}

pub(super) async fn check_archive_policy(db: &mut PgConnection, p: &str, actor: &Actor) -> Result<(), Fault> {
    if actor.proof.is_none()
        && checklist_store_projects::project(db, p).await?["policy"]["agent_rule_changes"] == "owner_only"
    {
        return Err(Fault::code("POLICY_DENIED"));
    }
    Ok(())
}

async fn archive_change(
    db: &mut PgConnection, p: &str, task: &Value, call: &Value,
    mutation: &Mutation<'_>, effects: &mut Effects<'_>,
) -> Result<i64, Fault> {
    let task_id = id(&task["id"])?;
    let Mutation { change, original, .. } = *mutation;
    check_archive_policy(db, p, effects.actor).await?;
    let result = archive(db, p, task, call, effects).await?;
    if let Some(orig) = original {
        let row = orig["rows"].as_array()
            .and_then(|rows| rows.iter().find(|row| row["task_id"] == task_id))
            .ok_or(Error::Conflict)?;
        if matches!(change["action"].as_str(), Some("archive" | "unarchive"))
            && task["archived_at"] == row["after"]["archived_at"]
        {
            sqlx::query("UPDATE checklist.tickets SET details=(details-'archived_at') ||
                CASE WHEN $3::text IS NULL THEN '{}'::jsonb ELSE jsonb_build_object('archived_at',$3::text) END
                WHERE project_id=$1 AND id=$2").bind(p).bind(task_id).bind(row["before"]["archived_at"].as_str()).execute(&mut *db).await?;
        }
    }
    Ok(result)
}

async fn assignment_change(
    db: &mut PgConnection, p: &str, task: &Value, call: &mut Value,
    (compensation, undo): (&Value, bool), effects: &mut Effects<'_>,
) -> Result<i64, Fault> {
    let (actor, task_id) = (effects.actor, id(&task["id"])?);
    call["patch"] = json!({"planned_assignee":compensation["planned_assignee"]});
    if let Some(reason) = compensation.get("assignment_reason") {
        call["patch"]["assignment_reason"] = reason.clone();
    }
    let clear_reason = undo
        && call["patch"]["assignment_reason"].is_null()
        && assignment_kind(&call["patch"]["planned_assignee"]) != "agent";
    if undo && call["patch"]["assignment_reason"].is_null() {
        call["patch"]["assignment_reason"] = json!("Undo bulk assignment");
    }
    let rev = edit(db, p, task, call, actor, effects.events).await?;
    if clear_reason {
        sqlx::query("UPDATE checklist.tickets SET details=details-'assignment_reason' WHERE project_id=$1 AND id=$2")
            .bind(p).bind(task_id).execute(&mut *db).await?;
    }
    Ok(rev)
}

async fn tags_change(
    db: &mut PgConnection, p: &str, task: &Value, call: &mut Value,
    compensation: &Value, effects: &mut Effects<'_>,
) -> Result<i64, Fault> {
    let remove = ids(&compensation["remove"]);
    let mut tags = ids(&task["tag_ids"]);
    tags.retain(|tag| !remove.contains(tag));
    for tag in ids(&compensation["add"]) {
        if !tags.contains(&tag) { tags.push(tag); }
    }
    call["patch"] = json!({"tag_ids":tags});
    edit(db, p, task, call, effects.actor, effects.events).await
}

async fn epic_change(
    db: &mut PgConnection, p: &str, task: &Value, call: &mut Value,
    compensation: &Value, effects: &mut Effects<'_>,
) -> Result<i64, Fault> {
    let target = id(&compensation["epic_id"])?;
    let source = task["epic_id"].as_str();
    let target_revision = epics::get(db, p, target).await?["revision"].clone();
    call["action"] = json!("move");
    call["group_id"] = json!(target);
    call["expected_task_revision"] = call["expected_revision"].clone();
    call["expected_revision"] = target_revision;
    if let Some(source) = source {
        call["from_epic_id"] = json!(source);
        call["from_epic_revision"] = epics::get(db, p, source).await?["revision"].clone();
    }
    epics::membership(db, p, call, effects.actor, effects.events).await
}

async fn dispatch(
    db: &mut PgConnection, p: &str, task: &Value,
    (call, compensation, mutation, kind): (&mut Value, &Value, &Mutation<'_>, &str),
    effects: &mut Effects<'_>,
) -> Result<i64, Fault> {
    match kind {
        "status" => {
            call["action"] = compensation["action"].clone();
            if let Some(reason) = compensation.get("reason") { call["reason"] = reason.clone(); }
            transition(db, p, task, call, None, effects).await
        }
        "readiness" => readiness::apply(db, p, task, call, compensation, effects).await,
        "archive" => {
            call["action"] = compensation["action"].clone();
            archive_change(db, p, task, call, mutation, effects).await
        }
        "tags" => tags_change(db, p, task, call, compensation, effects).await,
        "assignee" => assignment_change(db, p, task, call, (compensation, mutation.original.is_some()), effects).await,
        "epic" => epic_change(db, p, task, call, compensation, effects).await,
        _ => Err(Fault::code("INVALID_INPUT")),
    }
}
