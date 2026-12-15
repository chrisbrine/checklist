use super::super::{LIMIT, failure, preview_refs};
use super::Owned;
use super::job_edges::{self, JobScan};
use checklist_domain::identity::Digest;
use checklist_store_projects::Fault;
use serde::Serialize;
use sqlx::PgConnection;
use std::collections::{BTreeMap, HashSet};

#[derive(Serialize, sqlx::FromRow, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Edge {
    source_id: String,
    project: Option<String>,
    target: String,
}

pub(in super::super) struct References {
    pub(super) edges: Vec<Edge>,
    pub(super) body_hashes: BTreeMap<(String, String), Digest>,
    pub shared: HashSet<String>,
    /// The storage-job match this proof used. A proof made outside the
    /// corpus fence hands it to the proof under the fence.
    pub jobs: JobScan,
}

const EDGE_LIMIT: i64 = LIMIT * 8;

/// Prove the reference graph of `owned`. `earlier` is a storage-job match
/// made outside the corpus fence. Under the fence, it limits the storage-job
/// reread to what changed since; see `job_edges`.
pub(in super::super) async fn references(
    db: &mut PgConnection,
    project: &str,
    owned: &[Owned],
    task: Option<&str>,
    ignored: &HashSet<String>,
    earlier: Option<&JobScan>,
) -> Result<References, Fault> {
    let by_token = tokens(owned);
    let targets = targets(&by_token, task);
    let (mut edges, jobs) = stored_edges(db, &targets, earlier).await?;
    let unproved: bool = sqlx::query_scalar(
        "SELECT NOT index_ready OR EXISTS(SELECT FROM checklist.epic_unproven_sources
            WHERE source_kind='record' AND (reason<>'payload_too_large' OR source_project_id IS NULL))
         FROM checklist.epic_reference_fence WHERE singleton",
    ).fetch_one(&mut *db).await?;
    if unproved {
        return Err(failure("PURGE_LIMIT"));
    }
    let mut body_hashes = BTreeMap::new();
    let mut record_matches = |project: String, source: String, hash, matches: HashSet<&str>| {
        if (edges.len() + matches.len()) as i64 > EDGE_LIMIT {
            return Err(failure("PURGE_LIMIT"));
        }
        edges.extend(matches.into_iter().map(|target| Edge {
            source_id: source.clone(),
            project: Some(project.clone()),
            target: target.into(),
        }));
        body_hashes.insert((project, source), hash);
        Ok(())
    };
    preview_refs::large_records(db, &targets, &mut record_matches).await?;
    preview_refs::matches(db, &targets, |_, _| false, record_matches).await?;
    edges.sort_unstable();

    let shared = shared_sources(project, owned, ignored, &by_token, &edges);
    Ok(References {
        edges,
        body_hashes,
        shared,
        jobs,
    })
}

/// Match the storage jobs for `owned` and `task` at the caller's snapshot,
/// without the corpus fence, for a later `references` call under it.
pub(in super::super) async fn job_prescan(
    db: &mut PgConnection,
    owned: &[Owned],
    task: &str,
) -> Result<JobScan, Fault> {
    let by_token = tokens(owned);
    let targets = targets(&by_token, Some(task));
    let (scan, _) = job_edges::edges(db, &targets, None, EDGE_LIMIT).await?;
    Ok(scan)
}

/// Each token that names an owned row: its ID and a distinct alias.
fn tokens(owned: &[Owned]) -> BTreeMap<&str, Vec<&str>> {
    let mut by_token = BTreeMap::<&str, Vec<&str>>::new();
    for row in owned {
        by_token.entry(&row.id).or_default().push(&row.source_id);
        if let Some(alias) = &row.alias
            && alias != &row.id
        {
            by_token.entry(alias).or_default().push(&row.source_id);
        }
    }
    by_token
}

fn targets<'a>(
    by_token: &BTreeMap<&'a str, Vec<&'a str>>,
    task: Option<&'a str>,
) -> HashSet<&'a str> {
    let mut targets: HashSet<_> = by_token.keys().copied().collect();
    targets.extend(task);
    targets
}

/// The indexed edges and the storage-job edges, as one set.
async fn stored_edges(
    db: &mut PgConnection,
    targets: &HashSet<&str>,
    earlier: Option<&JobScan>,
) -> Result<(Vec<Edge>, JobScan), Fault> {
    let keys: Vec<_> = targets.iter().copied().collect();
    let mut edges = sqlx::query_as::<_, Edge>(include_str!("../purge_edges.sql"))
        .bind(&keys)
        .bind(EDGE_LIMIT + 1)
        .fetch_all(&mut *db)
        .await?;
    let (jobs, job_edges) = job_edges::edges(db, targets, earlier, EDGE_LIMIT).await?;
    // An archive page edge can also appear in its job's own document.
    edges.extend(job_edges);
    edges.sort_unstable();
    edges.dedup();
    if edges.len() as i64 > EDGE_LIMIT {
        return Err(failure("PURGE_LIMIT"));
    }
    Ok((edges, jobs))
}

fn shared_sources(
    project: &str,
    owned: &[Owned],
    ignored: &HashSet<String>,
    by_token: &BTreeMap<&str, Vec<&str>>,
    edges: &[Edge],
) -> HashSet<String> {
    let owned_sources: HashSet<_> = owned.iter().map(|item| item.source_id.as_str()).collect();
    let mut shared = HashSet::new();
    let mut outgoing = BTreeMap::<&str, Vec<&str>>::new();
    for edge in edges {
        let local = edge.project.as_deref() == Some(project);
        let matched = by_token
            .get(edge.target.as_str())
            .into_iter()
            .flatten()
            .copied();
        if local && owned_sources.contains(edge.source_id.as_str()) {
            outgoing.entry(&edge.source_id).or_default().extend(matched);
        } else if !local || !ignored.contains(&edge.source_id) {
            shared.extend(matched);
        }
    }
    let mut pending: Vec<_> = shared.iter().copied().collect();
    while let Some(source) = pending.pop() {
        for &target in outgoing.get(source).into_iter().flatten() {
            if shared.insert(target) {
                pending.push(target);
            }
        }
    }
    shared.into_iter().map(str::to_owned).collect()
}
