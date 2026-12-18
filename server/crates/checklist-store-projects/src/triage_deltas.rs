//! Shared exited-member lookup and cursor delta helpers for Triage projections (CL-653, CL-657).

use crate::ReadError;
use checklist_domain::identity::identifier_valid;
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

/// Verified caller identity and scope binding shared by Triage read projections.
#[derive(Clone, Copy)]
pub struct TriageReadCaller<'a> {
    pub session_id: &'a str,
    pub generation: i64,
    pub grant_generation: i64,
    pub authority_epoch: i64,
    pub server_id: uuid::Uuid,
    pub incarnation: uuid::Uuid,
    pub owner: bool,
}

/// Build the AEAD scope document binding a Triage cursor to caller, grant, and incarnation.
pub fn triage_cursor_scope(
    caller: TriageReadCaller<'_>,
    project: &str,
    triage_id: &str,
    kind: &str,
    page: Option<(usize, bool, Option<&str>)>,
) -> Value {
    json!({
        "kind": kind,
        "server_id": caller.server_id,
        "incarnation": caller.incarnation,
        "authority_epoch": caller.authority_epoch,
        "project_id": project,
        "grant_generation": caller.grant_generation,
        "triage_id": triage_id,
        "session_id": caller.session_id,
        "generation": caller.generation,
        "owner": caller.owner,
        "page": page
    })
}

/// Validate a required `triage_id` field for Triage read projections.
pub fn require_triage_id(args: &Value) -> Result<&str, ReadError> {
    args.get("triage_id")
        .and_then(Value::as_str)
        .filter(|s| identifier_valid(s))
        .ok_or_else(|| {
            ReadError::Rule(
                "INVALID_INPUT",
                json!({"field": "triage_id", "expected": "valid triage ID or key"}),
            )
        })
}

/// Parse an optional boolean flag with a default for Triage read projections.
pub fn parse_optional_bool(value: Option<&Value>, field: &str, default: bool) -> Result<bool, ReadError> {
    match value {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v.as_bool().ok_or_else(|| {
            ReadError::Rule("INVALID_INPUT", json!({"field": field, "expected": "boolean"}))
        }),
    }
}

/// Parse an optional bounded non-empty cursor string for Triage read projections.
pub fn optional_cursor_str<'a>(args: &'a Value, field: &str) -> Result<Option<&'a str>, ReadError> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 4000)
            .map(Some)
            .ok_or_else(|| {
                ReadError::Rule("INVALID_INPUT", json!({"field": field, "expected": "non-empty string"}))
            }),
    }
}

/// Core header fields shared by Triage read projections (`triage_overview`, `triage_parallel_suggest`, `triage_outcome`).
#[derive(sqlx::FromRow)]
pub struct TriageSummaryHeader {
    pub id: String,
    pub key: String,
    pub name: String,
    pub revision: i64,
    pub archived: bool,
    pub purpose: Option<String>,
    pub policy_revision: i64,
    pub now_epoch_us: i64,
}

/// Load a single Triage header joined with its project policy revision and current epoch.
pub async fn load_triage_summary_header(
    db: &mut PgConnection,
    project: &str,
    triage_id: &str,
) -> Result<TriageSummaryHeader, ReadError> {
    sqlx::query_as(
        "SELECT g.id::text, g.key, g.name, g.revision::bigint, g.archived,
                g.details->>'purpose' AS purpose, p.policy_revision::bigint,
                (extract(epoch FROM clock_timestamp()) * 1000000)::bigint AS now_epoch_us
         FROM checklist.triages g
         JOIN checklist.projects p ON p.id=g.project_id
         WHERE g.project_id=$1 AND g.id=$2",
    )
    .bind(project)
    .bind(triage_id)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| Error::NotFound.into())
}

/// Open handoff offer row with live target-session staleness checks.
#[derive(sqlx::FromRow)]
pub struct OpenHandoffOfferRow {
    pub offer_id: String,
    pub task_id: String,
    pub key: String,
    pub revision: i64,
    pub from_attempt_id: String,
    pub target_session_id: String,
    pub recorded_generation: Option<i64>,
    pub current_generation: i64,
    pub target_ended: bool,
    pub grant_active: bool,
    pub active_attempt_id: Option<String>,
}

/// Indexed lookup of open (`offered`) handoffs for a set of tickets in one project.
pub async fn load_open_handoff_offers(
    db: &mut PgConnection,
    project: &str,
    task_ids: &[String],
) -> Result<Vec<OpenHandoffOfferRow>, ReadError> {
    if task_ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_as(
        "SELECT h.id::text AS offer_id, h.task_id::text, t.key, h.revision::bigint,
                h.from_attempt_id::text, h.target_session_id::text,
                h.target_generation::bigint AS recorded_generation,
                COALESCE(s.authorization_generation::bigint, 0) AS current_generation,
                COALESCE(s.ended_at IS NOT NULL OR s.state NOT IN ('active','connected'), true) AS target_ended,
                COALESCE(g.revoked_at IS NULL AND g.issuer_id IS NOT NULL, false) AS grant_active,
                t.active_attempt_id::text
         FROM checklist.handoffs h
         JOIN checklist.tickets t ON t.project_id=h.project_id AND t.id=h.task_id
         LEFT JOIN checklist.sessions s ON s.id=h.target_session_id
         LEFT JOIN checklist.project_grants g ON g.project_id=h.project_id AND g.issuer_id=h.target_session_id
         WHERE h.project_id=$1 AND h.task_id=ANY($2::text[]) AND h.state='offered'
         ORDER BY h.created_at DESC, h.id DESC LIMIT 50",
    )
    .bind(project)
    .bind(task_ids)
    .fetch_all(db)
    .await?)
}

