use super::{
    Admission, Fault, Owned, Plan, ReferenceScope, advance_removal, capture, cleanup_state, fence,
    history, metadata, projection, records, references, remove_records, rule, runnable,
    start_cleanup, status, store_items, strip_records, tombstone,
};
use crate::Error;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

const PAGE: usize = 64;

pub(in crate::media_decisions) enum Prepared {
    New(Box<Plan>),
    Resume,
}

pub(in crate::media_decisions) enum Step {
    Committed,
    Refresh,
    Waiting(&'static str),
    Ready(Option<String>),
}

pub(in crate::media_decisions) struct Context<'a> {
    pub project: &'a str,
    pub args: &'a Value,
    pub auth: &'a Admission,
    pub command: &'a str,
    pub operation: Uuid,
    pub elapsed: f64,
}

impl Context<'_> {
    fn round(&self) -> Result<&str, Fault> {
        super::entity(&self.args["round_id"]).map_err(rule)
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Reset,
    Recovery,
    Files,
    Records,
    Attachments,
    Captures,
    History,
    Retire,
    Visibility,
    Strip,
    Holds,
    Detach,
    CaptureTail,
    Remove,
    Publish,
}

#[derive(Deserialize, Serialize)]
struct Cursor {
    operation: Uuid,
    phase: Phase,
    offset: usize,
}

impl Cursor {
    fn next(&mut self, phase: Phase) {
        self.phase = phase;
        self.offset = 0;
    }
}

#[derive(sqlx::FromRow)]
struct Job {
    id: String,
    round: String,
    state: String,
    details: Value,
    summary: Value,
    generation: Option<String>,
    item_count: i64,
    processed_count: i64,
}

async fn head(db: &mut PgConnection, project: &str, round: &str) -> Result<Option<Job>, Fault> {
    Ok(sqlx::query_as(
        "SELECT id::text,media_round_id::text AS round,state,details::jsonb,summary::jsonb,
                descriptor_page_generation::text AS generation,item_count,processed_count
         FROM checklist.storage_jobs WHERE project_id=$1 AND media_round_id=$2 AND cause='media_round_delete'
           AND state IN ('preparing','deleting')",
    )
    .bind(project).bind(round).fetch_optional(db).await?)
}

pub(in crate::media_decisions) async fn resume_requested(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
) -> Result<bool, Fault> {
    let round = super::entity(&args["round_id"]).map_err(rule)?;
    if let Some(job) = head(db, project, round).await?
        && job.state == "deleting"
    {
        if job.details["expected_revision"] != args["expected_revision"] {
            return Err(Fault::Rule(
                "REVISION_CONFLICT",
                json!({
                    "current_revision":job.details["expected_revision"]
                }),
            ));
        }
        return Ok(true);
    }
    Ok(false)
}

