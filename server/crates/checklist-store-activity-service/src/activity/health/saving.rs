use super::*;

/// Save an observation or a reply. Only a note raises the ticket revision, because an agent names
/// that revision in its next command. A change that readers see still makes an event.
pub(super) async fn save(
    db: &mut PgConnection,
    (project, task): (&str, &str),
    prior: &State,
    state: &State,
    due: Option<i64>,
    events: &mut Vec<EventDraft>,
) -> Result<(), Error> {
    let noted = !events.is_empty();
    let revision: i64 = sqlx::query_scalar(
        "UPDATE checklist.tickets SET details=details || jsonb_build_object('work_health',$3::jsonb),
            health_due_at=to_timestamp($4::bigint::double precision),revision=revision+$5::bigint
         WHERE project_id=$1 AND id=$2 RETURNING revision::bigint",
    )
    .bind(project)
    .bind(task)
    .bind(json!(state))
    .bind(due)
    .bind(i64::from(noted))
    .fetch_one(db)
    .await?;
    if !noted && state.shown() == prior.shown() {
        return Ok(());
    }
    let request = |state: &State| state.open.as_ref().map(|open| open.id.clone());
    let new_notice = if request(state) != request(prior) {
        request(state)
    } else {
        state.open.as_ref().and_then(|open| open.silence_id.clone())
    };
    events.push(EventDraft {
        id: Uuid::new_v4(),
        project_id: Some(project.into()),
        entity_id: Some(task.into()),
        actor: "system".into(),
        kind: "work_health_changed".into(),
        entity_kind: Some("task".into()),
        entity_revision: Some(revision),
        visibility: "project".into(),
        visibility_key: None,
        owner_proof_id: None,
        payload: new_notice.map_or_else(|| json!({}), |id| json!({"message_id":id})),
    });
    Ok(())
}

/// Save what a check changed. A check that changed nothing only moves the next one.
pub(super) async fn save_check(
    db: &mut PgConnection,
    input: Observation<'_>,
    prior: &State,
    mut state: State,
    due: Option<i64>,
    events: &mut Vec<EventDraft>,
) -> Result<(), Error> {
    let ticket = (input.project, input.task);
    if state == *prior && prior.observed.is_some() {
        return set_due(db, ticket, due).await;
    }
    state.observed = Some(input.at);
    save(db, ticket, prior, &state, due, events).await
}

/// Move the next check of a ticket whose saved state stays the same.
pub(super) async fn set_due(
    db: &mut PgConnection,
    (project, task): (&str, &str),
    due: Option<i64>,
) -> Result<(), Error> {
    sqlx::query(
        "UPDATE checklist.tickets SET health_due_at=to_timestamp($3::bigint::double precision)
         WHERE project_id=$1 AND id=$2",
    )
    .bind(project)
    .bind(task)
    .bind(due)
    .execute(db)
    .await?;
    Ok(())
}
