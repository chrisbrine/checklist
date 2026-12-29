use super::*;

pub(in crate::mutations::bulk) async fn prepare(
    db: &mut PgConnection,
    scope: (&str, &str),
    task: &Value,
    mutation: &Mutation<'_>,
    call: &mut Value,
    compensation: &mut Value,
) -> Result<Option<Option<String>>, Fault> {
    let (p, task_id) = scope;
    let Mutation {
        change,
        original,
        args,
        ..
    } = *mutation;
    let kind = change["kind"].as_str().ok_or(Error::InvalidInput)?;
    if let Some(orig) = original {
        let row = undo_row(db, p, task_id, task, mutation).await?;
        let before = &row["before"];
        let after = &row["after"];
        let field = undo_field(kind, change)?;
        if kind == "readiness" && task["revision"] != row["after_revision"] {
            return Err(Fault::code("UNDO_CONFLICT"));
        }
        if kind != "tags" && task[field] != after[field] {
            return Err(Fault::code("UNDO_CONFLICT"));
        }
        if kind == "status" {
            status(before, after, args, orig, call)?;
            return Ok(Some(
                before["current_manifest_id"].as_str().map(str::to_owned),
            ));
        }
        compensate(kind, field, before, after, task, compensation)?;
    }
    Ok(None)
}

fn status(
    before: &Value,
    after: &Value,
    args: &Value,
    orig: &Value,
    call: &mut Value,
) -> Result<(), Fault> {
    if before["disposition"] != after["disposition"]
        || before["duplicate_of_task_id"] != after["duplicate_of_task_id"]
    {
        return Err(Fault::code("UNDO_UNAVAILABLE"));
    }
    let further = args
        .get("reason")
        .map(|v| string(v, 4000, true))
        .transpose()?
        .unwrap_or_default();
    let mut reason = format!(
        "Undo of bulk change {}",
        orig["command_id"].as_str().ok_or(Error::Conflict)?
    );
    if !further.trim().is_empty() {
        reason.push_str(": ");
        reason.push_str(further.trim());
    }
    if reason.len() > 4000 {
        return Err(Fault::code("INVALID_INPUT"));
    }
    call["target_status_id"] = before["status_id"].clone();
    call["reason"] = json!(reason);
    Ok(())
}

fn compensate(
    kind: &str,
    field: &str,
    before: &Value,
    after: &Value,
    task: &Value,
    compensation: &mut Value,
) -> Result<(), Fault> {
    match kind {
        "readiness" => {
            compensation["to"] = before[field].clone();
        }
        "archive" => {
            compensation["action"] = json!(match (field, before[field] == true) {
                ("trashed", true) => "trash",
                ("trashed", false) => "restore",
                (_, true) => "archive",
                (_, false) => "unarchive",
            });
        }
        "tags" => {
            let old = ids(&before[field]);
            let new = ids(&after[field]);
            compensation["add"] = json!(
                old.iter()
                    .filter(|id| !new.contains(id))
                    .collect::<Vec<_>>()
            );
            compensation["remove"] = json!(
                new.iter()
                    .filter(|id| !old.contains(id))
                    .collect::<Vec<_>>()
            );
        }
        "epic" => compensation["epic_id"] = before[field].clone(),
        "assignee" => {
            compensation["planned_assignee"] =
                before.get(field).cloned().unwrap_or(json!("unassigned"));
            compensation["assignment_reason"] =
                if task["assignment_reason"] == after["assignment_reason"] {
                    before["assignment_reason"].clone()
                } else {
                    task["assignment_reason"].clone()
                };
        }
        _ => return Err(Fault::code("UNDO_UNAVAILABLE")),
    }
    Ok(())
}
