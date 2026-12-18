//! Static indexed PostgreSQL history and blocker reads for `work_submit_prepare` (CL-658).
use checklist_store_projects::{Fault, checkpoint::load_open_directions};
use serde_json::Value;
use sqlx::PgConnection;

#[derive(Debug, Clone, sqlx::FromRow)]
pub(in crate::submit_prepare) struct CheckpointRow {
    pub(in crate::submit_prepare) id: String, pub(in crate::submit_prepare) created_at: Option<String>,
    pub(in crate::submit_prepare) details: Value,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct PriorManifestRow {
    pub(crate) id: String, pub(crate) digest: String, pub(crate) details: Value,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct PriorReviewRow {
    pub(crate) id: String, pub(crate) manifest_id: String, pub(crate) gate: String,
    pub(crate) verdict: String, pub(crate) actor: String, pub(crate) details: Value,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub(in crate::submit_prepare) struct BlockingRequestRow {
    pub(in crate::submit_prepare) id: String, pub(in crate::submit_prepare) state: String,
    pub(in crate::submit_prepare) revision: i64, pub(in crate::submit_prepare) title: String,
    pub(in crate::submit_prepare) created_at: Option<String>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub(in crate::submit_prepare) struct DescendantRow {
    pub(in crate::submit_prepare) id: String, pub(in crate::submit_prepare) session_id: Option<String>,
    pub(in crate::submit_prepare) principal: Option<String>, pub(in crate::submit_prepare) parent_attempt_id: Option<String>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub(in crate::submit_prepare) struct SourceExecutionRow {
    pub(in crate::submit_prepare) id: String, pub(in crate::submit_prepare) parent_id: Option<String>,
    pub(in crate::submit_prepare) state: Option<String>,
}

#[derive(Debug, Clone)]
pub(in crate::submit_prepare) struct BlockersData {
    pub(in crate::submit_prepare) unresolved_directions: Vec<Value>,
    pub(in crate::submit_prepare) blocking_requests: Vec<BlockingRequestRow>,
    pub(in crate::submit_prepare) writable_descendants: Vec<DescendantRow>,
    pub(in crate::submit_prepare) active_source_executions: Vec<SourceExecutionRow>,
}

pub(in crate::submit_prepare) async fn load_attempt_checkpoint(db: &mut PgConnection, project: &str, attempt_id: &str) -> Result<Option<CheckpointRow>, Fault> {
    Ok(sqlx::query_as(
        "SELECT id::text,
                to_char(created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at,
                details
         FROM checklist.workflow_records
         WHERE project_id=$1 AND family='checkpoint' AND parent_id=$2
         ORDER BY created_at DESC, id DESC LIMIT 1",
    ).bind(project).bind(attempt_id).fetch_optional(db).await?)
}

pub(crate) async fn load_prior_manifests(db: &mut PgConnection, project: &str, task: &str) -> Result<Vec<PriorManifestRow>, Fault> {
    Ok(sqlx::query_as(
        "SELECT id::text, encode(digest, 'hex') AS digest, details
         FROM checklist.manifests
         WHERE project_id=$1 AND task_id=$2 ORDER BY created_at DESC, id DESC LIMIT 20",
    ).bind(project).bind(task).fetch_all(db).await?)
}

pub(crate) async fn load_prior_reviews(db: &mut PgConnection, project: &str, task: &str) -> Result<Vec<PriorReviewRow>, Fault> {
    Ok(sqlx::query_as(
        "SELECT id::text, manifest_id::text, gate, verdict, actor::text, details
         FROM checklist.reviews
         WHERE project_id=$1 AND task_id=$2 ORDER BY created_at DESC, id DESC LIMIT 50",
    ).bind(project).bind(task).fetch_all(db).await?)
}

pub(in crate::submit_prepare) async fn load_blockers(db: &mut PgConnection, project: &str, task: &str, attempt_id: &str) -> Result<BlockersData, Fault> {
    Ok(BlockersData {
        unresolved_directions: load_open_directions(db, project, task).await?,
        blocking_requests: load_blocking_requests(db, project, task).await?,
        writable_descendants: load_writable_descendants(db, project, task, attempt_id).await?,
        active_source_executions: load_active_source_executions(db, project, task, attempt_id).await?,
    })
}

async fn load_blocking_requests(db: &mut PgConnection, project: &str, task: &str) -> Result<Vec<BlockingRequestRow>, Fault> {
    Ok(sqlx::query_as(
        "SELECT id::text, state, revision::bigint,
                COALESCE(form->>'title', details->>'title', 'Needs your input') AS title,
                to_char(created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at
         FROM checklist.human_requests
         WHERE project_id=$1 AND task_id=$2 AND task_id IS NOT NULL AND blocking
           AND state NOT IN ('answered', 'resolved', 'canceled', 'cancelled', 'superseded')
         ORDER BY created_at ASC, id ASC LIMIT 50",
    ).bind(project).bind(task).fetch_all(db).await?)
}

async fn load_writable_descendants(db: &mut PgConnection, project: &str, task: &str, attempt_id: &str) -> Result<Vec<DescendantRow>, Fault> {
    Ok(sqlx::query_as(
        "WITH RECURSIVE descendants AS (
             SELECT id, session_id, principal, parent_attempt_id FROM checklist.attempts
             WHERE project_id=$1 AND task_id=$2 AND parent_attempt_id=$3 AND state='active'
             UNION
             SELECT child.id, child.session_id, child.principal, child.parent_attempt_id
             FROM checklist.attempts child JOIN descendants d ON child.parent_attempt_id=d.id
             WHERE child.project_id=$1 AND child.task_id=$2 AND child.state='active'
         )
         SELECT DISTINCT d.id::text, d.session_id::text, d.principal::text, d.parent_attempt_id::text
         FROM descendants d JOIN checklist.reservations r ON r.project_id=$1 AND r.attempt_id=d.id
         WHERE r.released_at IS NULL AND r.permission='write'
         ORDER BY 1 LIMIT 50",
    ).bind(project).bind(task).bind(attempt_id).fetch_all(db).await?)
}

async fn load_active_source_executions(db: &mut PgConnection, project: &str, task: &str, attempt_id: &str) -> Result<Vec<SourceExecutionRow>, Fault> {
    Ok(sqlx::query_as(
        "WITH RECURSIVE tree AS (
             SELECT id FROM checklist.attempts WHERE project_id=$1 AND task_id=$2 AND id=$3
             UNION
             SELECT child.id FROM checklist.attempts child JOIN tree t ON child.parent_attempt_id=t.id
             WHERE child.project_id=$1 AND child.task_id=$2 AND child.state='active'
         )
         SELECT w.id::text, w.parent_id::text, w.state
         FROM tree t JOIN checklist.workflow_records w
           ON w.project_id=$1 AND w.family='source_execution' AND w.parent_id=t.id
         WHERE w.state IN ('queued', 'running', 'interrupted')
            OR w.details->'process_stop_unverified'='true'::jsonb
         ORDER BY w.id LIMIT 50",
    ).bind(project).bind(task).bind(attempt_id).fetch_all(db).await?)
}
