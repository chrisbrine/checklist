//! Indexed PostgreSQL loaders and privacy-safe cross-workspace conflict checks (CL-654).

use super::matching::record_file_overlaps;
use super::paths::{ProposalInput, ancestor_digests, path_digest};
use checklist_store_projects::Fault;
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

#[derive(sqlx::FromRow)]
pub(super) struct FileCandidate {
    pub project_id: String,
    pub attempt_id: String,
    pub storage_id: String,
    pub canonical_path: String,
    pub permission: String,
}

#[derive(sqlx::FromRow)]
pub(super) struct SameProjectHolder {
    pub attempt_id: String,
    pub task_id: String,
    pub key: String,
    pub session_id: Option<String>,
    pub actor_display: Option<String>,
}

#[derive(sqlx::FromRow)]
pub(super) struct ActiveLaneRow {
    pub attempt_id: String,
    pub task_id: String,
    pub key: String,
    pub session_id: Option<String>,
    pub actor_display: Option<String>,
    pub lane_id: String,
    pub units: i64,
}

#[derive(sqlx::FromRow)]
pub(super) struct ActiveSharedRow {
    pub attempt_id: String,
    pub task_id: String,
    pub key: String,
    pub session_id: Option<String>,
    pub actor_display: Option<String>,
    pub resource: String,
}

pub(super) async fn load_project_meta(
    db: &mut PgConnection,
    project: &str,
) -> Result<(BTreeMap<String, i64>, Vec<String>), Fault> {
    let settings = checklist_store_projects::project(db, project).await?;
    let caps: BTreeMap<String, i64> = settings["policy"]["lane_capacities"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(lane, cap)| cap.as_i64().map(|n| (lane.clone(), n)))
        .collect();
    let mut storages: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT r.storage_id::text FROM checklist.attempts a
         JOIN checklist.reservations r ON r.project_id=a.project_id AND r.attempt_id=a.id
         WHERE a.project_id=$1 AND a.state='active'
           AND r.released_at IS NULL AND r.storage_id IS NOT NULL
         ORDER BY 1 LIMIT 32",
    )
    .bind(project)
    .fetch_all(&mut *db)
    .await?;
    if storages.is_empty() {
        storages = sqlx::query_scalar(
            "SELECT id::text FROM checklist.reservation_storage ORDER BY id LIMIT 32",
        )
        .fetch_all(&mut *db)
        .await?;
    }
    if storages.is_empty() {
        storages.push(project.to_owned());
    }
    Ok((caps, storages))
}

pub(super) async fn check_active_files(
    db: &mut PgConnection,
    project: &str,
    proposals: &[ProposalInput],
    project_storages: &[String],
    (conflicts, read_sharing, digest_entries): (&mut Vec<Value>, &mut Vec<Value>, &mut Vec<Value>),
) -> Result<(), Fault> {
    let by_storage = group_proposals_by_storage(proposals, project_storages);
    for (storage, group) in by_storage {
        let candidates = query_file_candidates(db, project, &storage, &group).await?;
        let same_ids: Vec<String> = candidates
            .iter()
            .filter(|c| c.project_id == project)
            .map(|c| c.attempt_id.clone())
            .collect();
        let holders = load_same_project_holders(db, project, &same_ids).await?;
        record_file_overlaps(
            (project, &storage, project_storages),
            &group,
            &candidates,
            &holders,
            (conflicts, read_sharing, digest_entries),
        );
    }
    Ok(())
}

fn group_proposals_by_storage<'a>(
    proposals: &'a [ProposalInput],
    project_storages: &[String],
) -> BTreeMap<String, Vec<&'a ProposalInput>> {
    let mut by_storage: BTreeMap<String, Vec<&'a ProposalInput>> = BTreeMap::new();
    for prop in proposals {
        add_proposal_storages(prop, project_storages, &mut by_storage);
    }
    by_storage
}

fn add_proposal_storages<'a>(
    prop: &'a ProposalInput,
    project_storages: &[String],
    by_storage: &mut BTreeMap<String, Vec<&'a ProposalInput>>,
) {
    for scope in &prop.file_scopes {
        if let Some(sid) = scope.storage_id.as_deref().or(prop.storage_id.as_deref()) {
            by_storage.entry(sid.to_owned()).or_default().push(prop);
            continue;
        }
        for sid in project_storages {
            by_storage.entry(sid.clone()).or_default().push(prop);
        }
    }
}

