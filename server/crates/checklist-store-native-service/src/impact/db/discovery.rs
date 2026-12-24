//! Scope discovery, cross-project overlap checks, and revision loaders (`work_impact_preview`).

use super::{
    ActiveAttemptRow, BatchMemberRow, CrossProjectOverlapRow, ExpectedRevisionRow,
    HistoricalScopeRow, OpenReviewRequestRow, ProjectFileScopeRow, SeedTaskRow,
};
use crate::impact::input::ImpactQuery;
use crate::impact::paths::{
    ProposedPath, ancestor_digests, batch_scope_paths, match_stored_path, path_digest,
};
use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;

pub(super) struct ScopeTables {
    pub(super) active_attempts: Vec<ActiveAttemptRow>,
    pub(super) project_file_scopes: Vec<ProjectFileScopeRow>,
    pub(super) historical_scopes: Vec<HistoricalScopeRow>,
    pub(super) active_batches: Vec<BatchMemberRow>,
    pub(super) open_reviews: Vec<OpenReviewRequestRow>,
    pub(super) scope_truncated: bool,
}

pub(super) async fn load_scope_tables(
    db: &mut PgConnection,
    project: &str,
) -> Result<ScopeTables, ReadError> {
    let active_attempts = sqlx::query_as(include_str!("../sql/active_project_attempts.sql"))
        .bind(project)
        .fetch_all(&mut *db)
        .await?;
    let project_file_scopes: Vec<ProjectFileScopeRow> =
        sqlx::query_as(include_str!("../sql/project_file_scopes.sql"))
            .bind(project)
            .fetch_all(&mut *db)
            .await?;
    let historical_scopes: Vec<HistoricalScopeRow> =
        sqlx::query_as(include_str!("../sql/historical_file_scopes.sql"))
            .bind(project)
            .fetch_all(&mut *db)
            .await?;
    let active_batches = sqlx::query_as(include_str!("../sql/active_batches.sql"))
        .bind(project)
        .fetch_all(&mut *db)
        .await?;
    let open_reviews = sqlx::query_as(include_str!("../sql/open_review_requests.sql"))
        .bind(project)
        .fetch_all(&mut *db)
        .await?;
    let scope_truncated = project_file_scopes.len() >= 1000 || historical_scopes.len() >= 1000;
    Ok(ScopeTables {
        active_attempts,
        project_file_scopes,
        historical_scopes,
        active_batches,
        open_reviews,
        scope_truncated,
    })
}

pub(super) async fn load_seed_task(
    db: &mut PgConnection,
    project: &str,
    task_id: Option<&str>,
) -> Result<Option<SeedTaskRow>, ReadError> {
    let Some(tid) = task_id else { return Ok(None) };
    sqlx::query_as(include_str!("../sql/seed_task.sql"))
        .bind(project)
        .bind(tid)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| ReadError::Rule("NOT_FOUND", json!({"field": "task_id"})))
        .map(Some)
}

pub(super) async fn load_expected_revisions(
    db: &mut PgConnection,
    project: &str,
    query: &ImpactQuery,
) -> Result<Vec<ExpectedRevisionRow>, ReadError> {
    if query.expected_task_revisions.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<String> = query.expected_task_revisions.keys().cloned().collect();
    let rows: Vec<ExpectedRevisionRow> =
        sqlx::query_as(include_str!("../sql/expected_revisions.sql"))
            .bind(project)
            .bind(&ids)
            .fetch_all(db)
            .await?;
    if rows.len() < ids.len() {
        return Err(ReadError::Rule(
            "NOT_FOUND",
            json!({"field": "expected_task_revisions"}),
        ));
    }
    Ok(rows)
}

pub(super) async fn load_triage_members(
    db: &mut PgConnection,
    project: &str,
    triage_id: Option<&str>,
) -> Result<BTreeSet<String>, ReadError> {
    let Some(tid) = triage_id else {
        return Ok(BTreeSet::new());
    };
    let rows: Vec<String> = sqlx::query_scalar(include_str!("../sql/triage_members.sql"))
        .bind(project)
        .bind(tid)
        .fetch_all(db)
        .await?;
    Ok(rows.into_iter().collect())
}

