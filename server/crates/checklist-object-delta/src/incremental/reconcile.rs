use super::{
    seal::{SEAL_BATCH, SealContext, SealSummary, SealedCopy, seal_copies},
    verify_primary,
};
use crate::{Res, unproved};
use checklist_object_operations::{
    backend::Locator,
    backups::{FileProof, StoredObject},
};
use sqlx::{Connection, PgConnection, types::Json};
use std::collections::HashSet;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
pub(super) struct ManifestLiveRow {
    pub object_id: Uuid,
    pub source_locator: Json<Locator>,
    pub locator: String,
    pub size: i64,
    pub sha256: Vec<u8>,
}

/// Keyset-paged read of all live objects belonging to `backup_id` in sorted
/// `object_id` order (each page runs as a short query).
pub(super) async fn manifest_live_page(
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

#[derive(sqlx::FromRow)]
struct DeltaAddedRow {
    object_id: Uuid,
    source_locator: Json<Locator>,
    locator: String,
    size: i64,
    sha256: Vec<u8>,
    has_backup_object: bool,
}

pub(super) async fn reconcile_delta_added(
    db: &mut PgConnection,
    ctx: &SealContext<'_>,
    just_sealed: &HashSet<Uuid>,
    summary: &mut SealSummary,
) -> Res<()> {
    let mut after: Option<Uuid> = None;
    loop {
        let page: Vec<DeltaAddedRow> = sqlx::query_as(include_str!("delta_added_page.sql"))
            .bind(ctx.id)
            .bind(after)
            .bind(SEAL_BATCH)
            .fetch_all(&mut *db)
            .await?;
        if page.is_empty() {
            break;
        }
        after = page.last().map(|r| r.object_id);
        reconcile_delta_page(db, ctx, just_sealed, &page, summary).await?;
    }
    Ok(())
}

async fn reconcile_delta_page(
    db: &mut PgConnection,
    ctx: &SealContext<'_>,
    just_sealed: &HashSet<Uuid>,
    page: &[DeltaAddedRow],
    summary: &mut SealSummary,
) -> Res<()> {
    let (mut missing, mut missing_bo) = (Vec::new(), Vec::new());
    for row in page {
        if !just_sealed.contains(&row.object_id) {
            reconcile_delta_row(ctx, row, &mut missing, &mut missing_bo, summary).await?;
        }
    }
    if !missing.is_empty() {
        let counts = seal_copies(ctx.managed, ctx.recovery, &missing, ctx.effect.clone()).await?;
        summary.counts.add(counts);
    }
    if !missing_bo.is_empty() {
        restore_delta_backup_objects(db, ctx.incarnation, ctx.id, &missing_bo).await?;
    }
    Ok(())
}

async fn reconcile_delta_row(
    ctx: &SealContext<'_>,
    row: &DeltaAddedRow,
    missing: &mut Vec<SealedCopy>,
    missing_bo: &mut Vec<Uuid>,
    summary: &mut SealSummary,
) -> Res<()> {
    let target_loc = ctx.recovery.locator(&row.locator)?;
    if !ctx.recovery.absent(&target_loc).await? {
        summary.counts.reused += 1;
        if !row.has_backup_object {
            missing_bo.push(row.object_id);
        }
        return Ok(());
    }
    let proof = FileProof {
        bytes: row.size.try_into().map_err(unproved)?,
        sha256: row.sha256.as_slice().try_into().map_err(unproved)?,
    };
    let src = StoredObject {
        locator: row.source_locator.0.clone(),
        proof,
    };
    let dst = StoredObject {
        locator: target_loc,
        proof,
    };
    missing.push((src, dst, None));
    missing_bo.push(row.object_id);
    Ok(())
}

async fn restore_delta_backup_objects(
    db: &mut PgConnection,
    incarnation: Uuid,
    id: &str,
    missing_bo: &[Uuid],
) -> Res<()> {
    let mut tx = db.begin().await?;
    verify_primary(&mut tx, incarnation).await?;
    sqlx::query(include_str!("restore_delta_backup_objects.sql"))
        .bind(id)
        .bind(missing_bo)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}
