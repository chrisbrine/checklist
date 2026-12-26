use super::{Error, ObjectRow, StoredObject, drive::PendingCopy, journal as j};
use sqlx::{PgConnection, types::Json};
use uuid::Uuid;

pub(super) async fn admit(db: &mut PgConnection, worker: Uuid, object: Uuid, copy: &PendingCopy) -> Result<(), Error> {
    let changed = sqlx::query(
        "UPDATE checklist.object_removal_intents SET state='admitted',admitted_at=clock_timestamp(),backup_id=$2
         WHERE id=$1 AND cleanup_worker_id=$3 AND live_revision=$4
           AND live_locator=$5 AND trash_locator=$6 AND state IN ('copying','verified')",
    )
    .bind(copy.intent).bind(&copy.backup.backup_id).bind(worker).bind(copy.revision)
    .bind(Json(&copy.live.locator)).bind(Json(&copy.trash))
    .execute(&mut *db).await?.rows_affected();
    if changed != 1 { return Err(Error::Changed); }
    sqlx::query(
        "INSERT INTO checklist.backup_objects(backup_id,object_id,sha256,size,locator,verified_at)
         VALUES ($1,$2,$3,$4,$5,clock_timestamp()) ON CONFLICT (backup_id,object_id) DO NOTHING",
    )
    .bind(&copy.backup.backup_id).bind(object).bind(copy.live.proof.sha256.as_slice())
    .bind(i64::try_from(copy.live.proof.bytes).map_err(|_| Error::Unproved)?).bind(&copy.backup.locator)
    .execute(&mut *db).await?;
    sqlx::query(
        "INSERT INTO checklist.backup_object_pins(backup_id,object_id,cleanup_job_id,created_at)
         VALUES ($1,$2,$3,clock_timestamp())",
    ).bind(&copy.backup.backup_id).bind(object).bind(worker).execute(&mut *db).await?;
    sqlx::query("UPDATE checklist.objects SET state='trash_pending',trash_key=$2,updated_at=clock_timestamp() WHERE id=$1")
        .bind(object).bind(copy.trash.key()).execute(&mut *db).await?;
    sqlx::query("UPDATE checklist.promotion_boundary SET external_effect_admitted=true WHERE promoted_at IS NOT NULL AND NOT external_effect_admitted")
        .execute(&mut *db).await?;
    Ok(())
}

impl PendingCopy {
    pub(super) async fn check_proof(
        &self,
        db: &mut PgConnection,
        target: &ObjectRow,
        backup: &StoredObject,
    ) -> Result<(), Error> {
        if target.live()?.locator != self.live.locator || target.proof()? != self.live.proof {
            return Err(Error::Unproved);
        }
        let present = j::proof_for(db, target, Some(&self.backup.backup_id))
            .await?
            .ok_or(Error::BackupRequired)?;
        (present.bytes(target.id, self.live.proof)?.locator == backup.locator)
            .then_some(())
            .ok_or(Error::BackupRequired)
    }
}
