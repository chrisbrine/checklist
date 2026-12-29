//! Shared read-only target, batch, claim-token and review-request helpers for `work_validate` (CL-660).

use super::{Collector, has_blocking_requests, load_ticket, read_binding};
use crate::{claim, evidence_target};
use checklist_store_projects::{
    Actor, Fault, id,
    keys::{self, KeyKind},
    revision,
};
use ring::hmac;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

type Result<T> = std::result::Result<T, Fault>;
pub type ContextMap = BTreeMap<String, std::result::Result<Value, (&'static str, Value)>>;

#[derive(sqlx::FromRow)]
pub struct ReqRow {
    pub id: String,
    pub task: String,
    pub manifest: String,
    pub gate: String,
    pub state: String,
}

#[derive(sqlx::FromRow)]
struct BatchRow {
    id: String,
    revision: i64,
    phase: String,
    digest: String,
}

pub async fn load_request(db: &mut PgConnection, project: &str, rid: &str) -> Result<Option<ReqRow>> {
    Ok(sqlx::query_as("SELECT id::text, task_id::text AS task, manifest_id::text AS manifest, gate, state FROM checklist.review_requests WHERE project_id=$1 AND id=$2")
        .bind(project).bind(rid).fetch_optional(db).await?)
}

async fn load_batch_row(db: &mut PgConnection, project: &str, bid: &str) -> Result<Option<BatchRow>> {
    Ok(sqlx::query_as("SELECT id::text, revision::bigint, phase, encode(digest,'hex') AS digest FROM checklist.batches WHERE project_id=$1 AND id=$2")
        .bind(project).bind(bid).fetch_optional(db).await?)
}

async fn load_batch_attempts(db: &mut PgConnection, project: &str, b: &BatchRow, phase: &str) -> Result<Vec<(String, String)>> {
    Ok(sqlx::query_as("SELECT id::text, task_id::text FROM checklist.attempts WHERE project_id=$1 AND details->>'batch_id'=$2 AND details->>'batch_digest'=$3 AND phase=$4 AND state='active'")
        .bind(project).bind(&b.id).bind(&b.digest).bind(phase).fetch_all(db).await?)
}

pub fn parse_operation(args: &Value) -> Result<&'static str> {
    match args["operation"].as_str() {
        Some("work_submit") => Ok("work_submit"),
        Some("batch_submit") => Ok("batch_submit"),
        Some("review_record") => Ok("review_record"),
        Some("batch_review_record") => Ok("batch_review_record"),
        _ => Err(Fault::Rule("INVALID_INPUT", json!({"field":"operation","expected":"work_submit, batch_submit, review_record, or batch_review_record"}))),
    }
}

pub async fn load_batch_active(db: &mut PgConnection, project: &str, payload: &Value, phase: &str, col: &mut Collector) -> Result<Option<BTreeMap<String, String>>> {
    let Some(bid) = col.err("batch_id", id(&payload["batch_id"]))? else {
        col.check("batch_header", false, None);
        col.unavailable("batch_members", "Batch header unavailable to verify active batch membership");
        return Ok(None);
    };
    let Some(b) = load_batch_row(db, project, bid).await? else {
        col.code("batch_id", "NOT_FOUND")?;
        col.check("batch_header", false, None);
        col.unavailable("batch_members", "Batch header unavailable to verify active batch membership");
        return Ok(None);
    };
    col.set_revision(b.revision);
    let hb = col.error_count();
    col.err("expected_revision", revision(payload, b.revision))?;
    if b.phase != phase { col.code("batch_id", "INVALID_TRANSITION")?; }
    col.check("batch_header", col.error_count() == hb, None);
    Ok(Some(load_batch_attempts(db, project, &b, phase).await?.into_iter().collect()))
}

