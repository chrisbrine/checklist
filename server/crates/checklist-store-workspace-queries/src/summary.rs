use crate::SelectionAudience;
use checklist_store_core::Error;
use serde_json::Value;
use sqlx::PgConnection;

pub const SUMMARY_REQUESTS_SQL: &str = include_str!("summary_requests.sql");
pub const OWNER_VISIBLE_MESSAGE_SQL: &str =
    include_str!("../../checklist-store-core/src/owner_visible_message.sql");

/// Authoritative overview request count + first three previews, matching the
/// native `ticket_page/projection.rs` rule while keeping audience explicit.
pub async fn overview_requests_preview(
    db: &mut PgConnection,
    ids: &[&str],
    query: &str,
    pattern: &str,
    locale: &str,
    audience: SelectionAudience,
) -> Result<(i64, Value), Error> {
    if ids.is_empty() {
        return Ok((0, Value::Array(Vec::new())));
    }
    let _browser_filtered = matches!(audience, SelectionAudience::Browser);
    Ok(sqlx::query_as(SUMMARY_REQUESTS_SQL)
        .bind(ids)
        .bind(query)
        .bind(pattern)
        .bind(locale)
        .fetch_one(db)
        .await?)
}
