//! Indexed PostgreSQL loaders for `triage_parallel_suggest` (CL-655).

use crate::work::overview::{OpenReviewRow, load_open_reviews};
use checklist_domain::identity::Permission;
use checklist_store_core::agent_actions::{AgentAction, LiveAgentActions};
use checklist_store_projects::{
    ReadError,
    triage_deltas::{TriageSummaryHeader, load_triage_summary_header},
};
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::BTreeMap;

pub(super) type TriageInfo = TriageSummaryHeader;
pub(super) type OpenReviewInfo = OpenReviewRow;

#[derive(sqlx::FromRow)]
pub(super) struct SuggestMemberRow {
    pub task_id: String,
    pub key: String,
    pub title: String,
    pub kind: String,
    pub revision: i64,
    pub priority: String,
    pub readiness: String,
    pub status_category: String,
    pub assigned_owner: bool,
    pub active_attempt_id: Option<String>,
    pub current_manifest_id: Option<String>,
    pub pending_blocking_requests: i64,
}

#[derive(sqlx::FromRow)]
pub(super) struct VerdictInfo {
    pub task_id: String,
    pub manifest_id: String,
    pub verdict: String,
}

#[derive(sqlx::FromRow)]
pub(super) struct ContributorRow {
    pub manifest_id: String,
    pub principal: Option<String>,
    pub session_id: Option<String>,
    pub native_conversation_id: Option<String>,
    pub native_subagent_id: Option<String>,
}

pub(super) struct CandidateSessionRow {
    pub session_id: String,
    pub principal: String,
    pub provider: String,
    pub can_review: bool,
    pub native_conversation_id: Option<String>,
    pub native_subagent_id: Option<String>,
}

#[derive(sqlx::FromRow)]
struct RawCandidateRow {
    session_id: String,
    principal: String,
    provider: String,
    native_conversation_id: Option<String>,
    native_subagent_id: Option<String>,
}

#[derive(sqlx::FromRow)]
struct BrokerAccessRow {
    generation: i64,
    permission: String,
    roles: Value,
    attested: Value,
    owner_capabilities: Option<Value>,
    agent: Value,
    workspace: Value,
    machine: Value,
}

pub(super) struct SuggestDb {
    pub triage: TriageInfo,
    pub policy: Value,
    pub members: Vec<SuggestMemberRow>,
    pub truncated: bool,
    pub open_reviews: BTreeMap<String, Vec<OpenReviewInfo>>,
    pub latest_verdicts: BTreeMap<String, VerdictInfo>,
    pub contributors: BTreeMap<String, Vec<ContributorRow>>,
    pub sessions: Vec<CandidateSessionRow>,
}

pub(super) async fn load_suggest_db(
    db: &mut PgConnection,
    project: &str,
    triage_id: &str,
    candidate_reviewers: Option<&[String]>,
) -> Result<SuggestDb, ReadError> {
    let settings = checklist_store_projects::project(db, project).await?;
    let triage = load_triage_summary_header(db, project, triage_id).await?;
    let mut members = load_members(db, project, &triage.id).await?;
    let truncated = members.len() > 200;
    members.truncate(200);
    let task_ids: Vec<String> = members.iter().map(|m| m.task_id.clone()).collect();
    let open_reviews = load_open_reviews(db, project, &task_ids).await?;
    let latest_verdicts = load_latest_verdicts(db, project, &task_ids).await?;
    let manifest_ids: Vec<String> = open_reviews
        .values()
        .flatten()
        .map(|r| r.manifest_id.clone())
        .collect();
    let contributors = load_contributors(db, project, &manifest_ids).await?;
    let sessions = load_candidate_sessions(db, project, candidate_reviewers).await?;
    Ok(SuggestDb {
        triage,
        policy: settings["policy"].clone(),
        members,
        truncated,
        open_reviews,
        latest_verdicts,
        contributors,
        sessions,
    })
}

async fn load_members(
    db: &mut PgConnection,
    project: &str,
    triage_id: &str,
) -> Result<Vec<SuggestMemberRow>, ReadError> {
    Ok(sqlx::query_as(
        "SELECT t.id::text AS task_id, t.key, t.title, COALESCE(t.kind,'work') AS kind,
                t.revision::bigint, COALESCE(t.priority,'normal') AS priority, t.readiness,
                s.category AS status_category,
                t.assigned_owner, t.active_attempt_id::text,
                t.current_manifest_id::text,
                (SELECT count(*)::bigint FROM checklist.human_requests r
                 WHERE r.project_id=t.project_id AND r.task_id=t.id
                   AND r.state='pending' AND r.blocking) AS pending_blocking_requests
         FROM checklist.triage_memberships m
         JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
         JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         WHERE m.project_id=$1 AND m.triage_id=$2 AND m.exited_at IS NULL
           AND NOT t.purged AND NOT t.trashed
         ORDER BY m.joined_at ASC, t.key ASC LIMIT 201",
    )
    .bind(project)
    .bind(triage_id)
    .fetch_all(db)
    .await?)
}

