//! Indexed read-only queries for caller active claims, orchestration, messages, and answered requests (`my_work`, CL-643).

use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub(super) struct ProjectMeta {
    pub(super) id: String,
    pub(super) key_prefix: String,
    pub(super) name: String,
    pub(super) policy_revision: i64,
}

#[derive(Clone, Debug)]
pub(super) struct UnreadMessage {
    pub(super) delivery_id: String,
    pub(super) message_id: String,
    pub(super) project_id: String,
    pub(super) task_id: Option<String>,
    pub(super) task_key: Option<String>,
    pub(super) task_title: Option<String>,
    pub(super) triage_id: Option<String>,
    pub(super) origin: String,
    pub(super) kind: String,
    pub(super) requires_action: bool,
    pub(super) recipient_role: Option<String>,
    pub(super) purpose: Option<String>,
    pub(super) action_requested: Option<String>,
    pub(super) expects_reply: bool,
    pub(super) created_at: String,
    pub(super) excerpt: String,
}

#[derive(sqlx::FromRow)]
struct ActiveAttemptRow {
    project_id: String,
    attempt_id: String,
    attempt_rev: i64,
    phase: String,
    task_id: String,
    key: String,
    task_rev: i64,
    title: String,
    progress: Option<String>,
    waiting: Option<String>,
    pending_policy: Option<i64>,
    req_id: Option<String>,
    manifest_id: Option<String>,
    gate: Option<String>,
    priority: Option<String>,
    auth_gen: Option<i64>,
    returned_from_review: bool,
}

pub(super) async fn load_projects(
    db: &mut PgConnection,
    project_ids: &[String],
) -> Result<BTreeMap<String, ProjectMeta>, ReadError> {
    if project_ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows: Vec<(String, String, String, i64)> = sqlx::query_as(
        "SELECT id::text, key_prefix, name, policy_revision::bigint
         FROM checklist.projects
         WHERE id=ANY($1::text[]) AND NOT archived
         ORDER BY name, id",
    )
    .bind(project_ids)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, key_prefix, name, policy_revision)| {
            (
                id.clone(),
                ProjectMeta {
                    id,
                    key_prefix,
                    name,
                    policy_revision,
                },
            )
        })
        .collect())
}

pub(super) async fn load_active_attempts(
    db: &mut PgConnection,
    session_id: &str,
    caller_generation: i64,
    project_ids: &[String],
) -> Result<(Vec<Value>, Vec<Value>), ReadError> {
    if project_ids.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let rows: Vec<ActiveAttemptRow> = sqlx::query_as(
        "SELECT a.project_id::text AS project_id, a.id::text AS attempt_id,
                a.revision::bigint AS attempt_rev, a.phase, t.id::text AS task_id,
                t.key, t.revision::bigint AS task_rev, t.title,
                a.details->>'progress' AS progress,
                a.details->>'waiting_for_resource' AS waiting,
                (a.details->>'pending_policy_revision')::bigint AS pending_policy,
                a.review_request_id::text AS req_id, a.manifest_id::text AS manifest_id,
                a.gate, t.priority, a.authorization_generation::bigint AS auth_gen,
                (a.details->>'returned_from_review_id' IS NOT NULL) AS returned_from_review
         FROM checklist.attempts a
         JOIN checklist.tickets t ON t.project_id=a.project_id AND t.id=a.task_id
         WHERE a.session_id=$1 AND a.state='active'
           AND a.project_id=ANY($2::text[]) AND NOT t.purged
         ORDER BY CASE COALESCE(t.priority,'normal') WHEN 'urgent' THEN 0 WHEN 'high' THEN 1
                  WHEN 'normal' THEN 2 WHEN 'low' THEN 3 ELSE 4 END, a.started_at ASC
         LIMIT 50",
    )
    .bind(session_id)
    .bind(project_ids)
    .fetch_all(db)
    .await?;
    let (mut impls, mut reviews) = (Vec::new(), Vec::new());
    for row in rows {
        let is_review = row.phase == "review";
        let entry = format_active_attempt(row, caller_generation, is_review);
        if is_review {
            reviews.push(entry);
        } else {
            impls.push(entry);
        }
    }
    Ok((impls, reviews))
}

fn format_active_attempt(row: ActiveAttemptRow, caller_generation: i64, is_review: bool) -> Value {
    let role = if is_review { "reviewer" } else { "implementer" };
    let (claim_state, reason, next_action) =
        classify_attempt_action(&row, caller_generation, is_review);
    let priority = row.priority.as_deref().unwrap_or("normal");
    json!({
        "claim_state": claim_state, "project_id": row.project_id, "task_id": row.task_id,
        "key": row.key, "title": row.title, "task_revision": row.task_rev, "priority": priority,
        "attempt_id": row.attempt_id, "attempt_revision": row.attempt_rev, "phase": row.phase,
        "progress": row.progress.unwrap_or_default(), "waiting_for_resource": row.waiting,
        "pending_policy_revision": row.pending_policy, "review_request_id": row.req_id,
        "target_manifest_id": row.manifest_id, "gate": row.gate,
        "responsible_role": role, "reason": reason, "next_action": next_action
    })
}

