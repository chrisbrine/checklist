//! Indexed batch PostgreSQL loaders for `triage_overview` (CL-653).

use super::db_extra::{
    load_checkpoints, load_latest_verdicts, load_open_reviews, load_outstanding_replies,
    load_owner_deps,
};
use checklist_store_projects::{
    ReadError,
    triage_deltas::{
        ExitedTriageMemberRow, TriageSummaryHeader, load_exited_triage_members,
        load_triage_summary_header,
    },
};
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

pub(super) type TriageHeaderRow = TriageSummaryHeader;

#[derive(sqlx::FromRow)]
pub(super) struct OrchHeaderRow {
    pub id: String,
    pub session_id: String,
    pub provider: String,
    pub actor_display: Option<String>,
    pub binding_generation: i64,
    pub authorization_generation: i64,
    pub session_current_authorization_generation: i64,
    pub state: String,
    pub started_at: Option<String>,
    pub progress: Option<String>,
    pub connection_current: bool,
}

#[derive(sqlx::FromRow)]
pub(super) struct OverviewMemberRow {
    pub task_id: String,
    pub key: String,
    pub title: String,
    pub revision: i64,
    pub epic_id: Option<String>,
    pub priority: Option<String>,
    pub readiness: String,
    pub status_id: String,
    pub status_name: String,
    pub status_category: String,
    pub assigned_owner: bool,
    pub assigned_session_id: Option<String>,
    pub current_manifest_id: Option<String>,
    pub updated_epoch_us: i64,
    pub joined_epoch_us: i64,
    pub active_attempt_id: Option<String>,
    pub attempt_revision: Option<i64>,
    pub attempt_phase: Option<String>,
    pub attempt_state: Option<String>,
    pub holder_session_id: Option<String>,
    pub holder_display: Option<String>,
    pub holder_provider: Option<String>,
    pub holder_generation: Option<i64>,
    pub waiting_for_resource: Option<String>,
    pub open_blocking_findings: i64,
}

pub(super) type ExitedMemberRow = ExitedTriageMemberRow;

#[derive(sqlx::FromRow)]
pub(super) struct CheckpointRow {
    pub task_id: String,
    pub checkpoint_id: String,
    pub progress: String,
    pub next_step: Option<String>,
    pub next_responsible_role: Option<String>,
    pub attempt_id: Option<String>,
    pub created_at: Option<String>,
}

#[derive(sqlx::FromRow)]
pub(in crate::work) struct OpenReviewRow {
    pub task_id: String,
    pub review_request_id: String,
    pub gate: String,
    pub state: String,
    pub manifest_id: String,
    pub reviewer_session_id: Option<String>,
}

#[derive(sqlx::FromRow)]
pub(super) struct LatestVerdictRow {
    pub task_id: String,
    pub review_id: String,
    pub manifest_id: String,
    pub gate: String,
    pub verdict: String,
    pub blocked_on: Option<String>,
    pub created_at: Option<String>,
}

#[derive(sqlx::FromRow)]
pub(super) struct OwnerDepRow {
    pub task_id: String,
    pub pending_requests: i64,
    pub pending_blocking_requests: i64,
    pub unresolved_directions: i64,
}

pub(super) struct OutstandingReplyRow {
    pub message_id: String,
    pub state: String,
    pub responsible_role: Option<String>,
    pub recipients: Value,
}

pub(super) struct OverviewDb {
    pub project_id: String,
    pub triage: TriageHeaderRow,
    pub now_epoch_us: i64,
    pub orchestrator: Option<OrchHeaderRow>,
    pub members: Vec<OverviewMemberRow>,
    pub members_truncated: bool,
    pub exited: Vec<ExitedMemberRow>,
    pub checkpoints: BTreeMap<String, CheckpointRow>,
    pub open_reviews: BTreeMap<String, Vec<OpenReviewRow>>,
    pub latest_verdicts: BTreeMap<String, LatestVerdictRow>,
    pub owner_deps: BTreeMap<String, OwnerDepRow>,
    pub replies: BTreeMap<String, Vec<OutstandingReplyRow>>,
}

