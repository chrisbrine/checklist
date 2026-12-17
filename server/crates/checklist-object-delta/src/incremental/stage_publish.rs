use super::verify_primary;
use crate::Res;
use checklist_object_operations::StorageError as Error;
use sqlx::{Connection, PgConnection};
use uuid::Uuid;

const STAGE_PUBLISH_BATCH: i64 = 4_096;

/// Pre-allocate a monotonic `cleanup_proof_order` in `backup_generations.details`
/// and stamp `backup_sealed_objects.first_proof_order` in bounded short
/// transactions so `publish_verified_backup` stays well under the 5 s
/// transaction budget even for the one-time 240k+ object seed.
pub async fn stage_publish_proof_order(
    db: &mut PgConnection,
    incarnation: Uuid,
    backup_id: &str,
) -> Res<i64> {
    let order = allocate_staged_proof_order(db, incarnation, backup_id).await?;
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
    Ok(order)
}

/// Undo any pre-stamped `first_proof_order` rows in bounded short transactions
/// before an aborted capturing generation transitions to `incomplete`.
pub async fn clear_staged_proof_order(
    db: &mut PgConnection,
    incarnation: Uuid,
    backup_id: &str,
) -> Res<()> {
    let staged = read_staged_proof_order(db, incarnation, backup_id).await?;
    let Some(order) = staged.filter(|&n| n > 0) else {
        return Ok(());
    };
    loop {
        let cleared = clear_staged_batch(db, incarnation, backup_id, order).await?;
        if cleared == 0 {
            break;
        }
    }
    Ok(())
}

async fn allocate_staged_proof_order(
    db: &mut PgConnection,
    incarnation: Uuid,
    backup_id: &str,
) -> Res<i64> {
    let mut tx = db.begin().await?;
    verify_primary(&mut tx, incarnation).await?;
    sqlx::query("SELECT checklist.lock_backup_records()")
        .execute(&mut *tx)
        .await?;
    let order: Option<i64> = sqlx::query_scalar(
        "UPDATE checklist.backup_generations
         SET details = details || jsonb_build_object(
             'staged_proof_order',
             CASE WHEN jsonb_typeof(details->'staged_proof_order') = 'number'
                  THEN (details->>'staged_proof_order')::bigint
                  ELSE nextval('checklist.cleanup_backup_proof_order') END
         )
         WHERE id = $1::checklist.entity_id
           AND state = 'capturing'
           AND storage_format = 'incremental_v2'
         RETURNING (details->>'staged_proof_order')::bigint",
    )
    .bind(backup_id)
    .fetch_optional(&mut *tx)
    .await?;
    let order = order.ok_or(Error::Changed)?;
    if order <= 0 {
        return Err(Error::Unproved);
    }
    tx.commit().await?;
    Ok(order)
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
    let (last_id, scanned, _updated): (Option<Uuid>, i64, i64) =
        sqlx::query_as(include_str!("stage_publish_page.sql"))
            .bind(backup_id)
            .bind(after)
            .bind(STAGE_PUBLISH_BATCH)
            .bind(order)
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;
    Ok((last_id, scanned))
}

async fn read_staged_proof_order(
    db: &mut PgConnection,
    incarnation: Uuid,
    backup_id: &str,
) -> Res<Option<i64>> {
    let mut tx = db.begin().await?;
    verify_primary(&mut tx, incarnation).await?;
    let staged: Option<i64> = sqlx::query_scalar(
        "SELECT (details->>'staged_proof_order')::bigint
         FROM checklist.backup_generations
         WHERE id = $1::checklist.entity_id
           AND state = 'capturing'
           AND jsonb_typeof(details->'staged_proof_order') = 'number'",
    )
    .bind(backup_id)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(staged)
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
