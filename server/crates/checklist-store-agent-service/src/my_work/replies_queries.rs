//! Indexed queries for unread deliveries and expected replies (`my_work`, CL-643, CL-649).

use super::queries::UnreadMessage;
use checklist_domain::communication::expected_response::session_owes_reply;
use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::OnceLock;

const DELIVERY_MSG_TAIL: &str = "to_char(d.created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at,
    left(m.body, 240) AS excerpt
 FROM checklist.deliveries d
 JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id
 LEFT JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
 WHERE d.recipient_session_id=$1 AND d.recipient_generation=$2
   AND d.project_id=ANY($3::text[])";

static UNREAD_SQL: OnceLock<String> = OnceLock::new();
static OWED_SQL: OnceLock<String> = OnceLock::new();

#[derive(sqlx::FromRow)]
struct UnreadRow {
    delivery_id: String,
    message_id: String,
    project_id: String,
    task_id: Option<String>,
    task_key: Option<String>,
    task_title: Option<String>,
    triage_id: Option<String>,
    origin: String,
    kind: String,
    requires_action: bool,
    recipient_role: Option<String>,
    purpose: Option<String>,
    action_requested: Option<String>,
    expected_response: Option<Value>,
    created_at: String,
    excerpt: String,
}

pub(super) async fn load_unread_messages(
    db: &mut PgConnection,
    session_id: &str,
    generation: i64,
    project_ids: &[String],
    limit: i64,
) -> Result<Vec<UnreadMessage>, ReadError> {
    if project_ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = UNREAD_SQL.get_or_init(|| {
        format!(
            "SELECT d.id::text AS delivery_id, d.message_id::text AS message_id,
                    d.project_id::text AS project_id, m.task_id::text AS task_id,
                    t.key AS task_key, t.title AS task_title, m.triage_id::text AS triage_id,
                    CASE m.origin WHEN 'owner_verified' THEN 'human_ui' ELSE m.origin END AS origin,
                    m.kind, m.requires_action, d.recipient_role,
                    m.details->>'purpose' AS purpose, m.details->>'action_requested' AS action_requested,
                    m.details->'expected_response' AS expected_response,
                    {DELIVERY_MSG_TAIL}
               AND d.state='queued' AND d.acknowledged_at IS NULL
             ORDER BY d.created_at DESC, d.id DESC LIMIT $4"
        )
    });
    let rows: Vec<UnreadRow> = sqlx::query_as(sql.as_str())
        .bind(session_id)
        .bind(generation)
        .bind(project_ids)
        .bind((limit * 2).clamp(20, 100))
        .fetch_all(db)
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| unread_from_row(row, session_id))
        .collect())
}

fn unread_from_row(r: UnreadRow, session_id: &str) -> UnreadMessage {
    let roles: Vec<&str> = r.recipient_role.as_deref().into_iter().collect();
    let expects_reply = r
        .expected_response
        .as_ref()
        .is_some_and(|exp| session_owes_reply(exp, session_id, &roles));
    UnreadMessage {
        delivery_id: r.delivery_id, message_id: r.message_id, project_id: r.project_id,
        task_id: r.task_id, task_key: r.task_key, task_title: r.task_title, triage_id: r.triage_id,
        origin: r.origin, kind: r.kind, requires_action: r.requires_action,
        recipient_role: r.recipient_role, purpose: r.purpose, action_requested: r.action_requested,
        expects_reply, created_at: r.created_at, excerpt: r.excerpt,
    }
}

#[derive(sqlx::FromRow)]
struct OutstandingRow {
    project_id: String,
    message_id: String,
    task_id: Option<String>,
    task_key: Option<String>,
    task_title: Option<String>,
    triage_id: Option<String>,
    purpose: Option<String>,
    action_requested: Option<String>,
    expected_response: Value,
    created_at: String,
    excerpt: String,
}

#[derive(sqlx::FromRow)]
struct OwedRow {
    delivery_id: String,
    message_id: String,
    project_id: String,
    task_id: Option<String>,
    task_key: Option<String>,
    task_title: Option<String>,
    triage_id: Option<String>,
    purpose: Option<String>,
    action_requested: Option<String>,
    expected_response: Value,
    recipient_role: Option<String>,
    created_at: String,
    excerpt: String,
}

