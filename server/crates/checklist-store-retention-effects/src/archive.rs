use checklist_store_core::Error;
use sqlx::PgConnection;

pub async fn cleanup_job_json(
    db: &mut PgConnection,
    project: &str,
    id: &str,
) -> Result<String, Error> {
    sqlx::query_scalar(include_str!("archive/job_get.sql"))
        .bind(project)
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)
}

pub async fn cleanup_job_ids(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Vec<(String, i64)>, Error> {
    Ok(sqlx::query_as(include_str!("archive/job_list.sql"))
        .bind(project)
        .bind(task)
        .fetch_all(db)
        .await?)
}

pub async fn lock_cleanup_job(
    db: &mut PgConnection,
    project: &str,
    id: &str,
) -> Result<(i64, String), Error> {
    sqlx::query_as(
        "SELECT revision::bigint, state FROM checklist.storage_jobs
         WHERE project_id=$1 AND id=$2
           AND (kind IN ('archive_cleanup','ticket_object_delete') OR cause='media_round_delete')
           AND state IN ('queued','running','suspended','failed','completed','canceled')
         FOR UPDATE",
    )
    .bind(project)
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)
}

pub async fn retry_cleanup_job(
    db: &mut PgConnection,
    project: &str,
    id: &str,
    state: &str,
) -> Result<Option<String>, Error> {
    let worker_state: Option<String> = sqlx::query_scalar(
        "SELECT state FROM checklist.worker_jobs
         WHERE kind='retention_bytes' AND dedupe_key=$1 AND project_id=$2 FOR UPDATE",
    )
    .bind(id)
    .bind(project)
    .fetch_optional(&mut *db)
    .await?;
    let retryable = matches!(state, "suspended" | "failed")
        || (matches!(state, "queued" | "running")
            && matches!(worker_state.as_deref(), Some("failed" | "suspended")));
    if !retryable {
        return Ok(None);
    }
    let not_before: String = sqlx::query_scalar(
        "UPDATE checklist.storage_jobs
         SET revision=revision+1, state='queued', last_error_code=NULL,
             updated_at=clock_timestamp(),
             details=CASE
                 WHEN kind='archive_cleanup' THEN jsonb_set(
                     COALESCE(details::jsonb,'{}'::jsonb),
                     '{not_before}',
                     to_jsonb(clock_timestamp() + interval '30 seconds')
                 )
                 ELSE details
             END
         WHERE project_id=$1 AND id=$2
           AND state IN ('queued','running','suspended','failed')
         RETURNING CASE
             WHEN kind='archive_cleanup' THEN details->>'not_before'
             ELSE clock_timestamp()::text
         END",
    )
    .bind(project)
    .bind(id)
    .fetch_one(&mut *db)
    .await?;
    sqlx::query(
        "UPDATE checklist.storage_job_items SET state='pending', reason=NULL
         WHERE job_id=$1 AND section IN ('originals','files') AND state IN ('suspended','held')",
    )
    .bind(id)
    .execute(db)
    .await?;
    Ok(Some(not_before))
}

pub async fn cancel_archive_job(
    db: &mut PgConnection,
    project: &str,
    id: &str,
) -> Result<(), Error> {
    // The item recheck uses this same lock order (project work then corpus
    // then exact job). A durable admission may still reconcile after cancel.
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT kind, state FROM checklist.storage_jobs
         WHERE project_id=$1 AND id=$2 FOR UPDATE",
    )
    .bind(project)
    .bind(id)
    .fetch_optional(&mut *db)
    .await?;
    let (kind, state) = row.ok_or(Error::NotFound)?;
    if kind != "archive_cleanup"
        || !matches!(
            state.as_str(),
            "queued" | "running" | "suspended" | "failed"
        )
    {
        return Err(Error::Conflict);
    }
    sqlx::query(
        "UPDATE checklist.storage_job_items item SET state='canceled',reason=NULL
         FROM checklist.storage_jobs j WHERE j.id=item.job_id AND j.project_id=$1 AND j.id=$2
           AND j.kind='archive_cleanup' AND j.state IN ('queued','running','suspended','failed')
           AND item.section='originals'
           AND item.state NOT IN ('canceled','removed','moved','already_missing','retained')
           AND NOT EXISTS (SELECT FROM checklist.object_removal_intents intent
                            WHERE intent.object_id=item.object_id AND intent.state='admitted')",
    )
    .bind(project)
    .bind(id)
    .execute(&mut *db)
    .await?;
    sqlx::query(
        "UPDATE checklist.storage_jobs SET revision=revision+1,state='canceled',updated_at=clock_timestamp(),
             completed_at=clock_timestamp()
         WHERE project_id=$1 AND id=$2 AND kind='archive_cleanup'
           AND state IN ('queued','running','suspended','failed')",
    ).bind(project).bind(id).execute(&mut *db).await?;
    sqlx::query(
        "UPDATE checklist.worker_jobs SET state='complete' WHERE kind='retention_bytes'
             AND project_id=$1 AND dedupe_key=$2 AND state IN ('ready','failed','suspended')",
    )
    .bind(project)
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

/// Call from the unarchive transaction after the project's work fence is held.
pub async fn cancel_for_unarchive(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<(), Error> {
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.storage_jobs WHERE project_id=$1 AND task_id=$2
            AND kind='archive_cleanup' AND state IN ('queued','running','suspended','failed')
            FOR UPDATE",
    )
    .bind(project)
    .bind(task)
    .fetch_all(&mut *db)
    .await?;
    for id in ids {
        cancel_archive_job(db, project, &id).await?;
    }
    Ok(())
}
