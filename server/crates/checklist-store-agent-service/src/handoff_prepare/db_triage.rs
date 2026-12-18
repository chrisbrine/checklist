//! Indexed PostgreSQL Triage and handoff-history loaders for `work_handoff_prepare` (CL-656).

use super::db::{AttemptRow, TriageHandoffFacts};
use checklist_store_core::Error;
use checklist_store_projects::{ReadError, context::pins};
use serde_json::{Value, json};
use sqlx::PgConnection;

type OfferRow = (String, i64, String, String, String, Option<i64>, Option<String>, Option<String>, i64, bool, bool);

pub(super) async fn load_handoff_offers(
    db: &mut PgConnection,
    project: &str,
    task_id: &str,
    active: Option<&AttemptRow>,
) -> Result<Vec<Value>, ReadError> {
    let rows: Vec<OfferRow> = sqlx::query_as(
        "SELECT h.id::text, h.revision::bigint, h.state, h.from_attempt_id::text,
                h.target_session_id::text, h.target_generation::bigint, h.accepted_attempt_id::text,
                to_char(h.created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                COALESCE(s.authorization_generation::bigint, 0),
                COALESCE(s.ended_at IS NOT NULL OR s.state NOT IN ('active','connected'), true),
                COALESCE(g.revoked_at IS NULL AND g.issuer_id IS NOT NULL, false)
         FROM checklist.handoffs h
         LEFT JOIN checklist.sessions s ON s.id=h.target_session_id
         LEFT JOIN checklist.project_grants g ON g.project_id=h.project_id AND g.issuer_id=h.target_session_id
         WHERE h.project_id=$1 AND h.task_id=$2
         ORDER BY h.created_at DESC, h.id DESC LIMIT 20",
    )
    .bind(project)
    .bind(task_id)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| format_offer(r, active))
        .collect())
}

fn format_offer(r: OfferRow, active: Option<&AttemptRow>) -> Value {
    let transfer_kind = match r.2.as_str() {
        "offered" => "proposed_transfer",
        "accepted" => "accepted_transfer",
        "withdrawn" => "withdrawn_transfer",
        other => other,
    };
    let stale_reason = if r.2 != "offered" {
        None
    } else if active.map(|a| a.id.as_str()) != Some(r.3.as_str()) {
        Some("source_attempt_ended_or_replaced")
    } else if r.9 || !r.10 {
        Some("target_session_unavailable")
    } else if r.5.is_some_and(|g| g != r.8) {
        Some("target_session_restarted_generation_changed")
    } else {
        None
    };
    json!({
        "offer_id": r.0, "revision": r.1, "state": r.2, "transfer_kind": transfer_kind,
        "from_attempt_id": r.3, "target_session_id": r.4, "target_generation": r.5,
        "current_target_generation": r.8, "accepted_attempt_id": r.6,
        "created_at": r.7, "stale": stale_reason.is_some(), "stale_reason": stale_reason
    })
}

type TakeoverRow = (String, Option<String>, Option<String>, Option<String>, Option<String>);
type TriageMetaRow = (String, String, String, i64, bool, Option<String>);
type OrchRow = (String, String, i64, String, Option<String>);
type TriageMemberRow = (String, String, String, String, Option<String>);

pub(super) async fn load_takeovers(
    db: &mut PgConnection,
    project: &str,
    task_id: &str,
) -> Result<Vec<Value>, ReadError> {
    let rows: Vec<TakeoverRow> = sqlx::query_as(
        "SELECT id::text, session_id::text, details->>'takeover_from_attempt_id', details->>'takeover_reason',
                to_char(started_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
         FROM checklist.attempts
         WHERE project_id=$1 AND task_id=$2 AND details->>'takeover_from_attempt_id' IS NOT NULL
         ORDER BY started_at DESC, id DESC LIMIT 10",
    )
    .bind(project)
    .bind(task_id)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, sess, from, reason, created_at)| {
            json!({"transfer_kind": "takeover", "attempt_id": id, "session_id": sess, "from_attempt_id": from, "reason": reason, "created_at": created_at})
        })
        .collect())
}

pub(super) async fn load_ticket_triage(
    db: &mut PgConnection,
    project: &str,
    task_id: &str,
) -> Result<Option<Value>, ReadError> {
    let row: Option<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT g.id::text, g.key, g.name, o.session_id::text
         FROM checklist.triage_memberships m
         JOIN checklist.triages g ON g.project_id=m.project_id AND g.id=m.triage_id
         LEFT JOIN checklist.triage_orchestrations o
           ON o.project_id=g.project_id AND o.triage_id=g.id AND o.ended_at IS NULL
         WHERE m.project_id=$1 AND m.task_id=$2 AND m.exited_at IS NULL LIMIT 1",
    )
    .bind(project)
    .bind(task_id)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|(id, key, name, orch)| {
        json!({"triage_id": id, "key": key, "name": name, "orchestrator_session_id": orch})
    }))
}

