//! The next closed ticket whose objects an automatic clear may remove (CL-772).

use sqlx::PgConnection;
use sqlx::types::time::OffsetDateTime;

/// The caller holds a verified-primary write and enqueues the frozen job in
/// the same transaction. A keyset advances even when the candidate changes.
/// Reasons are set-based; `cleanup::automatic` freezes them again and the
/// worker rechecks each item with `clear_object_reason_v2` before removal.
pub(super) async fn automatic_candidate(
    db: &mut PgConnection,
    after: Option<(&str, &str)>,
) -> Result<Option<(String, String, OffsetDateTime)>, sqlx::Error> {
    sqlx::query("SELECT checklist.lock_object_retention()")
        .execute(&mut *db)
        .await?;
    let (project, ticket) = after.unzip();
    sqlx::query_as(include_str!("clear_candidate.sql"))
        .bind(project)
        .bind(ticket)
        .fetch_optional(db)
        .await
}
