use super::{
    CaptureEffect, Captures, Error, ExactStorage, FileProof, Locator, PAGE, Res, StoredObject,
    manifest::{ManifestObject, ManifestWriter},
    primary, unproved,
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
    fn copy_to(&self, recovery: &ExactStorage, operation: Uuid) -> Res<ManagedCopy> {
        let proof = FileProof {
            bytes: self.size.try_into().map_err(unproved)?,
            sha256: self.sha256.as_slice().try_into().map_err(unproved)?,
        };
        let dst = recovery.locator(&format!(
            "system/backups/{operation}/managed/{}",
            self.object_id
        ))?;
        Ok((
            StoredObject {
                locator: self.locator.0.clone(),
                proof,
            },
            StoredObject {
                locator: dst,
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
        manifest: &mut ManifestWriter<impl AsyncWrite + Unpin>,
        effect: &CaptureEffect,
    ) -> Res<()> {
        let (id, mut observed) = (operation.to_string(), 0);
        let first = include_str!("capture_page_first.sql");
        let next = include_str!("capture_page_next.sql");
        let mut page: Vec<Captured> = backup_keyset_page(db, first, next, &id, None).await?;
        while let Some(last) = page.last() {
            self.copy_managed_page(db, operation, &page, manifest, effect)
                .await?;
            observed += page.len() as i64;
            page = backup_keyset_page(db, first, next, &id, Some(last.object_id)).await?;
        }
        (observed == objects).then_some(()).ok_or(Error::Unproved)
    }
    async fn copy_managed_page(
        &self,
        db: &mut PgConnection,
        operation: Uuid,
        page: &[Captured],
        manifest: &mut ManifestWriter<impl AsyncWrite + Unpin>,
        effect: &CaptureEffect,
    ) -> Res<()> {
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
        manifest: &mut ManifestWriter<impl AsyncWrite + Unpin>,
        effect: &CaptureEffect,
    ) -> Res<()> {
        let copies: Vec<_> = entries
            .iter()
            .map(|e| e.copy_to(&self.recovery, operation))
            .collect::<Res<_>>()?;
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
            manifest.write_line(&item).await?;
        }
        Ok(())
    }
    async fn dispatch_managed_group(
        &self,
        db: &mut PgConnection,
        id: &str,
        entries: &[Captured],
    ) -> Res<()> {
        let pending: Vec<_> = entries
            .iter()
            .filter(|e| e.dispatch_at.is_none())
            .map(|e| e.object_id)
            .collect();
        if pending.is_empty() {
            return Ok(());
        }
        let mut tx = db.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        let changed = sqlx::query(include_str!("dispatch_group.sql"))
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
pub(super) async fn backup_keyset_page<T>(
    db: &mut PgConnection,
    first_sql: &'static str,
    next_sql: &'static str,
    id: &str,
    after: Option<Uuid>,
) -> Res<Vec<T>>
where
    T: for<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow> + Send + Unpin,
{
    let mut query = sqlx::query_as(if after.is_some() { next_sql } else { first_sql }).bind(id);
    if let Some(after) = after {
        query = query.bind(after);
    }
    Ok(query.bind(PAGE).fetch_all(db).await?)
}
async fn remember_group(
    db: &mut PgConnection,
    id: &str,
    entries: &[Captured],
    copies: &[ManagedCopy],
) -> Res<()> {
    let (ids, keys): (Vec<_>, Vec<_>) = entries
        .iter()
        .zip(copies)
        .filter(|(e, _)| !e.copied)
        .map(|(e, (_, target))| (e.object_id, target.locator.key()))
        .unzip();
    if ids.is_empty() {
        return Ok(());
    }
    let changed = sqlx::query(include_str!("remember_group.sql"))
        .bind(id)
        .bind(&ids)
        .bind(&keys)
        .execute(db)
        .await?
        .rows_affected();
    (changed == ids.len() as u64)
        .then_some(())
        .ok_or(Error::Changed)
}
