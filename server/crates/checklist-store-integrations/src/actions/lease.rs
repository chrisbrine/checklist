//! Lease acquisition, expiry exhaustion, due-time lookup, and renewal for `checklist.integration_actions`.
use super::row::{action_columns, active_action_candidate};
use crate::{
    codec::require_non_empty, error::IntegrationStoreError, types::IntegrationActionRecord,
};
use sqlx::PgConnection;
use time::OffsetDateTime;
/// Earliest timestamp when a pending or leased write-back action on an active link/connection is due.
pub async fn next_due_action_at(
    db: &mut PgConnection,
) -> Result<Option<OffsetDateTime>, IntegrationStoreError> {
    Ok(sqlx::query_scalar(
        "SELECT LEAST(
            (SELECT a.due_at FROM checklist.integration_actions a
             JOIN checklist.integration_links l ON l.id = a.link_id
             JOIN checklist.integration_connections c ON c.id = a.connection_id
             WHERE a.state = 'pending' AND a.attempts < a.max_attempts
               AND l.state = 'active' AND l.removed_at IS NULL AND c.state = 'active'
             ORDER BY a.due_at, a.id LIMIT 1),
            (SELECT MIN(a.lease_expires_at) FROM checklist.integration_actions a
             JOIN checklist.integration_links l ON l.id = a.link_id
             JOIN checklist.integration_connections c ON c.id = a.connection_id
             WHERE a.state = 'leased'
               AND l.state = 'active' AND l.removed_at IS NULL AND c.state = 'active'))",
    )
    .fetch_one(db)
    .await?)
}
pub async fn lease_due_actions(
    db: &mut PgConnection,
    lease_owner: &str,
    lease_seconds: i64,
    limit: i64,
) -> Result<Vec<IntegrationActionRecord>, IntegrationStoreError> {
    require_non_empty(lease_owner, "lease_owner", 256)?;
    let lease_secs = lease_seconds.clamp(1, 3600) as f64;
    let limit = limit.clamp(1, 100);
    fail_exhausted_expired_actions(db, limit).await?;
    Ok(sqlx::query_as::<_, IntegrationActionRecord>(concat!(
        "WITH due AS (",
        active_action_candidate!("a.state = 'pending' AND a.due_at <= clock_timestamp()"),
        "), expired AS (",
        active_action_candidate!("a.state = 'leased' AND a.lease_expires_at <= clock_timestamp()"),
        "), picked AS (SELECT id FROM due UNION ALL SELECT id FROM expired LIMIT $3)
         UPDATE checklist.integration_actions AS a
         SET state = 'leased', attempts = a.attempts + 1, lease_owner = $1,
             lease_expires_at = clock_timestamp() + make_interval(secs => $2),
             updated_at = clock_timestamp()
         FROM picked WHERE a.id = picked.id RETURNING ",
        action_columns!()
    ))
    .bind(lease_owner)
    .bind(lease_secs)
    .bind(limit)
    .fetch_all(db)
    .await?)
}
async fn fail_exhausted_expired_actions(
    db: &mut PgConnection,
    limit: i64,
) -> Result<u64, IntegrationStoreError> {
    let res = sqlx::query(
        "UPDATE checklist.integration_actions AS a
         SET state = 'failed', lease_owner = NULL, lease_expires_at = NULL,
             last_error_code = COALESCE(a.last_error_code, 'provider_unreachable'),
             receipt_json = COALESCE(a.receipt_json, jsonb_build_object(
                 'state', 'failed', 'text', 'External update failed: lease expired after maximum attempts.',
                 'at', to_char(clock_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                 'reason_code', COALESCE(a.last_error_code, 'provider_unreachable'))),
             completed_at = clock_timestamp(), updated_at = clock_timestamp()
         WHERE a.id IN (
             SELECT id FROM checklist.integration_actions
             WHERE state = 'leased' AND lease_expires_at <= clock_timestamp() AND attempts >= max_attempts
             ORDER BY due_at, id LIMIT $1 FOR UPDATE SKIP LOCKED
         )",
    )
    .bind(limit)
    .execute(db)
    .await?;
    Ok(res.rows_affected())
}
pub async fn renew_action_leases(
    db: &mut PgConnection,
    action_ids: &[String],
    lease_owner: &str,
    lease_seconds: i64,
) -> Result<Vec<String>, IntegrationStoreError> {
    require_non_empty(lease_owner, "lease_owner", 256)?;
    if action_ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_scalar(
        "UPDATE checklist.integration_actions AS a
         SET lease_expires_at = clock_timestamp() + make_interval(secs => $3), updated_at = clock_timestamp()
         FROM checklist.integration_links l, checklist.integration_connections c
         WHERE a.id = ANY($1) AND a.state = 'leased' AND a.lease_owner = $2
           AND a.lease_expires_at > clock_timestamp()
           AND l.id = a.link_id AND l.state = 'active' AND l.removed_at IS NULL
           AND c.id = a.connection_id AND c.state = 'active'
         RETURNING a.id::text",
    )
    .bind(action_ids)
    .bind(lease_owner)
    .bind(lease_seconds.clamp(1, 3600) as f64)
    .fetch_all(db)
    .await?)
}
