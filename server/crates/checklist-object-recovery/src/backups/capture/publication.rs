use sqlx::{Connection, PgConnection};
use std::path::Path;
use uuid::Uuid;

use super::{
    Captures, Error, ExactStorage, FileProof, StoredObject, primary, snapshot::reserve_recovery,
};

pub(super) enum RecoveryFile {
    Database(Uuid),
    Manifest(Uuid),
}

impl Captures {
    pub(super) async fn publish_file(
        &self,
        db: &mut PgConnection,
        id: &str,
        file: RecoveryFile,
        path: &Path,
        object: &StoredObject,
    ) -> Result<(), Error> {
        let part = self.admit_file(db, id, file, object).await?;
        if self.recovery.absent(&object.locator).await? {
            self.recovery
                .write_backup_file(&object.locator, self.open_spool(path).await?, object.proof)
                .await?;
        } else {
            self.recovery.verify(object).await?;
        }
        let changed = sqlx::query(
            "UPDATE checklist.objects SET state='available',updated_at=clock_timestamp()
             WHERE id=$1 AND bucket_role='operator_recovery' AND bucket=$2 AND object_key=$3
               AND sha256=$4 AND size=$5 AND state IN ('verifying','available')",
        )
        .bind(part)
        .bind(object.locator.bucket())
        .bind(object.locator.key())
        .bind(object.proof.sha256.as_slice())
        .bind(i64::try_from(object.proof.bytes).map_err(|_| Error::Unproved)?)
        .execute(db)
        .await?
        .rows_affected();
        if changed == 1 {
            Ok(())
        } else {
            Err(Error::Unproved)
        }
    }

    async fn admit_file(
        &self,
        db: &mut PgConnection,
        id: &str,
        file: RecoveryFile,
        object: &StoredObject,
    ) -> Result<Uuid, Error> {
        let mut tx = db.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        let (part, query) = match file {
            RecoveryFile::Database(part) => (
                part,
                "UPDATE checklist.backup_capture_barriers
                           SET database_dispatch_at=coalesce(database_dispatch_at,clock_timestamp())
                           WHERE backup_id=$1 AND state='capturing' AND database_part=$2",
            ),
            RecoveryFile::Manifest(part) => (
                part,
                "UPDATE checklist.backup_capture_barriers
                           SET manifest_dispatch_at=coalesce(manifest_dispatch_at,clock_timestamp())
                           WHERE backup_id=$1 AND state='capturing' AND manifest_part=$2",
            ),
        };
        let exact: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.objects
               WHERE id=$1 AND bucket_role='operator_recovery' AND bucket=$2 AND object_key=$3
                 AND sha256=$4 AND size=$5 AND provider_version IS NULL
                 AND state IN ('verifying','available'))",
        )
        .bind(part)
        .bind(object.locator.bucket())
        .bind(object.locator.key())
        .bind(object.proof.sha256.as_slice())
        .bind(i64::try_from(object.proof.bytes).map_err(|_| Error::Unproved)?)
        .fetch_one(&mut *tx)
        .await?;
        if !exact {
            return Err(Error::Unproved);
        }
        let recorded = sqlx::query(query)
            .bind(id)
            .bind(part)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if recorded != 1 {
            return Err(Error::Changed);
        }
        tx.commit().await?;
        Ok(part)
    }
}

pub(super) async fn reserve_manifest(
    db: &mut PgConnection,
    incarnation: Uuid,
    storage: &ExactStorage,
    generation: Uuid,
    proof: FileProof,
) -> Result<Uuid, Error> {
    let mut tx = db.begin().await?;
    primary(&mut tx, incarnation).await?;
    let id = generation.to_string();
    let part: Option<Uuid> = sqlx::query_scalar(
        "SELECT manifest_part FROM checklist.backup_capture_barriers
         WHERE backup_id=$1 AND state='capturing' FOR UPDATE",
    )
    .bind(&id)
    .fetch_one(&mut *tx)
    .await?;
    let part = if let Some(part) = part {
        let exact: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.objects WHERE id=$1 AND sha256=$2 AND size=$3)",
        )
        .bind(part)
        .bind(proof.sha256.as_slice())
        .bind(i64::try_from(proof.bytes).map_err(|_| Error::Unproved)?)
        .fetch_one(&mut *tx)
        .await?;
        if !exact {
            return Err(Error::Unproved);
        }
        part
    } else {
        let part = Uuid::new_v4();
        let locator = storage.locator(&format!("system/backups/{generation}/manifest/{part}"))?;
        reserve_recovery(&mut tx, part, &StoredObject { locator, proof }).await?;
        sqlx::query(
            "UPDATE checklist.backup_capture_barriers SET manifest_part=$2 WHERE backup_id=$1",
        )
        .bind(&id)
        .bind(part)
        .execute(&mut *tx)
        .await?;
        part
    };
    tx.commit().await?;
    Ok(part)
}
