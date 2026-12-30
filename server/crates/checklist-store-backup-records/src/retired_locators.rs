use checklist_store_core::Error;
use sqlx::PgConnection;
use uuid::Uuid;

const MAX_RETIRED_LOCATOR_BATCH: u16 = 1000;

/// Delete up to `limit` orphaned `backup_capture_locators` rows belonging to
/// already-retired backup generations. Runs in bounded PK-ordered batches with
/// `SKIP LOCKED` so production maintenance drains historical backlogs safely.
pub async fn prune_retired_capture_locators(
    db: &mut PgConnection,
    limit: u16,
) -> Result<u64, Error> {
    if !(1..=MAX_RETIRED_LOCATOR_BATCH).contains(&limit) {
        return Err(Error::InvalidInput);
    }
    let retired_ids: Vec<String> = sqlx::query_scalar(
        "SELECT g.id::text
         FROM checklist.backup_generations g
         JOIN LATERAL (
             SELECT 1
             FROM checklist.backup_capture_locators l
             WHERE l.backup_id = g.id
               AND l.object_id >= $1
               AND l.object_id <= $2
             LIMIT $3
         ) has_locators ON true
         WHERE g.state = 'retired'
         ORDER BY g.created_at, g.id",
    )
    .bind(Uuid::nil())
    .bind(Uuid::max())
    .bind(1_i64)
    .fetch_all(&mut *db)
    .await?;
    let mut remaining = u64::from(limit);
    let mut total_deleted = 0_u64;
    for backup_id in retired_ids {
        if remaining == 0 {
            break;
        }
        let deleted = delete_locator_batch(&mut *db, &backup_id, remaining).await?;
        total_deleted += deleted;
        remaining = remaining.saturating_sub(deleted);
    }
    Ok(total_deleted)
}

async fn delete_locator_batch(
    db: &mut PgConnection,
    backup_id: &str,
    limit: u64,
) -> Result<u64, Error> {
    let limit = i64::try_from(limit).map_err(|_| Error::InvalidInput)?;
    let result = sqlx::query(
        "WITH doomed AS (
             SELECT backup_id, object_id
             FROM checklist.backup_capture_locators
             WHERE backup_id = $1::checklist.entity_id
               AND object_id >= $2
               AND object_id <= $3
             ORDER BY object_id
             LIMIT $4
             FOR UPDATE SKIP LOCKED
         )
         DELETE FROM checklist.backup_capture_locators l
         USING doomed d
         WHERE l.backup_id = d.backup_id AND l.object_id = d.object_id",
    )
    .bind(backup_id)
    .bind(Uuid::nil())
    .bind(Uuid::max())
    .bind(limit)
    .execute(db)
    .await?;
    Ok(result.rows_affected())
}
