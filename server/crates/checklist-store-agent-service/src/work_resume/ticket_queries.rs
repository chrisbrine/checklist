//! Auxiliary indexed queries for ticket `work_resume` (CL-645).

use super::ResumeCaller;
use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(super) async fn load_missed_notes(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    caller: ResumeCaller<'_>,
) -> Result<Vec<Value>, ReadError> {
    if caller.owner {
        return Ok(Vec::new());
    }
    let rows: Vec<(String, String, String, String, bool, String, String)> = sqlx::query_as(
        "SELECT d.id::text, d.message_id::text, CASE m.origin WHEN 'owner_verified' THEN 'human_ui' ELSE m.origin END, m.kind, m.requires_action, left(m.body, 400), to_char(d.created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
         FROM checklist.deliveries d JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id
         WHERE d.recipient_session_id=$1 AND d.recipient_generation=$2 AND d.project_id=$3 AND m.task_id=$4 AND d.state='queued' AND d.acknowledged_at IS NULL
         ORDER BY d.created_at ASC, d.id ASC LIMIT 25",
    )
    .bind(caller.session_id)
    .bind(caller.generation)
    .bind(project)
    .bind(task)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(did, mid, origin, kind, req, excerpt, at)| {
            json!({"delivery_id": did, "message_id": mid, "origin": origin, "kind": kind, "requires_action": req, "excerpt": excerpt, "created_at": at})
        })
        .collect())
}

pub(super) async fn load_requests_for_tasks(
    db: &mut PgConnection,
    project: &str,
    task_ids: &[String],
    include_task_id: bool,
) -> Result<(Vec<Value>, Vec<Value>), ReadError> {
    if task_ids.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    type ReqRow = (String, Option<String>, i64, String, bool, String, String, Option<String>, Option<String>, Option<Value>);
    let rows: Vec<ReqRow> = sqlx::query_as(
        "SELECT r.id::text, r.task_id::text, r.revision::bigint, r.state, r.blocking,
                    COALESCE(r.form->>'title', r.details->>'title', 'Owner request'),
                    to_char(r.created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                    resp.id::text,
                    to_char(resp.created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                    resp.payload
             FROM checklist.human_requests r
             LEFT JOIN LATERAL (
                 SELECT id, created_at, payload FROM checklist.request_responses rr
                 WHERE rr.project_id=r.project_id AND rr.request_id=r.id
                 ORDER BY rr.created_at DESC, rr.id DESC LIMIT 1
             ) resp ON true
             WHERE r.project_id=$1 AND r.task_id=ANY($2::text[]) AND r.state IN ('pending','answered')
             ORDER BY r.created_at DESC, r.id DESC
             LIMIT 25",
    )
    .bind(project)
    .bind(task_ids)
    .fetch_all(db)
    .await?;
    let (mut pending, mut answered) = (Vec::new(), Vec::new());
    for (id, task_id, rev, state, blocking, title, created_at, resp_id, answered_at, payload) in rows {
        let mut entry = if state == "answered" {
            json!({"request_id": id, "revision": rev, "title": title, "response_id": resp_id, "answered_at": answered_at, "answers": payload})
        } else {
            json!({"request_id": id, "revision": rev, "blocking": blocking, "title": title, "created_at": created_at})
        };
        if include_task_id {
            entry["task_id"] = json!(task_id);
        }
        if state == "answered" {
            answered.push(entry);
        } else {
            pending.push(entry);
        }
    }
    Ok((pending, answered))
}

pub(super) async fn load_evidence_refs(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    manifest_id: Option<&str>,
    checkpoint: Option<&Value>,
) -> Result<Vec<Value>, ReadError> {
    let rows: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT id::text, name, availability, encode(sha256, 'hex')
         FROM checklist.attachments
         WHERE project_id=$1 AND task_id=$2 AND NOT unlinked
         ORDER BY created_at DESC NULLS LAST, id DESC
         LIMIT 25",
    )
    .bind(project)
    .bind(task)
    .fetch_all(db)
    .await?;
    let mut refs: Vec<Value> = rows
        .into_iter()
        .map(|(id, name, availability, sha256)| {
            json!({"kind": "attachment", "id": id, "name": name, "availability": availability, "sha256": sha256})
        })
        .collect();
    if let Some(mid) = manifest_id {
        refs.push(json!({"kind": "manifest", "id": mid}));
    }
    if let Some(cp_refs) = checkpoint.and_then(|c| c["evidence_refs"].as_array()) {
        refs.extend(cp_refs.iter().take(50usize.saturating_sub(refs.len())).cloned());
    }
    Ok(refs)
}

pub(super) async fn load_waiting_tickets(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<(Vec<Value>, Vec<Value>, bool), ReadError> {
    let dep_rows: Vec<(String, String, String, String, bool)> = sqlx::query_as(
        "SELECT t.id::text, t.key, t.title, s.category, COALESCE(r.required, true)
         FROM checklist.relations r
         JOIN checklist.tickets t ON t.project_id=r.project_id AND t.id=r.source_task_id
         JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         WHERE r.project_id=$1 AND r.target_task_id=$2 AND r.relation='depends_on'
           AND r.state='active' AND NOT t.purged AND NOT t.trashed AND NOT t.archived AND s.category<>'done'
         ORDER BY t.key LIMIT 25",
    )
    .bind(project)
    .bind(task)
    .fetch_all(&mut *db)
    .await?;
    let dependents = dep_rows
        .into_iter()
        .map(|(id, key, title, cat, req)| json!({"task_id": id, "key": key, "title": title, "status_category": cat, "required": req}))
        .collect();
    type PreRow = (String, Option<String>, Option<String>, Option<String>, Option<String>, bool, bool, bool, String);
    let pre_rows: Vec<PreRow> = sqlx::query_as(
        "SELECT r.target_task_id::text, p.id::text, p.key, p.title, ps.category,
                COALESCE(r.required, true), COALESCE(p.purged, true), COALESCE(p.trashed, false),
                COALESCE(p.details->>'disposition', 'open')
         FROM checklist.relations r
         LEFT JOIN checklist.tickets p ON p.project_id=r.project_id AND p.id=r.target_task_id AND r.state<>'unresolved'
         LEFT JOIN checklist.statuses ps ON ps.project_id=p.project_id AND ps.id=p.status_id
         WHERE r.project_id=$1 AND r.source_task_id=$2 AND r.relation='depends_on'
           AND r.state<>'removed'
         ORDER BY p.key NULLS LAST, r.target_task_id LIMIT 25",
    )
    .bind(project)
    .bind(task)
    .fetch_all(db)
    .await?;
    let mut prereqs_ok = true;
    let prerequisites = pre_rows
        .into_iter()
        .map(|(target_id, found_id, key, title, cat, req, purged, trashed, disp)| {
            let satisfied = found_id.is_some()
                && !purged
                && !trashed
                && disp != "superseded"
                && cat.as_deref() == Some("done");
            if req && !satisfied {
                prereqs_ok = false;
            }
            json!({"task_id": target_id, "key": key, "title": title, "status_category": cat, "required": req, "satisfied": satisfied})
        })
        .collect();
    Ok((dependents, prerequisites, prereqs_ok))
}

pub(super) async fn count_open_findings(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<i64, ReadError> {
    Ok(sqlx::query_scalar(
        "SELECT count(*)::bigint FROM checklist.findings WHERE project_id=$1 AND task_id=$2 AND state='open'",
    )
    .bind(project)
    .bind(task)
    .fetch_one(db)
    .await?)
}
