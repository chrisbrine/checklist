use checklist_store_core::{Error, Lane, Primary};
use time::OffsetDateTime;
use uuid::Uuid;

const MAX_PRUNE_BATCH: u16 = 200;

/// Delete up to `limit` auth tokens that have been expired for more than
/// 7 days past both `expires_at` and `absolute_expires_at`, using
/// `auth_token_expiry_idx` and `SKIP LOCKED` for safe concurrent cleanup.
pub async fn prune_expired_auth_tokens(primary: &Primary, limit: u16) -> Result<u64, Error> {
    if !(1..=MAX_PRUNE_BATCH).contains(&limit) {
        return Err(Error::InvalidInput);
    }
    let (mut tx, _) = primary.begin(Lane::Write).await?;
    let cutoff: OffsetDateTime =
        sqlx::query_scalar("SELECT statement_timestamp() - interval '7 days'")
            .fetch_one(&mut *tx)
            .await?;
    let doomed: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id
         FROM checklist.auth_tokens
         WHERE expires_at < $1
           AND absolute_expires_at < $1
         ORDER BY expires_at
         LIMIT $2
         FOR UPDATE SKIP LOCKED",
    )
    .bind(cutoff)
    .bind(i64::from(limit))
    .fetch_all(&mut *tx)
    .await?;
    if doomed.is_empty() {
        tx.commit().await?;
        return Ok(0);
    }
    let result = sqlx::query("DELETE FROM checklist.auth_tokens WHERE id = ANY($1)")
        .bind(&doomed)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(result.rows_affected())
}
