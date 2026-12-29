//! Static SQL queries for actionable and filtered `session_inbox` projections (CL-646).

use super::inbox_page::{INBOX_BASE_TABLES, INBOX_MALFORMED_EXPR, INBOX_SELECTED_HEAD};
use super::*;
use std::sync::OnceLock;

static QUEUED_SQL: OnceLock<String> = OnceLock::new();
static ACKED_ATTENTION_SQL: OnceLock<String> = OnceLock::new();
static HISTORY_SQL: OnceLock<String> = OnceLock::new();

const INBOX_STALE_RECIPIENT: &str = include_str!("inbox_stale_recipient.sql");
const ACTION_FILTERS: &str = "AND d.storage_order>$7 AND ($9::text IS NULL OR d.recipient_attempt_id=$9) AND ($10::text IS NULL OR m.task_id=$10) AND ($11::text IS NULL OR COALESCE(m.triage_id,m.details->>'triage_id',d.details->>'triage_id')=$11)";
const ACTION_OUTER: &str = "ORDER BY d.storage_order ASC LIMIT $8) AS candidate ORDER BY candidate.storage_order ASC LIMIT $8) SELECT selected.storage_order,selected.project_id::text,selected.message_id::text,selected.id::text AS delivery_id,selected.malformed";
const ACTION_FROM: &str = "FROM selected JOIN checklist.deliveries d ON d.project_id=selected.project_id AND d.id=selected.id JOIN checklist.messages m ON m.project_id=selected.project_id AND m.id=selected.message_id";

fn build_action_sql(where_clause: &str) -> String {
    let recipient = INBOX_RECIPIENT.replace("{DIRECT}", "scope.project=ANY($4)");
    let joins = MESSAGE_JOINS.replace("{SUBJECT_JOINS}", SUBJECT_JOINS);
    format!(
        "{INBOX_SELECTED_HEAD} SELECT d.storage_order,d.id,d.project_id,d.message_id,d.created_at,{INBOX_MALFORMED_EXPR} {INBOX_BASE_TABLES} WHERE {where_clause} {ACTION_FILTERS} AND ({recipient}) {ACTION_OUTER},CASE WHEN NOT selected.malformed THEN {DELIVERY_FIELDS}||{ACTIVE_DELIVERY_FIELDS} END AS delivery,CASE WHEN NOT selected.malformed THEN {MESSAGE_FIELDS}||{MESSAGE_SUBJECT} END AS message,CASE WHEN NOT selected.malformed THEN m.content_source END AS content_source {ACTION_FROM} {joins} ORDER BY selected.storage_order ASC"
    )
}

pub(super) fn queued_sql() -> &'static str {
    QUEUED_SQL.get_or_init(|| {
        build_action_sql(
            "d.recipient_session_id=$2 AND d.recipient_generation=$3 AND d.project_id=scope.project AND d.state='queued'",
        )
    })
}

pub(super) fn acked_attention_sql() -> &'static str {
    ACKED_ATTENTION_SQL.get_or_init(|| {
        build_action_sql(
            "d.recipient_session_id=$2 AND d.recipient_generation=$3 AND d.project_id=scope.project AND d.state='acknowledged'
             AND ((m.requires_action AND m.origin='owner_verified' AND COALESCE(m.details->>'addressed','false')<>'true')
                  OR (m.details->'expected_response'->>'state') IN ('pending','partially_answered'))",
        )
    })
}

pub(super) fn history_sql() -> &'static str {
    HISTORY_SQL.get_or_init(|| {
        let recipient = INBOX_STALE_RECIPIENT.replace("{DIRECT}", "scope.project=ANY($4)");
        let joins = MESSAGE_JOINS.replace("{SUBJECT_JOINS}", SUBJECT_JOINS);
        format!(
            "{INBOX_SELECTED_HEAD} SELECT d.storage_order,d.id,d.project_id,d.message_id,d.created_at,{INBOX_MALFORMED_EXPR} {INBOX_BASE_TABLES} WHERE d.project_id=scope.project AND d.recipient_session_id=$2 {ACTION_FILTERS} AND ({recipient}) {ACTION_OUTER},CASE WHEN NOT selected.malformed THEN {DELIVERY_FIELDS}||{ACTIVE_DELIVERY_FIELDS} END AS delivery,CASE WHEN NOT selected.malformed THEN {MESSAGE_FIELDS}||{MESSAGE_SUBJECT} END AS message,CASE WHEN NOT selected.malformed THEN m.content_source END AS content_source {ACTION_FROM} {joins} ORDER BY selected.storage_order ASC"
        )
    })
}

#[cfg(test)]
#[test]
fn actionable_sql_queries_expand_fragments_once() {
    for sql in [queued_sql(), acked_attention_sql(), history_sql()] {
        assert!(!sql.contains("{DIRECT}") && !sql.contains("{SUBJECT_JOINS}"));
    }
}
