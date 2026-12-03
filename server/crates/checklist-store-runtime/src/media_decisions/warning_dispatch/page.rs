use super::*;

pub(super) async fn apply_warning_page(
    db: &mut sqlx::PgConnection,
    lease: &Lease,
    notes: &impl TerminalMediaNotes,
    project: &str,
    plan: Value,
) -> Result<Vec<crate::events::EventDraft>, Error> {
    let body = plan["body"].as_str().ok_or(Error::Conflict)?;
    let id = plan["recipients"]
        .as_array()
        .filter(|records| records.len() <= PAGE_SIZE as usize)
        .ok_or(Error::Conflict)?;
    let ids = id
        .iter()
        .map(|item| item.as_str().ok_or(Error::Conflict))
        .collect::<Result<Vec<_>, _>>()?;
    let pending: Vec<(String, Value)> = sqlx::query_as(
            "SELECT id::text,details::jsonb FROM checklist.internal_receipts
             WHERE project_id=$1 AND id=ANY($2::text[]) AND family='media_terminal_warning_recipient'
               AND state='pending' ORDER BY details->>'task_id' FOR UPDATE",
        ).bind(project).bind(ids).fetch_all(&mut *db).await?;
    let mut events = Vec::new();
    for (record, target) in pending {
        events.extend(append_terminal_recipient(db, notes, project, body, record, target).await?);
    }
    sqlx::query(
        "UPDATE checklist.internal_receipts SET state='complete',revision=revision+1,
                details=details::jsonb - 'body' WHERE id=$1",
    )
    .bind(&lease.target_id)
    .execute(&mut *db)
    .await?;
    finish_lease(db, lease).await?;
    Ok(events)
}

async fn append_terminal_recipient(
    db: &mut sqlx::PgConnection,
    notes: &impl TerminalMediaNotes,
    project: &str,
    body: &str,
    record: String,
    target: Value,
) -> Result<Vec<crate::events::EventDraft>, Error> {
    let mut events = Vec::new();
    let task = target["task_id"].as_str().ok_or(Error::Conflict)?;
    let retained: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.tickets WHERE project_id=$1 AND id=$2 AND NOT purged)",
    )
    .bind(project)
    .bind(task)
    .fetch_one(&mut *db)
    .await?;
    let message = if retained {
        let work = notes
            .append(
                db,
                project,
                task,
                body,
                target.get("fence").filter(|value| value.is_object()),
            )
            .await
            .map_err(media_error)?;
        events = work.events;
        Some(work.outcome)
    } else {
        None
    };
    sqlx::query(
                "UPDATE checklist.internal_receipts SET state=$2,revision=revision+1,
                    details=jsonb_strip_nulls((details::jsonb - 'fence') || jsonb_build_object('message_id',$3::text))
                 WHERE id=$1",
            ).bind(record).bind(if message.is_some() { "complete" } else { "retired" })
             .bind(message).execute(&mut *db).await?;

    Ok(events)
}