pub(super) async fn load_cross_project_overlaps(
    db: &mut PgConnection,
    project: &str,
    paths: &[ProposedPath],
) -> Result<Vec<CrossProjectOverlapRow>, ReadError> {
    let mut storages: Vec<String> = sqlx::query_scalar(include_str!("../sql/project_storages.sql"))
        .bind(project)
        .fetch_all(&mut *db)
        .await?;
    if storages.is_empty() {
        storages = sqlx::query_scalar(include_str!("../sql/all_storages.sql"))
            .fetch_all(&mut *db)
            .await?;
    }
    if storages.is_empty() {
        return Ok(Vec::new());
    }
    let (mut exact, mut anc) = (BTreeSet::new(), BTreeSet::new());
    for p in paths {
        for canon in std::iter::once(p.canonical.as_str()).chain(p.raw_canonical.as_deref()) {
            exact.insert(path_digest(canon));
            anc.extend(ancestor_digests(canon));
        }
    }
    let (exact, anc): (Vec<_>, Vec<_>) = (exact.into_iter().collect(), anc.into_iter().collect());
    let mut out = Vec::new();
    for storage in storages {
        let mut rows = sqlx::query_as(include_str!("../sql/cross_project_write_overlaps.sql"))
            .bind(&storage)
            .bind(&anc)
            .bind(&exact)
            .bind(project)
            .fetch_all(&mut *db)
            .await?;
        out.append(&mut rows);
    }
    Ok(out)
}

pub(super) fn collect_forced_ids(
    query: &ImpactQuery,
    triage_members: &BTreeSet<String>,
    sc: &ScopeTables,
) -> (BTreeSet<String>, BTreeSet<String>) {
    let p = &query.paths;
    let mut ids = triage_members.clone();
    ids.extend(sc.active_attempts.iter().map(|r| r.task_id.clone()));
    ids.extend(sc.open_reviews.iter().map(|r| r.task_id.clone()));
    let mut seeds: BTreeSet<String> = query.task_id.iter().cloned().collect();
    for r in &sc.active_attempts {
        if r.has_reservation && any_overlap(p, &r.canonical_path, &r.declared_path) {
            seeds.insert(r.task_id.clone());
        }
    }
    for r in &sc.project_file_scopes {
        if any_overlap(p, &r.canonical_path, &r.declared_path) {
            seeds.insert(r.task_id.clone());
        }
    }
    for r in &sc.historical_scopes {
        if any_overlap(p, &r.canonical_path, &r.declared_path) {
            seeds.insert(r.task_id.clone());
        }
    }
    for r in &sc.active_batches {
        if r.file_scopes.as_array().into_iter().flatten().any(|e| {
            let (c, d) = batch_scope_paths(e);
            any_overlap(p, c, d)
        }) {
            seeds.insert(r.task_id.clone());
        }
    }
    ids.extend(seeds.iter().cloned());
    (ids, seeds)
}

pub(super) async fn extend_workflow_path_ids(
    db: &mut PgConnection,
    project: &str,
    paths: &[ProposedPath],
    forced: &mut BTreeSet<String>,
    seeds: &mut BTreeSet<String>,
) -> Result<bool, ReadError> {
    let ckpts: Vec<(String, Value)> =
        sqlx::query_as(include_str!("../sql/recent_checkpoint_paths.sql"))
            .bind(project)
            .fetch_all(&mut *db)
            .await?;
    let caps: Vec<(String, Value)> =
        sqlx::query_as(include_str!("../sql/recent_source_captures.sql"))
            .bind(project)
            .fetch_all(&mut *db)
            .await?;
    let truncated = ckpts.len() >= 500 || caps.len() >= 500;
    for (id, v) in ckpts {
        if value_overlap(paths, &v, None) {
            forced.insert(id.clone());
            seeds.insert(id);
        }
    }
    for (id, v) in caps {
        if value_overlap(paths, &v, Some("path")) {
            forced.insert(id.clone());
            seeds.insert(id);
        }
    }
    Ok(truncated)
}

pub(super) async fn extend_relation_ids(
    db: &mut PgConnection,
    project: &str,
    seeds: &BTreeSet<String>,
    forced: &mut BTreeSet<String>,
) -> Result<(), ReadError> {
    if seeds.is_empty() {
        return Ok(());
    }
    let seed_vec: Vec<String> = seeds.iter().cloned().collect();
    let related: Vec<String> = sqlx::query_scalar(include_str!("../sql/seed_relations.sql"))
        .bind(project)
        .bind(&seed_vec)
        .fetch_all(&mut *db)
        .await?;
    forced.extend(related);
    Ok(())
}

fn value_overlap(paths: &[ProposedPath], arr: &Value, field: Option<&str>) -> bool {
    arr.as_array().into_iter().flatten().any(|v| {
        let raw = field.map_or_else(|| v.as_str(), |k| v.get(k).and_then(Value::as_str));
        raw.is_some_and(|p| any_overlap(paths, p, p))
    })
}

fn any_overlap(paths: &[ProposedPath], canonical: &str, declared: &str) -> bool {
    paths
        .iter()
        .any(|p| match_stored_path(p, canonical, declared).is_some())
}
