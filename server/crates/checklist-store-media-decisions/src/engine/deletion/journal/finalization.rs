use super::super::{
    Fault, MAX_ROWS, Owned, Plan, ReferenceScope, advance_removal, capture, cleanup_state, fence,
    history, media, metadata, projection, records, references, remove_records, rule, start_cleanup,
    status, store_items, tombstone,
};
use super::storage::{decode, insert_head, insert_items, load, remove_items};
use super::{Context, Cursor, Job, Phase, Prepared, head};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(super) async fn first_ordinal(
    db: &mut PgConnection,
    job: &str,
    section: &str,
) -> Result<usize, Fault> {
    let ordinal: i64 = sqlx::query_scalar(
        "SELECT COALESCE(min(ordinal),0) FROM checklist.storage_job_items WHERE job_id=$1 AND section=$2",
    ).bind(job).bind(section).fetch_one(db).await?;
    Ok(ordinal as usize)
}

pub(super) async fn record_removals(
    db: &mut PgConnection,
    job: &Job,
    members: &[(&str, &str)],
) -> Result<(), Fault> {
    if !members.is_empty() {
        // Keep one content-free membership page per erasure batch. Late
        // history can name rows whose graph witnesses have already gone.
        let offset = job.details["removed_records"]
            .as_u64()
            .ok_or(Error::Conflict)? as usize;
        insert_items(
            db,
            &job.id,
            "delete_members",
            offset,
            &[json!({"members": members})],
        )
        .await?;
        sqlx::query(
            "UPDATE checklist.storage_jobs SET details=jsonb_set(details,'{removed_records}',
             to_jsonb((details->>'removed_records')::bigint+$2::bigint)) WHERE id=$1",
        )
        .bind(&job.id)
        .bind(members.len() as i64)
        .execute(db)
        .await?;
    }
    Ok(())
}

pub(super) async fn recheck_references(
    db: &mut PgConnection,
    context: &Context<'_>,
    job: &Job,
    ids: Option<&[&str]>,
) -> Result<(), Fault> {
    if ids.is_some_and(|ids| ids.is_empty()) {
        return Ok(());
    }
    references(
        db,
        context.project,
        &job.round,
        &ReferenceScope::default(),
        ids,
        Some(&job.id),
    )
    .await
    .map_err(|error| match error {
        Fault::Rule("MEDIA_ROUND_REFERENCED", mut details) => {
            details["check"] = json!("changed_reference");
            with_timings(Fault::Rule("MEDIA_CONTEXT_CHANGED", details), &job.details)
        }
        Fault::Rule("MEDIA_OWNER_REQUEST_PENDING", _) => with_timings(
            Fault::Rule(
                "MEDIA_CONTEXT_CHANGED",
                json!({
                    "check":"owner_request","record_type":"media_round","record_id":job.round
                }),
            ),
            &job.details,
        ),
        error => error,
    })
}

async fn late_history(
    db: &mut PgConnection,
    context: &Context<'_>,
    job: &Job,
) -> Result<Vec<history::Entry>, Fault> {
    history::late_pass(
        db,
        context.project,
        &job.id,
        &context.auth.principal,
        context.command,
    )
    .await
}

pub(super) async fn retire_late_history(
    db: &mut PgConnection,
    context: &Context<'_>,
    job: &Job,
) -> Result<bool, Fault> {
    let entries = late_history(db, context, job).await?;
    Ok(
        history::retire_step(db, context.project, &entries, Some(&job.id))
            .await
            .map_err(|error| with_timings(error, &job.details))?
            != 0,
    )
}

pub(super) fn with_timings(error: Fault, context: &Value) -> Fault {
    match error {
        Fault::Rule("MEDIA_CONTEXT_CHANGED", mut details) => {
            details["preparation_seconds"] = context["preparation_seconds"].clone();
            details["preparation_timings"] = context["preparation_timings"].clone();
            Fault::Rule("MEDIA_CONTEXT_CHANGED", details)
        }
        error => error,
    }
}

pub(super) async fn recheck_records(
    db: &mut PgConnection,
    context: &Context<'_>,
    job: &Job,
    rows: &[Owned],
) -> Result<(), Fault> {
    let ids = rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>();
    let current = records(db, context.project, &job.round, Some(&ids)).await?;
    if current != rows {
        return Err(Fault::Rule(
            "MEDIA_CONTEXT_CHANGED",
            json!({
                "check":"owned_graph","record_type":"media_round","record_id":job.round,
                "preparation_seconds":job.details["preparation_seconds"],
                "preparation_timings":job.details["preparation_timings"]
            }),
        ));
    }
    Ok(())
}

