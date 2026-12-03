use super::super::{Fault, Plan, metadata, rule, runnable};
use super::{Context, Cursor, Job, PAGE, Phase};
use checklist_store_core::{Error, lock_record_order};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub(super) async fn insert_head(
    db: &mut PgConnection,
    context: &Context<'_>,
    plan: &Plan,
) -> Result<(), Fault> {
    let receipt = Uuid::new_v4().to_string();
    let doc = plan_details(context, plan, &receipt);
    let (state, bytes, generation) = file_stats(plan)?;
    let cursor = Cursor {
        operation: context.operation,
        phase: Phase::Files,
        offset: 0,
    };
    lock_record_order(db).await?;
    sqlx::query(
        "INSERT INTO checklist.storage_jobs(id,project_id,media_round_id,cause,revision,kind,state,
            parent_principal,parent_command_id,created_at,updated_at,selected_bytes,item_count,processed_count,
            details,summary,descriptor_page_generation)
         VALUES($1,$2,$3,'media_round_delete',1,'media_round_delete','preparing',$4,$5,clock_timestamp(),
            clock_timestamp(),$6,$7,$8,$9,$10,$11)",
    ).bind(&receipt).bind(context.project).bind(&plan.round_id)
        .bind(&context.auth.principal).bind(context.command).bind(bytes).bind(plan.files.len() as i64)
        .bind(state).bind(doc).bind(encode(&cursor)?).bind(generation).execute(db).await?;
    Ok(())
}

pub(super) async fn reset_head(
    db: &mut PgConnection,
    context: &Context<'_>,
    job: &mut Job,
    plan: &Plan,
) -> Result<(), Fault> {
    let (kept, bytes, generation) = file_stats(plan)?;
    sqlx::query(
        "UPDATE checklist.storage_jobs SET selected_bytes=$2,item_count=$3,
         processed_count=$4,details=$5,descriptor_page_generation=$6 WHERE id=$1",
    )
    .bind(&job.id)
    .bind(bytes)
    .bind(plan.files.len() as i64)
    .bind(kept)
    .bind(plan_details(context, plan, &job.id))
    .bind(&generation)
    .execute(db)
    .await?;
    job.generation = generation;
    Ok(())
}

fn plan_details(context: &Context<'_>, plan: &Plan, receipt: &str) -> Value {
    let mut doc = metadata(
        context.project,
        context.auth,
        context.args,
        plan,
        receipt,
        context.elapsed,
    );
    doc["expected_revision"] = json!(plan.revision);
    doc["total_records"] = json!(plan.ids().len());
    doc["removed_records"] = json!(0);
    doc
}

fn file_stats(plan: &Plan) -> Result<(i64, i64, Option<String>), Fault> {
    let kept = plan
        .files
        .iter()
        .filter(|object| !runnable(object.reason.as_deref()))
        .count() as i64;
    let bytes = plan
        .files
        .iter()
        .try_fold(0_i64, |sum, object| sum.checked_add(object.size))
        .ok_or_else(|| rule("CLEANUP_INVENTORY_LIMIT"))?;
    let generation = (!plan.files.is_empty()).then(|| Uuid::new_v4().to_string());
    Ok((kept, bytes, generation))
}

pub(super) async fn reset_page(db: &mut PgConnection, job: &str) -> Result<bool, Fault> {
    let items = sqlx::query("DELETE FROM checklist.storage_job_items WHERE job_id=$1 AND (section,ordinal) IN
        (SELECT section,ordinal FROM checklist.storage_job_items WHERE job_id=$1 ORDER BY section,ordinal LIMIT $2)")
        .bind(job).bind(PAGE as i64).execute(&mut *db).await?;
    let pages = sqlx::query("DELETE FROM checklist.storage_job_descriptor_pages WHERE job_id=$1 AND (page_generation,first_item) IN
        (SELECT page_generation,first_item FROM checklist.storage_job_descriptor_pages WHERE job_id=$1
            ORDER BY page_generation,first_item LIMIT $2)")
        .bind(job).bind(PAGE as i64).execute(&mut *db).await?;
    Ok(items.rows_affected() == 0 && pages.rows_affected() == 0)
}

pub(super) async fn save_cursor(
    db: &mut PgConnection,
    job: &str,
    cursor: &Cursor,
) -> Result<(), Fault> {
    sqlx::query(
        "UPDATE checklist.storage_jobs SET summary=$2,updated_at=clock_timestamp() WHERE id=$1",
    )
    .bind(job)
    .bind(encode(cursor)?)
    .execute(db)
    .await?;
    Ok(())
}

pub(super) async fn stage<T: Serialize>(
    db: &mut PgConnection,
    job: &str,
    section: &str,
    cursor: &mut Cursor,
    entries: &[T],
    next: Phase,
) -> Result<(), Fault> {
    let batch = page(entries, cursor.offset);
    if !batch.is_empty() {
        insert_items(db, job, section, cursor.offset, batch).await?;
    }
    staged(cursor, batch.len(), entries.len(), next);
    Ok(())
}

pub(super) fn page<T>(entries: &[T], offset: usize) -> &[T] {
    &entries[offset..(offset + PAGE).min(entries.len())]
}

pub(super) fn staged(cursor: &mut Cursor, count: usize, total: usize, next: Phase) {
    cursor.offset += count;
    if cursor.offset >= total {
        cursor.next(next);
    }
}

pub(super) async fn insert_items<T: Serialize>(
    db: &mut PgConnection,
    job: &str,
    section: &str,
    offset: usize,
    rows: &[T],
) -> Result<(), Fault> {
    sqlx::query(
        "INSERT INTO checklist.storage_job_items(job_id,section,ordinal,descriptor)
         SELECT $1,$2,$3+ordinal-1,value FROM jsonb_array_elements($4::jsonb) WITH ORDINALITY rows(value,ordinal)",
    ).bind(job).bind(section).bind(offset as i64).bind(encode(rows)?).execute(db).await?;
    Ok(())
}

pub(super) async fn load<T: DeserializeOwned>(
    db: &mut PgConnection,
    job: &str,
    section: &str,
    offset: usize,
    limit: usize,
) -> Result<Vec<T>, Fault> {
    sqlx::query_scalar(
        "SELECT descriptor::jsonb FROM checklist.storage_job_items
         WHERE job_id=$1 AND section=$2 AND ordinal >= $3 ORDER BY ordinal LIMIT $4",
    )
    .bind(job)
    .bind(section)
    .bind(offset as i64)
    .bind(limit as i64)
    .fetch_all(db)
    .await?
    .into_iter()
    .map(decode)
    .collect()
}

pub(super) async fn remove_items(
    db: &mut PgConnection,
    job: &str,
    section: &str,
    offset: usize,
    count: usize,
) -> Result<(), Fault> {
    let result = sqlx::query(
        "DELETE FROM checklist.storage_job_items
         WHERE job_id=$1 AND section=$2 AND ordinal >= $3 AND ordinal < $4",
    )
    .bind(job)
    .bind(section)
    .bind(offset as i64)
    .bind((offset + count) as i64)
    .execute(db)
    .await?;
    if result.rows_affected() != count as u64 {
        return Err(Error::Conflict.into());
    }
    Ok(())
}

fn encode(value: &(impl Serialize + ?Sized)) -> Result<Value, Fault> {
    serde_json::to_value(value).map_err(|_| rule("CANONICAL_RECORD_INVALID"))
}

pub(super) fn decode<T: DeserializeOwned>(value: Value) -> Result<T, Fault> {
    serde_json::from_value(value).map_err(|_| rule("CANONICAL_RECORD_INVALID"))
}
