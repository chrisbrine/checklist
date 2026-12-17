use super::verify_primary;
use crate::{Res, unproved};
use checklist_object_operations::{StorageError as Error, backend::Locator};
use sqlx::{Connection, PgConnection, PgPool};
use uuid::Uuid;

/// Atomically stamp `retiring_by_backup_id = generation` on every sealed object
/// in `backup_sealed_objects` covered ONLY by `generation` and persist
/// `claimed: true` + `object_count` on the retirement receipt in the same
/// transaction so a crash before batch 0 completion resumes deterministically.
pub async fn claim_unreferenced_sealed_objects(
    db: &mut PgConnection,
    generation: &str,
    receipt: &str,
    incarnation: Uuid,
) -> Res<Vec<String>> {
    let mut tx = db.begin().await?;
    let (claimed, expected) = begin_retirement_claim(&mut tx, generation, receipt, incarnation).await?;
    if !claimed {
        claim_once(&mut tx, generation).await?;
    }
    let locators = fetch_claimed_locators(&mut tx, generation).await?;
    let total = i64::try_from(locators.len()).map_err(unproved)?;
    if !claimed {
        persist_claimed(&mut tx, receipt, total).await?;
    } else if expected != Some(total) {
        return Err(Error::Unproved);
    }
    tx.commit().await?;
    Ok(locators)
}

async fn begin_retirement_claim(
    tx: &mut PgConnection,
    generation: &str,
    receipt: &str,
    incarnation: Uuid,
) -> Res<(bool, Option<i64>)> {
    verify_primary(tx, incarnation).await?;
    sqlx::query("SELECT checklist.lock_object_retention()")
        .execute(&mut *tx)
        .await?;
    sqlx::query_as(
        "SELECT (r.details ? 'claimed')::bool, (r.details->>'object_count')::bigint
         FROM checklist.internal_receipts r
         JOIN checklist.backup_generations g ON g.id = r.subject_id
         WHERE r.id = $1 AND r.subject_id = $2::checklist.entity_id
           AND r.family = 'backup_trash' AND g.state = 'retiring'
         FOR UPDATE OF g, r",
    )
    .bind(receipt)
    .bind(generation)
    .fetch_optional(tx)
    .await?
    .ok_or(Error::Unproved)
}

async fn claim_once(tx: &mut PgConnection, generation: &str) -> Res<()> {
    let draining: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.backup_capture_barriers WHERE state = 'draining')",
    )
    .fetch_one(&mut *tx)
    .await?;
    if draining {
        return Err(Error::Busy);
    }
    sqlx::query(include_str!("claim_unreferenced_sealed.sql"))
        .bind(generation)
        .execute(tx)
        .await?;
    Ok(())
}

async fn fetch_claimed_locators(tx: &mut PgConnection, generation: &str) -> Res<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT locator FROM checklist.backup_sealed_objects
         WHERE retiring_by_backup_id = $1::checklist.entity_id
         ORDER BY object_id, sha256",
    )
    .bind(generation)
    .fetch_all(tx)
    .await?)
}

async fn persist_claimed(tx: &mut PgConnection, receipt: &str, total: i64) -> Res<()> {
    sqlx::query(
        "UPDATE checklist.internal_receipts
         SET revision = revision + 1,
             details = details || jsonb_build_object('claimed', true, 'object_count', $2::bigint)
         WHERE id = $1",
    )
    .bind(receipt)
    .bind(total)
    .execute(tx)
    .await?;
    Ok(())
}

/// Re-check under the retention lock right before unlinking a sealed-object
/// retirement batch that every locator is still owned exclusively by
/// `generation`'s retirement claim with zero live retained/capturing references.
pub async fn verify_retire_batch_unreferenced(
    tx: &mut PgConnection,
    generation: &str,
    locators: &[Locator],
) -> Res<()> {
    let keys: Vec<&str> = locators
        .iter()
        .map(Locator::key)
        .filter(|k| k.starts_with("system/objects/"))
        .collect();
    if keys.is_empty() {
        return Ok(());
    }
    let verified: i64 = sqlx::query_scalar(include_str!("verify_retire_batch.sql"))
        .bind(generation)
        .bind(&keys)
        .fetch_one(tx)
        .await?;
    let expected = i64::try_from(keys.len()).map_err(unproved)?;
    (verified == expected).then_some(()).ok_or(Error::Unproved)
}

/// Return true if another capture barrier or incremental retirement blocks
/// admitting a new `backup_create` capture for `id`.
pub async fn has_conflicting_activity(tx: &mut PgConnection, id: &str) -> Res<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.backup_capture_barriers
                       WHERE backup_id<>$1 AND state IN ('draining','capturing'))
             OR EXISTS(SELECT FROM checklist.backup_sealed_objects
                       WHERE retiring_by_backup_id IS NOT NULL)
             OR EXISTS(SELECT FROM checklist.backup_generations
                       WHERE state='retiring' AND storage_format='incremental_v2')",
    )
    .bind(id)
    .fetch_one(tx)
    .await?)
}

/// Return true if any `incremental_v2` generation is currently retiring or any
/// sealed object row still carries a `retiring_by_backup_id` claim.
pub async fn has_retiring_incremental(pool: &PgPool) -> Res<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT FROM checklist.backup_sealed_objects WHERE retiring_by_backup_id IS NOT NULL
         ) OR EXISTS(
             SELECT FROM checklist.backup_generations
             WHERE state = 'retiring' AND storage_format = 'incremental_v2'
         )",
    )
    .fetch_one(pool)
    .await?)
}