pub fn verify_batch_completeness(active: Option<&BTreeMap<String, String>>, seen_t: &BTreeSet<String>, mut mem_ok: bool, col: &mut Collector) -> Result<()> {
    let Some(active) = active else { return Ok(()) };
    let expected: BTreeSet<&str> = active.values().map(String::as_str).collect();
    let got: BTreeSet<&str> = seen_t.iter().map(String::as_str).collect();
    if got != expected {
        mem_ok = false;
        col.code("members", "REVISION_CONFLICT")?;
    }
    col.check("batch_members", mem_ok, None);
    Ok(())
}

pub fn check_batch_member(
    active: Option<&BTreeMap<String, String>>, (i, m, tid): (usize, &Value, Option<&str>),
    (seen_a, seen_t): (&mut BTreeSet<String>, &mut BTreeSet<String>), col: &mut Collector,
) -> Result<bool> {
    let (before, Some(aid)) = (col.error_count(), m["attempt_id"].as_str().filter(|s| !s.is_empty())) else { return Ok(false) };
    if !seen_a.insert(aid.to_owned()) { col.code(&format!("members[{i}].attempt_id"), "REVISION_CONFLICT")?; }
    if let Some(t) = tid && !seen_t.insert(t.to_owned()) { col.code(&format!("members[{i}].task_id"), "REVISION_CONFLICT")?; }
    if let Some(map) = active && map.get(aid).is_none_or(|t| tid.is_some_and(|x| x != t)) {
        col.code(&format!("members[{i}].attempt_id"), "STALE_CLAIM")?;
    }
    Ok(col.error_count() == before)
}

pub async fn resolve_task_id(db: &mut PgConnection, project: &str, payload: &Value, (req_task, fallback): (bool, Option<&str>), col: &mut Collector) -> Result<Option<String>> {
    if payload.get("task_id").is_some() {
        let Some(raw) = col.err("task_id", id(&payload["task_id"]))? else { return Ok(None) };
        return col.err("task_id", keys::resolve_id(db, project, KeyKind::Task, "task_id", raw).await);
    }
    if req_task { col.bad("task_id", "non-empty task_id")?; }
    Ok(fallback.map(str::to_owned))
}

pub async fn load_active_ticket(db: &mut PgConnection, project: &str, task: Option<&str>, col: &mut Collector) -> Result<Option<Value>> {
    let Some(tid) = task else { return Ok(None) };
    let mut ticket = col.err("task_id", load_ticket(db, project, tid).await)?;
    if ticket.as_ref().is_some_and(|t| t["purged"] == true) {
        col.code("task_id", "NOT_FOUND")?;
        ticket = None;
    }
    if let Some(rev) = ticket.as_ref().and_then(|t| t["revision"].as_i64()) { col.set_revision(rev); }
    Ok(ticket)
}

pub async fn load_caller_binding(db: &mut PgConnection, project: &str, actor: &Actor, (owner, is_review): (bool, bool), col: &mut Collector) -> Result<Option<claim::Binding>> {
    if owner {
        if is_review { col.code("session", "HUMAN_CHANNEL_REQUIRED")?; }
        return Ok(None);
    }
    match read_binding(db, project, &actor.issuer).await? {
        Some(b) if b.principal == actor.principal && b.generation == actor.generation => Ok(Some(b)),
        Some(_) => { col.code("session", "STALE_CLAIM")?; Ok(None) }
        None => { col.code("session", "UNVERIFIED_SESSION")?; Ok(None) }
    }
}

pub fn verify_claim_token(verifier: Option<&[u8]>, payload: &Value, owner: bool, col: &mut Collector) -> bool {
    let absent = payload.get("claim_token").is_none();
    let tok = checklist_store_core::effective_claim_token(payload["claim_token"].as_str(), owner && absent);
    if absent && tok.is_none() {
        col.unavailable("claim_token", "claim_token omitted from preflight payload; real write verifies ephemeral claim token");
        return true;
    }
    let ok = match (tok.as_deref(), verifier) {
        (Some(s), Some(v)) if s.len() == 64 => hmac::verify(&hmac::Key::new(hmac::HMAC_SHA256, s.as_bytes()), b"checklist.work.claim.v1", v).is_ok(),
        _ => false,
    };
    col.check("claim_token", ok, (!ok).then_some("claim_token_mismatch"));
    ok
}

