use super::{
    CaptureEffect, Captures, Error, ExactStorage, FileProof, Locator, PAGE, StoredObject,
    manifest::{ManifestObject, write_line},
    primary,
};
use sqlx::{Connection, PgConnection, types::Json};
use tokio::io::AsyncWrite;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct Captured {
    object_id: Uuid,
    locator: Json<Locator>,
    size: i64,
    sha256: Vec<u8>,
    dispatch_at: Option<time::OffsetDateTime>,
    copied: bool,
}

type ManagedCopy = (StoredObject, StoredObject);

impl Captured {
    fn copy_to(&self, recovery: &ExactStorage, operation: Uuid) -> Result<ManagedCopy, Error> {
        let proof = FileProof {
            bytes: self.size.try_into().map_err(|_| Error::Unproved)?,
            sha256: self
                .sha256
                .as_slice()
                .try_into()
                .map_err(|_| Error::Unproved)?,
        };
        Ok((
            StoredObject {
                locator: self.locator.0.clone(),
                proof,
            },
            StoredObject {
                locator: recovery.locator(&format!(
                    "system/backups/{operation}/managed/{}",
                    self.object_id
                ))?,
                proof,
            },
        ))
    }
}

impl Captures {
    pub(super) async fn copy_managed_objects(
        &self,
        db: &mut PgConnection,
        operation: Uuid,
        objects: i64,
        manifest: &mut (impl AsyncWrite + Unpin),
        effect: &CaptureEffect,
    ) -> Result<(), Error> {
        let id = operation.to_string();
        let mut observed = 0;
        let mut page = capture_page(db, &id, None).await?;
        while let Some(last) = page.last() {
            self.copy_managed_page(db, operation, &page, manifest, effect)
                .await?;
            observed += page.len() as i64;
            page = capture_page(db, &id, Some(last.object_id)).await?;
        }
        if observed != objects {
            return Err(Error::Unproved);
        }
        Ok(())
    }

    async fn copy_managed_page(
        &self,
        db: &mut PgConnection,
        operation: Uuid,
        page: &[Captured],
        manifest: &mut (impl AsyncWrite + Unpin),
        effect: &CaptureEffect,
    ) -> Result<(), Error> {
        for group in page.chunks(ExactStorage::MANAGED_COPY_BATCH) {
            self.copy_managed_group(db, operation, group, manifest, effect)
                .await?;
        }
        Ok(())
    }

    async fn copy_managed_group(
        &self,
        db: &mut PgConnection,
        operation: Uuid,
        entries: &[Captured],
        manifest: &mut (impl AsyncWrite + Unpin),
        effect: &CaptureEffect,
    ) -> Result<(), Error> {
        let copies: Vec<_> = entries
            .iter()
            .map(|entry| entry.copy_to(&self.recovery, operation))
            .collect::<Result<_, _>>()?;
        let id = operation.to_string();
        self.dispatch_managed_group(db, &id, entries).await?;
        self.managed
            .copy_managed_backup_batch(&self.recovery, &copies, effect.clone())
            .await?;
        remember_group(db, &id, entries, &copies).await?;
        for (entry, (source, backup)) in entries.iter().zip(copies) {
            let item = ManifestObject {
                id: entry.object_id,
                source: source.locator,
                backup,
            };
            write_line(manifest, &item).await?;
        }
        Ok(())
    }

    async fn dispatch_managed_group(
        &self,
        db: &mut PgConnection,
        id: &str,
        entries: &[Captured],
    ) -> Result<(), Error> {
        let pending: Vec<_> = entries
            .iter()
            .filter(|entry| entry.dispatch_at.is_none())
            .map(|entry| entry.object_id)
            .collect();
        if pending.is_empty() {
            return Ok(());
        }
        let mut tx = db.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        let changed = sqlx::query(
            "UPDATE checklist.backup_capture_locators SET dispatch_at=clock_timestamp()
             WHERE backup_id=$1 AND object_id=ANY($2) AND released_at IS NULL AND dispatch_at IS NULL",
        )
        .bind(id)
        .bind(&pending)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if changed != pending.len() as u64 {
            return Err(Error::Changed);
        }
        tx.commit().await?;
        Ok(())
    }
}

async fn capture_page(
    db: &mut PgConnection,
    id: &str,
    after: Option<Uuid>,
) -> Result<Vec<Captured>, Error> {
    Ok(sqlx::query_as(
        "SELECT c.object_id,c.locator::jsonb,c.size::bigint,c.sha256::bytea,c.dispatch_at,
                b.object_id IS NOT NULL AS copied
         FROM checklist.backup_capture_locators c LEFT JOIN checklist.backup_objects b
           ON (b.backup_id,b.object_id)=(c.backup_id,c.object_id)
         WHERE c.backup_id=$1 AND c.released_at IS NULL AND ($2::uuid IS NULL OR c.object_id>$2)
         ORDER BY c.object_id LIMIT $3",
    )
    .bind(id)
    .bind(after)
    .bind(PAGE)
    .fetch_all(db)
    .await?)
}

async fn remember_group(
    db: &mut PgConnection,
    id: &str,
    entries: &[Captured],
    copies: &[ManagedCopy],
) -> Result<(), Error> {
    let (ids, keys): (Vec<_>, Vec<_>) = entries
        .iter()
        .zip(copies)
        .filter(|(entry, _)| !entry.copied)
        .map(|(entry, (_, target))| (entry.object_id, target.locator.key()))
        .unzip();
    if ids.is_empty() {
        return Ok(());
    }
    let changed = sqlx::query(
        "INSERT INTO checklist.backup_objects(backup_id,object_id,sha256,size,locator,verified_at)
         SELECT c.backup_id,c.object_id,c.sha256,c.size,body.locator,clock_timestamp()
         FROM unnest($2::uuid[],$3::text[]) AS body(object_id,locator)
         JOIN checklist.backup_capture_locators c USING (object_id)
         WHERE c.backup_id=$1 AND c.dispatch_at IS NOT NULL AND c.released_at IS NULL",
    )
    .bind(id)
    .bind(&ids)
    .bind(&keys)
    .execute(db)
    .await?
    .rows_affected();
    if changed != ids.len() as u64 {
        return Err(Error::Changed);
    }
    Ok(())
}
