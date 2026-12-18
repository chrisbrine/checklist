//! Implementation claim verification, owner approval probes and build-id scanning for `work_submit_prepare` (CL-658).
use super::assemble::AttemptSnapshot;
use super::db::{self, AttachmentRow};
use crate::{claim, rubric};
use checklist_store_projects::{Actor, Fault, id, keys::{KeyKind, resolve_id}, project as load_project};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(super) struct ClaimContext {
    pub(super) task_id: String, pub(super) ticket: Value,
    pub(super) settings: Value, pub(super) attempt: AttemptSnapshot,
}

pub(super) async fn load_task_and_claim(
    db: &mut PgConnection, project: &str, args: &Value, actor: &Actor, owner: bool,
) -> Result<ClaimContext, Fault> {
    let raw_task = args["task_id"].as_str().ok_or_else(|| {
        Fault::Rule("INVALID_INPUT", json!({"field": "task_id", "expected": "required field"}))
    })?;
    let task_id = resolve_id(db, project, KeyKind::Task, "task_id", raw_task).await?;
    let explicit_attempt = parse_optional_attempt(args)?;
    let ticket = db::load_ticket(db, project, &task_id).await?;
    let settings = load_project(db, project).await?;
    if ticket["purged"] == true || settings["archived"] == true { return Err(Fault::code("NOT_FOUND")); }
    let attempt = verify_impl_claim(db, project, &ticket, explicit_attempt, (actor, owner)).await?;
    Ok(ClaimContext { task_id, ticket, settings, attempt })
}

fn parse_optional_attempt(args: &Value) -> Result<Option<&str>, Fault> {
    let Some(value) = args.get("attempt_id") else { return Ok(None); };
    id(value).map(Some).map_err(|_| Fault::Rule("INVALID_INPUT", json!({"field": "attempt_id", "expected": "non-empty valid identifier"})))
}

async fn verify_impl_claim(
    db: &mut PgConnection, project: &str, ticket: &Value, explicit_attempt: Option<&str>, caller: (&Actor, bool),
) -> Result<AttemptSnapshot, Fault> {
    let (actor, owner) = caller;
    let live = verify_session_binding(db, project, actor, owner).await?;
    let (task_id, active_id) = (ticket["id"].as_str().unwrap_or_default(), ticket["active_attempt_id"].as_str());
    let target_id = explicit_attempt.or(active_id).ok_or_else(|| Fault::code("STALE_CLAIM"))?;
    let attempt = load_impl_attempt(db, project, target_id).await?;
    let claim_check = claim::Claim { task: task_id, current_attempt: active_id, actor };
    match attempt.live_top(&claim_check, "implementation") {
        Ok(()) | Err(Fault::Rule("POLICY_DENIED", _)) => {}
        Err(err) => return Err(err),
    }
    if !attempt_owned_by_caller(&attempt, actor, live.as_ref()) { return Err(Fault::code("STALE_CLAIM")); }
    Ok(AttemptSnapshot { id: attempt.id, session: attempt.session, generation: attempt.generation, details: attempt.details })
}

async fn verify_session_binding(db: &mut PgConnection, project: &str, actor: &Actor, owner: bool) -> Result<Option<claim::Binding>, Fault> {
    if owner { return Ok(None); }
    let binding = db::read_binding(db, project, &actor.issuer).await?.ok_or_else(|| Fault::code("UNVERIFIED_SESSION"))?;
    if binding.generation != actor.generation || binding.principal != actor.principal { return Err(Fault::code("STALE_CLAIM")); }
    Ok(Some(binding))
}

async fn load_impl_attempt(db: &mut PgConnection, project: &str, target_id: &str) -> Result<claim::Attempt, Fault> {
    match claim::load(db, project, target_id).await {
        Ok(a) => Ok(a),
        Err(Fault::Rule("NOT_FOUND", _)) => Err(Fault::code("STALE_CLAIM")),
        Err(err) => Err(err),
    }
}

fn attempt_owned_by_caller(attempt: &claim::Attempt, actor: &Actor, live: Option<&claim::Binding>) -> bool {
    match live {
        Some(binding) => attempt.session.as_deref() == Some(&actor.issuer) && attempt.bound_to(binding),
        None => attempt.session.is_none() && attempt.principal.as_deref() == Some(&actor.principal),
    }
}

pub(super) async fn check_owner_approval(
    db: &mut PgConnection, project: &str, ticket: &Value, owner: bool,
) -> Result<bool, Fault> {
    let task = ticket["id"].as_str().unwrap_or_default();
    let probe = [json!({"item": 0, "text": "owner", "required_proof": ["owner"], "observation": "owner"})];
    match rubric::verify_owner_proofs(db, project, task, owner, &probe).await {
        Ok(()) => Ok(true),
        Err(Fault::Rule("ACCEPTANCE_EVIDENCE_MISSING", _)) => Ok(false),
        Err(err) => Err(err),
    }
}

pub(super) fn extract_build_id(row: &AttachmentRow, names_build: impl Fn(&str) -> bool) -> Option<String> {
    let explicit = row.details["build_id"].as_str().or_else(|| row.details["installed_build_id"].as_str())
        .map(str::trim).filter(|s| !s.is_empty());
    if let Some(id) = explicit && names_build(id) { return Some(id.to_owned()); }
    let text = row.details["description"].as_str().or_else(|| row.details["review_report_title"].as_str())?;
    let candidate = scan_build_token(text)?;
    names_build(candidate).then(|| candidate.to_owned())
}

fn scan_build_token(text: &str) -> Option<&str> {
    let mut words = text.split_whitespace();
    while let Some(word) = words.next() {
        let lower = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '_');
        if !matches!(lower.to_ascii_lowercase().as_str(), "build" | "build_id") { continue; }
        let cleaned = words.next()?.trim_matches(|c: char| matches!(c, ',' | ';' | '.' | ':' | ')' | '(' | '[' | ']'));
        if !cleaned.is_empty() && cleaned.len() <= 200 { return Some(cleaned); }
    }
    None
}