/// One exited Triage membership row used to track members that left or moved groups.
#[derive(sqlx::FromRow)]
pub struct ExitedTriageMemberRow {
    pub task_id: String,
    pub key: String,
    pub title: String,
    pub exit_reason: Option<String>,
    pub exited_at: Option<String>,
    exited_epoch_us: i64,
    pub status_category: String,
    pub status_name: String,
    current_triage_id: Option<String>,
    current_triage_key: Option<String>,
}

/// Decoded member fingerprint snapshot carried inside a scoped AEAD cursor.
pub struct SnapshotCursorState {
    pub at_epoch_us: i64,
    pub truncated: bool,
    pub members: Vec<(String, String)>,
}

impl SnapshotCursorState {
    pub fn from_value(v: &Value) -> Result<Self, ReadError> {
        let reset = || ReadError::from(Error::CursorReset);
        let at_epoch_us = v["at_epoch_us"].as_i64().ok_or_else(reset)?;
        let truncated = v["truncated"].as_bool().unwrap_or(false);
        let arr = v["members"].as_array().ok_or_else(reset)?;
        let mut members = Vec::with_capacity(arr.len());
        for pair in arr {
            let id = pair[0].as_str().ok_or_else(reset)?;
            let fp = pair[1].as_str().ok_or_else(reset)?;
            members.push((id.to_owned(), fp.to_owned()));
        }
        Ok(Self { at_epoch_us, truncated, members })
    }
}

/// Indexed lookup of exited memberships for specific prior task IDs of one Triage.
pub async fn load_exited_triage_members(
    db: &mut PgConnection,
    project: &str,
    triage_id: &str,
    prior_missing_ids: &[String],
) -> Result<Vec<ExitedTriageMemberRow>, ReadError> {
    if prior_missing_ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_as(
        "SELECT DISTINCT ON (m.task_id) m.task_id::text, t.key, t.title, m.exit_reason,
                to_char(m.exited_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS exited_at,
                (extract(epoch FROM m.exited_at) * 1000000)::bigint AS exited_epoch_us,
                s.category AS status_category, s.name AS status_name,
                cur.triage_id::text AS current_triage_id, cg.key AS current_triage_key
         FROM checklist.triage_memberships m
         JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
         JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         LEFT JOIN checklist.triage_memberships cur
           ON cur.project_id=m.project_id AND cur.task_id=m.task_id AND cur.exited_at IS NULL
         LEFT JOIN checklist.triages cg ON cg.project_id=cur.project_id AND cg.id=cur.triage_id
         WHERE m.project_id=$1 AND m.task_id=ANY($2::text[])
           AND m.triage_id=$3 AND m.exited_at IS NOT NULL AND NOT t.purged
         ORDER BY m.task_id, m.exited_at DESC, m.id DESC",
    )
    .bind(project)
    .bind(prior_missing_ids)
    .bind(triage_id)
    .fetch_all(db)
    .await?)
}

/// Format exited rows that left since `since_epoch_us` or were present in `prior_map`.
pub fn format_exited_members(
    since_epoch_us: i64,
    prior_map: &BTreeMap<&str, &str>,
    current_ids: &BTreeSet<&str>,
    exited: &[ExitedTriageMemberRow],
) -> Vec<Value> {
    exited
        .iter()
        .filter(|e| {
            !current_ids.contains(e.task_id.as_str())
                && (e.exited_epoch_us > since_epoch_us || prior_map.contains_key(e.task_id.as_str()))
        })
        .map(|e| {
            json!({
                "task_id": e.task_id, "key": e.key, "title": e.title,
                "exit_reason": e.exit_reason, "exited_at": e.exited_at,
                "status_category": e.status_category, "status_name": e.status_name,
                "current_triage_id": e.current_triage_id, "current_triage_key": e.current_triage_key
            })
        })
        .collect()
}

/// Compute changed and added member IDs against a prior snapshot map.
pub fn diff_member_fingerprints<'a>(
    since_epoch_us: i64,
    truncated: bool,
    prior_map: &BTreeMap<&str, &str>,
    items: impl Iterator<Item = (&'a str, i64, i64, &'a str)>,
) -> (BTreeSet<String>, Vec<String>) {
    let mut changed = BTreeSet::new();
    let mut added = Vec::new();
    for (task_id, joined_us, updated_us, fp) in items {
        match prior_map.get(task_id) {
            Some(old_fp) if *old_fp != fp => {
                changed.insert(task_id.to_owned());
            }
            None if !truncated || joined_us > since_epoch_us => {
                added.push(task_id.to_owned());
                changed.insert(task_id.to_owned());
            }
            None if updated_us > since_epoch_us => {
                changed.insert(task_id.to_owned());
            }
            _ => {}
        }
    }
    (changed, added)
}
