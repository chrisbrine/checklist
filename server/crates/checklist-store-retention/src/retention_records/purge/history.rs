//! The events a purge scrubs: each project event whose entity or payload
//! names a purged key. The structural reference index finds the candidates,
//! so the read under the corpus fence follows the ticket's own references,
//! not every event in the project.

use super::super::{LIMIT, failure};
use checklist_store_core::Error;
use checklist_store_projects::Fault;
use serde::Serialize;
use sqlx::PgConnection;

#[derive(Serialize, sqlx::FromRow)]
pub(super) struct History {
    pub(super) seq: i64,
    #[serde(skip)]
    pub(super) occurred_at: String,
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

pub(super) async fn scrub_history_events(
    db: &mut PgConnection,
    project: &str,
    history: &[History],
) -> Result<usize, Fault> {
    if history.is_empty() {
        return Ok(0);
    }
    let sequences: Vec<i64> = history.iter().map(|row| row.seq).collect();
    let times: Vec<&str> = history.iter().map(|row| row.occurred_at.as_str()).collect();
    let scrubbed = sqlx::query(
        "WITH bounds AS MATERIALIZED (
             SELECT min(occurred_at) AS min_at,max(occurred_at) AS max_at
             FROM unnest($2::text[]::timestamptz[]) AS t(occurred_at)
         )
         UPDATE checklist.events e
            SET payload='{}',visibility='purged',visibility_key=NULL,owner_proof_id=NULL
           FROM unnest($2::text[]::timestamptz[],$3::bigint[]) AS target(occurred_at,seq),
                bounds b
          WHERE e.project_id=$1
            AND e.occurred_at>=b.min_at AND e.occurred_at<=b.max_at
            AND e.occurred_at=target.occurred_at AND e.seq=target.seq",
    )
    .bind(project)
    .bind(&times)
    .bind(&sequences)
    .execute(&mut *db)
    .await?;
    if scrubbed.rows_affected() != sequences.len() as u64 {
        return Err(Error::Conflict.into());
    }
    Ok(sequences.len())
}
