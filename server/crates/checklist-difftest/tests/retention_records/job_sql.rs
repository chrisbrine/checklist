//! The storage-job reference match and the full walk it replaced, shared by the
//! retention test targets.

pub(crate) const JOB_EDGES: &str =
    include_str!("../../../checklist-store-retention/src/retention_records/job_edges.sql");

/// The match this replaced: the same walk over every retained document.
pub(crate) fn full_walk() -> String {
    let walk = JOB_EDGES
        .find(", hits AS (")
        .expect("job_edges.sql walks `hits`");
    format!(
        "{}{}",
        include_str!("job_edges_full_walk.sql"),
        &JOB_EDGES[walk..]
    )
}