/// The canonical large result is a small receipt pointer. Its original
/// outcomes are independent of later updates to the active cleanup projection.
pub async fn project_deletion_result(
    db: &mut PgConnection,
    project: &str,
    mut data: Value,
) -> Result<Value, Fault> {
    if data.get("deletion_receipt_projection").is_none() {
        return Ok(data);
    }
    if data["deletion_receipt_projection"] != true || data["project_id"] != project {
        return Err(Error::Conflict.into());
    }
    let receipt = crate::engine::string(&data["byte_deletion_receipt_id"])?;
    let round = crate::engine::string(&data["round_id"])?;
    let (state, count): (String, i64) = sqlx::query_as(
        "SELECT state,item_count FROM checklist.storage_jobs WHERE id=$1 AND project_id=$2
         AND media_round_id=$3 AND cause='media_round_delete'",
    )
    .bind(receipt)
    .bind(project)
    .bind(round)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::ResultExpired)?;
    if matches!(state.as_str(), "preparing" | "deleting" | "retired") {
        return Err(Error::ResultExpired.into());
    }
    let rows: Vec<(i64, Value)> = sqlx::query_as(
        "SELECT ordinal,descriptor::jsonb FROM checklist.storage_job_items
         WHERE job_id=$1 AND section='files' ORDER BY ordinal",
    )
    .bind(receipt)
    .fetch_all(&mut *db)
    .await?;
    if rows.len() as i64 != count
        || rows
            .iter()
            .enumerate()
            .any(|(index, (n, _))| index as i64 != *n)
    {
        return Err(rule("CANONICAL_RECORD_INVALID"));
    }
    let files = rows
        .into_iter()
        .map(|(_, row)| {
            let reason = row["initial_reason"].as_str().unwrap_or("pending_cleanup");
            projection(
                row["representation"].as_str().unwrap_or("original"),
                status(reason),
                reason,
            )
        })
        .collect::<Vec<_>>();
    let kept: Vec<Value> = load(db, receipt, "kept_attachments", 0, MAX_ROWS as usize).await?;
    data.as_object_mut()
        .ok_or(Error::Conflict)?
        .remove("deletion_receipt_projection");
    data["files"] = json!(files);
    data["kept_attachments"] = json!(kept);
    Ok(data)
}

pub async fn finalize(
    db: &mut PgConnection,
    context: &Context<'_>,
    prepared: &Prepared,
    journal: Option<String>,
) -> Result<Value, Fault> {
    match journal {
        Some(receipt) => finalize_journal(db, context, &receipt).await,
        None => {
            let Prepared::New(plan) = prepared else {
                return Err(Error::Conflict.into());
            };
            finalize_direct(db, context, plan).await
        }
    }
}

async fn publication_head(
    db: &mut PgConnection,
    context: &Context<'_>,
    receipt: &str,
) -> Result<(Job, Cursor), Fault> {
    let project = context.project;
    let job = head(db, project, context.round()?)
        .await?
        .ok_or(Error::Conflict)?;
    let cursor: Cursor = decode(job.summary.clone())?;
    if job.id != receipt
        || job.round != context.round()?
        || job.state != "deleting"
        || cursor.operation != context.operation
        || !matches!(cursor.phase, Phase::Publish)
    {
        return Err(Error::Conflict.into());
    }
    let round: Vec<Owned> = load(db, receipt, "delete_records", cursor.offset, 1).await?;
    if round.len() != 1 || round[0].id != job.round {
        return Err(Error::Conflict.into());
    }
    recheck_records(db, context, &job, &round).await?;
    recheck_references(db, context, &job, None).await?;
    // Snapshot caches have a separate writer path from command receipts.
    sqlx::query("LOCK TABLE checklist.query_snapshots IN SHARE MODE")
        .execute(&mut *db)
        .await?;
    // Read again inside the fenced publication transaction. A write can
    // commit between the preceding pass and this transaction.
    if !late_history(db, context, &job).await?.is_empty() {
        return Err(with_timings(
            Fault::Rule(
                "MEDIA_CONTEXT_CHANGED",
                json!({
                    "check":"history","record_type":"media_round","record_id":job.round
                }),
            ),
            &job.details,
        ));
    }
    Ok((job, cursor))
}

