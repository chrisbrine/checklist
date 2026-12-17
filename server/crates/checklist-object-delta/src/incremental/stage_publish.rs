use super::verify_primary;
use crate::Res;
use checklist_object_operations::StorageError as Error;
use sqlx::{Connection, PgConnection};
use uuid::Uuid;

const STAGE_PUBLISH_BATCH: i64 = 4_096;

/// Pre-allocate a monotonic `cleanup_proof_order` strictly above every committed
/// generation and stamp `backup_sealed_objects.first_proof_order` in bounded
/// short transactions so `publish_verified_backup` stays well under 5 s even
/// for the one-time 240k+ object seed. State lives exclusively in the
/// `recovery`-owned `backup_sealed_objects` table (never `backup_generations.details`).
pub async fn stage_publish_proof_order(
    db: &mut PgConnection,
    incarnation: Uuid,
    backup_id: &str,
) -> Res<Option<i64>> {
    let Some(order) = resolve_or_allocate_order(db, incarnation, backup_id).await? else {
        return Ok(None);
    };
    let mut after: Option<Uuid> = None;
    loop {
        let (last_id, scanned) =
            stamp_publish_batch(db, incarnation, backup_id, after, order).await?;
        if scanned < STAGE_PUBLISH_BATCH {
            break;
        }
        let Some(next) = last_id else { break };
        after = Some(next);
    }
    Ok(Some(order))
}

/// Undo any uncommitted pre-stamped `first_proof_order` rows (`> max committed`)
/// in bounded short transactions before an aborted capturing generation moves
/// to `incomplete`.
pub async fn clear_staged_proof_order(
    db: &mut PgConnection,
    incarnation: Uuid,
    backup_id: &str,
) -> Res<()> {
    while let Some(order) = read_uncommitted_order(db, incarnation).await? {
        if clear_order_batches(db, incarnation, backup_id, order).await? == 0 {
            return Err(Error::Changed);
        }
    }
    Ok(())
}

async fn clear_order_batches(
    db: &mut PgConnection,
    incarnation: Uuid,
    backup_id: &str,
    order: i64,
) -> Res<i64> {
    let mut total = 0;
    loop {
        let cleared = clear_staged_batch(db, incarnation, backup_id, order).await?;
        total += cleared;
        if cleared == 0 {
            return Ok(total);
        }
    }
}

async fn resolve_or_allocate_order(
    db: &mut PgConnection,
    incarnation: Uuid,
    backup_id: &str,
) -> Res<Option<i64>> {
    let mut tx = db.begin().await?;
    verify_primary(&mut tx, incarnation).await?;
    sqlx::query("SELECT checklist.lock_backup_records()")
        .execute(&mut *tx)
        .await?;
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM checklist.backup_generations
             WHERE id = $1::checklist.entity_id
               AND state = 'capturing'
               AND storage_format = 'incremental_v2'
         )",
    )
    .bind(backup_id)
    .fetch_one(&mut *tx)
    .await?;
    if !active {
        return Err(Error::Changed);
    }
    let has_added: bool = sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM checklist.backup_generation_deltas d
             WHERE d.backup_id = $1::checklist.entity_id
               AND d.change = 'added'
             LIMIT 1
         )",
    )
    .bind(backup_id)
    .fetch_one(&mut *tx)
    .await?;
    if !has_added {
        tx.commit().await?;
        return Ok(None);
    }
    let order = existing_or_next_order(&mut tx).await?;
    tx.commit().await?;
    Ok(Some(order))
}

async fn existing_or_next_order(tx: &mut PgConnection) -> Res<i64> {
    let (min_ord, max_ord): (Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT
             (SELECT s.first_proof_order FROM checklist.backup_sealed_objects s
              WHERE s.first_proof_order > COALESCE(
                  (SELECT max(g.cleanup_proof_order) FROM checklist.backup_generations g), 0)
              ORDER BY s.first_proof_order ASC LIMIT 1),
             (SELECT s.first_proof_order FROM checklist.backup_sealed_objects s
              WHERE s.first_proof_order > COALESCE(
                  (SELECT max(g.cleanup_proof_order) FROM checklist.backup_generations g), 0)
              ORDER BY s.first_proof_order DESC LIMIT 1)",
    )
    .fetch_one(&mut *tx)
    .await?;
    match (min_ord, max_ord) {
        (Some(lo), Some(hi)) if lo == hi && lo > 0 => Ok(lo),
        (None, None) => {
            let next: i64 =
                sqlx::query_scalar("SELECT nextval('checklist.cleanup_backup_proof_order')")
                    .fetch_one(&mut *tx)
                    .await?;
            (next > 0).then_some(next).ok_or(Error::Unproved)
        }
        _ => Err(Error::Unproved),
    }
}

async fn stamp_publish_batch(
    db: &mut PgConnection,
    incarnation: Uuid,
    backup_id: &str,
    after: Option<Uuid>,
    order: i64,
) -> Res<(Option<Uuid>, i64)> {
    let mut tx = db.begin().await?;
    verify_primary(&mut tx, incarnation).await?;
    let (last_id, scanned, _updated): (Option<Uuid>, i64, i64) = match after {
        None => sqlx::query_as(include_str!("stage_publish_first.sql"))
            .bind(backup_id)
            .bind(STAGE_PUBLISH_BATCH)
            .bind(order)
            .fetch_one(&mut *tx)
            .await?,
        Some(cursor) => sqlx::query_as(include_str!("stage_publish_next.sql"))
            .bind(backup_id)
            .bind(cursor)
            .bind(STAGE_PUBLISH_BATCH)
            .bind(order)
            .fetch_one(&mut *tx)
            .await?,
    };
    tx.commit().await?;
    Ok((last_id, scanned))
}

async fn read_uncommitted_order(db: &mut PgConnection, incarnation: Uuid) -> Res<Option<i64>> {
    let mut tx = db.begin().await?;
    verify_primary(&mut tx, incarnation).await?;
    let order: Option<i64> = sqlx::query_scalar(
        "SELECT s.first_proof_order
         FROM checklist.backup_sealed_objects s
         WHERE s.first_proof_order > COALESCE(
             (SELECT max(g.cleanup_proof_order) FROM checklist.backup_generations g), 0)
         ORDER BY s.first_proof_order ASC
         LIMIT 1",
    )
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(order.filter(|&n| n > 0))
}

async fn clear_staged_batch(
    db: &mut PgConnection,
    incarnation: Uuid,
    backup_id: &str,
    order: i64,
) -> Res<i64> {
    let mut tx = db.begin().await?;
    verify_primary(&mut tx, incarnation).await?;
    let cleared: i64 = sqlx::query_scalar(include_str!("clear_staged_proof_order.sql"))
        .bind(order)
        .bind(STAGE_PUBLISH_BATCH)
        .bind(backup_id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(cleared)
}
