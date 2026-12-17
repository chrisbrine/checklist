use super::{
    reconcile::reconcile_delta_added,
    types::{SealCounts, sealed_object_key},
    verify_primary,
};
use crate::{Res, unproved};
use checklist_object_operations::{
    StorageError as Error,
    backend::Locator,
    backups::{ExactStorage, FileProof, StoredObject},
};
use sqlx::{Connection, PgConnection, types::Json};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use uuid::Uuid;

pub(super) const SEAL_BATCH: i64 = ExactStorage::MANAGED_COPY_BATCH as i64;
pub(super) type SealedCopy = (StoredObject, StoredObject, Option<Locator>);

#[derive(Default)]
pub struct SealSummary {
    pub counts: SealCounts,
    pub sealed_added: u64,
}

#[derive(sqlx::FromRow)]
pub struct ManifestLiveRow {
    pub object_id: Uuid,
    pub source_locator: Json<Locator>,
    pub locator: String,
    pub size: i64,
    pub sha256: Vec<u8>,
}

#[derive(sqlx::FromRow)]
struct PendingSeal {
    object_id: Uuid,
    locator: Json<Locator>,
    size: i64,
    sha256: Vec<u8>,
    dispatch_at: Option<time::OffsetDateTime>,
}

pub(super) struct SealContext<'a> {
    pub(super) incarnation: Uuid,
    pub(super) managed: &'a ExactStorage,
    pub(super) recovery: &'a ExactStorage,
    pub(super) id: &'a str,
    pub(super) effect: &'a Arc<dyn Send + Sync>,
}

/// Seal every unsealed object pinned in `backup_capture_locators` for
/// `operation`, releasing each batch's removal barrier immediately after
/// sealing, and ensure all `added` delta rows exist on disk (for crash resume).
pub async fn seal_incremental_objects(
    db: &mut PgConnection,
    incarnation: Uuid,
    managed: &ExactStorage,
    recovery: &ExactStorage,
    operation: Uuid,
    effect: Arc<dyn Send + Sync>,
) -> Res<SealSummary> {
    let id = operation.to_string();
    let ctx = SealContext {
        incarnation,
        managed,
        recovery,
        id: &id,
        effect: &effect,
    };
    let mut summary = SealSummary::default();
    let mut just_sealed = HashSet::new();
    let mut after: Option<Uuid> = None;
    loop {
        let batch: Vec<PendingSeal> = sqlx::query_as(include_str!("seal_pending_page.sql"))
            .bind(ctx.id)
            .bind(after)
            .bind(SEAL_BATCH)
            .fetch_all(&mut *db)
            .await?;
        if batch.is_empty() {
            break;
        }
        after = batch.last().map(|r| r.object_id);
        seal_pending_batch(db, &ctx, &batch, &mut summary, &mut just_sealed).await?;
    }
    reconcile_delta_added(db, &ctx, &just_sealed, &mut summary).await?;
    Ok(summary)
}

async fn seal_pending_batch(
    db: &mut PgConnection,
    ctx: &SealContext<'_>,
    batch: &[PendingSeal],
    summary: &mut SealSummary,
    just_sealed: &mut HashSet<Uuid>,
) -> Res<()> {
    mark_dispatched(db, ctx.incarnation, ctx.id, batch).await?;
    let ids: Vec<Uuid> = batch.iter().map(|r| r.object_id).collect();
    let prior = prior_v1_map(db, &ids).await?;
    let copies = build_sealed_copies(batch, &prior, ctx.recovery)?;
    let counts = seal_copies(ctx.managed, ctx.recovery, &copies, ctx.effect.clone()).await?;
    record_sealed_batch(db, ctx.incarnation, ctx.id, batch, &copies).await?;
    summary.counts.add(counts);
    summary.sealed_added += batch.len() as u64;
    just_sealed.extend(ids);
    Ok(())
}