async fn finalize_journal(
    db: &mut PgConnection,
    context: &Context<'_>,
    receipt: &str,
) -> Result<Value, Fault> {
    let project = context.project;
    let (job, cursor) = publication_head(db, context, receipt).await?;
    tombstone(db, project, &job.round).await?;
    remove_items(db, receipt, "delete_records", cursor.offset, 1).await?;
    sqlx::query(
        "DELETE FROM checklist.storage_job_items WHERE job_id=$1 AND section='delete_members'",
    )
    .bind(receipt)
    .execute(&mut *db)
    .await?;
    let mut data = job.details;
    for key in ["expected_revision", "total_records", "removed_records"] {
        data.as_object_mut().ok_or(Error::Conflict)?.remove(key);
    }
    publish(
        db,
        project,
        receipt,
        job.item_count,
        job.processed_count,
        &data,
    )
    .await?;
    data["cleanup_state"] = json!(cleanup_state(
        job.item_count as usize,
        (job.item_count - job.processed_count) as usize,
        ""
    ));
    data["deletion_receipt_projection"] = json!(true);
    Ok(data)
}

async fn apply_direct(
    db: &mut PgConnection,
    context: &Context<'_>,
    plan: &Plan,
) -> Result<Vec<Value>, Fault> {
    let project = context.project;
    if head(db, project, context.round()?).await?.is_some() {
        return Err(Error::Conflict.into());
    }
    fence(db, project, plan, context.elapsed).await?;
    let current = history::plan(
        db,
        project,
        &plan.history_members(),
        &context.auth.principal,
        context.command,
        &[],
    )
    .await;
    match current {
        Ok(current) if current == plan.history => {}
        Ok(_) | Err(Fault::Rule(_, _)) => {
            return Err(plan.changed("history", media::ROUND, &plan.round_id, context.elapsed));
        }
        Err(error) => return Err(error),
    }
    let retired = history::retire_step(db, project, &plan.history.entries, None).await?;
    if retired != plan.history.len() {
        return Err(rule("CLEANUP_INVENTORY_LIMIT"));
    }
    advance_removal(db, project).await?;
    let split = plan
        .capture
        .records
        .partition_point(|row| row.family == capture::Family::Hold);
    let (holds, tail) = plan.capture.records.split_at(split);
    capture::apply_records(db, project, holds).await?;
    let kept = capture::apply_attachments(db, project, &plan.round_id, &plan.capture.attachments)
        .await?
        .into_iter()
        .map(|(_, value)| value)
        .collect::<Vec<_>>();
    capture::apply_records(db, project, tail).await?;
    let rows = plan
        .owned
        .iter()
        .filter(|row| row.id != plan.round_id)
        .cloned()
        .collect::<Vec<_>>();
    remove_records(db, project, &rows).await?;
    tombstone(db, project, &plan.round_id).await?;
    Ok(kept)
}

async fn finalize_direct(
    db: &mut PgConnection,
    context: &Context<'_>,
    plan: &Plan,
) -> Result<Value, Fault> {
    let project = context.project;
    let kept = apply_direct(db, context, plan).await?;
    insert_head(db, context, plan).await?;
    let job = head(db, project, context.round()?)
        .await?
        .ok_or(Error::Conflict)?;
    if let Some(generation) = job.generation {
        store_items(db, project, &job.id, &generation, 0, &plan.files).await?;
    }
    let mut data = metadata(
        project,
        context.auth,
        context.args,
        plan,
        &job.id,
        context.elapsed,
    );
    data["kept_attachments"] = json!(kept);
    publish(
        db,
        project,
        &job.id,
        job.item_count,
        job.processed_count,
        &data,
    )
    .await?;
    data["cleanup_state"] = json!(cleanup_state(
        job.item_count as usize,
        (job.item_count - job.processed_count) as usize,
        ""
    ));
    data["files"] = json!(
        plan.files
            .iter()
            .map(|object| {
                let reason = object.reason.as_deref().unwrap_or("pending_cleanup");
                projection(&object.representation, status(reason), reason)
            })
            .collect::<Vec<_>>()
    );
    Ok(data)
}

async fn publish(
    db: &mut PgConnection,
    project: &str,
    receipt: &str,
    count: i64,
    kept: i64,
    details: &Value,
) -> Result<(), Fault> {
    let state = if count == kept { "completed" } else { "queued" };
    sqlx::query(
        "UPDATE checklist.storage_jobs SET state=$2,
         completed_at=CASE WHEN $2='completed' THEN clock_timestamp() END,
         updated_at=clock_timestamp(),details=$3,summary='{}' WHERE id=$1",
    )
    .bind(receipt)
    .bind(state)
    .bind(details)
    .execute(&mut *db)
    .await?;
    if state == "queued" {
        start_cleanup(db, project, receipt).await?;
    }
    Ok(())
}