impl OverviewDb {
    pub(super) async fn load(
        db: &mut PgConnection,
        project: &str,
        triage_id: &str,
        prior_member_ids: &[String],
        (caller_owner, caller_session): (bool, &str),
    ) -> Result<Self, ReadError> {
        let triage = load_triage_summary_header(db, project, triage_id).await?;
        let now_epoch_us = triage.now_epoch_us;
        let orchestrator = load_active_orchestrator(db, project, &triage.id).await?;
        let (members, members_truncated) = load_members(db, project, &triage.id).await?;
        let current_set: BTreeSet<&str> = members.iter().map(|m| m.task_id.as_str()).collect();
        let left_ids: Vec<String> = prior_member_ids
            .iter()
            .filter(|id| !current_set.contains(id.as_str()))
            .cloned()
            .collect();
        let exited = load_exited_triage_members(db, project, &triage.id, &left_ids).await?;
        let task_ids: Vec<String> = members.iter().map(|m| m.task_id.clone()).collect();
        let checkpoints = load_checkpoints(db, project, &task_ids).await?;
        let open_reviews = load_open_reviews(db, project, &task_ids).await?;
        let latest_verdicts = load_latest_verdicts(db, project, &task_ids).await?;
        let owner_deps = load_owner_deps(db, project, &task_ids).await?;
        let replies = load_outstanding_replies(db, project, &task_ids, caller_owner, caller_session).await?;
        Ok(Self {
            project_id: project.to_owned(),
            triage,
            now_epoch_us,
            orchestrator,
            members,
            members_truncated,
            exited,
            checkpoints,
            open_reviews,
            latest_verdicts,
            owner_deps,
            replies,
        })
    }
}

async fn load_active_orchestrator(
    db: &mut PgConnection,
    project: &str,
    triage_id: &str,
) -> Result<Option<OrchHeaderRow>, ReadError> {
    Ok(sqlx::query_as(
        "SELECT o.id::text, o.session_id::text, s.provider,
                COALESCE(o.details->>'actor_display', s.details->>'label') AS actor_display,
                COALESCE((o.details->>'binding_generation')::bigint, o.authorization_generation::bigint) AS binding_generation,
                o.authorization_generation::bigint,
                s.authorization_generation::bigint AS session_current_authorization_generation,
                o.state,
                to_char(o.started_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS started_at,
                o.details->>'progress' AS progress,
                COALESCE(o.state='active' AND s.state IN ('active','connected')
                  AND s.ended_at IS NULL AND s.authorization_generation=o.authorization_generation
                  AND COALESCE(o.details->'binding_generation',to_jsonb(o.authorization_generation))=to_jsonb(o.authorization_generation)
                  AND sp.status='active' AND g.issuer_id IS NOT NULL AND g.revoked_at IS NULL, false) AS connection_current
         FROM checklist.triage_orchestrations o
         JOIN checklist.sessions s ON s.id=o.session_id
         LEFT JOIN checklist.session_projects sp ON sp.project_id=o.project_id AND sp.session_id=o.session_id
         LEFT JOIN checklist.project_grants g ON g.project_id=o.project_id AND g.issuer_id=o.session_id
         WHERE o.project_id=$1 AND o.triage_id=$2 AND o.ended_at IS NULL
         LIMIT 1",
    )
    .bind(project)
    .bind(triage_id)
    .fetch_optional(db)
    .await?)
}

async fn load_members(
    db: &mut PgConnection,
    project: &str,
    triage_id: &str,
) -> Result<(Vec<OverviewMemberRow>, bool), ReadError> {
    let mut rows: Vec<OverviewMemberRow> = sqlx::query_as(
        "SELECT t.id::text AS task_id, t.key, t.title, t.revision::bigint,
                t.epic_id::text, t.priority, t.readiness,
                s.id::text AS status_id, s.name AS status_name, s.category AS status_category,
                t.assigned_owner, t.assigned_session_id::text, t.current_manifest_id::text,
                COALESCE((extract(epoch FROM t.updated_at) * 1000000)::bigint, 0) AS updated_epoch_us,
                (extract(epoch FROM m.joined_at) * 1000000)::bigint AS joined_epoch_us,
                a.id::text AS active_attempt_id, a.revision::bigint AS attempt_revision,
                a.phase AS attempt_phase, a.state AS attempt_state,
                a.session_id::text AS holder_session_id,
                COALESCE(hs.details->>'label', hs.provider) AS holder_display,
                hs.provider AS holder_provider, a.authorization_generation::bigint AS holder_generation,
                a.details->>'waiting_for_resource' AS waiting_for_resource,
                (SELECT count(*)::bigint FROM checklist.findings f
                 WHERE f.project_id=t.project_id AND f.task_id=t.id
                   AND f.state='open' AND f.severity<>'advice') AS open_blocking_findings
         FROM checklist.triage_memberships m
         JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
         JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         LEFT JOIN checklist.attempts a
           ON a.project_id=t.project_id AND a.id=t.active_attempt_id AND a.state='active'
         LEFT JOIN checklist.sessions hs ON hs.id=a.session_id
         WHERE m.project_id=$1 AND m.triage_id=$2 AND m.exited_at IS NULL AND NOT t.trashed AND NOT t.purged
         ORDER BY m.joined_at ASC, t.key ASC LIMIT 201",
    )
    .bind(project)
    .bind(triage_id)
    .fetch_all(db)
    .await?;
    let truncated = rows.len() > 200;
    if truncated {
        rows.truncate(200);
    }
    Ok((rows, truncated))
}
