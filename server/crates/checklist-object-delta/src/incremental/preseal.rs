use super::{
    seal::{SEAL_BATCH, SealedCopy, make_sealed_copy, prior_v1_map, seal_copies},
    types::SealCounts,
    verify_primary,
};
use crate::{Res, unproved};
use checklist_object_operations::{backend::Locator, backups::ExactStorage};
use sqlx::{PgPool, Postgres, Transaction};
use std::{collections::HashMap, sync::Arc};
use uuid::Uuid;

/// Volatile, independent positions under the capture mutex. Both scans
/// restart from the beginning after a crash or the end of the index.
#[derive(Default)]
pub struct PresealCursor {
    candidate: Uuid,
    orphan: (Uuid, Vec<u8>),
}

#[derive(sqlx::FromRow)]
struct PresealCandidate {
    id: Uuid,
    bucket: String,
    key: String,
    size: i64,
    sha256: Vec<u8>,
    resume: bool,
}

#[derive(sqlx::FromRow)]
struct OrphanSealed {
    object_id: Uuid,
    sha256: Vec<u8>,
    locator: String,
    resume: bool,
}

impl PresealCursor {
    /// Continuously pre-seal up to `limit` newly available managed objects into
    /// `system/objects/<id>/<sha256>` outside any capture barrier, and retire dead
    /// unadopted pre-sealed orphans so no stale sealed files accumulate.
    pub async fn preseal_batch(
        &mut self,
        pool: &PgPool,
        incarnation: Uuid,
        managed: &ExactStorage,
        recovery: &ExactStorage,
        limit: i64,
    ) -> Res<SealCounts> {
        let clamped = limit.clamp(1, SEAL_BATCH);
        self.sweep_orphans(pool, incarnation, recovery, clamped)
            .await?;
        let mut tx = pool.begin().await?;
        verify_primary(&mut tx, incarnation).await?;
        // Whichever limit comes first (IDs inspected or copies requested),
        // SQL returns one extra row as the inclusive start of the next page.
        let mut rows: Vec<PresealCandidate> =
            sqlx::query_as(include_str!("preseal_candidates.sql"))
                .bind(managed.bucket())
                .bind(self.candidate)
                .bind(clamped + 1)
                .fetch_all(&mut *tx)
                .await?;
        let resume = rows.pop_if(|row| row.resume);
        let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
        let prior = if ids.is_empty() {
            HashMap::new()
        } else {
            prior_v1_map(&mut tx, &ids).await?
        };
        tx.commit().await?;
        // A bad source must not stall the rest of the inventory. Revisit it
        // on wraparound. Real captures always check their own complete snapshot.
        self.candidate = resume.map(|row| row.id).unwrap_or_default();
        if rows.is_empty() {
            return Ok(SealCounts::default());
        }
        let copies = build_preseal_copies(&rows, &prior, recovery)?;
        let counts = seal_copies(managed, recovery, &copies, Arc::new(())).await?;
        record_presealed(pool, incarnation, &rows, &copies).await?;
        Ok(counts)
    }

    pub async fn sweep_orphans(
        &mut self,
        pool: &PgPool,
        incarnation: Uuid,
        recovery: &ExactStorage,
        limit: i64,
    ) -> Res<()> {
        let mut tx = begin_retention_tx(pool, incarnation).await?;
        let mut orphans: Vec<OrphanSealed> = sqlx::query_as(include_str!("preseal_orphans.sql"))
            .bind(self.orphan.0)
            .bind(&self.orphan.1)
            .bind(limit.clamp(1, SEAL_BATCH) + 1)
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        self.orphan = orphans
            .pop_if(|row| row.resume)
            .map(|row| (row.object_id, row.sha256))
            .unwrap_or_default();
        if orphans.is_empty() {
            return Ok(());
        }
        let locators: Vec<Locator> = orphans
            .iter()
            .map(|row| recovery.locator(&row.locator))
            .collect::<Res<_>>()?;
        recovery.remove_backup_batch(&locators).await?;
        delete_orphan_rows(pool, incarnation, &orphans).await
    }
}

async fn begin_retention_tx(pool: &PgPool, incarnation: Uuid) -> Res<Transaction<'_, Postgres>> {
    let mut tx = pool.begin().await?;
    verify_primary(&mut tx, incarnation).await?;
    sqlx::query("SELECT checklist.lock_object_retention()")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

async fn delete_orphan_rows(pool: &PgPool, incarnation: Uuid, orphans: &[OrphanSealed]) -> Res<()> {
    let ids: Vec<Uuid> = orphans.iter().map(|row| row.object_id).collect();
    let shas: Vec<&[u8]> = orphans.iter().map(|row| row.sha256.as_slice()).collect();
    let mut tx = begin_retention_tx(pool, incarnation).await?;
    sqlx::query(
        "DELETE FROM checklist.backup_sealed_objects s
         USING unnest($1::uuid[], $2::bytea[]) AS dead(object_id, sha256)
         WHERE s.object_id = dead.object_id
           AND s.sha256 = dead.sha256
           AND s.first_backup_id IS NULL
           AND s.first_proof_order IS NULL
           AND s.retiring_by_backup_id IS NULL",
    )
    .bind(&ids)
    .bind(&shas)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

fn build_preseal_copies(
    rows: &[PresealCandidate],
    prior: &HashMap<(Uuid, Vec<u8>), String>,
    recovery: &ExactStorage,
) -> Res<Vec<SealedCopy>> {
    rows.iter()
        .map(|row| {
            let src = Locator::new(&row.bucket, &row.key)?;
            make_sealed_copy(row.id, &row.sha256, row.size, src, prior, recovery)
        })
        .collect()
}

async fn record_presealed(
    pool: &PgPool,
    incarnation: Uuid,
    rows: &[PresealCandidate],
    copies: &[SealedCopy],
) -> Res<()> {
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let shas: Vec<&[u8]> = rows.iter().map(|r| r.sha256.as_slice()).collect();
    let sizes: Vec<i64> = rows.iter().map(|r| r.size).collect();
    let keys: Vec<&str> = copies.iter().map(|(_, dst, _)| dst.locator.key()).collect();
    let sources: Vec<serde_json::Value> = copies
        .iter()
        .map(|(src, _, _)| serde_json::to_value(&src.locator).map_err(unproved))
        .collect::<Res<_>>()?;
    let mut tx = begin_retention_tx(pool, incarnation).await?;
    sqlx::query(include_str!("insert_presealed.sql"))
        .bind(&ids)
        .bind(&shas)
        .bind(&sizes)
        .bind(&keys)
        .bind(&sources)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}
