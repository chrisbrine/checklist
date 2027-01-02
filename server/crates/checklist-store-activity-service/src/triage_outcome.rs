//! Authoritative Triage outcome summary and incremental delta read (`triage_outcome`, CL-657).

mod db;
mod db_unblocked;
mod format;

use checklist_domain::identity::Digest;
use checklist_store_projects::{
    ReadError,
    cursor_token::{open_json, seal_json},
    triage_deltas::{
        SnapshotCursorState, TriageReadCaller, optional_cursor_str, parse_optional_bool,
        require_triage_id, triage_cursor_scope,
    },
    waits::load_tasks_waits_map,
};
use db::load_outcome_db;
use db_unblocked::{load_newly_eligible, load_outstanding_notices, load_unresolved_handoffs};
use format::assemble_outcome;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;

/// Verified caller scope binding for `triage_outcome`.
pub type OutcomeCaller<'a> = TriageReadCaller<'a>;

struct OutcomeQuery<'a> {
    triage_id: &'a str,
    changed_only: bool,
    key: [u8; 32],
    scope: Value,
    prior: Option<SnapshotCursorState>,
    prior_ids: Vec<String>,
}

fn parse_outcome_query<'a>(
    caller: OutcomeCaller<'_>,
    project: &str,
    args: &'a Value,
    cursor_seed: &[u8],
) -> Result<OutcomeQuery<'a>, ReadError> {
    let key: [u8; 32] = Digest::hash(cursor_seed).as_bytes().try_into().expect("SHA-256 key");
    if args.get("projection").is_some_and(|v| v != "summary_v1") {
        return Err(ReadError::Rule("INVALID_INPUT", json!({"field":"projection","expected":"summary_v1"})));
    }
    let triage_id = require_triage_id(args)?;
    let changed_only = parse_optional_bool(args.get("changed_only"), "changed_only", false)?;
    let since_cursor = optional_cursor_str(args, "since_cursor")?;
    if changed_only && since_cursor.is_none() {
        return Err(ReadError::Rule("INVALID_INPUT", json!({"field": "since_cursor", "expected": "required when changed_only is true"})));
    }
    let scope = triage_cursor_scope(caller, project, triage_id, "triage_outcome_snap", None);
    let prior = since_cursor.map(|tok| SnapshotCursorState::from_value(&open_json(&key, &scope, tok)?)).transpose()?;
    let prior_ids = prior.as_ref().map(|p| p.members.iter().map(|(id, _)| id.clone()).collect()).unwrap_or_default();
    Ok(OutcomeQuery { triage_id, changed_only, key, scope, prior, prior_ids })
}

/// Return the authoritative end-of-pass outcome summary and unblocked work for one Triage.
/// Read-only: preserves accepted work closed and never manufactures verdicts or completions.
pub async fn read_triage_outcome(
    db: &mut PgConnection,
    caller: OutcomeCaller<'_>,
    project: &str,
    args: &Value,
    cursor_seed: &[u8],
) -> Result<Value, ReadError> {
    let q = parse_outcome_query(caller, project, args, cursor_seed)?;
    let loaded = load_outcome_db(db, project, q.triage_id, &q.prior_ids).await?;
    let all_ids: Vec<String> = loaded.members.iter().map(|m| m.task_id.clone()).collect();
    let done_ids: Vec<String> = loaded.members.iter().filter(|m| m.status_category == "done").map(|m| m.task_id.clone()).collect();
    let (_, mut in_waits) = load_tasks_waits_map(db, project, &all_ids).await?;
    let triage_waits = checklist_store_projects::waits::load_waits_for_target(db, project, &loaded.triage.id, false).await?;
    if !triage_waits.is_empty() {
        in_waits.insert(loaded.triage.id.clone(), triage_waits);
    }
    let done_set: BTreeSet<&str> = done_ids.iter().map(String::as_str).collect();
    let newly_eligible = load_newly_eligible(db, project, &done_ids, &in_waits, &done_set).await?;
    let notices = load_outstanding_notices(db, project, &loaded.triage.id, &all_ids, &in_waits, (caller.owner, caller.session_id)).await?;
    let handoffs = load_unresolved_handoffs(db, project, &all_ids).await?;
    let (mut result, snap_payload) = assemble_outcome(project, &loaded, q.prior.as_ref(), q.changed_only, (newly_eligible, notices, handoffs))?;
    result["snapshot_cursor"] = json!(seal_json(&q.key, &q.scope, &snap_payload)?);
    if args["projection"] == "summary_v1" {
        key_buckets(&mut result);
    }
    Ok(result)
}

fn key_buckets(result: &mut Value) {
    result["projection"] = json!("summary_v1");
    for bucket in result["buckets"].as_object_mut().expect("outcome buckets").values_mut() {
        for ticket in bucket.as_array_mut().expect("bucket entries") {
            *ticket = ticket["task_id"].take();
        }
    }
}
