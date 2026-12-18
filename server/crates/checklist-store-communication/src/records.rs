//! Read projections for persistent messages and delivery receipts.
use checklist_domain::communication::container_relay::{self, Outcome, Reason};
use checklist_store_core::Error;
use checklist_store_projects::Fault;
use serde::Serialize;
use serde_json::{Value, value::RawValue};
use sqlx::PgConnection;
use std::sync::OnceLock;

pub fn closed_status(status: &str) -> bool {
    matches!(status, "done" | "canceled" | "cancelled")
}

pub const MESSAGE_FIELDS: &str = "(m.details - 'live_copy' - 'reply_sender_grant' - 'reply_recipient_grant') || jsonb_strip_nulls(jsonb_build_object(
   'id',m.id,'project_id',m.project_id,'revision',m.revision,'body',m.body,'kind',m.kind,
   'author',m.author,'author_session_id',COALESCE(m.author_session_id::text,CASE WHEN m.author_kind='owner' THEN 'human' ELSE m.author END),
   'author_display',CASE WHEN m.author_kind='owner' THEN 'You' WHEN m.author_kind='system' THEN 'Checklist'
                       ELSE COALESCE(s.details->>'label','Worker') END,
   'task_id',m.task_id,'triage_id',m.triage_id,'epic_id',m.epic_id,'reply_to',m.reply_to,
   'conversation_id',m.conversation_id,'audience',m.audience,'requires_action',m.requires_action,
   'origin',CASE WHEN m.origin='owner_verified' THEN 'human_ui' ELSE m.origin END,
   'created_at',m.created_at,'pickup_pending',CASE WHEN m.pickup_pending THEN true END,
   'addressed',COALESCE(m.details->'addressed','false'::jsonb)))";

pub const MESSAGE_SUBJECT: &str = "jsonb_build_object('subject',jsonb_build_object(
    'kind',CASE WHEN subject.triage IS NOT NULL THEN 'triage' WHEN subject.epic IS NOT NULL THEN 'epic'
                WHEN m.task_id IS NOT NULL THEN 'ticket' ELSE 'project' END,
    'id',COALESCE(subject.triage,subject.epic,m.task_id,p.id),
    'key',CASE WHEN subject.triage IS NOT NULL THEN g.key WHEN subject.epic IS NOT NULL THEN e.key ELSE t.key END,
    'title',CASE WHEN subject.triage IS NOT NULL THEN COALESCE(g.name,'')
                 WHEN subject.epic IS NOT NULL THEN COALESCE(e.name,'')
                 WHEN m.task_id IS NOT NULL THEN COALESCE(t.title,'') ELSE p.name END,
    'project_id',p.id,'project_name',p.name))";

// Ticket-routed notes store their validated group selector in details.
pub const SUBJECT_JOINS: &str = "CROSS JOIN LATERAL (
 SELECT COALESCE(m.triage_id::text,m.details->>'triage_id') AS triage,
        COALESCE(m.epic_id::text,m.details->>'epic_id') AS epic
 ) AS subject
 LEFT JOIN checklist.triages g ON g.project_id=m.project_id AND g.id=subject.triage
 LEFT JOIN checklist.epics e ON e.project_id=m.project_id AND e.id=subject.epic";

pub const MESSAGE_JOINS: &str = "JOIN checklist.projects p ON p.id=m.project_id
 LEFT JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
 {SUBJECT_JOINS}
 LEFT JOIN checklist.sessions s ON s.id=m.author_session_id";

static MESSAGE_SQL: OnceLock<String> = OnceLock::new();

fn message_sql() -> &'static str {
    MESSAGE_SQL.get_or_init(|| {
        let joins = MESSAGE_JOINS.replace("{SUBJECT_JOINS}", SUBJECT_JOINS);
        format!(
            "SELECT {MESSAGE_FIELDS} || {MESSAGE_SUBJECT} FROM checklist.messages m {joins}
         WHERE m.project_id=$1 AND m.id=$2 AND NOT COALESCE(t.purged,false)"
        )
    })
}

pub async fn message(db: &mut PgConnection, project: &str, message: &str) -> Result<Value, Fault> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(message_sql()))
        .bind(project)
        .bind(message)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| Fault::code("NOT_FOUND"))
}