async fn query_file_candidates(
    db: &mut PgConnection,
    project: &str,
    storage: &str,
    proposals: &[&ProposalInput],
) -> Result<Vec<FileCandidate>, Fault> {
    let mut exact = BTreeSet::new();
    let mut ancestors = BTreeSet::new();
    for p in proposals {
        for f in &p.file_scopes {
            exact.insert(path_digest(&f.canonical_path));
            ancestors.extend(ancestor_digests(&f.canonical_path));
        }
    }
    let exact_vec: Vec<Vec<u8>> = exact.into_iter().collect();
    let anc_vec: Vec<Vec<u8>> = ancestors.into_iter().collect();
    if exact_vec.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<FileCandidate> = sqlx::query_as(
        "SELECT r.project_id::text, r.attempt_id::text, r.storage_id::text, r.canonical_path, r.permission
         FROM checklist.reservations r
         JOIN checklist.attempts a ON a.project_id=r.project_id AND a.id=r.attempt_id AND a.state='active'
         WHERE r.storage_id=$1 AND r.path_digest=ANY($2::bytea[])
           AND r.scope_kind='file' AND r.permission='write' AND r.released_at IS NULL
         UNION
         SELECT r.project_id::text, r.attempt_id::text, r.storage_id::text, r.canonical_path, r.permission
         FROM checklist.reservation_path_prefixes p
         JOIN checklist.reservations r
           ON r.project_id=p.project_id AND r.attempt_id=p.attempt_id AND r.ordinal=p.ordinal
         JOIN checklist.attempts a ON a.project_id=r.project_id AND a.id=r.attempt_id AND a.state='active'
         WHERE p.storage_id=$1 AND p.prefix_digest=ANY($3::bytea[])
           AND r.storage_id=$1 AND r.scope_kind='file' AND r.permission='write' AND r.released_at IS NULL
         UNION
         SELECT r.project_id::text, r.attempt_id::text, r.storage_id::text, r.canonical_path, r.permission
         FROM checklist.attempts a
         JOIN checklist.reservations r ON r.project_id=a.project_id AND r.attempt_id=a.id
         WHERE a.project_id=$4 AND a.state='active' AND r.storage_id=$1
           AND r.scope_kind='file' AND r.permission='read' AND r.released_at IS NULL
         ORDER BY project_id, attempt_id, canonical_path",
    )
    .bind(storage)
    .bind(&anc_vec)
    .bind(&exact_vec)
    .bind(project)
    .fetch_all(db)
    .await?;
    Ok(rows)
}

async fn load_same_project_holders(
    db: &mut PgConnection,
    project: &str,
    attempt_ids: &[String],
) -> Result<BTreeMap<String, SameProjectHolder>, Fault> {
    if attempt_ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows: Vec<SameProjectHolder> = sqlx::query_as(
        "SELECT a.id::text AS attempt_id, a.task_id::text, t.key, a.session_id::text,
                COALESCE(s.details->>'label', s.provider) AS actor_display
         FROM checklist.attempts a
         JOIN checklist.tickets t ON t.project_id=a.project_id AND t.id=a.task_id
         LEFT JOIN checklist.sessions s ON s.id=a.session_id
         WHERE a.project_id=$1 AND a.id=ANY($2::text[]) AND a.state='active'",
    )
    .bind(project)
    .bind(attempt_ids)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(|r| (r.attempt_id.clone(), r)).collect())
}

pub(super) async fn load_active_lanes(
    db: &mut PgConnection,
    project: &str,
    lanes: &[String],
) -> Result<Vec<ActiveLaneRow>, Fault> {
    if lanes.is_empty() {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_as(
        "SELECT r.attempt_id::text, a.task_id::text, t.key, a.session_id::text,
                COALESCE(s.details->>'label', s.provider) AS actor_display,
                r.lane_id, r.units::bigint
         FROM checklist.reservations r
         JOIN checklist.attempts a ON a.project_id=r.project_id AND a.id=r.attempt_id AND a.state='active'
         JOIN checklist.tickets t ON t.project_id=a.project_id AND t.id=a.task_id
         LEFT JOIN checklist.sessions s ON s.id=a.session_id
         WHERE r.project_id=$1 AND r.lane_id=ANY($2::text[])
           AND r.scope_kind='lane' AND r.released_at IS NULL
         ORDER BY r.lane_id, r.attempt_id",
    )
    .bind(project)
    .bind(lanes)
    .fetch_all(db)
    .await?)
}

pub(super) async fn load_active_shared_resources(
    db: &mut PgConnection,
    project: &str,
) -> Result<Vec<ActiveSharedRow>, Fault> {
    Ok(sqlx::query_as(
        "SELECT a.id::text AS attempt_id, a.task_id::text, t.key, a.session_id::text,
                COALESCE(s.details->>'label', s.provider) AS actor_display,
                lower(trim(a.details->>'waiting_for_resource')) AS resource
         FROM checklist.attempts a
         JOIN checklist.tickets t ON t.project_id=a.project_id AND t.id=a.task_id
         LEFT JOIN checklist.sessions s ON s.id=a.session_id
         WHERE a.project_id=$1 AND a.state='active'
           AND a.details->>'waiting_for_resource' IS NOT NULL
           AND trim(a.details->>'waiting_for_resource') <> ''
         ORDER BY a.id LIMIT 200",
    )
    .bind(project)
    .fetch_all(db)
    .await?)
}
