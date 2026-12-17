use super::{
    seal::{SEAL_BATCH, SealedCopy, make_sealed_copy, prior_v1_map, seal_copies},
    types::SealCounts,
    verify_primary,
};
use crate::{Res, unproved};
use checklist_object_operations::{backend::Locator, backups::ExactStorage};
use sqlx::PgPool;
use std::{collections::HashMap, sync::Arc};
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct PresealCandidate {
    id: Uuid,
    bucket: String,
    key: String,
    size: i64,
    sha256: Vec<u8>,
}

/// Continuously pre-seal up to `limit` newly available managed objects into
/// `system/objects/<id>/<sha256>` outside any capture barrier.
pub async fn preseal_unsealed_objects(
    pool: &PgPool,
    incarnation: Uuid,
    managed: &ExactStorage,
    recovery: &ExactStorage,
    limit: i64,
) -> Res<SealCounts> {
    let mut tx = pool.begin().await?;
    verify_primary(&mut tx, incarnation).await?;
    let rows: Vec<PresealCandidate> = sqlx::query_as(include_str!("preseal_candidates.sql"))
        .bind(managed.bucket())
        .bind(limit.clamp(1, SEAL_BATCH))
        .fetch_all(&mut *tx)
        .await?;
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let prior = if ids.is_empty() {
        HashMap::new()
    } else {
        prior_v1_map(&mut tx, &ids).await?
    };
    tx.commit().await?;
    if rows.is_empty() {
        return Ok(SealCounts::default());
    }
    let copies = build_preseal_copies(&rows, &prior, recovery)?;
    let counts = seal_copies(managed, recovery, &copies, Arc::new(())).await?;
    record_presealed(pool, incarnation, &rows, &copies).await?;
    Ok(counts)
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
    let mut tx = pool.begin().await?;
    verify_primary(&mut tx, incarnation).await?;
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
