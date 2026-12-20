use super::*;
pub(super) async fn run(
    db: &mut PgConnection, p: &str, tasks: &[Value], mutation: &Mutation<'_>,
    (kind, preview): (&str, bool), effects: &mut Effects<'_>,
) -> Result<(Vec<Value>, usize), Fault> {
    let mut rows = preview_rows(db, p, tasks, mutation, kind, effects).await?;
    let count = rows.iter().filter(|row| row["eligible"] == true).count();
    if !preview {
        if count != rows.len() {
            return Err(Fault::Rule("BULK_CONFLICT", json!({"rows":rows,"affected_count":count})));
        }
        commit(db, p, tasks, &mut rows, mutation, effects).await?;
    }
    Ok((rows, count))
}

/// Check the row shape. Only a Triage edit accepts the preview's membership snapshot.
pub(super) fn validate_selection(tasks: &[Value], membership: bool) -> Result<(), Fault> {
    let mut selected = HashSet::new();
    for task in tasks {
        let obj = task.as_object().ok_or_else(|| Fault::code("INVALID_INPUT"))?;
        let id = checklist_store_projects::keys::raw_str("task_id", &task["task_id"])?;
        checklist_store_projects::keys::check_ident("task_id", id)?;
        let snapshot = match task.get("expected_membership") {
            None => 0,
            Some(v) if membership && v.as_str().is_some_and(|s| (1..=128).contains(&s.len())) => 1,
            Some(_) => return Err(Fault::code("INVALID_INPUT")),
        };
        if obj.len() != 2 + snapshot
            || task["expected_revision"].as_i64().is_none_or(|rev| rev <= 0)
            || !selected.insert(id)
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
    }
    Ok(())
}
async fn preview_rows(
    db: &mut PgConnection, p: &str, tasks: &[Value],
    mutation: &Mutation<'_>, kind: &str, effects: &Effects<'_>,
) -> Result<Vec<Value>, Fault> {
    let mut rows = Vec::with_capacity(tasks.len());
    let mut seen = HashSet::new();
    for (index, input) in tasks.iter().enumerate() {
        rows.push(preview_row(db, (p, kind), (index, input), (mutation, effects), &mut seen).await?);
    }
    Ok(rows)
}

async fn preview_row(
    db: &mut PgConnection, (p, kind): (&str, &str), (index, input): (usize, &Value),
    (mutation, effects): (&Mutation<'_>, &Effects<'_>), seen: &mut HashSet<String>,
) -> Result<Value, Fault> {
    let raw_task = checklist_store_projects::keys::raw_str("task_id", &input["task_id"])?;
    let mut row = json!({"task_id":raw_task,"eligible":false});
    let result = match resolve_bulk_task(db, p, raw_task).await {
        Ok(task) => {
            if !seen.insert(task.clone()) { return Err(Fault::code("INVALID_INPUT")); }
            row["task_id"] = json!(&task);
            preview_resolved(db, (p, &task), input, (mutation, effects), &mut row).await
        }
        Err(fault) => Err(fault),
    };
    match result {
        Ok(()) => row["eligible"] = json!(true),
        Err(Fault::Rule(code, details)) => {
            let (reason, next_step) = conflicts::row_failure(code, kind, mutation.original.is_some());
            row["row"] = json!(index);
            row["code"] = json!(code);
            row["reason"] = json!(reason);
            row["next_step"] = json!(next_step);
            recovery::copy_details(code, &details, &mut row);
        }
        Err(Fault::Store(error)) => return Err(Fault::Store(error)),
    }
    Ok(row)
}

async fn preview_resolved(
    db: &mut PgConnection, (p, task): (&str, &str), input: &Value,
    (mutation, effects): (&Mutation<'_>, &Effects<'_>), row: &mut Value,
) -> Result<(), Fault> {
    let before = crate::raw(db, p, task).await?;
    row["key"] = before["key"].clone();
    row["current_revision"] = before["revision"].clone();
    if mutation.original.is_none() && mutation.change["kind"] == "triage" {
        triage::check_snapshot(db, (p, task), input, row).await?;
    }
    let mut resolved_input = input.clone();
    resolved_input["task_id"] = json!(task);
    preview::check(db, (p, task), &resolved_input, &before, (mutation, effects), row).await
}

async fn resolve_bulk_task(db: &mut PgConnection, p: &str, raw: &str) -> Result<String, Fault> {
    checklist_store_projects::keys::resolve_id(db, p, checklist_store_projects::keys::KeyKind::Task, "task_id", raw).await
}
async fn commit(
    db: &mut PgConnection, p: &str, tasks: &[Value], rows: &mut [Value],
    mutation: &Mutation<'_>, effects: &mut Effects<'_>,
) -> Result<(), Fault> {
    let (actor, count) = (effects.actor, rows.len());
    for (input, row) in tasks.iter().zip(rows) {
        let raw = checklist_store_projects::keys::raw_str("task_id", &input["task_id"])?;
        let task = resolve_bulk_task(db, p, raw).await?;
        let mut resolved_input = input.clone();
        resolved_input["task_id"] = json!(&task);
        let before = command_task(db, p, &resolved_input).await?;
        let before_triages = triage::before_memberships(db, (p, &task), row, mutation).await?;
        let rev = perform(db, p, &resolved_input, &before, mutation, effects).await?;
        let after = crate::raw(db, p, &task).await?;
        row["task_id"] = json!(&task);
        row["after_revision"] = json!(rev);
        row["progress"] = json!(progress(db, p, &task, &after).await?);
        row["before"] = before;
        row["after"] = after;
        row["before_triages"] = json!(before_triages);
        row["after_triages"] = json!(memberships(db, p, &task).await?);
        effects.events.push(actor.event(p,(&task,"task"),if mutation.original.is_some() {"task_bulk_undone"} else {"task_bulk_changed"},
                rev,json!({"command_id":actor.command_id,"change":mutation.args.get("changes").cloned().unwrap_or(json!({}))})));
    }
    let kind = if mutation.original.is_some() { "task_bulk_undo" } else { "task_bulk_edit" };
    let mut event = actor.event(p, (p, "project"), kind, 1, json!({"command_id":actor.command_id,"affected_count":count}));
    event.entity_id = None;
    event.entity_revision = None;
    effects.events.push(event);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_bulk_task_id_names_field() {
        for bad in ["", "bad\nkey"] {
            let tasks = [json!({"task_id": bad, "expected_revision": 1})];
            let err = validate_selection(&tasks, false).unwrap_err();
            assert!(
                matches!(&err, Fault::Rule("INVALID_INPUT", details) if details == &json!({"field": "task_id"})),
                "expected field-tagged INVALID_INPUT for {bad:?}, got {err:?}"
            );
        }
    }
}
