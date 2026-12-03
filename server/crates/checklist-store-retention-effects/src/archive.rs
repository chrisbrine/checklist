use checklist_store_core::Error;
use sqlx::PgConnection;

pub async fn cancel_archive_job(
    db: &mut PgConnection,
    project: &str,
    id: &str,
) -> Result<(), Error> {
    // The item recheck uses this same lock order (project work then corpus
    // then exact job). A durable admission may still reconcile after cancel.
    sqlx::query(
        "UPDATE checklist.storage_job_items item SET state='canceled',reason=NULL
         FROM checklist.storage_jobs j WHERE j.id=item.job_id AND j.project_id=$1 AND j.id=$2
           AND j.state NOT IN ('canceled','completed') AND item.section='originals'
           AND item.state NOT IN ('canceled','removed','already_missing','retained')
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
         WHERE project_id=$1 AND id=$2 AND state NOT IN ('canceled','completed')",
    ).bind(project).bind(id).execute(&mut *db).await?;
    sqlx::query(
        "UPDATE checklist.worker_jobs SET state='complete' WHERE kind='retention_bytes'
             AND project_id=$1 AND target_id=$2 AND state='ready'",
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
            AND kind='archive_cleanup' AND state NOT IN ('canceled','completed') FOR UPDATE",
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
