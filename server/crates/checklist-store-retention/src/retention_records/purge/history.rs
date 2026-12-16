//! The events a purge scrubs: each project event whose entity or payload
//! names a purged key. The structural reference index finds the candidates,
//! so the read under the corpus fence follows the ticket's own references,
//! not every event in the project.

use super::super::{LIMIT, failure};
use checklist_store_projects::Fault;
use serde::Serialize;
use sqlx::PgConnection;

#[derive(Serialize, sqlx::FromRow)]
pub(super) struct History {
    pub(super) seq: i64,
    id: String,
    hash: String,
}

/// Index candidates a purge follows before it refuses. A candidate names a
/// key somewhere in its event row; the exact match then keeps the events
/// whose entity or payload names one.
const CANDIDATE_LIMIT: i64 = LIMIT * 4;

pub(super) async fn event_history(
    db: &mut PgConnection,
    project: &str,
    keys: &[String],
) -> Result<Vec<History>, Fault> {
    // The index leaves a retired Epic ID out of its own `epic_deleted` event,
    // so it cannot prove the history of a key that is one. Fail closed.
    let retired: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.retired_epic_targets
            WHERE target=ANY($1::text[] COLLATE \"C\"))",
    )
    .bind(keys)
    .fetch_one(&mut *db)
    .await?;
    let candidates: Vec<String> = sqlx::query_scalar(include_str!("../history_candidates.sql"))
        .bind(project)
        .bind(keys)
        .bind(CANDIDATE_LIMIT + 1)
        .fetch_all(&mut *db)
        .await?;
    if retired || candidates.len() as i64 > CANDIDATE_LIMIT {
        return Err(failure("PURGE_LIMIT"));
    }
    let history = sqlx::query_as::<_, History>(include_str!("../history.sql"))
        .bind(project)
        .bind(&candidates)
        .bind(keys)
        .bind(LIMIT + 1)
        .fetch_all(db)
        .await?;
    if history.len() as i64 > LIMIT {
        return Err(failure("PURGE_LIMIT"));
    }
    Ok(history)
}
