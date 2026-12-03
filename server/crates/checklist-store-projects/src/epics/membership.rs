use super::*;
pub async fn membership(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<i64, Fault> {
    let epic = id(args.get("group_id").unwrap_or(&args["epic_id"]))?;
    let task = id(&args["task_id"])?;
    let target = get(db, p, epic).await?;
    revision(args, target["revision"].as_i64().ok_or(Error::Conflict)?)?;
    let (source, mut task_revision): (Option<String>,i64) = sqlx::query_as(
        "SELECT epic_id::text,revision::bigint FROM checklist.tickets WHERE project_id=$1 AND id=$2 AND NOT purged")
        .bind(p).bind(task).fetch_optional(&mut *db).await?.ok_or(Error::NotFound)?;
    if let Some(expected) = args.get("expected_task_revision") {
        revision(&json!({"expected_revision":expected}), task_revision)?;
    }
    let action = args["action"].as_str().unwrap_or("add");
    match action {
        "remove" if source.as_deref() == Some(epic) => return Err(Fault::code("EPIC_REQUIRED")),
        "remove" => (),
        "add" | "move" => {
            if source.as_deref() != Some(epic) {
                task_revision = move_member(
                    db,
                    p,
                    Move {
                        target: &target,
                        source: source.as_deref(),
                        task,
                        epic,
                        task_revision,
                        action,
                    },
                    args,
                    actor,
                    events,
                )
                .await?;
            }
        }
        _ => return Err(Fault::code("INVALID_INPUT")),
    }
    let rev = record_membership(db, p, epic).await?;
    events.push(actor.event(
        p,
        (epic, "epic"),
        &format!("epic_member_{action}"),
        rev,
        json!({"task_id":task,"from_epic_id":source}),
    ));
    Ok(task_revision)
}

struct Move<'a> {
    target: &'a Value,
    source: Option<&'a str>,
    task: &'a str,
    epic: &'a str,
    task_revision: i64,
    action: &'a str,
}
async fn move_member(
    db: &mut PgConnection,
    p: &str,
    move_to: Move<'_>,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<i64, Fault> {
    let Move {
        target,
        source,
        task,
        epic,
        task_revision,
        action,
    } = move_to;
    if target["archived"] == true {
        return Err(Fault::code("INVALID_INPUT"));
    }
    if let Some(source) = source {
        if action != "move"
            || args.get("expected_task_revision").is_none()
            || args["from_epic_id"] != source
        {
            return Err(Fault::Rule(
                "EPIC_MOVE_REQUIRED",
                json!({"from_epic_id":source,"task_revision":task_revision}),
            ));
        }
        let previous = get(db, p, source).await?;
        revision(
            &json!({"expected_revision":args["from_epic_revision"]}),
            previous["revision"].as_i64().ok_or(Error::Conflict)?,
        )?;
        let rev = record_membership(db, p, source).await?;
        events.push(actor.event(
            p,
            (source, "epic"),
            "epic_task_moved_out",
            rev,
            json!({"task_id":task,"to_epic_id":epic}),
        ));
    }
    let task_revision = sqlx::query_scalar("UPDATE checklist.tickets SET epic_id=$3,revision=revision+1,
                    updated_at=statement_timestamp(),details=details || jsonb_build_object('epic_joined_at',statement_timestamp())
                    WHERE project_id=$1 AND id=$2 RETURNING revision::bigint").bind(p).bind(task).bind(epic).fetch_one(&mut *db).await?;
    Ok(task_revision)
}
