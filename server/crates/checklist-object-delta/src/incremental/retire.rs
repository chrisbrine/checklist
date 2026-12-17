use super::verify_primary;
use crate::Res;
use sqlx::{Connection, PgConnection};
use uuid::Uuid;

/// Atomically stamp `retiring_by_backup_id = generation` on every sealed object
/// in `backup_sealed_objects` covered ONLY by `generation` (unless already
/// claimed on a previous attempt before a crash), and return the sorted
/// content-addressed locators to delete.
pub async fn claim_unreferenced_sealed_objects(
    db: &mut PgConnection,
    generation: &str,
    incarnation: Uuid,
    already_claimed: bool,
) -> Res<Vec<String>> {
    let mut tx = db.begin().await?;
    verify_primary(&mut tx, incarnation).await?;
    sqlx::query("SELECT checklist.lock_object_retention()")
        .execute(&mut *tx)
        .await?;
    if !already_claimed {
        sqlx::query(include_str!("claim_unreferenced_sealed.sql"))
            .bind(generation)
            .execute(&mut *tx)
            .await?;
    }
    let locators: Vec<String> = sqlx::query_scalar(
        "SELECT locator FROM checklist.backup_sealed_objects
         WHERE retiring_by_backup_id = $1::checklist.entity_id
         ORDER BY object_id, sha256",
    )
    .bind(generation)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(locators)
}
