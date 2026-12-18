//! Indexed PostgreSQL loaders for `triage_outcome` (CL-657).

use checklist_store_projects::{ReadError, triage_deltas};
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

#[derive(sqlx::FromRow)]
pub(super) struct OutcomeMemberRow {
    pub task_id: String,
    pub key: String,
    pub title: String,
    pub revision: i64,
    pub status_name: String,
    pub status_category: String,
    pub current_manifest_id: Option<String>,
    pub in_current_triage: bool,
    pub exit_reason: Option<String>,
    pub exited_at: Option<String>,
    pub joined_epoch_us: i64,
    pub updated_epoch_us: i64,
    pub open_blocking_findings: i64,
    pub pending_blocking_requests: i64,
    pub unsatisfied_required_prereqs: i64,
}

#[derive(sqlx::FromRow)]
pub(super) struct ManifestRow {
    pub id: String,
    pub digest_hex: String,
    pub details: Value,
}

#[derive(sqlx::FromRow)]
pub(super) struct ReviewRow {
    pub task_id: String,
    pub id: String,
    pub manifest_id: String,
    pub gate: String,
    pub verdict: String,
    pub created_at: String,
    pub details: Value,
}

#[derive(sqlx::FromRow)]
pub(super) struct OpenRequestRow {
    pub task_id: String,
    pub review_request_id: String,
    pub gate: String,
    pub state: String,
    pub manifest_id: String,
}

pub(super) struct OutcomeDb {
    pub triage: triage_deltas::TriageSummaryHeader,
    pub members: Vec<OutcomeMemberRow>,
    pub left_members: Vec<triage_deltas::ExitedTriageMemberRow>,
    pub manifests: BTreeMap<String, ManifestRow>,
    pub reviews: BTreeMap<String, Vec<ReviewRow>>,
    pub open_requests: BTreeMap<String, Vec<OpenRequestRow>>,
}

pub(super) async fn load_outcome_db(
    db: &mut PgConnection,
    project: &str,
    triage_id: &str,
    prior_ids: &[String],
) -> Result<OutcomeDb, ReadError> {
    let triage = triage_deltas::load_triage_summary_header(db, project, triage_id).await?;
    let members = load_members(db, project, &triage.id).await?;
    let current_in_triage: BTreeSet<&str> = members
        .iter()
        .filter(|m| m.in_current_triage)
        .map(|m| m.task_id.as_str())
        .collect();
    let missing_prior: Vec<String> = prior_ids
        .iter()
        .filter(|id| !current_in_triage.contains(id.as_str()))
        .cloned()
        .collect();
    let left_members = triage_deltas::load_exited_triage_members(db, project, &triage.id, &missing_prior).await?;
    let task_ids: Vec<String> = members.iter().map(|m| m.task_id.clone()).collect();
    let reviews = load_reviews(db, project, &task_ids).await?;
    let mut manifest_set: BTreeSet<String> = members
        .iter()
        .filter_map(|m| m.current_manifest_id.clone())
        .collect();
    for list in reviews.values() {
        if let Some(latest) = list.first() {
            manifest_set.insert(latest.manifest_id.clone());
        }
    }
    let manifest_ids: Vec<String> = manifest_set.into_iter().collect();
    let manifests = load_manifests(db, project, &manifest_ids).await?;
    let open_requests = load_open_requests(db, project, &task_ids).await?;
    Ok(OutcomeDb { triage, members, left_members, manifests, reviews, open_requests })
}