pub(super) async fn advance(
    db: &mut PgConnection,
    context: &Context<'_>,
    prepared: &Prepared,
) -> Result<Step, Fault> {
    let project = context.project;
    let round = context.round()?;
    let job = head(db, project, round).await?;
    if job
        .as_ref()
        .is_none_or(|j| j.summary["operation"] != json!(context.operation))
    {
        let earlier: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.operations h CROSS JOIN checklist.operations active
             WHERE active.id=$1 AND h.project_id=$2 AND h.method='media_round_delete'
               AND h.state IN ('queued','running') AND ROW(h.created_at,h.id)<ROW(active.created_at,active.id))",
        ).bind(context.operation).bind(project).fetch_one(&mut *db).await?;
        if earlier {
            return Ok(Step::Waiting("media_deletion_project_head"));
        }
    }
    let Some(mut job) = job else {
        if let Prepared::New(plan) = prepared {
            if context.auth.owner && small(plan) {
                return Ok(Step::Ready(None));
            }
            insert_head(db, context, plan).await?;
            return Ok(Step::Committed);
        }
        return Err(rule("NOT_FOUND"));
    };
    let mut cursor: Cursor = decode(job.summary.clone())?;
    if cursor.operation != context.operation {
        let running: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.operations WHERE id=$1 AND state='running')",
        )
        .bind(cursor.operation)
        .fetch_one(&mut *db)
        .await?;
        if running {
            return Ok(Step::Waiting("media_deletion_project_head"));
        }
        if job.state == "preparing" {
            cursor.next(Phase::Reset);
        } else {
            if retire_late_history(db, context, &job).await? {
                return Ok(Step::Committed);
            }
            recheck_references(db, context, &job, None).await?;
        }
        cursor.operation = context.operation;
    }
    let plan = match prepared {
        Prepared::New(plan) => Some(plan),
        Prepared::Resume => None,
    };
    match cursor.phase {
        Phase::Reset => {
            if reset_page(db, &job.id).await? {
                reset_head(db, context, &mut job, plan.ok_or(Error::Conflict)?).await?;
                cursor.next(Phase::Files);
            }
        }
        Phase::Recovery => {
            let plan = plan.ok_or(Error::Conflict)?;
            if plan.import_pending {
                if capture::waiting_import(db, project, &plan.capture.import_ids()).await? {
                    return Ok(Step::Waiting("media_import_recovery"));
                }
                return Ok(Step::Refresh);
            }
            cursor.next(Phase::Reset);
        }
        Phase::Files => {
            let plan = plan.ok_or(Error::Conflict)?;
            let rows = page(&plan.files, cursor.offset);
            if !rows.is_empty() {
                store_items(
                    db,
                    project,
                    &job.id,
                    job.generation.as_deref().ok_or(Error::Conflict)?,
                    cursor.offset as i64,
                    rows,
                )
                .await?;
            }
            staged(&mut cursor, rows.len(), plan.files.len(), Phase::Records);
        }
        Phase::Records => {
            let plan = plan.ok_or(Error::Conflict)?;
            stage(
                db,
                &job.id,
                "delete_records",
                &mut cursor,
                &plan.owned,
                Phase::Attachments,
            )
            .await?;
        }
        Phase::Attachments => {
            let plan = plan.ok_or(Error::Conflict)?;
            stage(
                db,
                &job.id,
                "delete_attachments",
                &mut cursor,
                &plan.capture.attachments,
                Phase::Captures,
            )
            .await?;
        }
        Phase::Captures => {
            let plan = plan.ok_or(Error::Conflict)?;
            stage(
                db,
                &job.id,
                "delete_captures",
                &mut cursor,
                &plan.capture.records,
                Phase::History,
            )
            .await?;
        }
        Phase::History => {
            let plan = plan.ok_or(Error::Conflict)?;
            stage(
                db,
                &job.id,
                "delete_history",
                &mut cursor,
                &plan.history.entries,
                Phase::Retire,
            )
            .await?;
        }
        Phase::Retire => {
            let rows = load(db, &job.id, "delete_history", cursor.offset, 1_024).await?;
            if rows.is_empty() {
                let plan = plan.ok_or(Error::Conflict)?;
                cursor.next(if plan.import_pending {
                    Phase::Recovery
                } else {
                    Phase::Visibility
                });
            } else {
                let count = history::retire_step(db, project, &rows, Some(&job.id))
                    .await
                    .map_err(|error| with_timings(error, &job.details))?;
                remove_items(db, &job.id, "delete_history", cursor.offset, count).await?;
                cursor.offset += count;
            }
        }
        Phase::Visibility => {
            let plan = plan.ok_or(Error::Conflict)?;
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
                Ok(current) if current.len() == 0 => {}
                Ok(_) | Err(Fault::Rule(_, _)) => {
                    return Err(plan.changed(
                        "history",
                        super::media::ROUND,
                        &plan.round_id,
                        context.elapsed,
                    ));
                }
                Err(error) => return Err(error),
            }
            sqlx::query(
                "UPDATE checklist.media_records SET state='deleting'
                 WHERE project_id=$1 AND id=$2 AND family='media_round'",
            )
            .bind(project)
            .bind(&job.round)
            .execute(&mut *db)
            .await?;
            sqlx::query("UPDATE checklist.storage_jobs SET state='deleting' WHERE id=$1")
                .bind(&job.id)
                .execute(&mut *db)
                .await?;
            advance_removal(db, project).await?;
            sqlx::query(
                "UPDATE checklist.operations SET captured_removal_epoch=
                 (SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$2) WHERE id=$1",
            ).bind(context.operation).bind(project).execute(&mut *db).await?;
            cursor.next(Phase::Strip);
        }
        Phase::Strip => {
            let rows: Vec<Owned> = load(db, &job.id, "delete_records", cursor.offset, PAGE).await?;
            if rows.is_empty() {
                cursor.next(Phase::Holds);
            } else {
                recheck_records(db, context, &job, &rows).await?;
                strip_records(db, project, &rows).await?;
                let ids = rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>();
                let shells = records(db, project, &job.round, Some(&ids)).await?;
                remove_items(db, &job.id, "delete_records", cursor.offset, rows.len()).await?;
                insert_items(db, &job.id, "delete_records", cursor.offset, &shells).await?;
                cursor.offset += rows.len();
            }
        }
        Phase::Holds | Phase::CaptureTail => {
            let holds = matches!(cursor.phase, Phase::Holds);
            let mut rows: Vec<capture::Record> =
                load(db, &job.id, "delete_captures", cursor.offset, PAGE).await?;
            if holds {
                rows.truncate(
                    rows.iter()
                        .take_while(|row| row.family == capture::Family::Hold)
                        .count(),
                );
            }
            if rows.is_empty() {
                // Import/owner ordinals begin after the holds.
                if holds {
                    cursor.next(Phase::Detach);
                } else {
                    cursor.next(Phase::Remove);
                }
            } else {
                let ids = rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>();
                recheck_references(db, context, &job, Some(&ids)).await?;
                capture::apply_records(db, project, &rows)
                    .await
                    .map_err(|error| with_timings(error, &job.details))?;
                remove_items(db, &job.id, "delete_captures", cursor.offset, rows.len()).await?;
                cursor.offset += rows.len();
                let members = rows
                    .iter()
                    .map(|row| (row.id.as_str(), row.record_type()))
                    .collect::<Vec<_>>();
                record_removals(db, &job, &members).await?;
            }
        }
        Phase::Detach => {
            let rows: Vec<capture::Attachment> =
                load(db, &job.id, "delete_attachments", cursor.offset, PAGE).await?;
            if rows.is_empty() {
                cursor.phase = Phase::CaptureTail;
                cursor.offset = first_ordinal(db, &job.id, "delete_captures").await?;
            } else {
                let ids = rows
                    .iter()
                    .filter(|row| row.task_id.is_none() && !row.borrowed)
                    .map(|row| row.id.as_str())
                    .collect::<Vec<_>>();
                let mut targets = ids.clone();
                targets.extend(rows.iter().filter_map(|row| row.reciprocal.as_deref()));
                recheck_references(db, context, &job, Some(&targets)).await?;
                let kept = capture::apply_attachments(db, project, &job.round, &rows)
                    .await
                    .map_err(|error| with_timings(error, &job.details))?;
                for (relative, entry) in kept {
                    insert_items(
                        db,
                        &job.id,
                        "kept_attachments",
                        cursor.offset + relative,
                        &[entry],
                    )
                    .await?;
                }
                remove_items(db, &job.id, "delete_attachments", cursor.offset, rows.len()).await?;
                cursor.offset += rows.len();
                let members = ids.iter().map(|id| (*id, "attachment")).collect::<Vec<_>>();
                record_removals(db, &job, &members).await?;
            }
        }
        Phase::Remove => {
            let rows: Vec<Owned> = load(db, &job.id, "delete_records", cursor.offset, PAGE).await?;
            let to_remove = rows
                .iter()
                .take_while(|row| row.id != job.round)
                .cloned()
                .collect::<Vec<_>>();
            if to_remove.is_empty() {
                cursor.phase = Phase::Publish;
            } else {
                recheck_records(db, context, &job, &to_remove).await?;
                let ids = to_remove
                    .iter()
                    .map(|row| row.id.as_str())
                    .collect::<Vec<_>>();
                recheck_references(db, context, &job, Some(&ids)).await?;
                remove_records(db, project, &to_remove).await?;
                remove_items(
                    db,
                    &job.id,
                    "delete_records",
                    cursor.offset,
                    to_remove.len(),
                )
                .await?;
                cursor.offset += to_remove.len();
                let members = to_remove
                    .iter()
                    .map(|row| (row.id.as_str(), row.family.as_str()))
                    .collect::<Vec<_>>();
                record_removals(db, &job, &members).await?;
            }
        }
        Phase::Publish => {
            if retire_late_history(db, context, &job).await? {
                return Ok(Step::Committed);
            }
            save_cursor(db, &job.id, &cursor).await?;
            return Ok(Step::Ready(Some(job.id)));
        }
    }
    save_cursor(db, &job.id, &cursor).await?;
    Ok(Step::Committed)
}

