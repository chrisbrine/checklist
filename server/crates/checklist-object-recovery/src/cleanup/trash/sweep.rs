use super::{Cleanup, Error, Sweep, journal::blocked};
use crate::{
    backend::Locator,
    backups::{FileProof, StoredObject},
    cleanup::{exclusive_effect, lock, primary, schedule},
};
use checklist_object_delta::incremental::ExplicitEffect;
use sqlx::{Connection, PgConnection, types::Json};
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct Release {
    id: Uuid,
    trash_locator: Json<Locator>,
    size: i64,
    sha256: Vec<u8>,
    verified: bool,
}

impl Cleanup {
    pub async fn sweep(&self, sweep: &mut Sweep) -> Result<(), Error> {
        let mut tx = self.pool.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        schedule::retire_expired(&mut tx).await?;
        tx.commit().await?;

        self.sweep_page(&mut sweep.trash, true).await?;
        self.sweep_page(&mut sweep.abandoned, false).await
    }

    async fn sweep_page(
        &self,
        after: &mut Option<(OffsetDateTime, Uuid)>,
        trash: bool,
    ) -> Result<(), Error> {
        let page = if trash {
            self.due_trash(*after).await?
        } else {
            self.due_abandoned(*after).await?
        };
        for &(at, id) in page.iter().take(4) {
            let result = self.sweep_item(trash, id).await;
            *after = Some((at, id));
            match result {
                Ok(()) | Err(Error::Changed | Error::CaptureBlocked | Error::Busy) => (),
                Err(error) => return Err(error),
            }
        }
        if page.len() <= 4 {
            *after = None;
        }
        Ok(())
    }

    async fn sweep_item(&self, trash: bool, id: Uuid) -> Result<(), Error> {
        if trash {
            self.release(id).await
        } else {
            self.retire_abandoned(id).await
        }
    }

    /// A bounded page for the existing maintenance dispatcher. Protected
    /// objects are never enumerated through Garage or selected by key prefix.
    async fn due_trash(
        &self,
        after: Option<(OffsetDateTime, Uuid)>,
    ) -> Result<Vec<(OffsetDateTime, Uuid)>, Error> {
        let mut tx = self.pool.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        let (time, id) = after.unzip();
        let page=sqlx::query_as(
            "SELECT trash_expires_at,id FROM checklist.objects
             WHERE bucket_role='managed' AND state='trashed' AND trash_expires_at<=statement_timestamp()
               AND ($1::timestamptz IS NULL OR (trash_expires_at,id)>($1,$2::uuid))
             ORDER BY trash_expires_at,id LIMIT 5",
        ).bind(time).bind(id).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        Ok(page)
    }

    /// Abandoned copies have no restore authority. Enumerate only journaled
    /// intents, including those whose schedule document or result has expired.
    pub async fn due_abandoned(
        &self,
        after: Option<(OffsetDateTime, Uuid)>,
    ) -> Result<Vec<(OffsetDateTime, Uuid)>, Error> {
        let mut tx = self.pool.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        let (time, id) = after.unzip();
        let page = sqlx::query_as(
            "SELECT finished_at,id FROM checklist.object_removal_intents
             WHERE state='abandoned' AND released_at IS NULL AND cleanup_worker_id IS NOT NULL
               AND finished_at IS NOT NULL
               AND ($1::timestamptz IS NULL OR (finished_at,id)>($1,$2::uuid))
             ORDER BY finished_at,id LIMIT 5",
        )
        .bind(time)
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(page)
    }

    /// Retire the intent's private duplicate after its previous writer stops.
    /// A retry after a lost delete reply proves absence at the same locator.
    pub async fn retire_abandoned(&self, intent: Uuid) -> Result<(), Error> {
        let mut db = ExplicitEffect::new(exclusive_effect(&self.pool, intent).await?);
        let result = self.retire_abandoned_locked(db.conn_mut()?, intent).await;
        db.release().await;
        result
    }

