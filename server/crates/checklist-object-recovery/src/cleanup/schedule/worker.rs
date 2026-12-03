use super::{Error, Issuer, ScheduledObject, fingerprint, owner_scope, page_limit};
use serde_json::Value;
use sqlx::{PgConnection, types::Json};
use uuid::Uuid;

/// Reuse the reviewed digest, which already binds the device and both grant
/// generations. Take the identity locks before the retention and job locks.
pub(crate) async fn worker_authorized(
    db: &mut PgConnection,
    worker_job: Uuid,
    incarnation: Uuid,
) -> Result<bool, Error> {
    let (project, owner, scope): (String, Option<String>, Option<Vec<u8>>) = sqlx::query_as(
        "SELECT j.project_id::text,j.details->>'owner_device_id',s.scope_digest::bytea
         FROM checklist.worker_jobs w JOIN checklist.storage_jobs j ON j.id=w.target_id
         LEFT JOIN checklist.clear_schedules s ON s.applied_job_id=j.id AND s.project_id=j.project_id
           AND j.details->>'schedule_id'=s.id::text
         WHERE w.id=$1 AND w.kind='object_clear_schedule' AND j.kind=w.kind
           AND j.details->>'incarnation'=$2",
    )
    .bind(worker_job)
    .bind(incarnation.to_string())
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::Forbidden)?;
    let Some(scope) = scope else { return Ok(false) };
    let current = if let Some(owner) = owner.as_deref() {
        let issuer = Issuer {
            id: owner,
            owner: true,
            capability: "owner",
            write: true,
        };
        match owner_scope(db, &issuer, &project).await {
            Ok(current) => current,
            Err(Error::Forbidden) => return Ok(false),
            Err(error) => return Err(error),
        }
    } else {
        fingerprint(&("automatic", &project))?
    };
    Ok(current.as_slice() == scope)
}

pub(crate) async fn next(
    db: &mut PgConnection,
    job: &str,
) -> Result<Option<(i64, Json<ScheduledObject>)>, Error> {
    Ok(sqlx::query_as(
        "SELECT j.processed_count, s.manifest->j.processed_count::integer
         FROM checklist.clear_schedules s JOIN checklist.storage_jobs j ON j.id=s.applied_job_id
         WHERE j.id=$1 AND j.processed_count < j.item_count
         FOR UPDATE OF j",
    )
    .bind(job)
    .fetch_optional(db)
    .await?)
}

pub(crate) async fn record(
    db: &mut PgConnection,
    job: &str,
    ordinal: i64,
    item: &ScheduledObject,
    state: &str,
    reason: Option<&str>,
) -> Result<(), Error> {
    let descriptor = serde_json::to_value(item).map_err(|_| Error::Unproved)?;
    sqlx::query(
        "INSERT INTO checklist.storage_job_items
         (job_id,section,ordinal,object_id,state,reason,size,descriptor)
         VALUES ($1,'clear_schedule',$2,$3,$4,$5,$6,$7)",
    )
    .bind(job)
    .bind(ordinal)
    .bind(item.id)
    .bind(state)
    .bind(reason)
    .bind(item.size)
    .bind(descriptor)
    .execute(&mut *db)
    .await?;
    let changed = sqlx::query(
        "UPDATE checklist.storage_jobs SET processed_count=processed_count+1,
         cleared_bytes=cleared_bytes+$3, revision=revision+1,updated_at=clock_timestamp(),
         state=CASE WHEN processed_count+1=item_count THEN 'complete' ELSE 'running' END,
         completed_at=CASE WHEN processed_count+1=item_count THEN clock_timestamp() END
         WHERE id=$1 AND processed_count=$2",
    )
    .bind(job)
    .bind(ordinal)
    .bind(if state == "removed" { item.size } else { 0 })
    .execute(db)
    .await?;
    if changed.rows_affected() == 1 {
        Ok(())
    } else {
        Err(Error::Changed)
    }
}

pub async fn result_page(
    db: &mut PgConnection,
    issuer: &Issuer<'_>,
    project: &str,
    job: Uuid,
    ordinal: i64,
    limit: Option<i32>,
) -> Result<Value, Error> {
    let limit = page_limit(limit)?;
    if !(0..=20_000).contains(&ordinal) {
        return Err(Error::Changed);
    }
    owner_scope(db, issuer, project).await?;
    sqlx::query_scalar(
        "SELECT jsonb_build_object('job_id',j.id,'status',j.state,'item_count',j.item_count,
             'processed_count',j.processed_count,'removed_bytes',j.cleared_bytes,
             'items',coalesce(r.items,'[]'),'next_ordinal',r.next_ordinal)
         FROM checklist.storage_jobs j CROSS JOIN LATERAL (
            SELECT jsonb_agg(jsonb_build_object('ordinal',ordinal,'object_id',object_id,
                        'state',state,'reason',reason,'size',size) ORDER BY ordinal) AS items,
                   CASE WHEN max(ordinal)+1<j.processed_count THEN max(ordinal)+1 END AS next_ordinal
            FROM (SELECT * FROM checklist.storage_job_items WHERE job_id=j.id
                    AND section='clear_schedule' AND ordinal>=$3 ORDER BY ordinal LIMIT $4) page
         ) r WHERE j.id=$1 AND j.project_id=$2 AND j.kind='object_clear_schedule'",
    ).bind(job.to_string()).bind(project).bind(ordinal).bind(limit)
        .fetch_optional(db).await?.ok_or(Error::Missing)
}