pub fn check_submit_revisions(ticket: Option<&Value>, payload: &Value, col: &mut Collector) -> Result<()> {
    let Some(t) = ticket else {
        col.unavailable("revisions", "Ticket unavailable to verify revision and acceptance_revision");
        return Ok(());
    };
    let before = col.error_count();
    if payload.get("expected_revision").is_some() {
        col.err("expected_revision", revision(payload, t["revision"].as_i64().unwrap_or(1)))?;
    }
    col.err("acceptance_revision", evidence_target::require_acceptance_revision(payload, t["acceptance_revision"].as_i64().unwrap_or(1)))?;
    col.check("revisions", col.error_count() == before, None);
    Ok(())
}

pub fn check_final_report(owner: bool, payload: &Value, actor: &Actor, col: &mut Collector) -> Result<()> {
    if owner && payload.get("final_report").is_some() {
        return col.code("final_report", "HUMAN_CHANNEL_REQUIRED");
    }
    col.err("final_report", claim::final_report(payload, actor))?;
    Ok(())
}

pub async fn check_blocking_requests(db: &mut PgConnection, project: &str, task: Option<&str>, submit: bool, col: &mut Collector) -> Result<()> {
    if submit && let Some(tid) = task && has_blocking_requests(db, project, tid).await? {
        col.push("human_requests", "warning", "BLOCKING_REQUEST_EXISTS",
            "Open blocking human request exists on this ticket; submission may succeed but completion remains blocked.", json!({}));
    }
    Ok(())
}

pub fn resolve_review_ctx<'a>(ticket: Option<&Value>, r: &ReqRow, contexts: &'a ContextMap, col: &mut Collector) -> Result<Option<&'a Value>> {
    if r.gate == "human_approval" {
        col.code("gate", "HUMAN_CHANNEL_REQUIRED")?;
        return Ok(None);
    }
    match contexts.get(&r.id) {
        Some(Ok(ctx)) => Ok(Some(ctx)),
        Some(Err((c, d))) if !(r.state != "active" && *c == "REVIEW_TARGET_MISMATCH" && *d == json!({})) => {
            col.push_fault("target_manifest_id", Fault::Rule(c, d.clone()), None)?;
            Ok(None)
        }
        None if ticket.is_some_and(|t| t["current_manifest_id"] != r.manifest) => {
            col.code("target_manifest_id", "REVIEW_TARGET_MISMATCH")?;
            Ok(None)
        }
        _ => Ok(None),
    }
}

fn matches_attempt_target(att_target: (Option<&str>, Option<&str>, Option<&str>), r: &ReqRow) -> bool {
    att_target == (Some(r.id.as_str()), Some(r.manifest.as_str()), Some(r.gate.as_str()))
}

pub fn check_request_fields(task: Option<&str>, att_target: Option<(Option<&str>, Option<&str>, Option<&str>)>, r: &ReqRow, payload: &Value, col: &mut Collector) -> Result<()> {
    if task != Some(r.task.as_str()) || r.state != "active" || payload["review_request_id"] != r.id {
        col.code("review_request_id", "REVIEW_TARGET_MISMATCH")?;
    }
    if payload["target_manifest_id"] != r.manifest { col.code("target_manifest_id", "REVIEW_TARGET_MISMATCH")?; }
    if payload["gate"] != r.gate { col.code("gate", "REVIEW_TARGET_MISMATCH")?; }
    if att_target.is_some_and(|t| !matches_attempt_target(t, r)) {
        col.code("attempt_id", "REVIEW_TARGET_MISMATCH")?;
    }
    Ok(())
}