async fn load_members(
    db: &mut PgConnection,
    project: &str,
    triage_id: &str,
) -> Result<Vec<OutcomeMemberRow>, ReadError> {
    Ok(sqlx::query_as(
        "SELECT DISTINCT ON (m.task_id)
                t.id::text AS task_id, t.key, t.title, t.revision::bigint,
                s.name AS status_name, s.category AS status_category,
                t.current_manifest_id::text,
                m.exited_at IS NULL AS in_current_triage,
                m.exit_reason,
                to_char(m.exited_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS exited_at,
                (extract(epoch FROM m.joined_at) * 1000000)::bigint AS joined_epoch_us,
                COALESCE((extract(epoch FROM t.updated_at) * 1000000)::bigint, 0) AS updated_epoch_us,
                (SELECT count(*)::bigint FROM checklist.findings f
                 WHERE f.project_id=t.project_id AND f.task_id=t.id
                   AND f.state='open' AND f.severity<>'advice') AS open_blocking_findings,
                (SELECT count(*)::bigint FROM checklist.human_requests r
                 WHERE r.project_id=t.project_id AND r.task_id=t.id
                   AND r.state='pending' AND r.blocking) AS pending_blocking_requests,
                (SELECT count(*)::bigint FROM checklist.relations r
                 LEFT JOIN checklist.tickets p ON p.project_id=r.project_id AND p.id=r.target_task_id AND r.state<>'unresolved'
                 LEFT JOIN checklist.statuses ps ON ps.project_id=p.project_id AND ps.id=p.status_id
                 WHERE r.project_id=t.project_id AND r.source_task_id=t.id
                   AND r.relation='depends_on' AND r.state<>'removed' AND COALESCE(r.required,true)
                   AND (p.id IS NULL OR p.purged OR p.trashed OR COALESCE(ps.category,'')<>'done')) AS unsatisfied_required_prereqs
         FROM checklist.triage_memberships m
         JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
         JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         WHERE m.project_id=$1 AND m.triage_id=$2 AND NOT t.trashed AND NOT t.purged
           AND (m.exited_at IS NULL OR (s.category='done' AND m.exit_reason='done'))
         ORDER BY m.task_id, (m.exited_at IS NULL) DESC, m.joined_at DESC, m.id DESC
         LIMIT 200",
    )
    .bind(project)
    .bind(triage_id)
    .fetch_all(db)
    .await?)
}

async fn load_manifests(
    db: &mut PgConnection,
    project: &str,
    manifest_ids: &[String],
) -> Result<BTreeMap<String, ManifestRow>, ReadError> {
    if manifest_ids.is_empty() { return Ok(BTreeMap::new()); }
    let rows: Vec<ManifestRow> = sqlx::query_as(
        "SELECT id::text, encode(digest, 'hex') AS digest_hex, details
         FROM checklist.manifests WHERE project_id=$1 AND id=ANY($2::text[])",
    ).bind(project).bind(manifest_ids).fetch_all(db).await?;
    Ok(rows.into_iter().map(|r| (r.id.clone(), r)).collect())
}

async fn load_reviews(
    db: &mut PgConnection,
    project: &str,
    task_ids: &[String],
) -> Result<BTreeMap<String, Vec<ReviewRow>>, ReadError> {
    if task_ids.is_empty() { return Ok(BTreeMap::new()); }
    let rows: Vec<ReviewRow> = sqlx::query_as(
        "SELECT rv.task_id::text, rv.id::text, rv.manifest_id::text, rv.gate, rv.verdict,
                to_char(rv.created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at,
                rv.details
         FROM checklist.reviews rv
         WHERE rv.project_id=$1 AND rv.task_id=ANY($2::text[])
         ORDER BY rv.task_id, rv.created_at DESC, rv.id DESC",
    ).bind(project).bind(task_ids).fetch_all(db).await?;
    let mut map: BTreeMap<String, Vec<ReviewRow>> = BTreeMap::new();
    for r in rows { map.entry(r.task_id.clone()).or_default().push(r); }
    Ok(map)
}

async fn load_open_requests(
    db: &mut PgConnection,
    project: &str,
    task_ids: &[String],
) -> Result<BTreeMap<String, Vec<OpenRequestRow>>, ReadError> {
    if task_ids.is_empty() { return Ok(BTreeMap::new()); }
    let rows: Vec<OpenRequestRow> = sqlx::query_as(
        "SELECT task_id::text, id::text AS review_request_id, gate, state, manifest_id::text
         FROM checklist.review_requests
         WHERE project_id=$1 AND task_id=ANY($2::text[]) AND closed_at IS NULL
         ORDER BY created_at ASC, id ASC",
    ).bind(project).bind(task_ids).fetch_all(db).await?;
    let mut map: BTreeMap<String, Vec<OpenRequestRow>> = BTreeMap::new();
    for r in rows { map.entry(r.task_id.clone()).or_default().push(r); }
    Ok(map)
}
