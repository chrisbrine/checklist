use super::*;

pub(super) async fn check(
    db: &mut PgConnection,
    (p, task_id): (&str, &str),
    input: &Value,
    before: &Value,
    (mutation, effects): (&Mutation<'_>, &Effects<'_>),
    row: &mut Value,
) -> Result<(), Fault> {
    if before["purged"] == true {
        return Err(Fault::code("NOT_FOUND"));
    }
    let kind = mutation.change["kind"].as_str().ok_or(Error::InvalidInput)?;
    match kind {
        "status" => preview_status(db, (p, task_id), input, before, mutation, row).await,
        "readiness" => readiness::preview(db, (p, task_id), (input, before), mutation, row).await,
        "archive" => {
            preview_archive(db, (p, task_id), input, before, (mutation, effects), row).await
        }
        _ => preview_via_savepoint(db, p, input, before, (mutation, effects)).await,
    }
}

pub(super) fn check_common(input: &Value, task: &Value) -> Result<(), Fault> {
    revision(input, task["revision"].as_i64().ok_or(Error::Conflict)?)?;
    if crate::has_work(task) {
        return Err(Fault::code("CLAIM_CONFLICT"));
    }
    Ok(())
}

async fn preview_status(
    db: &mut PgConnection,
    (p, task_id): (&str, &str),
    input: &Value,
    task: &Value,
    mutation: &Mutation<'_>,
    row: &mut Value,
) -> Result<(), Fault> {
    check_common(input, task)?;
    let mut call = input.clone();
    let mut compensation = mutation.change.clone();
    let is_undo =
        operation::prepare_undo(db, (p, task_id), task, mutation, &mut call, &mut compensation)
            .await?
            .is_some();
    if !is_undo {
        call["action"] = compensation["action"].clone();
        if let Some(reason) = compensation.get("reason") {
            call["reason"] = reason.clone();
        }
    }
    let validated = validate_transition(db, p, task, &call, is_undo).await?;
    row["would_change"] = json!(task["status_id"] != validated.target["id"]);
    row["target_status_id"] = validated.target["id"].clone();
    row["target_status"] = validated.target["name"].clone();
    row["target_status_category"] = json!(validated.category);
    Ok(())
}

async fn preview_archive(
    db: &mut PgConnection,
    (p, task_id): (&str, &str),
    input: &Value,
    task: &Value,
    (mutation, effects): (&Mutation<'_>, &Effects<'_>),
    row: &mut Value,
) -> Result<(), Fault> {
    check_common(input, task)?;
    let mut call = input.clone();
    let mut compensation = mutation.change.clone();
    operation::prepare_undo(db, (p, task_id), task, mutation, &mut call, &mut compensation).await?;
    operation::check_archive_policy(db, p, effects.actor).await?;
    retirement_safe(db, p, task).await?;
    let action = compensation["action"].as_str().unwrap_or("archive");
    let (would_change, field, value) = match action {
        "archive" => (task["archived"] != true, "target_archived", true),
        "unarchive" => (task["archived"] != false, "target_archived", false),
        "trash" => (task["trashed"] != true, "target_trashed", true),
        "restore" => (task["trashed"] != false, "target_trashed", false),
        _ => return Err(Fault::code("INVALID_INPUT")),
    };
    row["would_change"] = json!(would_change);
    row[field] = json!(value);
    Ok(())
}

async fn preview_via_savepoint(
    db: &mut PgConnection,
    p: &str,
    input: &Value,
    before: &Value,
    (mutation, effects): (&Mutation<'_>, &Effects<'_>),
) -> Result<(), Fault> {
    let mut check = db.begin().await?;
    let mut preview = Effects {
        events: &mut Vec::new(),
        ..*effects
    };
    let result = perform(&mut check, p, input, before, mutation, &mut preview).await;
    check.rollback().await?;
    result?;
    Ok(())
}
