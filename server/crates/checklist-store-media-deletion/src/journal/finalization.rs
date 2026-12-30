mod direct;

use super::super::{
    Fault, MAX_ROWS, Owned, ReferenceScope, cleanup_state, history, projection, records,
    references, rule, start_cleanup, status, tombstone,
};
use super::storage::{decode, insert_items, load, remove_items};
use super::{Context, Cursor, Job, Phase, Prepared, head};
use checklist_store_core::Error;
use direct::finalize_direct;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(super) async fn first_ordinal(
    db: &mut PgConnection,
    job: &str,
    section: &str,
) -> Result<usize, Fault> {
    let ordinal: i64 = sqlx::query_scalar(
        "SELECT COALESCE(min(ordinal),0) FROM checklist.storage_job_items WHERE job_id=$1 AND section=$2",
    )
    .bind(job)
    .bind(section)
    .fetch_one(db)
    .await?;
    Ok(ordinal as usize)
}

pub(super) async fn record_removals(
    db: &mut PgConnection,
    job: &Job,
    members: &[(&str, &str)],
) -> Result<(), Fault> {
    if !members.is_empty() {
        let offset = job.details["removed_records"]
            .as_u64()
            .ok_or(Error::Conflict)? as usize;
        insert_items(db, &job.id, "delete_members", offset, &[json!({"members": members})]).await?;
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

/// Records of the round are gone in these steps, so a refusal names what blocks, not a change.
pub(super) async fn recheck_references(
    db: &mut PgConnection,
    context: &Context<'_>,
    job: &Job,
    ids: Option<&[&str]>,
) -> Result<(), Fault> {
    if ids.is_some_and(|ids| ids.is_empty()) {
        return Ok(());
    }
    references(db, context.project, &job.round, &ReferenceScope::default(), ids, Some(&job.id))
        .await
}

async fn late_history(
    db: &mut PgConnection,
    context: &Context<'_>,
    job: &Job,
) -> Result<Vec<history::Entry>, Fault> {
    history::late_pass(db, context.corpus(), &job.id, context.own()).await
}

pub(super) async fn retire_late_history(
    db: &mut PgConnection,
    context: &Context<'_>,
    job: &Job,
) -> Result<bool, Fault> {
    let entries = late_history(db, context, job).await?;
    Ok(history::retire_step(db, context.project, &entries, Some(&job.id))
        .await
        .map_err(|error| with_timings(error, &job.details))?
        != 0)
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
    let receipt = crate::helpers::string(&data["byte_deletion_receipt_id"])?;
    let round = crate::helpers::string(&data["round_id"])?;
    let count = load_published_job_count(db, receipt, project, round).await?;
    let files = load_projected_files(db, receipt, count).await?;
    let kept: Vec<Value> = load(db, receipt, "kept_attachments", 0, MAX_ROWS as usize).await?;
    data.as_object_mut()
        .ok_or(Error::Conflict)?
        .remove("deletion_receipt_projection");
    data["files"] = json!(files);
    data["kept_attachments"] = json!(kept);
    Ok(data)
}

async fn load_published_job_count(
    db: &mut PgConnection,
    receipt: &str,
    project: &str,
    round: &str,
) -> Result<i64, Fault> {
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
    Ok(count)
}

async fn load_projected_files(
    db: &mut PgConnection,
    receipt: &str,
    count: i64,
) -> Result<Vec<Value>, Fault> {
    let rows: Vec<(i64, Value)> = sqlx::query_as(
        "SELECT ordinal,descriptor::jsonb FROM checklist.storage_job_items
         WHERE job_id=$1 AND section='files' ORDER BY ordinal",
    )
    .bind(receipt)
    .fetch_all(&mut *db)
    .await?;
    if rows.len() as i64 != count
        || rows.iter().enumerate().any(|(index, (n, _))| index as i64 != *n)
    {
        return Err(rule("CANONICAL_RECORD_INVALID"));
    }
    Ok(rows
        .into_iter()
        .map(|(_, row)| {
            let reason = row["initial_reason"].as_str().unwrap_or("pending_cleanup");
            projection(row["representation"].as_str().unwrap_or("original"), status(reason), reason)
        })
        .collect())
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

fn verify_publish_head(
    job: &Job,
    cursor: &Cursor,
    context: &Context<'_>,
    receipt: &str,
) -> Result<(), Fault> {
    let ok = job.id == receipt
        && job.round == context.round()?
        && job.state == "deleting"
        && cursor.operation == context.operation
        && matches!(cursor.phase, Phase::Publish);
    if !ok {
        return Err(Error::Conflict.into());
    }
    Ok(())
}

async fn assert_no_late_history(
    db: &mut PgConnection,
    context: &Context<'_>,
    job: &Job,
) -> Result<(), Fault> {
    sqlx::query("LOCK TABLE checklist.query_snapshots IN SHARE MODE")
        .execute(&mut *db)
        .await?;
    if !late_history(db, context, job).await?.is_empty() {
        return Err(with_timings(
            Fault::Rule(
                "MEDIA_CONTEXT_CHANGED",
                json!({"check":"history","record_type":"media_round","record_id":job.round}),
            ),
            &job.details,
        ));
    }
    Ok(())
}

async fn publication_head(
    db: &mut PgConnection,
    context: &Context<'_>,
    receipt: &str,
) -> Result<(Job, Cursor), Fault> {
    let job = head(db, context.project, context.round()?)
        .await?
        .ok_or(Error::Conflict)?;
    let cursor: Cursor = decode(job.summary.clone())?;
    verify_publish_head(&job, &cursor, context, receipt)?;
    let round: Vec<Owned> = load(db, receipt, "delete_records", cursor.offset, 1).await?;
    if round.len() != 1 || round[0].id != job.round {
        return Err(Error::Conflict.into());
    }
    recheck_records(db, context, &job, &round).await?;
    recheck_references(db, context, &job, None).await?;
    assert_no_late_history(db, context, &job).await?;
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
    let mut data = job.details.clone();
    for key in ["expected_revision", "total_records", "removed_records"] {
        data.as_object_mut().ok_or(Error::Conflict)?.remove(key);
    }
    publish_job(db, project, &job, &mut data).await?;
    data["deletion_receipt_projection"] = json!(true);
    Ok(data)
}

async fn publish_job(
    db: &mut PgConnection,
    project: &str,
    job: &Job,
    data: &mut Value,
) -> Result<(), Fault> {
    let state = if job.item_count == job.processed_count {
        "completed"
    } else {
        "queued"
    };
    sqlx::query(
        "UPDATE checklist.storage_jobs SET state=$2,
         completed_at=CASE WHEN $2='completed' THEN clock_timestamp() END,
         updated_at=clock_timestamp(),details=$3,summary='{}' WHERE id=$1",
    )
    .bind(&job.id)
    .bind(state)
    .bind(&*data)
    .execute(&mut *db)
    .await?;
    if state == "queued" {
        start_cleanup(db, project, &job.id).await?;
    }
    data["cleanup_state"] = json!(cleanup_state(
        job.item_count as usize,
        (job.item_count - job.processed_count) as usize,
        ""
    ));
    Ok(())
}
