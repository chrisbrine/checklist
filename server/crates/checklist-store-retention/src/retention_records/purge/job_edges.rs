//! Storage-job headers and items are outside the structural reference index,
//! so the reference proof matches their documents directly. That match reads
//! every retained job in the store. A caller runs it at its own snapshot
//! before it takes the corpus fence. Under the fence, `edges` then rereads
//! only the jobs written after that snapshot or matched by it. Every writer
//! of both tables takes the fence first (`retention_proof_lock`), so the
//! reread stays exact until the caller commits.

use super::super::failure;
use super::graph::Edge;
use checklist_store_projects::Fault;
use sqlx::PgConnection;
use std::collections::HashSet;

const ALL_JOBS: &str = concat!(
    include_str!("../jobs_all.sql"),
    include_str!("../job_edges.sql")
);
const JOBS_SINCE: &str = concat!(
    include_str!("../jobs_since.sql"),
    include_str!("../job_edges.sql")
);

/// One storage-job match: the oldest transaction its snapshot could not see,
/// the targets it matched against and the jobs that matched one of them.
pub(in super::super) struct JobScan {
    horizon: String,
    targets: HashSet<String>,
    matched: Vec<String>,
}

impl JobScan {
    fn covers(&self, targets: &HashSet<&str>) -> bool {
        targets.iter().all(|target| self.targets.contains(*target))
    }
}

#[derive(sqlx::FromRow)]
struct JobEdge {
    job_id: String,
    #[sqlx(flatten)]
    edge: Edge,
}

/// The current storage-job edges for `targets`. With an `earlier` scan that
/// covered every target, only the jobs that can differ from it are reread.
/// Otherwise every retained job is read.
pub(super) async fn edges(
    db: &mut PgConnection,
    targets: &HashSet<&str>,
    earlier: Option<&JobScan>,
    limit: i64,
) -> Result<(JobScan, Vec<Edge>), Fault> {
    // Read the horizon before the match. A later statement snapshot can
    // only have a newer one, so a reread from this horizon never misses.
    let horizon: String =
        sqlx::query_scalar("SELECT pg_snapshot_xmin(pg_current_snapshot())::text")
            .fetch_one(&mut *db)
            .await?;
    let keys: Vec<&str> = targets.iter().copied().collect();
    let query = match earlier.filter(|scan| scan.covers(targets)) {
        Some(scan) => sqlx::query_as::<_, JobEdge>(JOBS_SINCE)
            .bind(&keys)
            .bind(limit + 1)
            .bind(&scan.horizon)
            .bind(&scan.matched),
        None => sqlx::query_as::<_, JobEdge>(ALL_JOBS)
            .bind(&keys)
            .bind(limit + 1),
    };
    let rows = query.fetch_all(&mut *db).await?;
    if rows.len() as i64 > limit {
        return Err(failure("PURGE_LIMIT"));
    }
    let mut matched: Vec<String> = rows.iter().map(|row| row.job_id.clone()).collect();
    matched.sort_unstable();
    matched.dedup();
    let scan = JobScan {
        horizon,
        targets: keys.iter().map(|target| (*target).to_owned()).collect(),
        matched,
    };
    Ok((scan, rows.into_iter().map(|row| row.edge).collect()))
}
