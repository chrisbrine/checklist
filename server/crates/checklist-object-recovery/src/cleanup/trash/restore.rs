use super::{Cleanup, Error};
use crate::{
    backend::Locator,
    backups::{FileProof, StoredObject},
    cleanup::{lock, primary},
};
use sqlx::{PgConnection, types::Json};
use uuid::Uuid;

impl Cleanup {
    /// Reserve an exact protected source for an authorized restore. The caller
    /// releases the hold only after the existing 4A publisher or its stopped
    /// worker has resolved the fresh version's effect.
    pub async fn hold_trash(
        &self,
        db: &mut PgConnection,
        issuer: &crate::versions::Issuer<'_>,
        project: &str,
        object: Uuid,
        revision: i64,
    ) -> Result<Uuid, Error> {
        if !issuer.owner {
            return Err(Error::Forbidden);
        }
        issuer
            .lock(db, project)
            .await
            .map_err(|_| Error::Forbidden)?;
        lock(db).await?;
        let valid:Option<i32>=sqlx::query_scalar(
            "SELECT 1 FROM checklist.objects o JOIN checklist.object_removal_intents i ON i.object_id=o.id
             WHERE o.id=$1 AND o.project_id=$2 AND o.revision=$3 AND o.state='trashed'
               AND o.bucket_role='managed' AND i.state='reconciled' AND i.release_dispatched_at IS NULL
             FOR UPDATE OF o NOWAIT",
        ).bind(object).bind(project).bind(revision).fetch_optional(&mut *db).await?;
        if valid.is_none() {
            return Err(Error::Changed);
        }
        let hold = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO checklist.storage_holds(id,project_id,object_id,revision,owner_reference_id,kind,state)
             VALUES($1,$2,$3,1,$4,'trash_restore','active')",
        ).bind(hold.to_string()).bind(project).bind(object).bind(issuer.id).execute(db).await?;
        Ok(hold)
    }

    /// Operator-side read into private staging. Return no locator. The
    /// caller publishes with new authority and a fresh 4A version reservation.
    pub async fn read_trash(
        &self,
        hold: Uuid,
        writer: impl tokio::io::AsyncWrite + Unpin,
    ) -> Result<FileProof, Error> {
        let mut tx = self.pool.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        let (locator, size, digest): (Json<Locator>, i64, Vec<u8>) = sqlx::query_as(
            "SELECT i.trash_locator::jsonb,o.size::bigint,o.sha256::bytea
             FROM checklist.storage_holds h JOIN checklist.objects o ON o.id=h.object_id
             JOIN checklist.object_removal_intents i ON i.object_id=o.id
             WHERE h.id=$1 AND h.kind='trash_restore' AND h.state='active'
               AND o.state='trashed' AND i.state='reconciled' AND i.release_dispatched_at IS NULL",
        )
        .bind(hold.to_string())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Forbidden)?;
        tx.commit().await?;
        let source = StoredObject {
            locator: locator.0,
            proof: FileProof {
                bytes: size.try_into().map_err(|_| Error::Unproved)?,
                sha256: digest.try_into().map_err(|_| Error::Unproved)?,
            },
        };
        self.managed.download(&source, writer).await?;
        Ok(source.proof)
    }
}
