//! Storage-job headers and items are outside the structural reference index,
//! so the reference proof matches their documents directly. Their token
//! indexes find the candidate documents, and `job_edges.sql` keeps the exact
//! matches. The match reads only those candidates, so it runs under the
//! corpus fence that every writer of both tables takes first
//! (`retention_proof_lock`), and it stays exact until the caller commits.
//!
//! CL-680 / review 8c5217fc N2: the historical CL-676 `JobScan::covers` miss
//! full-scan fallback was eliminated when CL-696 (migration 070221) and CL-698
//! (migration 070223) indexed retained headers (`storage_jobs_reference_idx`)
//! and items (`storage_job_items_reference_idx WHERE reference_match`). Every
//! target set now probes those GIN indexes directly via `job_edges.sql` with
//! no full-table fallback.

use super::super::failure;
use super::graph::Edge;
use checklist_store_projects::Fault;
use sqlx::PgConnection;
use std::collections::HashSet;

/// The current storage-job edges for `targets`.
pub(super) async fn edges(
    db: &mut PgConnection,
    targets: &HashSet<&str>,
    limit: i64,
) -> Result<Vec<Edge>, Fault> {
    let keys: Vec<&str> = targets.iter().copied().collect();
    let edges = sqlx::query_as::<_, Edge>(include_str!("../job_edges.sql"))
        .bind(&keys)
        .bind(limit + 1)
        .fetch_all(&mut *db)
        .await?;
    if edges.len() as i64 > limit {
        return Err(failure("PURGE_LIMIT"));
    }
    Ok(edges)
}
