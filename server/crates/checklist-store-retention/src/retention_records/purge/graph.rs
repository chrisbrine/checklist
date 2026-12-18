use super::super::{LIMIT, failure, preview_refs};
use super::Owned;
use super::job_edges;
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
}

const EDGE_LIMIT: i64 = LIMIT * 8;

/// Page of `payload_too_large` source keys kept inside `purge/graph.rs` so
/// `epic_unproven_sources` consumers match the derived-reader inventory.
pub(in super::super) async fn unproven_large_record_keys(
    db: &mut PgConnection,
    after_project: &str,
    after_source: &str,
    limit: i64,
) -> Result<Vec<(String, String)>, Fault> {
    Ok(sqlx::query_as(
        "SELECT source_project_id::text,source_id::text FROM checklist.epic_unproven_sources
         WHERE source_kind='record' AND reason='payload_too_large'
           AND (source_project_id,source_id)>($1::text COLLATE \"C\",$2::text COLLATE \"C\")
         ORDER BY source_project_id,source_id LIMIT $3",
    )
    .bind(after_project)
    .bind(after_source)
    .bind(limit)
    .fetch_all(db)
    .await?)
}

/// All owned target tokens (row IDs, distinct aliases, and optional task ID).
pub(in super::super) fn target_tokens(owned: &[Owned], task: Option<&str>) -> HashSet<String> {
    let by_token = tokens(owned);
    targets(&by_token, task)
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// Prove the reference graph of `owned`. When `earlier` covers the targets,
/// `preview_refs` verifies unchanged rows without rereading detached bodies.
pub(in super::super) async fn references(
    db: &mut PgConnection,
    project: &str,
    owned: &[Owned],
    task: Option<&str>,
    ignored: &HashSet<String>,
    earlier: Option<&preview_refs::PreviewScan>,
) -> Result<References, Fault> {
    let unproved: bool = sqlx::query_scalar(
        "SELECT NOT index_ready OR EXISTS(SELECT FROM checklist.epic_unproven_sources
            WHERE source_kind='record' AND (reason<>'payload_too_large' OR source_project_id IS NULL))
         FROM checklist.epic_reference_fence WHERE singleton",
    ).fetch_one(&mut *db).await?;
    if unproved {
        return Err(failure("PURGE_LIMIT"));
    }
    let by_token = tokens(owned);
    let targets = targets(&by_token, task);
    let mut edges = stored_edges(db, &targets).await?;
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
    preview_refs::large_records(db, &targets, earlier, &mut record_matches).await?;
    preview_refs::matches(db, &targets, earlier, |_, _| false, record_matches).await?;
    edges.sort_unstable();

    let shared = shared_sources(project, owned, ignored, &by_token, &edges);
    Ok(References {
        edges,
        body_hashes,
        shared,
    })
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
async fn stored_edges(db: &mut PgConnection, targets: &HashSet<&str>) -> Result<Vec<Edge>, Fault> {
    let keys: Vec<_> = targets.iter().copied().collect();
    let mut edges = sqlx::query_as::<_, Edge>(include_str!("../purge_edges.sql"))
        .bind(&keys)
        .bind(EDGE_LIMIT + 1)
        .fetch_all(&mut *db)
        .await?;
    let job_edges = job_edges::edges(db, targets, EDGE_LIMIT).await?;
    // An archive page edge can also appear in its job's own document.
    edges.extend(job_edges);
    edges.sort_unstable();
    edges.dedup();
    if edges.len() as i64 > EDGE_LIMIT {
        return Err(failure("PURGE_LIMIT"));
    }
    Ok(edges)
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