pub(super) async fn load_triage_facts(
    db: &mut PgConnection,
    project: &str,
    triage_id: &str,
    settings: &Value,
    caller: (bool, &str),
) -> Result<TriageHandoffFacts, ReadError> {
    let (id, triage, orchestration, member_rows) = load_triage_header_and_members(db, project, triage_id).await?;
    let task_ids: Vec<String> = member_rows.iter().map(|r| r.0.clone()).collect();
    let open_directions = load_triage_directions(db, project, &id).await?;
    let unanswered_messages = load_triage_unanswered(db, project, &id, caller).await?;
    let pending_handoffs = load_triage_pending_handoffs(db, project, &task_ids).await?;
    let members = member_rows
        .into_iter()
        .map(|(tid, k, title, cat, holder)| {
            json!({"task_id": tid, "key": k, "title": title, "status_category": cat, "holder_session_id": holder})
        })
        .collect();
    Ok(TriageHandoffFacts {
        triage, orchestration, members, decisions: json!(pins(settings)?),
        open_directions, unanswered_messages, pending_handoffs,
        policy: checklist_store_projects::effective_policy(&settings["policy"], "work"),
    })
}

async fn load_triage_header_and_members(
    db: &mut PgConnection,
    project: &str,
    triage_id: &str,
) -> Result<(String, Value, Option<Value>, Vec<TriageMemberRow>), ReadError> {
    let tr: Option<TriageMetaRow> = sqlx::query_as(
        "SELECT id::text, key, name, revision::bigint, archived, details->>'purpose'
         FROM checklist.triages WHERE project_id=$1 AND id=$2",
    ).bind(project).bind(triage_id).fetch_optional(&mut *db).await?;
    let Some((id, key, name, rev, archived, purpose)) = tr else {
        return Err(Error::NotFound.into());
    };
    let orch: Option<OrchRow> = sqlx::query_as(
        "SELECT id::text, session_id::text, authorization_generation::bigint, state, details->>'progress'
         FROM checklist.triage_orchestrations
         WHERE project_id=$1 AND triage_id=$2 AND ended_at IS NULL LIMIT 1",
    ).bind(project).bind(&id).fetch_optional(&mut *db).await?;
    let member_rows: Vec<TriageMemberRow> = sqlx::query_as(
        "SELECT t.id::text, t.key, t.title, s.category, a.session_id::text
         FROM checklist.triage_memberships m
         JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
         JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         LEFT JOIN checklist.attempts a ON a.project_id=t.project_id AND a.id=t.active_attempt_id AND a.state='active'
         WHERE m.project_id=$1 AND m.triage_id=$2 AND m.exited_at IS NULL AND NOT t.purged
         ORDER BY m.joined_at ASC, t.key ASC LIMIT 100",
    ).bind(project).bind(&id).fetch_all(&mut *db).await?;
    let triage = json!({"id": id, "key": key, "name": name, "revision": rev, "archived": archived, "purpose": purpose});
    let orchestration = orch.map(|(oid, sid, generation, state, prog)| {
        json!({"orchestration_id": oid, "session_id": sid, "authorization_generation": generation, "state": state, "progress": prog})
    });
    Ok((id, triage, orchestration, member_rows))
}

async fn load_triage_directions(
    db: &mut PgConnection,
    project: &str,
    triage_id: &str,
) -> Result<Vec<Value>, ReadError> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT id::text, left(body, 400) FROM checklist.messages
         WHERE project_id=$1 AND triage_id=$2 AND origin='owner_verified' AND requires_action
           AND details->'retracted' IS DISTINCT FROM 'true'::jsonb
         ORDER BY created_at DESC LIMIT 20",
    )
    .bind(project)
    .bind(triage_id)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(|(id, body)| json!({"message_id": id, "excerpt": body})).collect())
}

async fn load_triage_unanswered(
    db: &mut PgConnection,
    project: &str,
    triage_id: &str,
    (caller_owner, caller_session): (bool, &str),
) -> Result<Vec<Value>, ReadError> {
    type Row = (String, String, Option<String>, String, String);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT m.id::text, left(m.body, 300), m.details->'expected_response'->>'state',
                to_char((m.created_at - interval '1 hour') AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                to_char((m.created_at + interval '1 hour') AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
         FROM checklist.messages m
         WHERE m.project_id=$1 AND m.triage_id=$2
           AND m.conversation_id IS NULL
           AND NOT COALESCE(m.details->'canonical_record_invalid'='true'::jsonb, false)
           AND m.details->'expected_response'->>'state' IN ('pending','partially_answered')
         ORDER BY m.created_at DESC LIMIT 20",
    )
    .bind(project)
    .bind(triage_id)
    .fetch_all(&mut *db)
    .await?;
    let windows: Vec<(String, String, String)> = rows.iter().map(|r| (r.0.clone(), r.3.clone(), r.4.clone())).collect();
    let hidden = checklist_store_projects::checkpoint::hidden_message_ids(db, project, caller_owner, caller_session, &windows).await?;
    Ok(rows
        .into_iter()
        .filter(|r| !hidden.contains(&r.0))
        .map(|(id, body, st, _, _)| json!({"message_id": id, "excerpt": body, "expected_response_state": st}))
        .collect())
}

async fn load_triage_pending_handoffs(
    db: &mut PgConnection,
    project: &str,
    task_ids: &[String],
) -> Result<Vec<Value>, ReadError> {
    let rows = checklist_store_projects::triage_deltas::load_open_handoff_offers(db, project, task_ids).await?;
    Ok(rows
        .into_iter()
        .take(30)
        .map(|h| {
            json!({"offer_id": h.offer_id, "task_id": h.task_id, "target_session_id": h.target_session_id, "revision": h.revision, "transfer_kind": "proposed_transfer"})
        })
        .collect())
}
