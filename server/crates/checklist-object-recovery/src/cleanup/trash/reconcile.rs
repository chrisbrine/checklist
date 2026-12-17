use super::{
    Backup, Cleanup, Error, StoredObject,
    drive::{Entry, Work},
    journal::{intent_for, live_worker, lock_exact_receipt, lock_object, proof_for, record},
};
use crate::cleanup::{lock, primary};
use sqlx::{Connection, PgConnection};
use uuid::Uuid;

struct Admitted {
    live: StoredObject,
    trash: StoredObject,
    proof: Backup,
    backup_id: String,
}

impl Cleanup {
    pub(super) async fn reconcile(
        &self,
        db: &mut PgConnection,
        work: &Work,
        entry: &Entry,
        intent_id: Uuid,
    ) -> Result<(), Error> {
        let mut tx = db.begin().await?;
        self.lock_reconciliation(&mut tx, work).await?;
        let admitted = read_admitted(&mut tx, work, entry, intent_id).await?;
        tx.commit().await?;

        self.recovery
            .verify(&admitted.proof.bytes(entry.item.id(), admitted.live.proof)?)
            .await?;
        self.managed.verify(&admitted.trash).await?;
        self.remove_then_prove_absent(&admitted.live.locator)
            .await?;
        self.managed.verify(&admitted.trash).await?;

        let mut tx = db.begin().await?;
        self.lock_reconciliation(&mut tx, work).await?;
        finish_reconciliation(&mut tx, work, entry, intent_id, &admitted.backup_id).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn lock_reconciliation(&self, db: &mut PgConnection, work: &Work) -> Result<(), Error> {
        primary(db, self.incarnation).await?;
        work.check_exact_scope(db).await?;
        lock(db).await?;
        if work.is_exact() {
            lock_exact_receipt(db, &work.job).await?;
        }
        live_worker(db, work.permit, work.kind()).await?;
        Ok(())
    }
}

async fn read_admitted(
    db: &mut PgConnection,
    work: &Work,
    entry: &Entry,
    intent_id: Uuid,
) -> Result<Admitted, Error> {
    let intent = intent_for(db, entry.item.id())
        .await?
        .filter(|i| i.id == intent_id && i.state == "admitted")
        .ok_or(Error::Changed)?;
    let object = lock_object(db, &entry.item).await?.ok_or(Error::Unproved)?;
    let live = object.live()?;
    if live.locator != intent.live_locator.0
        || intent.live_revision != object.revision
        || object.state != "trash_pending"
    {
        return Err(Error::Unproved);
    }
    let trash = StoredObject {
        locator: intent.trash_locator.0,
        proof: live.proof,
    };
    let backup_id = intent.backup_id.ok_or(Error::Unproved)?;
    let proof = proof_for(db, &object, Some(&backup_id))
        .await?
        .ok_or(Error::BackupRequired)?;
    let pinned:bool=sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.backup_object_pins
                           WHERE backup_id=$1 AND object_id=$2 AND cleanup_job_id=$3 AND released_at IS NULL)",
        ).bind(&backup_id).bind(entry.item.id()).bind(work.permit.job_id).fetch_one(db).await?;
    if !pinned {
        return Err(Error::BackupRequired);
    }
    Ok(Admitted {
        live,
        trash,
        proof,
        backup_id,
    })
}

async fn finish_reconciliation(
    db: &mut PgConnection,
    work: &Work,
    entry: &Entry,
    intent_id: Uuid,
    backup_id: &str,
) -> Result<(), Error> {
    let changed=sqlx::query(
            "UPDATE checklist.object_removal_intents SET state='reconciled',finished_at=clock_timestamp()
             WHERE id=$1 AND state='admitted' AND backup_id=$2",
        ).bind(intent_id).bind(backup_id).execute(&mut *db).await?.rows_affected();
    if changed != 1 {
        return Err(Error::Changed);
    }
    sqlx::query(
            "UPDATE checklist.objects o SET state='trashed',revision=revision+1,trashed_at=i.finished_at,
                    trash_expires_at=i.finished_at+interval '720 hours',updated_at=i.finished_at
             FROM checklist.object_removal_intents i WHERE i.id=$1 AND o.id=i.object_id AND o.state='trash_pending'",
        ).bind(intent_id).execute(&mut *db).await?;
    sqlx::query(
            "UPDATE checklist.object_references SET active=false
             WHERE object_id=$1 AND ref_kind='object_series' AND representation='current' AND active",
        ).bind(entry.item.id()).execute(&mut *db).await?;
    sqlx::query(
        "UPDATE checklist.backup_object_pins SET released_at=clock_timestamp()
             WHERE backup_id=$1 AND object_id=$2 AND cleanup_job_id=$3 AND released_at IS NULL",
    )
    .bind(backup_id)
    .bind(entry.item.id())
    .bind(work.permit.job_id)
    .execute(&mut *db)
    .await?;
    record(db, &work.job, entry.ordinal, &entry.item, "removed", None).await?;
    Ok(())
}
