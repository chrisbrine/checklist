//! Newly eligible work, outstanding notices, and unresolved handoffs for `triage_outcome` (CL-657).

use checklist_store_projects::{
    ReadError, checkpoint::hidden_message_ids, triage_deltas::load_open_handoff_offers,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

pub(super) async fn load_newly_eligible(
    db: &mut PgConnection,
    project: &str,
    done_ids: &[String],
    in_waits: &BTreeMap<String, Vec<Value>>,
    done_set: &BTreeSet<&str>,
) -> Result<Vec<Value>, ReadError> {
    let mut items = load_unblocked_dependents(db, project, done_ids).await?;
    let mut seen: BTreeSet<String> = items
        .iter()
        .filter_map(|v| v["task_id"].as_str().map(str::to_owned))
        .collect();
    for (target_id, waits) in in_waits {
        append_released_waits(target_id, waits, done_set, &mut seen, &mut items);
    }
    Ok(items)
}

fn append_released_waits(
    target_id: &str,
    waits: &[Value],
    done_set: &BTreeSet<&str>,
    seen: &mut BTreeSet<String>,
    items: &mut Vec<Value>,
) {
    for w in waits.iter().filter(|w| w["release_condition_met"] == true) {
        let wid = w["waiter"]["task_id"].as_str().unwrap_or("");
        if !wid.is_empty() && !seen.insert(wid.to_owned()) {
            continue;
        }
        items.push(json!({
            "kind": "released_wait",
            "wait_id": w["id"],
            "task_id": w["waiter"]["task_id"],
            "key": w["waiter"]["key"],
            "title": w["waiter"]["title"],
            "unblocked_by_task_id": target_id,
            "unblocked_by_done": done_set.contains(target_id),
            "release_event": w["release_event"],
            "reason": "Coordination wait release condition is met."
        }));
    }
}

async fn load_unblocked_dependents(
    db: &mut PgConnection,
    project: &str,
    done_ids: &[String],
) -> Result<Vec<Value>, ReadError> {
    if done_ids.is_empty() {
        return Ok(Vec::new());
    }
    type DepRow = (String, String, String, i64, String, String);
    let rows: Vec<DepRow> = sqlx::query_as(
        "SELECT DISTINCT ON (t.id) t.id::text, t.key, t.title, t.revision::bigint,
                r.target_task_id::text, dp.key
         FROM checklist.relations r
         JOIN checklist.tickets t ON t.project_id=r.project_id AND t.id=r.source_task_id
         JOIN checklist.tickets dp ON dp.project_id=r.project_id AND dp.id=r.target_task_id
         JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         WHERE r.project_id=$1 AND r.target_task_id=ANY($2::text[])
           AND r.relation='depends_on' AND r.state='active' AND COALESCE(r.required,true)
           AND NOT t.purged AND NOT t.trashed AND NOT t.archived
           AND s.category='queued' AND t.readiness='ready'
           AND t.active_attempt_id IS NULL AND NOT t.assigned_owner
           AND NOT EXISTS (
             SELECT 1 FROM checklist.relations pr
             LEFT JOIN checklist.tickets pt ON pt.project_id=pr.project_id AND pt.id=pr.target_task_id AND pr.state<>'unresolved'
             LEFT JOIN checklist.statuses ps ON ps.project_id=pt.project_id AND ps.id=pt.status_id
             WHERE pr.project_id=t.project_id AND pr.source_task_id=t.id
               AND pr.relation='depends_on' AND pr.state<>'removed' AND COALESCE(pr.required,true)
               AND (pt.id IS NULL OR pt.purged OR pt.trashed OR COALESCE(ps.category,'')<>'done')
           )
         ORDER BY t.id, t.key ASC LIMIT 50",
    )
    .bind(project)
    .bind(done_ids)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(tid, key, title, rev, by_id, by_key)| {
            json!({
                "kind": "unblocked_dependent",
                "task_id": tid, "key": key, "title": title, "revision": rev,
                "unblocked_by_task_id": by_id, "unblocked_by_key": by_key,
                "reason": format!("Required prerequisite {by_key} is Done and all required prerequisites are satisfied.")
            })
        })
        .collect())
}

pub(super) async fn load_outstanding_notices(
    db: &mut PgConnection,
    project: &str,
    triage_id: &str,
    task_ids: &[String],
    in_waits: &BTreeMap<String, Vec<Value>>,
    (caller_owner, caller_session): (bool, &str),
) -> Result<Vec<Value>, ReadError> {
    let mut out = load_pending_message_notices(db, project, triage_id, task_ids, (caller_owner, caller_session)).await?;
    let mut source_ids = task_ids.to_vec();
    source_ids.push(triage_id.to_owned());
    append_unnotified_waits(db, project, &source_ids, in_waits, &mut out).await?;
    Ok(out)
}

