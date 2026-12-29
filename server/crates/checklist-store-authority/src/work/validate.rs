//! Read-only `work_validate` preflight orchestration over single and batch writes (CL-660).
use super::{Result, StoreGeneration, attempts, directions::{self, DirectionProof, DirectionScope}};
use crate::projects::{self, Actor, Fault, ReadError, effective_policy, id, revision};
use checklist_store_review::{claim, preflight::{self, Collector, ReviewBodyCtx, SubmitBodyCtx, helpers}};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

pub struct PreflightEnv<'a> {
    pub proof: DirectionProof<'a>,
    pub verified_captures: &'a BTreeSet<String>,
    pub archive_backend: bool,
    pub contexts: &'a helpers::ContextMap,
    pub owner: bool,
}
struct Loaded { settings: Value, task: Option<String>, ticket: Option<Value>, policy: Option<Value>, attempt: Option<attempts::Attempt> }
#[derive(Clone, Copy)]
struct ReqCtx<'a> { project: &'a str, payload: &'a Value, actor: &'a Actor, env: &'a PreflightEnv<'a>, req_task: bool }

pub async fn review_targets(db: &mut PgConnection, project: &str, args: &Value) -> std::result::Result<Vec<(String, Value)>, ReadError> {
    let items: &[Value] = match args["operation"].as_str() {
        Some("review_record") => std::slice::from_ref(&args["payload"]),
        Some("batch_review_record") => args["payload"]["members"].as_array().map(Vec::as_slice).unwrap_or(&[]),
        _ => return Ok(Vec::new()),
    };
    let (mut seen, mut out) = (BTreeSet::new(), Vec::new());
    for item in items.iter().take(200) {
        let rid = match item["review_request_id"].as_str().filter(|s| !s.is_empty()) {
            Some(rid) => Some(rid.to_owned()),
            None => match item["attempt_id"].as_str().filter(|s| !s.is_empty()) {
                Some(aid) => attempts::load(db, project, aid).await.ok().and_then(|a| a.request),
                None => None,
            },
        };
        if let Some(rid) = rid && seen.insert(rid.clone()) && let Some(r) = helpers::load_request(db, project, &rid).await? {
            out.push((r.id.clone(), json!({"project_id": project, "task_id": r.task, "review_request_id": r.id, "target_manifest_id": r.manifest, "gate": r.gate})));
        }
    }
    Ok(out)
}
pub async fn run(db: &mut PgConnection, project: &str, args: &Value, actor: &Actor, env: &PreflightEnv<'_>) -> std::result::Result<Value, ReadError> {
    let (op, payload) = (helpers::parse_operation(args)?, &args["payload"]);
    if !payload.is_object() { let mut c = Collector::new(op); c.bad("payload", "object")?; return Ok(c.finish()); }
    let req = ReqCtx { project, payload, actor, env, req_task: false };
    Ok(match op {
        "work_submit" => { let mut c = Collector::new(op); validate_submit(db, req, &mut c).await?; c.finish() }
        "review_record" => { let mut c = Collector::new(op); validate_review(db, req, &mut c).await?; c.finish() }
        "batch_submit" => validate_batch(db, req, false).await?,
        _ => validate_batch(db, req, true).await?,
    })
}
async fn load_target(db: &mut PgConnection, req: ReqCtx<'_>, col: &mut Collector) -> Result<Loaded> {
    let settings = projects::project(db, req.project).await?;
    let attempt = match col.err("attempt_id", id(&req.payload["attempt_id"]))? {
        Some(aid) => col.err("attempt_id", attempts::load(db, req.project, aid).await)?,
        None => None,
    };
    let task = helpers::resolve_task_id(db, req.project, req.payload, (req.req_task, attempt.as_ref().map(|a| a.task.as_str())), col).await?;
    let ticket = helpers::load_active_ticket(db, req.project, task.as_deref(), col).await?;
    let policy = ticket.as_ref().map(|t| effective_policy(&settings["policy"], t["kind"].as_str().unwrap_or("work")));
    Ok(Loaded { settings, task, ticket, policy, attempt })
}
async fn check_claim(db: &mut PgConnection, loaded: &Loaded, req: ReqCtx<'_>, phase: &str, col: &mut Collector) -> Result<()> {
    let (is_review, before) = (phase == "review", col.error_count());
    let binding = helpers::load_caller_binding(db, req.project, req.actor, (req.env.owner, is_review), col).await?;
    if is_review && let (Some(b), Some(p)) = (&binding, &loaded.policy) && !claim::allowed(p, b, true) { col.code("session", "POLICY_DENIED")?; }
    if let Some(att) = &loaded.attempt { check_attempt_auth(db, loaded, (att, binding.as_ref()), req, (phase, col)).await?; }
    if is_review && !req.env.owner { check_independence(db, loaded, req, col).await?; }
    col.check(if is_review { "claim_and_independence" } else { "claim_authority" }, col.error_count() == before, None);
    Ok(())
}
fn attempt_is_live(loaded: &Loaded, att: &attempts::Attempt, store: StoreGeneration, phase: &str) -> bool {
    let cur = loaded.ticket.as_ref().and_then(|t| t["active_attempt_id"].as_str());
    loaded.task.as_deref() == Some(att.task.as_str()) && att.parent.is_none() && att.state == "active"
        && att.phase == phase && att.same_store(store) && cur == Some(att.id.as_str())
}
async fn check_attempt_auth(
    db: &mut PgConnection, loaded: &Loaded, (att, binding): (&attempts::Attempt, Option<&claim::Binding>),
    req: ReqCtx<'_>, (phase, col): (&str, &mut Collector),
) -> Result<()> {
    let live = attempt_is_live(loaded, att, StoreGeneration::read(db).await?, phase);
    if !live { col.code("attempt_id", "STALE_CLAIM")?; }
    col.err("attempt_id", att.policy_current())?;
    let owned = attempt_owned(att, binding, req.actor, req.env.owner);
    let tok_ok = owned && helpers::verify_claim_token(att.token_verifier.as_deref(), req.payload, req.env.owner, col);
    if live && !tok_ok {
        let same = !req.env.owner && att.session.as_deref() == Some(&req.actor.issuer) && att.principal.as_deref() == Some(&req.actor.principal);
        col.push_fault("claim_token", if same { Fault::claim_recovery_required(&att.id) } else { Fault::code("STALE_CLAIM") }, None)?;
    }
    Ok(())
}
fn attempt_owned(att: &attempts::Attempt, binding: Option<&claim::Binding>, actor: &Actor, owner: bool) -> bool {
    match binding {
        Some(b) => att.session.as_deref() == Some(&actor.issuer) && att.principal.as_deref() == Some(&b.principal)
            && att.generation == Some(b.generation) && att.details["installation"] == b.installation
            && att.details["execution_domain"] == b.domain && att.details["workspace_id"] == b.workspace
            && att.details["workspace_revision"] == b.workspace_revision,
        None if owner => att.session.is_none() && att.principal.as_deref() == Some(&actor.principal),
        None => false,
    }
}
async fn check_independence(db: &mut PgConnection, loaded: &Loaded, req: ReqCtx<'_>, col: &mut Collector) -> Result<()> {
    let mid = req.payload["target_manifest_id"].as_str().or_else(|| loaded.attempt.as_ref().and_then(|a| a.manifest.as_deref()))
        .or_else(|| loaded.ticket.as_ref().and_then(|t| t["current_manifest_id"].as_str()));
    if let Some(mid) = mid {
        col.err("session", claim::independent(db, req.project, mid, req.actor).await)?;
    } else if let Some(tid) = loaded.task.as_deref() {
        let contribs = attempts::implementation_contributors(db, req.project, tid).await?;
        if claim::contributor(db, req.project, None, &req.actor.principal, Some(&req.actor.issuer), &json!(contribs)).await? { col.code("session", "REVIEW_INDEPENDENCE")?; }
    }
    Ok(())
}
async fn check_directions(db: &mut PgConnection, loaded: &Loaded, req: ReqCtx<'_>, col: &mut Collector) -> Result<()> {
    let (Some(tid), Some(ticket)) = (loaded.task.as_deref(), loaded.ticket.as_ref()) else {
        col.unavailable("directions", "Ticket unavailable to verify owner directions and direction_cursor");
        return Ok(());
    };
    let (before, scope) = (col.error_count(), DirectionScope { project: req.project, task: tid, actor: req.actor, ticket, settings: &loaded.settings });
    if let Err(e) = directions::validate(Some(&req.env.proof), db, &scope, req.payload).await {
        let pending = matches!(&e, Fault::Rule("USER_DIRECTION_PENDING", _));
        col.push_fault("direction_cursor", e, None)?;
        if pending && req.payload.get("direction_cursor").is_some() {
            col.err("direction_cursor", directions::verify_supplied(Some(&req.env.proof), db, &scope, req.payload).await)?;
        }
    }
    col.check("directions", col.error_count() == before, None);
    Ok(())
}
async fn check_blockers(db: &mut PgConnection, loaded: &Loaded, req: ReqCtx<'_>, submit: bool, col: &mut Collector) -> Result<()> {
    let before = col.error_count();
    helpers::check_final_report(req.env.owner, req.payload, req.actor, col)?;
    if let Some(att) = &loaded.attempt {
        col.err("attempt_id", attempts::require_no_writable_children(db, req.project, att).await)?;
        if preflight::has_active_source_executions(db, req.project, &att.task, &att.id).await? { col.code("attempt_id", "SOURCE_EXECUTION_ACTIVE")?; }
    }
    helpers::check_blocking_requests(db, req.project, loaded.task.as_deref(), submit, col).await?;
    col.check("blockers_and_descendants", col.error_count() == before, None);
    Ok(())
}
async fn validate_submit(db: &mut PgConnection, req: ReqCtx<'_>, col: &mut Collector) -> Result<Option<String>> {
    let loaded = load_target(db, req, col).await?;
    check_claim(db, &loaded, req, "implementation", col).await?;
    helpers::check_submit_revisions(loaded.ticket.as_ref(), req.payload, col)?;
    check_directions(db, &loaded, req, col).await?;
    let contributors = match loaded.task.as_deref() { Some(t) => attempts::implementation_contributors(db, req.project, t).await?, None => Vec::new() };
    let att_ref = loaded.attempt.as_ref().map(|a| (a.id.as_str(), a.session.as_deref(), a.generation, &a.details));
    let ctx = SubmitBodyCtx { project: req.project, task: loaded.task.as_deref(), ticket: loaded.ticket.as_ref(), policy: loaded.policy.as_ref(), attempt: att_ref, contributors: &contributors, verified_captures: req.env.verified_captures, archive_backend: req.env.archive_backend, owner: req.env.owner };
    preflight::validate_submit_body(db, &ctx, req.payload, col).await?;
    check_blockers(db, &loaded, req, true, col).await?;
    Ok(loaded.task)
}
async fn check_review_target<'a>(db: &mut PgConnection, loaded: &Loaded, req: ReqCtx<'a>, col: &mut Collector) -> Result<(Option<&'a Value>, Option<String>)> {
    let (before, gate) = (col.error_count(), req.payload["gate"].as_str().map(str::to_owned));
    if let Some(t) = &loaded.ticket && req.payload.get("expected_revision").is_some() { col.err("expected_revision", revision(req.payload, t["revision"].as_i64().unwrap_or(1)))?; }
    let rid = req.payload["review_request_id"].as_str().or_else(|| loaded.attempt.as_ref().and_then(|a| a.request.as_deref()));
    let r = match rid { Some(rid) => helpers::load_request(db, req.project, rid).await?, None => None };
    let Some(r) = r else { col.code("review_request_id", "REVIEW_TARGET_MISMATCH")?; col.check("target_and_revisions", false, None); return Ok((None, gate)); };
    let att_t = loaded.attempt.as_ref().map(|a| (a.request.as_deref(), a.manifest.as_deref(), a.gate.as_deref()));
    helpers::check_request_fields(loaded.task.as_deref(), att_t, &r, req.payload, col)?;
    let rctx = helpers::resolve_review_ctx(loaded.ticket.as_ref(), &r, req.env.contexts, col)?;
    col.check("target_and_revisions", col.error_count() == before, None);
    Ok((rctx, Some(r.gate)))
}
async fn validate_review(db: &mut PgConnection, req: ReqCtx<'_>, col: &mut Collector) -> Result<Option<String>> {
    let loaded = load_target(db, req, col).await?;
    check_claim(db, &loaded, req, "review", col).await?;
    let (rctx, gate) = check_review_target(db, &loaded, req, col).await?;
    check_directions(db, &loaded, req, col).await?;
    let ctx = ReviewBodyCtx { project: req.project, task: loaded.task.as_deref(), ticket: loaded.ticket.as_ref(), policy: loaded.policy.as_ref(), attempt_id: loaded.attempt.as_ref().map(|a| a.id.as_str()), gate: gate.as_deref(), actor: req.actor, review_ctx: rctx };
    preflight::validate_review_body(db, &ctx, req.payload, col).await?;
    check_blockers(db, &loaded, req, false, col).await?;
    Ok(loaded.task)
}
async fn validate_batch(db: &mut PgConnection, req: ReqCtx<'_>, is_review: bool) -> Result<Value> {
    let (op, phase) = if is_review { ("batch_review_record", "review") } else { ("batch_submit", "implementation") };
    let mut col = Collector::new(op);
    let active = helpers::load_batch_active(db, req.project, req.payload, phase, &mut col).await?;
    let Some(members) = req.payload["members"].as_array().filter(|m| !m.is_empty() && m.len() <= 200) else { col.bad("members", "non-empty array of at most 200 member payloads")?; return Ok(col.finish()); };
    let (seen_t, mem_ok) = validate_batch_members(db, req, members, active.as_ref(), is_review, &mut col).await?;
    helpers::verify_batch_completeness(active.as_ref(), &seen_t, mem_ok, &mut col)?;
    Ok(col.finish())
}
async fn validate_batch_members(db: &mut PgConnection, req: ReqCtx<'_>, members: &[Value], active: Option<&BTreeMap<String, String>>, is_review: bool, col: &mut Collector) -> Result<(BTreeSet<String>, bool)> {
    let (mut seen_a, mut seen_t, mut mem_ok) = (BTreeSet::new(), BTreeSet::new(), true);
    let member_op = if is_review { "review_record" } else { "work_submit" };
    for (i, m) in members.iter().enumerate() {
        let (mut mc, mreq) = (Collector::new(member_op), ReqCtx { payload: m, req_task: false, ..req });
        let tid = if is_review { validate_review(db, mreq, &mut mc).await? } else { validate_submit(db, mreq, &mut mc).await? };
        mem_ok &= helpers::check_batch_member(active, (i, m, tid.as_deref()), (&mut seen_a, &mut seen_t), col)?;
        col.merge_member(&format!("members[{i}]."), mc);
    }
    Ok((seen_t, mem_ok))
}
