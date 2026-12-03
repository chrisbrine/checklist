use checklist_object_recovery::cleanup::WorkerPermit;
use checklist_store_core::Error;
use sqlx::PgConnection;
use uuid::Uuid;

pub async fn find_import_blocker(
    db: &mut PgConnection,
    project: &str,
    imports: &[&str],
) -> Result<Option<String>, Error> {
    Ok(sqlx::query_scalar(
        "SELECT id::text FROM checklist.storage_jobs WHERE project_id=$1 AND id=ANY($2)
               AND kind='attachment_import' AND state IN ('committed','repair_required')
             ORDER BY id LIMIT 1 FOR SHARE",
    )
    .bind(project)
    .bind(imports)
    .fetch_optional(db)
    .await?)
}

pub async fn park_waiting_operation(
    db: &mut PgConnection,
    operation: Uuid,
    project: &str,
    blocker: &str,
    permit: WorkerPermit,
) -> Result<(), Error> {
    let changed = sqlx::query(
            "INSERT INTO checklist.internal_receipts(id,project_id,family,revision,subject_id,state,created_at,details)
             SELECT 'media-delete-wait:'||o.id::text,o.project_id,'media_delete_wait',1,o.id::text,'waiting',
                    clock_timestamp(),jsonb_build_object('import_id',$3::text)
               FROM checklist.operations o WHERE o.id=$1 AND o.project_id=$2 AND o.state='running'
                 AND o.method='media_round_delete'
             ON CONFLICT(id) DO UPDATE SET revision=checklist.internal_receipts.revision+1,details=EXCLUDED.details",
        ).bind(operation).bind(project).bind(blocker).execute(&mut *db).await?.rows_affected();
    if changed != 1 {
        return Err(Error::LeaseLost);
    }
    sqlx::query(
            "UPDATE checklist.worker_jobs SET state='ready',lease_owner=NULL,lease_until=NULL,
                available_at='infinity',last_error_code='media_import_recovery',attempt_count=greatest(attempt_count-1,0)
             WHERE id=$1 AND lease_epoch=$2",
        ).bind(permit.job_id).bind(permit.epoch).execute(&mut *db).await?;
    Ok(())
}