fn small(plan: &Plan) -> bool {
    !plan.import_pending
        && plan.owned.len() + plan.capture.records.len() + plan.capture.attachments.len() <= PAGE
        && plan.files.len() <= PAGE
        && plan.history.len() <= PAGE
        && plan.history.fits_pass()
}

async fn insert_head(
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
    crate::base::lock_record_order(db).await?;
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

async fn reset_head(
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

async fn reset_page(db: &mut PgConnection, job: &str) -> Result<bool, Fault> {
    let items = sqlx::query("DELETE FROM checklist.storage_job_items WHERE job_id=$1 AND (section,ordinal) IN
        (SELECT section,ordinal FROM checklist.storage_job_items WHERE job_id=$1 ORDER BY section,ordinal LIMIT $2)")
        .bind(job).bind(PAGE as i64).execute(&mut *db).await?;
    let pages = sqlx::query("DELETE FROM checklist.storage_job_descriptor_pages WHERE job_id=$1 AND (page_generation,first_item) IN
        (SELECT page_generation,first_item FROM checklist.storage_job_descriptor_pages WHERE job_id=$1
            ORDER BY page_generation,first_item LIMIT $2)")
        .bind(job).bind(PAGE as i64).execute(&mut *db).await?;
    Ok(items.rows_affected() == 0 && pages.rows_affected() == 0)
}

async fn save_cursor(db: &mut PgConnection, job: &str, cursor: &Cursor) -> Result<(), Fault> {
    sqlx::query(
        "UPDATE checklist.storage_jobs SET summary=$2,updated_at=clock_timestamp() WHERE id=$1",
    )
    .bind(job)
    .bind(encode(cursor)?)
    .execute(db)
    .await?;
    Ok(())
}

async fn stage<T: Serialize>(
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

fn page<T>(entries: &[T], offset: usize) -> &[T] {
    &entries[offset..(offset + PAGE).min(entries.len())]
}

fn staged(cursor: &mut Cursor, count: usize, total: usize, next: Phase) {
    cursor.offset += count;
    if cursor.offset >= total {
        cursor.next(next);
    }
}

async fn insert_items<T: Serialize>(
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

async fn load<T: DeserializeOwned>(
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

async fn remove_items(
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

fn decode<T: DeserializeOwned>(value: Value) -> Result<T, Fault> {
    serde_json::from_value(value).map_err(|_| rule("CANONICAL_RECORD_INVALID"))
}

async fn first_ordinal(db: &mut PgConnection, job: &str, section: &str) -> Result<usize, Fault> {
    let ordinal: i64 = sqlx::query_scalar(
        "SELECT COALESCE(min(ordinal),0) FROM checklist.storage_job_items WHERE job_id=$1 AND section=$2",
    ).bind(job).bind(section).fetch_one(db).await?;
    Ok(ordinal as usize)
}

async fn record_removals(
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

async fn recheck_references(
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

async fn retire_late_history(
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

fn with_timings(error: Fault, context: &Value) -> Fault {
    match error {
        Fault::Rule("MEDIA_CONTEXT_CHANGED", mut details) => {
            details["preparation_seconds"] = context["preparation_seconds"].clone();
            details["preparation_timings"] = context["preparation_timings"].clone();
            Fault::Rule("MEDIA_CONTEXT_CHANGED", details)
        }
        error => error,
    }
}

async fn recheck_records(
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
    let receipt = crate::media_decisions::string(&data["byte_deletion_receipt_id"])?;
    let round = crate::media_decisions::string(&data["round_id"])?;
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
    let kept: Vec<Value> =
        load(db, receipt, "kept_attachments", 0, super::MAX_ROWS as usize).await?;
    data.as_object_mut()
        .ok_or(Error::Conflict)?
        .remove("deletion_receipt_projection");
    data["files"] = json!(files);
    data["kept_attachments"] = json!(kept);
    Ok(data)
}

pub(in crate::media_decisions) async fn finalize(
    db: &mut PgConnection,
    context: &Context<'_>,
    prepared: &Prepared,
    journal: Option<String>,
) -> Result<Value, Fault> {
    let project = context.project;
    if let Some(receipt) = journal {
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
        let round: Vec<Owned> = load(db, &receipt, "delete_records", cursor.offset, 1).await?;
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
        tombstone(db, project, &job.round).await?;
        remove_items(db, &receipt, "delete_records", cursor.offset, 1).await?;
        sqlx::query(
            "DELETE FROM checklist.storage_job_items WHERE job_id=$1 AND section='delete_members'",
        )
        .bind(&receipt)
        .execute(&mut *db)
        .await?;
        let mut data = job.details;
        for key in ["expected_revision", "total_records", "removed_records"] {
            data.as_object_mut().ok_or(Error::Conflict)?.remove(key);
        }
        publish(
            db,
            project,
            &receipt,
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
        return Ok(data);
    }
    let Prepared::New(plan) = prepared else {
        return Err(Error::Conflict.into());
    };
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
            return Err(plan.changed(
                "history",
                super::media::ROUND,
                &plan.round_id,
                context.elapsed,
            ));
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