async fn load_pending_message_notices(
    db: &mut PgConnection,
    project: &str,
    triage_id: &str,
    task_ids: &[String],
    (caller_owner, caller_session): (bool, &str),
) -> Result<Vec<Value>, ReadError> {
    type MsgRow = (String, Option<String>, Option<String>, String, Option<String>, i64, String, String);
    let rows: Vec<MsgRow> = sqlx::query_as(
        "WITH scoped AS (
           SELECT m.id, m.task_id, m.triage_id, m.body, m.details, m.created_at
           FROM checklist.messages m
           WHERE m.project_id=$1 AND m.task_id=ANY($2::text[])
             AND m.conversation_id IS NULL
             AND NOT COALESCE(m.details->'canonical_record_invalid'='true'::jsonb, false)
           UNION ALL
           SELECT m.id, m.task_id, m.triage_id, m.body, m.details, m.created_at
           FROM checklist.messages m
           WHERE m.project_id=$1 AND m.triage_id=$3
             AND m.task_id IS NULL AND m.conversation_id IS NULL
             AND NOT COALESCE(m.details->'canonical_record_invalid'='true'::jsonb, false)
         )
         SELECT m.id::text, m.task_id::text, m.triage_id::text, left(m.body, 240),
                m.details->'expected_response'->>'state',
                (SELECT count(*)::bigint FROM checklist.deliveries d
                 WHERE d.project_id=$1 AND d.message_id=m.id
                   AND d.state='queued' AND d.acknowledged_at IS NULL) AS pending_deliveries,
                to_char((m.created_at - interval '1 hour') AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                to_char((m.created_at + interval '1 hour') AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
         FROM scoped m
         WHERE m.details->'expected_response'->>'state' IN ('pending', 'partially_answered')
            OR EXISTS (SELECT 1 FROM checklist.deliveries d
                       WHERE d.project_id=$1 AND d.message_id=m.id
                         AND d.state='queued' AND d.acknowledged_at IS NULL)
         ORDER BY m.created_at DESC, m.id DESC LIMIT 50",
    )
    .bind(project)
    .bind(task_ids)
    .bind(triage_id)
    .fetch_all(&mut *db)
    .await?;
    let windows: Vec<(String, String, String)> =
        rows.iter().map(|r| (r.0.clone(), r.6.clone(), r.7.clone())).collect();
    let hidden = hidden_message_ids(db, project, caller_owner, caller_session, &windows).await?;
    Ok(rows
        .into_iter()
        .filter(|r| !hidden.contains(&r.0))
        .map(|(mid, tid, tr, excerpt, resp_state, pending, _, _)| {
            json!({
                "kind": if resp_state.is_some() { "expected_reply_open" } else { "delivery_unacknowledged" },
                "message_id": mid, "task_id": tid, "triage_id": tr,
                "excerpt": excerpt, "expected_response_state": resp_state,
                "pending_deliveries": pending
            })
        })
        .collect())
}

async fn append_unnotified_waits(
    db: &mut PgConnection,
    project: &str,
    task_ids: &[String],
    in_waits: &BTreeMap<String, Vec<Value>>,
    out: &mut Vec<Value>,
) -> Result<(), ReadError> {
    if task_ids.is_empty() {
        return Ok(());
    }
    let dispatched: Vec<(Value, String)> = sqlx::query_as(
        "SELECT COALESCE(details->'wait_ids', '[]'::jsonb), COALESCE(details->>'event_kind', '')
         FROM checklist.workflow_records
         WHERE project_id=$1 AND family='wait_notice_dispatch' AND parent_id=ANY($2::text[])",
    )
    .bind(project)
    .bind(task_ids)
    .fetch_all(db)
    .await?;
    let mut notified_events: BTreeSet<(String, String)> = BTreeSet::new();
    for (ids, ev) in &dispatched {
        for wid in ids.as_array().into_iter().flatten().filter_map(Value::as_str) {
            notified_events.insert((wid.to_owned(), ev.clone()));
        }
    }
    for (target_id, waits) in in_waits {
        push_unnotified_target_waits(target_id, waits, &notified_events, out);
    }
    Ok(())
}

fn push_unnotified_target_waits(
    target_id: &str,
    waits: &[Value],
    notified_events: &BTreeSet<(String, String)>,
    out: &mut Vec<Value>,
) {
    for w in waits.iter().filter(|w| w["release_condition_met"] == true) {
        let wid = w["id"].as_str().unwrap_or("");
        let rel = w["release_event"].as_str().unwrap_or("");
        let sent = !wid.is_empty()
            && (notified_events.contains(&(wid.to_owned(), rel.to_owned()))
                || (rel == "manual" && notified_events.iter().any(|(id, _)| id == wid)));
        if sent {
            continue;
        }
        out.push(json!({
            "kind": "unnotified_released_wait",
            "wait_id": w["id"], "target_task_id": target_id,
            "waiting_task_id": w["waiter"]["task_id"], "waiting_task_key": w["waiter"]["key"],
            "waiting_session_id": w["waiter"]["session_id"],
            "release_event": w["release_event"],
            "reason": "Release condition is met and no matching wait_notice_send receipt is recorded yet."
        }));
    }
}

pub(super) async fn load_unresolved_handoffs(
    db: &mut PgConnection,
    project: &str,
    task_ids: &[String],
) -> Result<Vec<Value>, ReadError> {
    let rows = load_open_handoff_offers(db, project, task_ids).await?;
    Ok(rows
        .into_iter()
        .map(|h| {
            let stale_reason = if h.active_attempt_id.as_deref() != Some(h.from_attempt_id.as_str()) {
                Some("source_attempt_changed")
            } else if h.target_ended || !h.grant_active {
                Some("target_session_unavailable")
            } else if h.recorded_generation.is_some_and(|g| g != h.current_generation) {
                Some("target_session_generation_changed")
            } else {
                None
            };
            json!({
                "offer_id": h.offer_id, "task_id": h.task_id, "key": h.key,
                "from_attempt_id": h.from_attempt_id, "target_session_id": h.target_session_id,
                "stale": stale_reason.is_some(), "stale_reason": stale_reason
            })
        })
        .collect())
}
