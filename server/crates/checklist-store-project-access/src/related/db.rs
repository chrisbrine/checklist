//! Indexed PostgreSQL loaders for `task_find_related` (CL-725).

use super::input::RelatedQuery;
use checklist_store_core::Error;
use checklist_store_workspace_queries::related_text::{CandidateInput, QueryTokens, SeedRel};
use checklist_store_projects::{ReadError, checkpoint::hidden_message_ids};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

#[derive(sqlx::FromRow)]
pub(super) struct ProjectHeader { pub key_prefix: String, pub decisions_revision: i64, pub pinned_decisions: Value }

#[derive(sqlx::FromRow)]
pub(super) struct SeedTaskRow {
    pub id: String, pub key: String, pub title: String, pub brief: String,
    pub epic_id: Option<String>, pub kind: String, pub acceptance: Value, pub tag_ids: Value,
}

#[derive(sqlx::FromRow)]
pub(super) struct SeedRelationRow { source_task_id: String, target_task_id: String, relation: String, required: bool }

impl SeedRelationRow {
    pub(super) fn as_rel(&self) -> SeedRel<'_> {
        SeedRel { source_task_id: &self.source_task_id, target_task_id: &self.target_task_id, relation: &self.relation, required: self.required }
    }
}

#[derive(sqlx::FromRow)]
pub(super) struct CandidateRow {
    pub id: String, pub key: String, pub title: String, pub brief: String,
    pub epic_id: Option<String>, pub epic_key: Option<String>, pub epic_name: Option<String>,
    pub kind: String, pub readiness: String, pub priority: Option<String>, pub archived: bool,
    pub revision: i64, pub status_name: String, pub status_category: String, pub acceptance: Value,
    pub disposition: String, pub duplicate_of_task_id: Option<String>, pub tag_ids: Value,
    pub updated_at: Option<String>, fts_rank: f64, simple_rank: f64,
}

impl CandidateRow {
    pub(super) fn as_input(&self) -> CandidateInput<'_> {
        CandidateInput {
            id: &self.id, key: &self.key, title: &self.title, brief: &self.brief,
            epic_id: self.epic_id.as_deref(), status_category: &self.status_category,
            acceptance: &self.acceptance, duplicate_of_task_id: self.duplicate_of_task_id.as_deref(),
            fts_rank: self.fts_rank, simple_rank: self.simple_rank,
        }
    }
}

pub(super) struct LoadedCandidates {
    pub exact_key_ids: BTreeSet<String>, pub seed_relations: Vec<SeedRelationRow>,
    pub rows: Vec<CandidateRow>, pub pool_truncated: bool,
}

#[derive(sqlx::FromRow)]
pub(super) struct FindingRow { pub id: String, task_id: String, pub gate: String, pub severity: String, pub body: String }

#[derive(sqlx::FromRow)]
pub(super) struct ManifestRow { pub id: String, task_id: String, pub acceptance_evidence: Value }

#[derive(sqlx::FromRow)]
pub(super) struct ReviewRow { pub id: String, task_id: String, pub gate: String, pub verdict: String, pub blocked_on: Option<String>, pub reason: Option<String> }

#[derive(sqlx::FromRow)]
pub(super) struct CheckpointIssueRow { pub id: String, task_id: String, pub open_issues: Value }

#[derive(sqlx::FromRow)]
pub(super) struct DirectionRow {
    pub id: String, task_id: String, pub kind: String, pub origin: String, pub body: String,
    pub body_truncated: bool, pub created_at: Option<String>, win_lo: String, win_hi: String,
}

#[derive(sqlx::FromRow)]
pub(super) struct HumanAnswerRow { pub created_at: String, pub response_id: String, pub request_id: String, task_id: String, pub origin: String, pub title: String, pub response_payload: Value }

#[derive(sqlx::FromRow)]
pub(super) struct TaskRelationRow {
    pub id: String, owner_task_id: String, pub direction: String, pub relation: String, pub required: bool,
    pub other_task_id: String, pub other_key: String, pub other_title: String, pub other_status_category: String,
}

#[derive(Default)]
pub(super) struct HydratedEvidence {
    pub findings: BTreeMap<String, Vec<FindingRow>>, pub manifests: BTreeMap<String, Vec<ManifestRow>>,
    pub reviews: BTreeMap<String, Vec<ReviewRow>>, pub checkpoints: BTreeMap<String, Vec<CheckpointIssueRow>>,
    pub directions: BTreeMap<String, Vec<DirectionRow>>, pub answers: BTreeMap<String, Vec<HumanAnswerRow>>,
    pub relations: BTreeMap<String, Vec<TaskRelationRow>>,
}

pub(super) async fn load_project_header(db: &mut PgConnection, project: &str) -> Result<ProjectHeader, ReadError> {
    sqlx::query_as(include_str!("sql/project_header.sql")).bind(project)
        .fetch_optional(db).await?.ok_or_else(|| Error::NotFound.into())
}

pub(super) async fn load_seed_task(db: &mut PgConnection, project: &str, task_id: &str) -> Result<SeedTaskRow, ReadError> {
    sqlx::query_as(include_str!("sql/seed_task.sql")).bind(project).bind(task_id)
        .fetch_optional(db).await?.ok_or_else(|| ReadError::Rule("NOT_FOUND", json!({"field": "task_id"})))
}

