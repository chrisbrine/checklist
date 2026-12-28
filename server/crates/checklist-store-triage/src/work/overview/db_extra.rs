//! Secondary indexed batch queries for `triage_overview` (CL-653).

use super::db::{
    CheckpointRow, LatestVerdictRow, OpenReviewRow, OutstandingReplyRow, OwnerDepRow,
};
use checklist_store_projects::ReadError;
use sqlx::PgConnection;
use std::collections::BTreeMap;

fn index_by_task<T>(rows: Vec<T>, key: fn(&T) -> &str) -> BTreeMap<String, T> {
    rows.into_iter().map(|r| (key(&r).to_owned(), r)).collect()
}

pub(super) async fn load_checkpoints(
    db: &mut PgConnection,
    project: &str,
    task_ids: &[String],
) -> Result<BTreeMap<String, CheckpointRow>, ReadError> {
    if task_ids.is_empty() { return Ok(BTreeMap::new()); }
    let rows: Vec<CheckpointRow> = sqlx::query_as(
        "SELECT DISTINCT ON (w.task_id) w.task_id::text, w.id::text AS checkpoint_id,
                left(COALESCE(w.details->>'progress', ''), 400) AS progress,
                w.details->>'next_step' AS next_step,
                w.details->>'next_responsible_role' AS next_responsible_role,
                w.parent_id::text AS attempt_id,
                to_char(w.created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at
         FROM checklist.workflow_records w
         WHERE w.project_id=$1 AND w.family='checkpoint' AND w.task_id=ANY($2::text[])
         ORDER BY w.task_id, w.created_at DESC, w.id DESC",
    ).bind(project).bind(task_ids).fetch_all(db).await?;
    Ok(index_by_task(rows, |r| &r.task_id))
}

pub(in crate::work) async fn load_open_reviews(
    db: &mut PgConnection,
    project: &str,
    task_ids: &[String],
) -> Result<BTreeMap<String, Vec<OpenReviewRow>>, ReadError> {
    if task_ids.is_empty() { return Ok(BTreeMap::new()); }
    let rows: Vec<OpenReviewRow> = sqlx::query_as(
        "SELECT rr.task_id::text, rr.id::text AS review_request_id, rr.gate, rr.state,
                rr.manifest_id::text,
                (SELECT a.session_id::text FROM checklist.attempts a
                 WHERE a.project_id=rr.project_id AND a.task_id=rr.task_id
                   AND a.review_request_id=rr.id AND a.phase='review' AND a.state='active'
                 LIMIT 1) AS reviewer_session_id
         FROM checklist.review_requests rr
         WHERE rr.project_id=$1 AND rr.task_id=ANY($2::text[]) AND rr.closed_at IS NULL
         ORDER BY rr.created_at ASC, rr.id ASC",
    ).bind(project).bind(task_ids).fetch_all(db).await?;
    let mut grouped: BTreeMap<String, Vec<OpenReviewRow>> = BTreeMap::new();
    for r in rows { grouped.entry(r.task_id.clone()).or_default().push(r); }
    Ok(grouped)
}

pub(super) async fn load_latest_verdicts(
    db: &mut PgConnection,
    project: &str,
    task_ids: &[String],
) -> Result<BTreeMap<String, LatestVerdictRow>, ReadError> {
    if task_ids.is_empty() { return Ok(BTreeMap::new()); }
    let rows: Vec<LatestVerdictRow> = sqlx::query_as(
        "SELECT DISTINCT ON (rv.task_id) rv.task_id::text, rv.id::text AS review_id,
                rv.manifest_id::text, rv.gate, rv.verdict, rv.details->>'blocked_on' AS blocked_on,
                to_char(rv.created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at
         FROM checklist.reviews rv
         WHERE rv.project_id=$1 AND rv.task_id=ANY($2::text[])
         ORDER BY rv.task_id, rv.created_at DESC, rv.id DESC",
    ).bind(project).bind(task_ids).fetch_all(db).await?;
    Ok(index_by_task(rows, |r| &r.task_id))
}

pub(super) async fn load_owner_deps(
    db: &mut PgConnection,
    project: &str,
    task_ids: &[String],
) -> Result<BTreeMap<String, OwnerDepRow>, ReadError> {
    if task_ids.is_empty() { return Ok(BTreeMap::new()); }
    let rows: Vec<OwnerDepRow> = sqlx::query_as(
        "SELECT t.id::text AS task_id,
                (SELECT count(*)::bigint FROM checklist.human_requests r
                 WHERE r.project_id=t.project_id AND r.task_id=t.id AND r.state='pending') AS pending_requests,
                (SELECT count(*)::bigint FROM checklist.human_requests r
                 WHERE r.project_id=t.project_id AND r.task_id=t.id AND r.state='pending' AND r.blocking) AS pending_blocking_requests,
                (SELECT count(*)::bigint FROM checklist.messages m
                 WHERE m.project_id=t.project_id AND m.task_id=t.id
                   AND m.origin='owner_verified' AND m.requires_action
                   AND m.details->'retracted' IS DISTINCT FROM 'true'::jsonb
                   AND NOT EXISTS (SELECT 1 FROM checklist.direction_dispositions d
                                   WHERE d.project_id=m.project_id AND d.task_id=m.task_id AND d.direction_id=m.id)) AS unresolved_directions
         FROM checklist.tickets t
         WHERE t.project_id=$1 AND t.id=ANY($2::text[])",
    ).bind(project).bind(task_ids).fetch_all(db).await?;
    Ok(index_by_task(rows, |r| &r.task_id))
}

pub(super) async fn load_outstanding_replies(
    db: &mut PgConnection,
    project: &str,
    task_ids: &[String],
    caller_owner: bool,
    caller_session: &str,
) -> Result<(BTreeMap<String, Vec<OutstandingReplyRow>>, bool), ReadError> {
    if task_ids.is_empty() {
        return Ok((BTreeMap::new(), false));
    }
    type Row = (String, String, String, Option<String>, serde_json::Value, String, String);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT m.task_id::text, m.id::text,
                m.details->'expected_response'->>'state',
                m.details->'expected_response'->>'responsible_role',
                COALESCE(m.details->'expected_response'->'recipients', '[]'::jsonb),
                to_char((m.created_at - interval '1 hour') AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                to_char((m.created_at + interval '1 hour') AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
         FROM checklist.messages m
         WHERE m.project_id=$1 AND m.task_id=ANY($2::text[])
           AND m.conversation_id IS NULL
           AND NOT COALESCE(m.details->'canonical_record_invalid'='true'::jsonb, false)
           AND m.details->'expected_response'->>'state' IN ('pending', 'partially_answered')
         ORDER BY m.created_at DESC, m.id DESC LIMIT 100",
    )
    .bind(project)
    .bind(task_ids)
    .fetch_all(&mut *db)
    .await?;
    let windows: Vec<(String, String, String)> = rows
        .iter()
        .map(|(_, id, _, _, _, s, e)| (id.clone(), s.clone(), e.clone()))
        .collect();
    let hidden = checklist_store_projects::checkpoint::hidden_message_ids(
        db,
        project,
        caller_owner,
        caller_session,
        &windows,
    )
    .await?;
    // Reaching the bounded query cannot establish complete coverage.
    let at_bound = rows.len() == 100;
    let mut grouped: BTreeMap<String, Vec<OutstandingReplyRow>> = BTreeMap::new();
    for (task_id, message_id, state, responsible_role, recipients, _, _) in rows {
        if !hidden.contains(&message_id) {
            grouped.entry(task_id).or_default().push(OutstandingReplyRow {
                message_id,
                state,
                responsible_role,
                recipients,
            });
        }
    }
    Ok((grouped, at_bound))
}