fn classify_attempt_action(
    row: &ActiveAttemptRow,
    caller_generation: i64,
    is_review: bool,
) -> (&'static str, String, Value) {
    let resume = json!({"tool": "work_resume", "kind": "read", "arguments": {"project_id": row.project_id, "task_id": row.task_id, "attempt_id": row.attempt_id}});
    if row.auth_gen != Some(caller_generation) {
        return (
            "changed_generation",
            "Session authorization generation changed; inspect work_resume before mutating.".into(),
            resume,
        );
    }
    if !is_review && row.returned_from_review {
        return ("returned_claim", "Implementation attempt returned from review; inspect work_resume and re-claim to continue.".into(), resume);
    }
    if let Some(pol) = row.pending_policy {
        let state = if is_review {
            "active_review"
        } else {
            "active_claim"
        };
        let act = json!({"tool": "work_checkpoint", "kind": "command", "arguments": {"project_id": row.project_id, "attempt_id": row.attempt_id, "expected_revision": row.attempt_rev}});
        return (
            state,
            format!(
                "Pending project policy revision {pol} requires checkpoint and policy_acknowledge."
            ),
            act,
        );
    }
    if is_review {
        let act = json!({"tool": "review_context", "kind": "read", "arguments": {"project_id": row.project_id, "task_id": row.task_id, "review_request_id": row.req_id, "target_manifest_id": row.manifest_id, "gate": row.gate}});
        return (
            "active_review",
            "Active review claim awaiting verdict.".into(),
            act,
        );
    }
    let act = json!({"tool": "task_context", "kind": "read", "arguments": {"project_id": row.project_id, "task_id": row.task_id}});
    (
        "active_claim",
        "Active implementation claim held by your session.".into(),
        act,
    )
}

type TriageRow = (
    String,
    String,
    String,
    String,
    i64,
    i64,
    i64,
    String,
    String,
    i64,
);

pub(super) async fn load_orchestrated_triages(
    db: &mut PgConnection,
    session_id: &str,
    generation: i64,
    project_ids: &[String],
) -> Result<Vec<Value>, ReadError> {
    if project_ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<TriageRow> = sqlx::query_as(
        "SELECT o.project_id::text, g.id::text, g.key, g.name, g.revision::bigint,
                o.authorization_generation::bigint,
                COALESCE((o.details->>'binding_generation')::bigint, o.authorization_generation::bigint),
                o.state, COALESCE(o.details->>'progress',''),
                (SELECT count(*) FROM checklist.triage_memberships m
                 WHERE m.project_id=g.project_id AND m.triage_id=g.id AND m.exited_at IS NULL)
         FROM checklist.triage_orchestrations o
         JOIN checklist.triages g ON g.project_id=o.project_id AND g.id=o.triage_id
         WHERE o.project_id=ANY($1::text[]) AND o.session_id=$2 AND o.ended_at IS NULL
           AND NOT g.archived
         ORDER BY g.name, g.id
         LIMIT 50",
    )
    .bind(project_ids)
    .bind(session_id)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| format_triage_row(row, generation))
        .collect())
}

fn format_triage_row(row: TriageRow, generation: i64) -> Value {
    let (project_id, triage_id, key, name, revision, auth_gen, binding_gen, state, progress, members) = row;
    let recovery_required = auth_gen != generation || binding_gen != generation || state != "active";
    let (reason, next_action) = if recovery_required {
        (
            "Orchestration authorization generation changed; explicit resume required.",
            json!({"tool": "triage_orchestrate", "kind": "command", "arguments": {"project_id": project_id, "triage_id": triage_id, "action": "resume", "expected_revision": revision, "reason": "Resume orchestration after session authorization generation changed"}}),
        )
    } else {
        (
            "Active Triage orchestrated by your session.",
            json!({"tool": "triage_list", "kind": "read", "arguments": {"project_id": project_id, "triage_id": triage_id, "detail_level": "full"}}),
        )
    };
    json!({
        "project_id": project_id, "triage_id": triage_id, "key": key, "name": name,
        "revision": revision, "member_count": members, "progress": progress,
        "recovery_required": recovery_required, "responsible_role": "coordinator",
        "reason": reason, "next_action": next_action
    })
}
