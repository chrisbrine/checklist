use super::*;
pub(super) struct RemapEffects<'a> {
    pub actor: &'a Actor,
    pub events: &'a mut Vec<EventDraft>,
}
pub(super) async fn retire_status(
    db: &mut PgConnection,
    p: &str,
    status: &str,
    value: &Value,
    args: &Value,
    mut effects: RemapEffects<'_>,
) -> Result<(), Fault> {
    let category = value["category"].as_str().ok_or(Error::Conflict)?;
    if let Some(target) = args.get("remap_target_status_id") {
        let target = id(target)?;
        remap_status_tickets(db, p, (status, target, category), args, &mut effects).await?;
    }
    ensure_retirable(db, p, status, category).await
}

async fn remap_status_tickets(
    db: &mut PgConnection,
    p: &str,
    (status, target, category): (&str, &str, &str),
    args: &Value,
    effects: &mut RemapEffects<'_>,
) -> Result<(), Fault> {
    compatible_target(db, p, status, target, category).await?;
    let expected = args["expected_task_revisions"].as_object();
    validate_selection(db, p, status, expected).await?;
    let mut after = 0_i64;
    loop {
        let affected: Vec<(String, i64, bool, i64)> = sqlx::query_as(
            "SELECT id::text,revision::bigint,
             active_attempt_id IS NOT NULL OR details ? 'active_verification_request_id',
             storage_order FROM checklist.tickets WHERE project_id=$1 AND status_id=$2
             AND storage_order>$3 ORDER BY storage_order LIMIT 200",
        )
        .bind(p)
        .bind(status)
        .bind(after)
        .fetch_all(&mut *db)
        .await?;
        if let Some(order) = effects.emit(p, status, target, &affected, expected)? {
            after = order;
        }
        if affected.is_empty() {
            break;
        }
        let ids: Vec<_> = affected.iter().map(|row| row.0.as_str()).collect();
        sqlx::query("UPDATE checklist.tickets SET status_id=$3,revision=revision+1,
            updated_at=statement_timestamp() WHERE project_id=$1 AND status_id=$2 AND id=ANY($4::text[])")
            .bind(p).bind(status).bind(target).bind(&ids).execute(&mut *db).await?;
        if checklist_domain::tickets::closing(category) {
            finish_remapped(db, p, &ids, effects).await?;
        }
        if affected.len() < 200 {
            break;
        }
    }
    Ok(())
}
async fn validate_selection(
    db: &mut PgConnection,
    p: &str,
    status: &str,
    expected: Option<&serde_json::Map<String, Value>>,
) -> Result<(), Fault> {
    // Compare the exact selection separately so a stale revision or claim
    // cannot hide a membership conflict. The project fence covers both
    // reads and the update.
    let selected: (i64, i64) = sqlx::query_as(
        "SELECT count(*),count(*) FILTER (WHERE id=ANY($3::text[]))
             FROM checklist.tickets WHERE project_id=$1 AND status_id=$2",
    )
    .bind(p)
    .bind(status)
    .bind(
        expected
            .into_iter()
            .flat_map(|map| map.keys().map(String::as_str))
            .collect::<Vec<_>>(),
    )
    .fetch_one(&mut *db)
    .await?;
    if selected.0 != selected.1 || selected.0 != expected.map_or(0, |m| m.len()) as i64 {
        return Err(Fault::code("REVISION_CONFLICT"));
    }

    Ok(())
}
pub(super) async fn ensure_retirable(
    db: &mut PgConnection,
    p: &str,
    status: &str,
    category: &str,
) -> Result<(), Fault> {
    if protected_category(category) {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM checklist.statuses
            WHERE project_id=$1 AND category=$2 AND NOT retired",
        )
        .bind(p)
        .bind(category)
        .fetch_one(&mut *db)
        .await?;
        if count <= 1 {
            return Err(Fault::code("STATUS_REQUIRED"));
        }
    }
    let still_used: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.tickets WHERE project_id=$1 AND status_id=$2)",
    )
    .bind(p)
    .bind(status)
    .fetch_one(db)
    .await?;
    if still_used {
        return Err(Fault::code("STATUS_IN_USE"));
    }

    Ok(())
}

impl<'a> RemapEffects<'a> {
    pub(super) fn new(actor: &'a Actor, events: &'a mut Vec<EventDraft>) -> Self {
        Self { actor, events }
    }
    fn emit(
        &mut self,
        p: &str,
        status: &str,
        target: &str,
        affected: &[(String, i64, bool, i64)],
        expected: Option<&serde_json::Map<String, Value>>,
    ) -> Result<Option<i64>, Fault> {
        emit_remap_events(self, (p, status, target), affected, expected)
    }
}

fn emit_remap_events(
    effects: &mut RemapEffects<'_>,
    (p, status, target): (&str, &str, &str),
    affected: &[(String, i64, bool, i64)],
    expected: Option<&serde_json::Map<String, Value>>,
) -> Result<Option<i64>, Fault> {
    let mut after = None;
    for (id, current, active, order) in affected {
        revision(
            &json!({"expected_revision":expected.and_then(|map| map.get(id))}),
            *current,
        )?;
        if *active {
            return Err(Fault::code("CLAIM_CONFLICT"));
        }
        effects.events.push(effects.actor.event(
            p,
            (id, "task"),
            "status_remapped",
            current + 1,
            json!({"from_status_id":status,"to_status_id":target}),
        ));
        after = Some(*order);
    }

    Ok(after)
}

async fn compatible_target(
    db: &mut PgConnection,
    p: &str,
    status: &str,
    target: &str,
    category: &str,
) -> Result<(), Fault> {
    let valid: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.statuses
            WHERE project_id=$1 AND id=$2 AND NOT retired AND category=$3)",
    )
    .bind(p)
    .bind(target)
    .bind(category)
    .fetch_one(&mut *db)
    .await?;
    if !valid || target == status {
        return Err(Fault::code("INVALID_TRANSITION"));
    }

    Ok(())
}

async fn finish_remapped(
    db: &mut PgConnection,
    p: &str,
    ids: &[&str],
    effects: &mut RemapEffects<'_>,
) -> Result<(), Fault> {
    for id in ids {
        checklist_store_retention::retention_records::ticket_status_changed(db, p, id).await?;
        crate::projects::ticket_effects::finish_terminal_transition(
            db,
            p,
            id,
            effects.actor,
            effects.events,
        )
        .await?;
    }
    Ok(())
}