async fn load_latest_verdicts(
    db: &mut PgConnection,
    project: &str,
    task_ids: &[String],
) -> Result<BTreeMap<String, VerdictInfo>, ReadError> {
    if task_ids.is_empty() { return Ok(BTreeMap::new()); }
    let rows: Vec<VerdictInfo> = sqlx::query_as(
        "SELECT DISTINCT ON (rv.task_id) rv.task_id::text, rv.manifest_id::text, rv.verdict
         FROM checklist.reviews rv
         WHERE rv.project_id=$1 AND rv.task_id=ANY($2::text[])
         ORDER BY rv.task_id, rv.created_at DESC, rv.id DESC",
    )
    .bind(project)
    .bind(task_ids)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(|r| (r.task_id.clone(), r)).collect())
}

async fn load_contributors(
    db: &mut PgConnection,
    project: &str,
    manifest_ids: &[String],
) -> Result<BTreeMap<String, Vec<ContributorRow>>, ReadError> {
    if manifest_ids.is_empty() { return Ok(BTreeMap::new()); }
    let rows: Vec<ContributorRow> = sqlx::query_as(
        "WITH rec AS (
           SELECT c.manifest_id::text AS mid, c.principal::text, c.session_id::text
           FROM checklist.manifest_contributors c
           WHERE c.project_id=$1 AND c.manifest_id=ANY($2::text[])
           UNION ALL
           SELECT m.id::text, a.principal::text, a.session_id::text
           FROM checklist.manifests m
           JOIN checklist.attempts a ON a.project_id=m.project_id AND a.task_id=m.task_id AND a.id=m.attempt_id
           WHERE m.project_id=$1 AND m.id=ANY($2::text[])
           UNION ALL
           SELECT m.id::text, m.details->>'author_principal', m.details->>'author_session_id'
           FROM checklist.manifests m
           WHERE m.project_id=$1 AND m.id=ANY($2::text[])
         )
         SELECT r.mid AS manifest_id, r.principal, r.session_id,
                s.native_conversation_id, s.native_subagent_id
         FROM rec r LEFT JOIN checklist.sessions s ON s.id=r.session_id",
    )
    .bind(project)
    .bind(manifest_ids)
    .fetch_all(db)
    .await?;
    let mut map: BTreeMap<String, Vec<ContributorRow>> = BTreeMap::new();
    for r in rows { map.entry(r.manifest_id.clone()).or_default().push(r); }
    Ok(map)
}

async fn load_candidate_sessions(
    db: &mut PgConnection,
    project: &str,
    requested: Option<&[String]>,
) -> Result<Vec<CandidateSessionRow>, ReadError> {
    let raw: Vec<RawCandidateRow> = match requested {
        Some([]) => return Ok(Vec::new()),
        Some(ids) => sqlx::query_as(
            "SELECT s.id::text AS session_id, s.principal::text, s.provider,
                    s.native_conversation_id, s.native_subagent_id
             FROM checklist.project_grants g
             JOIN checklist.sessions s ON s.id=g.issuer_id
             WHERE g.project_id=$1 AND g.revoked_at IS NULL AND s.id=ANY($2::text[])
               AND s.ended_at IS NULL AND s.state IN ('active','connected')",
        ).bind(project).bind(ids).fetch_all(&mut *db).await?,
        None => sqlx::query_as(
            "SELECT s.id::text AS session_id, s.principal::text, s.provider,
                    s.native_conversation_id, s.native_subagent_id
             FROM checklist.project_grants g
             JOIN checklist.sessions s ON s.id=g.issuer_id
             WHERE g.project_id=$1 AND g.revoked_at IS NULL
               AND s.ended_at IS NULL AND s.state IN ('active','connected')
             ORDER BY s.id ASC LIMIT 50",
        ).bind(project).fetch_all(&mut *db).await?,
    };
    let mut out = Vec::with_capacity(raw.len());
    for r in raw {
        let can_review = session_can_review(db, &r.session_id, project).await?;
        out.push(CandidateSessionRow {
            session_id: r.session_id, principal: r.principal, provider: r.provider, can_review,
            native_conversation_id: r.native_conversation_id, native_subagent_id: r.native_subagent_id,
        });
    }
    Ok(out)
}

async fn session_can_review(db: &mut PgConnection, session: &str, project: &str) -> Result<bool, ReadError> {
    let row: Option<BrokerAccessRow> = sqlx::query_as(
        "SELECT generation::bigint, permission, roles, attested, owner_capabilities, agent, workspace, machine
         FROM checklist.broker_project_access($1,$2)",
    ).bind(session).bind(project).fetch_optional(db).await?;
    let Some(r) = row else { return Ok(false); };
    let live = LiveAgentActions::from_row(
        project.to_owned(), r.generation, r.permission, r.roles,
        [r.attested, r.agent, r.workspace, r.machine], r.owner_capabilities,
    );
    let claim = AgentAction { method: "work_claim", capability: "work_claim", role: "reviewer", permission: Permission::Write };
    let record = AgentAction { method: "review_record", capability: "review_record", role: "reviewer", permission: Permission::Write };
    Ok(live.permits(claim) && live.permits(record))
}