/// Messages sent by the caller that still have an open expected response (indexed on `agents_message_sender`).
pub(super) async fn load_outstanding_replies(
    db: &mut PgConnection,
    session_id: &str,
    project_ids: &[String],
    limit: i64,
) -> Result<Vec<Value>, ReadError> {
    if project_ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<OutstandingRow> = sqlx::query_as(
        "SELECT m.project_id::text AS project_id, m.id::text AS message_id,
                m.task_id::text AS task_id, t.key AS task_key, t.title AS task_title,
                COALESCE(m.triage_id, m.details->>'triage_id') AS triage_id,
                m.details->>'purpose' AS purpose,
                m.details->>'action_requested' AS action_requested,
                m.details->'expected_response' AS expected_response,
                to_char(m.created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at,
                left(m.body, 200) AS excerpt
         FROM checklist.messages m
         LEFT JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
         WHERE m.author_session_id=$1 AND m.project_id=ANY($2::text[])
           AND (m.details->'expected_response'->>'state') IN ('pending','partially_answered')
           AND (t.id IS NULL OR (NOT t.purged AND NOT t.trashed))
         ORDER BY m.created_at DESC, m.id DESC
         LIMIT $3",
    )
    .bind(session_id)
    .bind(project_ids)
    .bind(limit.clamp(1, 50))
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(format_outstanding).collect())
}

fn format_outstanding(row: OutstandingRow) -> Value {
    let pending: Vec<Value> = row.expected_response["recipients"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter(|r| r["state"] == "pending")
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let mut delivery_args = json!({"project_id": row.project_id, "message_id": row.message_id});
    if let Some(ref tid) = row.task_id {
        delivery_args["task_id"] = json!(tid);
    } else if let Some(ref tr) = row.triage_id {
        delivery_args["triage_id"] = json!(tr);
    }
    json!({
        "kind": "outstanding_reply",
        "project_id": row.project_id,
        "message_id": row.message_id,
        "task_id": row.task_id,
        "key": row.task_key,
        "title": row.task_title,
        "triage_id": row.triage_id,
        "purpose": row.purpose,
        "action_requested": row.action_requested,
        "expected_response_state": row.expected_response["state"],
        "responsible_role": row.expected_response["responsible_role"],
        "required_count": row.expected_response["required_count"],
        "answered_count": row.expected_response["answered_count"],
        "pending_recipients": pending,
        "created_at": row.created_at,
        "excerpt": row.excerpt,
        "reason": "Waiting on an expected response (acknowledgment alone does not satisfy it).",
        "next_action": {
            "tool": "message_delivery_list",
            "kind": "read",
            "arguments": delivery_args,
        }
    })
}

/// Already-acknowledged deliveries that still require a reply from the caller (`deliveries_inbox_idx`).
pub(super) async fn load_acknowledged_replies_owed(
    db: &mut PgConnection,
    session_id: &str,
    generation: i64,
    project_ids: &[String],
    limit: i64,
) -> Result<Vec<Value>, ReadError> {
    if project_ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = OWED_SQL.get_or_init(|| {
        format!(
            "SELECT d.id::text AS delivery_id, d.message_id::text AS message_id,
                    d.project_id::text AS project_id, m.task_id::text AS task_id,
                    t.key AS task_key, t.title AS task_title,
                    COALESCE(m.triage_id, m.details->>'triage_id') AS triage_id,
                    m.details->>'purpose' AS purpose, m.details->>'action_requested' AS action_requested,
                    m.details->'expected_response' AS expected_response, d.recipient_role,
                    {DELIVERY_MSG_TAIL}
               AND d.state='acknowledged'
               AND (m.details->'expected_response'->>'state') IN ('pending','partially_answered')
               AND (t.id IS NULL OR NOT t.purged)
             ORDER BY d.created_at DESC, d.id DESC LIMIT $4"
        )
    });
    let rows: Vec<OwedRow> = sqlx::query_as(sql.as_str())
    .bind(session_id)
    .bind(generation)
    .bind(project_ids)
    .bind(limit.clamp(1, 50))
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .filter(|row| {
            let roles: Vec<&str> = row.recipient_role.as_deref().into_iter().collect();
            session_owes_reply(&row.expected_response, session_id, &roles)
        })
        .map(format_owed)
        .collect())
}

fn format_owed(row: OwedRow) -> Value {
    let mut reply_args = json!({"project_id": row.project_id, "reply_to": row.message_id});
    if let Some(ref tid) = row.task_id {
        reply_args["task_id"] = json!(tid);
    } else if let Some(ref tr) = row.triage_id {
        reply_args["triage_id"] = json!(tr);
    }
    json!({
        "kind": "expected_reply",
        "priority_rank": 5,
        "project_id": row.project_id,
        "delivery_id": row.delivery_id,
        "message_id": row.message_id,
        "task_id": row.task_id,
        "key": row.task_key,
        "title": row.task_title.unwrap_or_else(|| "Expected reply".into()),
        "triage_id": row.triage_id,
        "purpose": row.purpose,
        "action_requested": row.action_requested,
        "created_at": row.created_at,
        "excerpt": row.excerpt,
        "responsible_role": row.recipient_role.as_deref().unwrap_or("recipient"),
        "reason": "Message expects a linked reply; acknowledgment alone did not satisfy it.",
        "read_route": {
            "tool": "session_inbox",
            "kind": "read",
            "arguments": {"project_id": row.project_id, "delivery_id": row.delivery_id},
        },
        "next_action": {
            "tool": "message_send",
            "kind": "command",
            "arguments": reply_args,
        }
    })
}