pub(super) async fn load_candidates(db: &mut PgConnection, project: &str, q: &RelatedQuery, sig: &QueryTokens) -> Result<LoadedCandidates, ReadError> {
    let exact_key_ids = resolve_seed_keys(db, project, q, sig).await?;
    let seed_relations = load_seed_relations(db, project, q.task_id.as_deref(), &exact_key_ids).await?;
    let force_vec = build_force_ids(&exact_key_ids, &seed_relations, q.task_id.as_deref());
    let rows: Vec<CandidateRow> = sqlx::query_as(include_str!("sql/candidates.sql"))
        .bind(project).bind(q.include_archived).bind(q.task_id.as_deref().unwrap_or(""))
        .bind(&sig.fts_english).bind(&sig.fts_simple).bind(&force_vec)
        .fetch_all(&mut *db).await?;
    let pool_truncated = rows.len() >= 200;
    Ok(LoadedCandidates { exact_key_ids, seed_relations, rows, pool_truncated })
}

async fn resolve_seed_keys(db: &mut PgConnection, project: &str, q: &RelatedQuery, sig: &QueryTokens) -> Result<BTreeSet<String>, ReadError> {
    if sig.explicit_keys.is_empty() { return Ok(BTreeSet::new()); }
    let rows: Vec<(String, String)> = sqlx::query_as(include_str!("sql/seed_keys.sql"))
        .bind(project).bind(q.include_archived).bind(&sig.explicit_keys).fetch_all(db).await?;
    Ok(rows.into_iter().map(|(id, _)| id).filter(|id| q.task_id.as_deref() != Some(id.as_str())).collect())
}

async fn load_seed_relations(db: &mut PgConnection, project: &str, seed_task: Option<&str>, exact_keys: &BTreeSet<String>) -> Result<Vec<SeedRelationRow>, ReadError> {
    let mut seeds: Vec<String> = exact_keys.iter().cloned().collect();
    if let Some(tid) = seed_task { seeds.push(tid.to_owned()); }
    if seeds.is_empty() { return Ok(Vec::new()); }
    Ok(sqlx::query_as(include_str!("sql/seed_relations.sql")).bind(project).bind(&seeds).fetch_all(db).await?)
}

fn build_force_ids(exact_keys: &BTreeSet<String>, rels: &[SeedRelationRow], seed_task: Option<&str>) -> Vec<String> {
    let mut ids = exact_keys.clone();
    for r in rels { ids.insert(r.source_task_id.clone()); ids.insert(r.target_task_id.clone()); }
    if let Some(tid) = seed_task { ids.remove(tid); }
    ids.into_iter().collect()
}

pub(super) async fn hydrate_evidence(
    db: &mut PgConnection, project: &str, task_ids: &[String], include_archived: bool, caller: (bool, &str),
) -> Result<HydratedEvidence, ReadError> {
    if task_ids.is_empty() { return Ok(HydratedEvidence::default()); }
    let findings: Vec<FindingRow> = sqlx::query_as(include_str!("sql/findings.sql")).bind(project).bind(task_ids).fetch_all(&mut *db).await?;
    let manifests: Vec<ManifestRow> = sqlx::query_as(include_str!("sql/manifests.sql")).bind(project).bind(task_ids).fetch_all(&mut *db).await?;
    let reviews: Vec<ReviewRow> = sqlx::query_as(include_str!("sql/reviews.sql")).bind(project).bind(task_ids).fetch_all(&mut *db).await?;
    let checkpoints: Vec<CheckpointIssueRow> = sqlx::query_as(include_str!("sql/checkpoints.sql")).bind(project).bind(task_ids).fetch_all(&mut *db).await?;
    let directions = load_visible_directions(db, project, task_ids, caller).await?;
    let answers: Vec<HumanAnswerRow> = sqlx::query_as(include_str!("sql/human_answers.sql")).bind(project).bind(task_ids).fetch_all(&mut *db).await?;
    let relations: Vec<TaskRelationRow> = sqlx::query_as(include_str!("sql/candidate_relations.sql")).bind(project).bind(task_ids).bind(include_archived).fetch_all(&mut *db).await?;
    Ok(HydratedEvidence {
        findings: group_by(findings, |r| r.task_id.clone()),
        manifests: group_by(manifests, |r| r.task_id.clone()),
        reviews: group_by(reviews, |r| r.task_id.clone()),
        checkpoints: group_by(checkpoints, |r| r.task_id.clone()),
        directions: group_by(directions, |r| r.task_id.clone()),
        answers: group_by(answers, |r| r.task_id.clone()),
        relations: group_by(relations, |r| r.owner_task_id.clone()),
    })
}

async fn load_visible_directions(
    db: &mut PgConnection, project: &str, task_ids: &[String], (caller_owner, caller_session): (bool, &str),
) -> Result<Vec<DirectionRow>, ReadError> {
    let raw: Vec<DirectionRow> = sqlx::query_as(include_str!("sql/directions.sql")).bind(project).bind(task_ids).fetch_all(&mut *db).await?;
    let windows: Vec<(String, String, String)> = raw.iter().map(|d| (d.id.clone(), d.win_lo.clone(), d.win_hi.clone())).collect();
    let hidden = hidden_message_ids(db, project, caller_owner, caller_session, &windows).await?;
    Ok(raw.into_iter().filter(|d| !hidden.contains(&d.id)).collect())
}

fn group_by<T>(items: Vec<T>, key: impl Fn(&T) -> String) -> BTreeMap<String, Vec<T>> {
    let mut map: BTreeMap<String, Vec<T>> = BTreeMap::new();
    for item in items { map.entry(key(&item)).or_default().push(item); }
    map
}
