use super::*;

pub(super) struct JobTarget {
    pub(super) task: String,
    pub(super) cause: String,
    pub(super) detail: Value,
    pub(super) target: CleanupTarget,
}
pub(super) async fn admitted_target(
    db: &mut PgConnection,
    project: &str,
    job: &str,
    object: Uuid,
    archive: bool,
) -> Result<JobTarget, Error> {
    let (task, cause, state, detail, descriptor): (String, String, String, Value, Value) =
        sqlx::query_as(
            "SELECT j.task_id::text,j.cause,j.state,j.details::jsonb,i.descriptor::jsonb
         FROM checklist.storage_jobs j JOIN checklist.storage_job_items i ON i.job_id=j.id
         WHERE j.project_id=$1 AND j.id=$2 AND i.object_id=$3 AND i.state='pending'
           AND j.kind=$4 AND j.state IN ('queued','running')
           AND COALESCE((j.details->>'not_before')::timestamptz <= clock_timestamp(),true)
         FOR UPDATE OF j,i",
        )
        .bind(project)
        .bind(job)
        .bind(object)
        .bind(if archive {
            "archive_cleanup"
        } else {
            "ticket_object_delete"
        })
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?;
    debug_assert!(state == "queued" || state == "running");
    let target: CleanupTarget =
        serde_json::from_value(descriptor).map_err(|_| Error::RetentionUnproved)?;
    Ok(JobTarget {
        task,
        cause,
        detail,
        target,
    })
}
pub(super) async fn enqueue_items(
    db: &mut PgConnection,
    id: &str,
    items: &[CleanupTarget],
) -> Result<(), Fault> {
    let mut offset = 0_i64;
    for page in items.chunks(super::inventory::OBJECT_PAGE as usize) {
        let descriptors = serde_json::to_value(page).map_err(|_| Error::Conflict)?;
        sqlx::query(
            "INSERT INTO checklist.storage_job_items(job_id,section,ordinal,object_id,state,reason,size,sha256,descriptor)
             SELECT $1,'originals',$3::bigint+item.ordinal-1,(item.doc->>'object_id')::uuid,
                    CASE WHEN item.doc->>'reason' IS NULL THEN 'pending' ELSE 'retained' END,
                    item.doc->>'reason',(item.doc->>'size')::bigint,decode(item.doc->>'sha256','hex'),item.doc
             FROM jsonb_array_elements($2::jsonb) WITH ORDINALITY AS item(doc,ordinal)",
        ).bind(id).bind(descriptors).bind(offset).execute(&mut *db).await?;
        offset += page.len() as i64;
    }
    Ok(())
}