    async fn retire_abandoned_locked(
        &self,
        db: &mut PgConnection,
        intent: Uuid,
    ) -> Result<(), Error> {
        let Some(locator) = self.load_abandoned_locator(db, intent).await? else {
            return Ok(());
        };
        self.remove_then_prove_absent(&locator).await?;
        let mut tx = db.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        sqlx::query(
            "UPDATE checklist.object_removal_intents SET released_at=clock_timestamp()
             WHERE id=$1 AND state='abandoned' AND released_at IS NULL",
        )
        .bind(intent)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
    async fn load_abandoned_locator(
        &self,
        db: &mut PgConnection,
        intent: Uuid,
    ) -> Result<Option<Locator>, Error> {
        let mut tx = db.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        let (object, Json(locator), retired): (Uuid, Json<Locator>, bool) = sqlx::query_as(
            "SELECT i.object_id,i.trash_locator::jsonb,i.released_at IS NOT NULL
             FROM checklist.object_removal_intents i
             WHERE i.id=$1 AND i.state='abandoned' AND i.cleanup_worker_id IS NOT NULL
              AND NOT EXISTS (SELECT FROM checklist.objects o
                 WHERE o.bucket=i.trash_locator->>'bucket'
                   AND (o.object_key=i.trash_locator->>'key' OR o.trash_key=i.trash_locator->>'key'))
             FOR SHARE OF i",
        )
        .bind(intent)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Changed)?;
        tx.commit().await?;
        if retired {
            return Ok(None);
        }
        let exact = locator
            .key()
            .strip_prefix("trash/held/")
            .and_then(|k| k.split_once('/'));
        if locator.bucket() != self.managed.bucket()
            || exact.is_none_or(|(_, tail)| tail != format!("{object}/{intent}"))
        {
            return Err(Error::Unproved);
        }
        Ok(Some(locator))
    }
    /// The lifecycle prefix has no readers and can expire independently. A
    /// documented repair case retains the original protected copy if its
    /// exact release cannot be proved after an unknown copy outcome.
    pub async fn release(&self, object: Uuid) -> Result<(), Error> {
        let mut db = ExplicitEffect::new(exclusive_effect(&self.pool, object).await?);
        let result = self.release_locked(db.conn_mut()?, object).await;
        db.release().await;
        result
    }
    async fn release_locked(&self, db: &mut PgConnection, object: Uuid) -> Result<(), Error> {
        let mut tx = db.begin().await?;
        let entry = self.dispatch_release(&mut tx, object).await?;
        tx.commit().await?;
        let (id, verified, source) = release_source(entry)?;
        if !verified {
            self.copy_and_verify_release(db, object, id, &source)
                .await?;
        }
        self.remove_then_prove_absent(&source.locator).await?;
        let mut tx = db.begin().await?;
        self.finish_release(&mut tx, object, id).await?;
        tx.commit().await?;
        Ok(())
    }
    async fn copy_and_verify_release(
        &self,
        db: &mut PgConnection,
        object: Uuid,
        id: Uuid,
        source: &StoredObject,
    ) -> Result<(), Error> {
        let target = self
            .managed
            .locator(&format!("trash/expire/{object}/{id}"))?;
        self.managed.ensure_local_copy(source, target).await?;
        let mut tx = db.begin().await?;
        self.verify_release(&mut tx, object, id).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn dispatch_release(
        &self,
        db: &mut PgConnection,
        object: Uuid,
    ) -> Result<Release, Error> {
        primary(db, self.incarnation).await?;
        lock(db).await?;
        let entry: Option<Release> = sqlx::query_as(
            "SELECT i.id,i.trash_locator,o.size::bigint,o.sha256::bytea,
                    i.release_verified_at IS NOT NULL AS verified
             FROM checklist.objects o JOIN checklist.object_removal_intents i ON i.object_id=o.id
             WHERE o.id=$1 AND o.bucket_role='managed' AND o.state='trashed' AND NOT o.hold
               AND o.trash_expires_at<=clock_timestamp() AND i.state='reconciled' AND i.released_at IS NULL
               AND NOT EXISTS(SELECT FROM checklist.storage_holds h WHERE h.object_id=o.id
                   AND h.state='active' AND (h.expires_at IS NULL OR h.expires_at>clock_timestamp()))
             FOR UPDATE OF o,i",
        ).bind(object).fetch_optional(&mut *db).await?;
        let entry = entry.ok_or(Error::Changed)?;
        let locator = &entry.trash_locator.0;
        if !entry.verified && blocked(db, object).await? {
            return Err(Error::CaptureBlocked);
        }
        if !locator.key().starts_with("trash/held/") || locator.bucket() != self.managed.bucket() {
            return Err(Error::Unproved);
        }
        sqlx::query(
            "UPDATE checklist.object_removal_intents SET release_dispatched_at=clock_timestamp()
             WHERE id=$1 AND release_dispatched_at IS NULL",
        )
        .bind(entry.id)
        .execute(&mut *db)
        .await?;
        Ok(entry)
    }

    async fn verify_release(
        &self,
        db: &mut PgConnection,
        object: Uuid,
        id: Uuid,
    ) -> Result<(), Error> {
        primary(db, self.incarnation).await?;
        lock(db).await?;
        if blocked(db, object).await? {
            return Err(Error::CaptureBlocked);
        }
        let admitted = sqlx::query(
                "UPDATE checklist.object_removal_intents SET release_verified_at=coalesce(release_verified_at,clock_timestamp())
                 WHERE id=$1 AND release_dispatched_at IS NOT NULL AND released_at IS NULL",
            ).bind(id).execute(db).await?.rows_affected();
        if admitted != 1 {
            return Err(Error::Changed);
        }
        Ok(())
    }

    async fn finish_release(
        &self,
        db: &mut PgConnection,
        object: Uuid,
        id: Uuid,
    ) -> Result<(), Error> {
        primary(db, self.incarnation).await?;
        lock(db).await?;
        sqlx::query(
            "UPDATE checklist.object_removal_intents SET released_at=clock_timestamp()
             WHERE id=$1 AND released_at IS NULL AND release_verified_at IS NOT NULL",
        )
        .bind(id)
        .execute(&mut *db)
        .await?;
        sqlx::query(
            "UPDATE checklist.objects SET state='expired',revision=revision+1,updated_at=clock_timestamp()
             WHERE id=$1 AND state='trashed'",
        ).bind(object).execute(&mut *db).await?;
        Ok(())
    }
}

fn release_source(entry: Release) -> Result<(Uuid, bool, StoredObject), Error> {
    let source = StoredObject {
        locator: entry.trash_locator.0,
        proof: FileProof {
            bytes: entry.size.try_into().map_err(|_| Error::Unproved)?,
            sha256: entry.sha256.try_into().map_err(|_| Error::Unproved)?,
        },
    };
    Ok((entry.id, entry.verified, source))
}