async fn mark_dispatched(
    db: &mut PgConnection,
    incarnation: Uuid,
    id: &str,
    batch: &[PendingSeal],
) -> Res<()> {
    let pending: Vec<Uuid> = batch
        .iter()
        .filter(|r| r.dispatch_at.is_none())
        .map(|r| r.object_id)
        .collect();
    if pending.is_empty() {
        return Ok(());
    }
    let mut tx = db.begin().await?;
    verify_primary(&mut tx, incarnation).await?;
    let changed = sqlx::query(
        "UPDATE checklist.backup_capture_locators SET dispatch_at = clock_timestamp()
         WHERE backup_id = $1::checklist.entity_id AND object_id = ANY($2)
           AND released_at IS NULL AND dispatch_at IS NULL",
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

pub(super) async fn prior_v1_map(
    db: &mut PgConnection,
    ids: &[Uuid],
) -> Res<HashMap<(Uuid, Vec<u8>), String>> {
    let rows: Vec<(Uuid, Vec<u8>, String)> = sqlx::query_as(include_str!("prior_v1_locators.sql"))
        .bind(ids)
        .fetch_all(db)
        .await?;
    Ok(rows
        .into_iter()
        .map(|(id, sha, loc)| ((id, sha), loc))
        .collect())
}

pub(super) fn make_sealed_copy(
    object_id: Uuid,
    sha256: &[u8],
    size: i64,
    source_locator: Locator,
    prior: &HashMap<(Uuid, Vec<u8>), String>,
    recovery: &ExactStorage,
) -> Res<SealedCopy> {
    let proof = FileProof {
        bytes: size.try_into().map_err(unproved)?,
        sha256: sha256.try_into().map_err(unproved)?,
    };
    let target = StoredObject {
        locator: recovery.locator(&sealed_object_key(object_id, sha256))?,
        proof,
    };
    let source = StoredObject {
        locator: source_locator,
        proof,
    };
    let clone_from = prior
        .get(&(object_id, sha256.to_vec()))
        .map(|k| recovery.locator(k))
        .transpose()?;
    Ok((source, target, clone_from))
}

fn build_sealed_copies(
    batch: &[PendingSeal],
    prior: &HashMap<(Uuid, Vec<u8>), String>,
    recovery: &ExactStorage,
) -> Res<Vec<SealedCopy>> {
    batch
        .iter()
        .map(|row| {
            make_sealed_copy(
                row.object_id,
                &row.sha256,
                row.size,
                row.locator.0.clone(),
                prior,
                recovery,
            )
        })
        .collect()
}

async fn record_sealed_batch(
    db: &mut PgConnection,
    incarnation: Uuid,
    id: &str,
    batch: &[PendingSeal],
    copies: &[SealedCopy],
) -> Res<()> {
    let ids: Vec<Uuid> = batch.iter().map(|r| r.object_id).collect();
    let keys: Vec<&str> = copies.iter().map(|(_, dst, _)| dst.locator.key()).collect();
    let mut tx = db.begin().await?;
    verify_primary(&mut tx, incarnation).await?;
    sqlx::query(include_str!("upsert_sealed_batch.sql"))
        .bind(id)
        .bind(&ids)
        .bind(&keys)
        .execute(&mut *tx)
        .await?;
    sqlx::query(include_str!("record_delta_added.sql"))
        .bind(id)
        .bind(&ids)
        .bind(&keys)
        .execute(&mut *tx)
        .await?;
    sqlx::query(include_str!("record_backup_objects_delta.sql"))
        .bind(id)
        .bind(&ids)
        .bind(&keys)
        .execute(&mut *tx)
        .await?;
    sqlx::query(include_str!("release_batch_locators.sql"))
        .bind(id)
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub(super) async fn seal_copies(
    managed: &ExactStorage,
    recovery: &ExactStorage,
    copies: &[SealedCopy],
    effect: Arc<dyn Send + Sync>,
) -> Res<SealCounts> {
    let mut counts = SealCounts::default();
    let mut to_encrypt = Vec::new();
    for (src, dst, prior) in copies {
        if !try_reuse_or_clone(recovery, dst, prior.as_ref(), &mut counts).await? {
            to_encrypt.push((src.clone(), dst.clone()));
        }
    }
    if !to_encrypt.is_empty() {
        managed
            .copy_managed_backup_batch(recovery, &to_encrypt, effect)
            .await?;
        counts.garage_reads += to_encrypt.len() as u64;
        counts.encrypted += to_encrypt.len() as u64;
    }
    Ok(counts)
}

async fn try_reuse_or_clone(
    recovery: &ExactStorage,
    dst: &StoredObject,
    prior: Option<&Locator>,
    counts: &mut SealCounts,
) -> Res<bool> {
    if !recovery.absent(&dst.locator).await? {
        recovery.verify(dst).await?;
        counts.reused += 1;
        return Ok(true);
    }
    let Some(prior_loc) = prior else {
        return Ok(false);
    };
    let Some(reflinked) = recovery
        .clone_backup_file(prior_loc, &dst.locator, dst.proof)
        .await?
    else {
        return Ok(false);
    };
    if reflinked {
        counts.reflinked += 1;
    } else {
        counts.copied += 1;
    }
    Ok(true)
}

/// Keyset-paged read of all live objects belonging to `backup_id` in sorted
/// `object_id` order (each page runs as a short query).
pub async fn manifest_live_page(
    db: &mut PgConnection,
    backup_id: &str,
    parent_proof_order: Option<i64>,
    after: Option<Uuid>,
    limit: i64,
) -> Res<Vec<ManifestLiveRow>> {
    Ok(sqlx::query_as(include_str!("manifest_live_page.sql"))
        .bind(backup_id)
        .bind(parent_proof_order)
        .bind(after)
        .bind(limit)
        .fetch_all(db)
        .await?)
}
