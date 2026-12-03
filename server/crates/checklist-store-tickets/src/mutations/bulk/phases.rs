use super::*;
pub(super) fn validate_selection(tasks: &[Value]) -> Result<(), Fault> {
    let mut selected = HashSet::new();
    for task in tasks {
        let id = id(&task["task_id"])?;
        if task.as_object().map_or(0, |v| v.len()) != 2
            || task["expected_revision"]
                .as_i64()
                .is_none_or(|rev| rev <= 0)
            || !selected.insert(id)
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
    }
    Ok(())
}
pub(super) async fn preview(
    db: &mut PgConnection,
    p: &str,
    tasks: &[Value],
    mutation: &Mutation<'_>,
    kind: &str,
    effects: &Effects<'_>,
) -> Result<Vec<Value>, Fault> {
    let actor = effects.actor;
    let undo = mutation.original.is_some();
    let mut rows = Vec::with_capacity(tasks.len());
    for input in tasks {
        let task = input["task_id"].as_str().ok_or(Error::InvalidInput)?;
        let mut row = json!({"task_id":task,"eligible":false});
        let result = match crate::raw(db, p, task).await {
            Ok(before) => {
                row["key"] = before["key"].clone();
                row["current_revision"] = before["revision"].clone();
                let mut check = db.begin().await?;
                let mut preview = Effects {
                    actor,
                    events: &mut Vec::new(),
                    terminal: effects.terminal,
                };
                let result = perform(&mut check, p, input, &before, mutation, &mut preview).await;
                check.rollback().await?;
                result
            }
            Err(error) => Err(Fault::from(error)),
        };
        match result {
            Ok(_) => row["eligible"] = json!(true),
            Err(Fault::Rule(code, _)) => {
                row["code"] = json!(code);
                row["reason"] = json!(row_failure_reason(code, kind, undo));
            }
            Err(Fault::Store(error)) => return Err(Fault::Store(error)),
        }
        rows.push(row);
    }
    Ok(rows)
}
pub(super) async fn commit(
    db: &mut PgConnection,
    p: &str,
    tasks: &[Value],
    rows: &mut [Value],
    mutation: &Mutation<'_>,
    effects: &mut Effects<'_>,
) -> Result<(), Fault> {
    let actor = effects.actor;
    let count = rows.len();
    for (input, row) in tasks.iter().zip(rows) {
        let task = id(&input["task_id"])?;
        let before = command_task(db, p, input).await?;
        let before_triages = memberships(db, p, task).await?;
        let rev = perform(db, p, input, &before, mutation, effects).await?;
        let after = crate::raw(db, p, task).await?;
        row["after_revision"] = json!(rev);
        row["progress"] = json!(progress(db, p, task, &after).await?);
        row["before"] = before;
        row["after"] = after;
        row["before_triages"] = json!(before_triages);
        row["after_triages"] = json!(memberships(db, p, task).await?);
        effects.events.push(actor.event(p,(task,"task"),if mutation.original.is_some() {"task_bulk_undone"} else {"task_bulk_changed"},
                rev,json!({"command_id":actor.command_id,"change":mutation.args.get("changes").cloned().unwrap_or(json!({}))})));
    }
    let mut event = actor.event(
        p,
        (p, "project"),
        if mutation.original.is_some() {
            "task_bulk_undo"
        } else {
            "task_bulk_edit"
        },
        1,
        json!({"command_id":actor.command_id,"affected_count":count}),
    );
    event.entity_id = None;
    event.entity_revision = None;
    effects.events.push(event);
    Ok(())
}