// A new adapter field is private until explicitly projected here.
pub const DELIVERY_FIELDS: &str = "jsonb_strip_nulls(jsonb_build_object(
   'id',d.id,'project_id',d.project_id,'revision',d.revision,'message_id',d.message_id,
   'recipient_session_id',d.recipient_session_id,'recipient_authorization_generation',d.recipient_generation::text,
   'recipient_attempt_id',d.recipient_attempt_id,'recipient_role',d.recipient_role,
   'state',d.state,'push_state',d.push_state,'hook_state',d.hook_state,'created_at',d.created_at,
   'updated_at',d.updated_at,'acknowledged_at',d.acknowledged_at,'external_outcome',d.external_outcome,
   'push_reason',CASE WHEN d.push_state='unavailable'
                     THEN 'Available through authenticated MCP pickup; no native acknowledgment yet.' END,
   'label',d.details->'label','triage_id',d.details->'triage_id','host_status',d.details->'host_status',
   'delivered_at',d.details->'delivered_at','addressed_at',d.details->'addressed_at',
   'host_status_at',d.details->'host_status_at','native_closure_ref',d.details->'native_closure_ref',
   'owner_disconnect_ref',d.details->'owner_disconnect_ref','fenced_at',d.details->'fenced_at',
   'resumed_from_delivery_id',d.details->'resumed_from_delivery_id',
   'relay_skipped_for_delivery_id',d.details->'relay_skipped_for_delivery_id',
   'resumed_native_closure_ref',d.details->'resumed_native_closure_ref',
   'hook_route',d.details->'hook_route','hook_written_at',d.details->'hook_written_at',
   'hook_reason',d.details->'hook_reason'))";

pub const ACTIVE_DELIVERY_FIELDS: &str = "jsonb_strip_nulls(jsonb_build_object(
   'reaction',d.details->'reaction','reaction_at',d.details->'reaction_at','disposition_id',d.details->'disposition_id'))";

pub fn raw_message(mut fields: Value, content: Option<&str>) -> Result<Box<RawValue>, Error> {
    #[derive(Serialize)]
    struct Message<'a> {
        #[serde(flatten)]
        fields: Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        content: Option<&'a RawValue>,
    }

    let content = content
        .map(serde_json::from_str::<&RawValue>)
        .transpose()
        .map_err(|_| Error::Conflict)?;
    if content.is_some() {
        fields
            .as_object_mut()
            .ok_or(Error::Conflict)?
            .remove("content");
    }
    serde_json::value::to_raw_value(&Message { fields, content }).map_err(|_| Error::Conflict)
}

pub fn route_receipt(receipt: &Value) -> Option<Value> {
    if receipt["route"] == container_relay::ROUTE {
        let outcome = match receipt["result"].as_str()? {
            "relayed" => Outcome::Relayed,
            "refused" => Outcome::Refused {
                reason: serde_json::from_value::<Reason>(receipt["reason"].clone()).ok()?,
            },
            _ => return None,
        };
        return Some(outcome.receipt());
    }
    (receipt["route"] == "codex_app_queue")
        .then(|| {
            checklist_domain::communication::delivery_timeline::sanitize_codex_receipt(receipt)
        })
        .flatten()
}

static DELIVERY_SQL: OnceLock<String> = OnceLock::new();

fn delivery_sql() -> &'static str {
    DELIVERY_SQL.get_or_init(|| {
        format!(
            "SELECT {DELIVERY_FIELDS} || {ACTIVE_DELIVERY_FIELDS} FROM checklist.deliveries d WHERE d.project_id=$1 AND d.id=$2"
        )
    })
}

pub async fn delivery(
    db: &mut PgConnection,
    project: &str,
    delivery: &str,
) -> Result<Value, Fault> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(delivery_sql()))
        .bind(project)
        .bind(delivery)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| Fault::code("NOT_FOUND"))
}

#[cfg(test)]
mod sql_tests {
    use super::*;

    #[test]
    fn record_sql_is_built_once_with_every_fragment_expanded() {
        for build in [message_sql, delivery_sql] {
            let sql = build();
            assert!(std::ptr::eq(sql, build()));
            assert!(!sql.contains("{SUBJECT_JOINS}") && !sql.contains("_FIELDS}"));
        }
        assert!(message_sql().contains(MESSAGE_SUBJECT) && message_sql().contains(SUBJECT_JOINS));
        assert!(delivery_sql().contains(DELIVERY_FIELDS));
        assert!(delivery_sql().contains(ACTIVE_DELIVERY_FIELDS));
    }
}
