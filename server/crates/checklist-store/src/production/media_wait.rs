use crate::{
    Error, Store,
    base::Lane,
    queues::{Lease, lock_lease},
};
use uuid::Uuid;

impl Store {
    /// Wait on one exact still-active member of the prepared deletion. Its
    /// settlement will cause another pass to prepare the remaining dependencies.
    pub(crate) async fn park_media_import(
        &self,
        project: &str,
        lease: &Lease,
        imports: &[&str],
    ) -> Result<bool, Error> {
        if imports.is_empty() {
            return Ok(false);
        }
        let operation = Uuid::parse_str(&lease.target_id).map_err(|_| Error::LeaseLost)?;
        let (mut tx, _) = self.begin(Lane::Write).await?;
        let blocker: Option<String> = sqlx::query_scalar(
            "SELECT id::text FROM checklist.storage_jobs WHERE project_id=$1 AND id=ANY($2)
               AND kind='attachment_import' AND state IN ('committed','repair_required')
             ORDER BY id LIMIT 1 FOR SHARE",
        )
        .bind(project)
        .bind(imports)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(blocker) = blocker else {
            return Ok(false);
        };
        let job = lock_lease(&mut tx, self.identity(), lease).await?;
        if job.kind != "operation"
            || job.project_id.as_deref() != Some(project)
            || job.target_id != lease.target_id
        {
            return Err(Error::LeaseLost);
        }
        let changed = sqlx::query(
            "INSERT INTO checklist.internal_receipts(id,project_id,family,revision,subject_id,state,created_at,details)
             SELECT 'media-delete-wait:'||o.id::text,o.project_id,'media_delete_wait',1,o.id::text,'waiting',
                    clock_timestamp(),jsonb_build_object('import_id',$3::text)
               FROM checklist.operations o WHERE o.id=$1 AND o.project_id=$2 AND o.state='running'
                 AND o.method='media_round_delete'
             ON CONFLICT(id) DO UPDATE SET revision=checklist.internal_receipts.revision+1,details=EXCLUDED.details",
        ).bind(operation).bind(project).bind(blocker).execute(&mut *tx).await?.rows_affected();
        if changed != 1 {
            return Err(Error::LeaseLost);
        }
        let permit = lease.worker_permit();
        sqlx::query(
            "UPDATE checklist.worker_jobs SET state='ready',lease_owner=NULL,lease_until=NULL,
                available_at='infinity',last_error_code='media_import_recovery',attempt_count=greatest(attempt_count-1,0)
             WHERE id=$1 AND lease_epoch=$2",
        ).bind(permit.job_id).bind(permit.epoch).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(true)
    }
}
