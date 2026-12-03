//! Exact requests, immutable submission publication and review context.

use super::validation::array;
use super::{Result, Review, actor, attempts, directions, evidence, input, policy_for, text};
use crate::{
    Error,
    authority::{self, Subject},
    projects::{Fault, ReadError, id, new_id, revision},
};
use checklist_domain::{identity::Digest, triages::WorkEvent};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;

#[derive(sqlx::FromRow)]
pub(super) struct Manifest {
    pub id: String,
    pub attempt: Option<String>,
    pub digest: Vec<u8>,
    pub acceptance_revision: i64,
    pub details: Value,
}

#[derive(sqlx::FromRow)]
pub(super) struct Request {
    pub id: String,
    pub task: String,
    pub manifest: String,
    pub gate: String,
    pub state: String,
    pub revision: i64,
    pub details: Value,
}

impl Request {
    fn view(&self, project: &str) -> Value {
        let mut value = self.details.clone();
        value["id"] = json!(self.id);
        value["project_id"] = json!(project);
        value["task_id"] = json!(self.task);
        value["manifest_id"] = json!(self.manifest);
        value["gate"] = json!(self.gate);
        value["state"] = json!(self.state);
        value["revision"] = json!(self.revision);
        value
    }
}

impl Manifest {
    pub(super) fn gates(&self) -> Result<Vec<&str>> {
        input(array(&self.details, "required_gates", 100))?
            .iter()
            .map(|gate| input(super::validation::text(gate, 100)))
            .collect::<Result<_>>()
    }

    fn view(&self, project: &str, task: &str) -> Result<Value> {
        let mut value = self.details.clone();
        value["id"] = json!(self.id);
        value["attempt_id"] = json!(self.attempt);
        value["project_id"] = json!(project);
        value["task_id"] = json!(task);
        value["acceptance_revision"] = json!(self.acceptance_revision);
        value["digest"] = json!(Digest::from_slice(&self.digest).map_err(|_| Error::Conflict)?);
        Ok(value)
    }
}

pub(super) async fn load_manifest(
    db: &mut PgConnection,
    work: &Review<'_>,
    target: &str,
) -> Result<Manifest> {
    if work.ticket["current_manifest_id"] != target {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    let manifest: Manifest = sqlx::query_as(
        "SELECT id::text,attempt_id::text AS attempt,digest::bytea,acceptance_revision::bigint,details
         FROM checklist.manifests WHERE project_id=$1 AND task_id=$2 AND id=$3",
    ).bind(work.project).bind(work.task).bind(target).fetch_optional(&mut *db).await?
        .ok_or_else(|| Fault::code("REVIEW_TARGET_MISMATCH"))?;
    if work.ticket["acceptance_revision"].as_i64().unwrap_or(1) != manifest.acceptance_revision {
        return Err(Fault::code("EVIDENCE_STALE"));
    }
    evidence::check_target(db, work, &manifest).await?;
    Ok(manifest)
}

pub(super) async fn load_request(db: &mut PgConnection, p: &str, request: &str) -> Result<Request> {
    sqlx::query_as(
        "SELECT id::text,task_id::text AS task,manifest_id::text AS manifest,gate,state,revision::bigint,details
         FROM checklist.review_requests WHERE project_id=$1 AND id=$2",
    ).bind(p).bind(request).fetch_optional(db).await?.ok_or_else(|| Fault::code("REVIEW_TARGET_MISMATCH"))
}

pub async fn request_view(
    db: &mut PgConnection,
    p: &str,
    request: &str,
) -> std::result::Result<Value, ReadError> {
    let request = load_request(db, p, request).await?;
    Ok(request.view(p))
}

pub(super) async fn review_claim(
    db: &mut PgConnection,
    work: &Review<'_>,
    args: &Value,
    selectors: bool,
) -> Result<(attempts::Attempt, Request, Manifest)> {
    let attempt = attempts::authenticate(db, work, args, "review").await?;
    let (request, manifest) = review_target(db, work, args, &attempt, selectors).await?;
    Ok((attempt, request, manifest))
}

pub(super) async fn review_target(
    db: &mut PgConnection,
    work: &Review<'_>,
    args: &Value,
    attempt: &attempts::Attempt,
    selectors: bool,
) -> Result<(Request, Manifest)> {
    let request = load_request(
        db,
        work.project,
        attempt
            .request
            .as_deref()
            .ok_or_else(|| Fault::code("REVIEW_TARGET_MISMATCH"))?,
    )
    .await?;
    if request.task != work.task
        || request.state != "active"
        || Some(request.gate.as_str()) != attempt.gate.as_deref()
        || Some(request.manifest.as_str()) != attempt.manifest.as_deref()
        || (selectors
            && (args["review_request_id"] != request.id
                || args["target_manifest_id"] != request.manifest
                || args["gate"] != request.gate))
    {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    if request.gate == "human_approval" {
        return Err(Fault::code("HUMAN_CHANNEL_REQUIRED"));
    }
    let binding = attempts::authorized(db, work.project, &work.actor)
        .await?
        .ok_or_else(|| Fault::code("HUMAN_CHANNEL_REQUIRED"))?;
    let effective = policy_for(&work.ticket, &work.settings["policy"]);
    if !attempts::allowed(&effective, &binding, true) {
        return Err(Fault::code("POLICY_DENIED"));
    }
    let manifest = load_manifest(db, work, &request.manifest).await?;
    attempts::independent(
        db,
        work.project,
        &manifest.id,
        &work.actor,
        &binding.installation,
    )
    .await?;
    Ok((request, manifest))
}

/// Extra evidence checks for the authority claim, run after its work fences
/// and inside the same transaction as the active-attempt update.
pub async fn validate_claim_target(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    subject: &Subject<'_>,
) -> std::result::Result<(), ReadError> {
    validate_claim_target_with_archives(db, p, args, subject, &super::Archives::default()).await
}

pub(crate) async fn validate_claim_target_with_archives(
    db: &mut PgConnection, p: &str, args: &Value, subject: &Subject<'_>, archives: &super::Archives,
) -> std::result::Result<(), ReadError> {
    let fallback;
    let task = if let Some(task) = args.get("task_id") {
        id(task)?
    } else {
        fallback = crate::tickets::task_ref(db, p, text(args, "key", 512)?).await?;
        id(&fallback["id"])?
    };
    let mut work = Review::load(db, p, task, actor(subject)).await?;
    work.write = true;
    work.archives = archives.clone();
    let request = load_request(db, p, id(&args["review_request_id"])?).await?;
    if request.task != task
        || request.manifest != args["target_manifest_id"]
        || request.gate != args["gate"]
        || request.state != "queued"
    {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH").into());
    }
    if request.gate == "human_approval" {
        return Err(Fault::code("HUMAN_CHANNEL_REQUIRED").into());
    }
    load_manifest(db, &work, &request.manifest).await?;
    Ok(())
}

pub(crate) async fn validate_takeover_target(
    db: &mut PgConnection,
    project: &str,
    attempt: &str,
    subject: &Subject<'_>,
    archives: &super::Archives,
) -> std::result::Result<(), ReadError> {
    let attempt = attempts::load(db, project, attempt).await?;
    let mut work = Review::load(db, project, &attempt.task, actor(subject)).await?;
    work.write = true;
    work.archives = archives.clone();
    attempt.live_top(&work, "review")?;
    let request = load_request(
        db,
        project,
        attempt.request.as_deref().ok_or(Error::Conflict)?,
    )
    .await?;
    if request.task != attempt.task
        || Some(request.manifest.as_str()) != attempt.manifest.as_deref()
        || Some(request.gate.as_str()) != attempt.gate.as_deref()
        || request.state != "active"
    {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH").into());
    }
    load_manifest(db, &work, &request.manifest).await?;
    Ok(())
}

/// Produce scoped review inputs with fresh evidence and policy. Preparation
/// never enrolls a reviewer or takes a claim.
pub async fn prepare_review(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    subject: &Subject<'_>,
) -> std::result::Result<Value, ReadError> {
    prepare_review_with_archives(db, p, args, subject, &super::Archives::default()).await
}

pub(crate) async fn prepare_review_with_archives(
    db: &mut PgConnection, p: &str, args: &Value, subject: &Subject<'_>, archives: &super::Archives,
) -> std::result::Result<Value, ReadError> {
    let request = id(&args["review_request_id"])?;
    let task = id(&args["task_id"])?;
    let provider = text(args, "provider", 40)?;
    let mut prepared = context_with_archives(db, p, request, args, subject, archives).await?;
    let work = Review::load(db, p, task, actor(subject)).await?;
    let policy = policy_for(&work.ticket, &work.settings["policy"]);
    let supported = policy["roles"]["reviewer"]["providers"]
        .as_array()
        .is_some_and(|providers| providers.iter().any(|value| value == provider));
    if !supported {
        return Err(Fault::code("POLICY_DENIED").into());
    }
    prepared["provider"] = json!(provider);
    prepared["mode"] = json!("copy_instruction");
    prepared["review_instruction"] = json!(
        "Use an independent enrolled conversation. Claim this exact request before reviewing; refresh review context on the claim."
    );
    Ok(prepared)
}

pub(super) async fn submit(
    db: &mut PgConnection,
    work: &mut Review<'_>,
    args: &Value,
) -> Result<Value> {
    let attempt = attempts::authenticate(db, work, args, "implementation").await?;
    let acceptance = work.ticket["acceptance_revision"].as_i64().unwrap_or(1);
    if args["acceptance_revision"].as_i64() != Some(acceptance) {
        return Err(Fault::code("EVIDENCE_STALE"));
    }
    directions::validate(db, work, args).await?;
    let snapshot = attempt
        .details
        .get("policy_snapshot")
        .filter(|value| value.is_object())
        .unwrap_or(&work.settings["policy"]);
    let policy = policy_for(&work.ticket, snapshot);
    let gates = input(array(&policy, "required_gates", 100))?
        .iter()
        .map(|gate| input(super::validation::text(gate, 100)))
        .collect::<Result<Vec<_>>>()?;
    if gates.iter().copied().collect::<BTreeSet<_>>().len() != gates.len() {
        return Err(Fault::code("POLICY_DENIED"));
    }
    let contributors = authority::implementation_contributors(db, work.project, work.task).await?;
    let evidence = evidence::submission(db, work, args, &attempt, &contributors, &policy).await?;
    let digest = Digest::canonical(&evidence).map_err(|_| Error::InvalidInput)?;
    let manifest = new_id();
    let mut report = attempts::final_report(args, &work.actor)?;
    report["manifest_id"] = json!(manifest);
    attempts::finish(db, work, &attempt, "submitted", &report).await?;

    let details = json!({"author_principal":work.actor.principal,
        "author_session_id":attempt.session,"author_installation":attempt.details["installation"],
        "policy_snapshot":policy,"required_gates":gates,"evidence":evidence});
    sqlx::query(
        "INSERT INTO checklist.manifests(project_id,id,revision,task_id,attempt_id,digest,acceptance_revision,
            policy_revision,created_at,details) VALUES($1,$2,1,$3,$4,$5,$6,$7,statement_timestamp(),$8)",
    ).bind(work.project).bind(&manifest).bind(work.task).bind(&attempt.id).bind(digest.as_bytes())
      .bind(acceptance).bind(attempt.policy_revision).bind(&details).execute(&mut *db).await?;
    for (ordinal, contributor) in contributors.iter().enumerate() {
        sqlx::query(
            "INSERT INTO checklist.manifest_contributors(project_id,manifest_id,ordinal,principal,session_id,execution_domain,snapshot)
             VALUES($1,$2,$3,$4,$5,$6,$7)",
        ).bind(work.project).bind(&manifest).bind(i32::try_from(ordinal).map_err(|_| Error::InvalidInput)?)
          .bind(contributor["principal"].as_str()).bind(contributor["session_id"].as_str())
          .bind(contributor["execution_domain"].as_str()).bind(contributor).execute(&mut *db).await?;
    }
    sqlx::query("UPDATE checklist.attempts SET manifest_id=$3,health_progress_at=statement_timestamp() WHERE project_id=$1 AND id=$2")
        .bind(work.project).bind(&attempt.id).bind(&manifest).execute(&mut *db).await?;
    supersede_open(db, work, None).await?;
    let mut requests = Vec::with_capacity(gates.len());
    for gate in gates {
        requests.push(insert_request(db, work, &manifest, gate, None, &json!({})).await?);
    }
    work.update(
        db,
        "review",
        None,
        Some(&manifest),
        &json!({"release_hold":null}),
        &args["target_status_id"],
    )
    .await?;
    let return_triage = work.reconcile(db, WorkEvent::Submission).await?;
    sqlx::query("UPDATE checklist.attempts SET return_triage_id=$3 WHERE project_id=$1 AND id=$2")
        .bind(work.project)
        .bind(&attempt.id)
        .bind(return_triage.as_deref())
        .execute(&mut *db)
        .await?;
    work.event(
        "work_submitted",
        json!({"manifest_id":manifest,"review_request_ids":requests}),
    )?;
    Ok(
        json!({"task":work.ticket,"manifest_id":manifest,"review_request_ids":requests,"triage_exits":[]}),
    )
}

async fn insert_request(
    db: &mut PgConnection,
    work: &Review<'_>,
    manifest: &str,
    gate: &str,
    prior: Option<&str>,
    details: &Value,
) -> Result<String> {
    let request = new_id();
    sqlx::query(
        "INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,
          prior_request_id,created_at,details) VALUES($1,$2,1,$3,$4,$5,'queued',$6,statement_timestamp(),$7)",
    ).bind(work.project).bind(&request).bind(work.task).bind(manifest).bind(gate)
      .bind(prior).bind(details).execute(db).await?;
    Ok(request)
}

pub(super) async fn supersede_open(
    db: &mut PgConnection,
    work: &Review<'_>,
    manifest: Option<&str>,
) -> Result<()> {
    sqlx::query(
        "UPDATE checklist.review_requests SET state='superseded',revision=revision+1,closed_at=statement_timestamp()
         WHERE project_id=$1 AND task_id=$2 AND ($3::text IS NULL OR manifest_id=$3)
           AND state IN ('queued','blocked','evidence_requested')",
    ).bind(work.project).bind(work.task).bind(manifest).execute(db).await?;
    Ok(())
}

pub(super) async fn request(
    db: &mut PgConnection,
    work: &mut Review<'_>,
    args: &Value,
) -> Result<Value> {
    revision(args, work.revision()?)?;
    if !work.ticket["active_attempt_id"].is_null()
        || !work.ticket["active_verification_request_id"].is_null()
    {
        return Err(Fault::code("REVIEW_ALREADY_ACTIVE"));
    }
    let manifest = load_manifest(db, work, id(&args["target_manifest_id"])?).await?;
    let gate = text(args, "gate", 100)?;
    if !manifest.gates()?.contains(&gate) {
        return Err(Fault::code("POLICY_DENIED"));
    }
    let prior: Option<(String, String, Value)> = sqlx::query_as(
        "SELECT id::text,state,details FROM checklist.review_requests WHERE project_id=$1 AND task_id=$2 AND manifest_id=$3 AND gate=$4
           ORDER BY created_at DESC,id DESC LIMIT 1",
    ).bind(work.project).bind(work.task).bind(&manifest.id).bind(gate).fetch_optional(&mut *db).await?;
    let mut details = json!({});
    if args.get("supplemental_evidence_refs").is_some() {
        if prior
            .as_ref()
            .is_none_or(|(_, state, _)| state != "evidence_requested")
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
        let refs = input(array(args, "supplemental_evidence_refs", 50))?;
        if refs.is_empty() {
            return Err(Fault::code("INVALID_INPUT"));
        }
        evidence::refs(db, work, refs).await?;
        details["supplemental_evidence_refs"] = json!(refs);
    }
    let prior_id = if let Some((id, state, prior_details)) = &prior {
        if state == "queued" {
            return Ok(load_request(db, work.project, id).await?.view(work.project));
        }
        if args["supersedes_request_id"] != *id {
            return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
        }
        details["reason"] = json!(text(args, "reason", 8_000)?);
        if state == "evidence_requested" {
            details["answers_evidence_request"] = prior_details["evidence_request"].clone();
        }
        sqlx::query("UPDATE checklist.review_requests SET state='superseded',revision=revision+1,closed_at=statement_timestamp()
                    WHERE project_id=$1 AND task_id=$2 AND id=$3 AND state IN ('blocked','evidence_requested')")
            .bind(work.project).bind(work.task).bind(id).execute(&mut *db).await?;
        Some(id.as_str())
    } else {
        None
    };
    if let Some(reviewer) = args.get("reviewer_session_id") {
        let session = id(reviewer)?;
        let binding = attempts::binding(db, work.project, session)
            .await?
            .ok_or_else(|| Fault::code("UNVERIFIED_SESSION"))?;
        let policy = policy_for(&work.ticket, &work.settings["policy"]);
        if !attempts::allowed(&policy, &binding, true)
            || attempts::contributor(
                db,
                work.project,
                &manifest.id,
                &binding.principal,
                Some(session),
                Some(&binding.installation),
            )
            .await?
        {
            return Err(Fault::code("REVIEW_INDEPENDENCE"));
        }
        details["reviewer_session_id"] = json!(session);
    }
    let request = insert_request(db, work, &manifest.id, gate, prior_id, &details).await?;
    work.update(
        db,
        "review",
        None,
        Some(&manifest.id),
        &json!({}),
        &Value::Null,
    )
    .await?;
    work.reconcile(db, WorkEvent::Status).await?;
    work.event(
        "review_requested",
        json!({"review_request_id":request,"manifest_id":manifest.id,"gate":gate}),
    )?;
    Ok(load_request(db, work.project, &request)
        .await?
        .view(work.project))
}

pub(super) fn applicable_decisions(work: &Review<'_>) -> Result<Vec<Value>> {
    let kind = work.ticket["kind"].as_str().unwrap_or("work");
    let tags = work.ticket["tag_ids"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let pins = input(array(&work.settings, "pinned_decisions", 100))?;
    let mut selected = Vec::new();
    for (index, pin) in pins.iter().enumerate() {
        if let Some(body) = pin.as_str() {
            selected.push(json!({"id":format!("legacy-{index}"),"body":body,"revision":1}));
            continue;
        }
        let kinds = input(array(pin, "task_kinds", 100))?;
        let required_tags = input(array(pin, "tag_ids", 100))?;
        if (kinds.is_empty() || kinds.iter().any(|value| value == kind))
            && (required_tags.is_empty() || required_tags.iter().any(|tag| tags.contains(tag)))
        {
            selected.push(pin.clone());
        }
    }
    Ok(selected)
}

pub(super) fn contract(
    work: &Review<'_>,
    manifest: &Manifest,
    attempt: Option<&attempts::Attempt>,
) -> Result<Value> {
    fn row(id: String, text: &str, kind: &str) -> Value {
        json!({"id":id,"text":text,"kind":kind,"sha256":Digest::hash(text.as_bytes())})
    }
    let acceptance: Vec<_> = input(array(&work.ticket, "acceptance", 1_000))?
        .iter()
        .enumerate()
        .map(|(i, v)| {
            Ok(row(
                format!("acceptance:{i}"),
                input(super::validation::text(v, 16_000))?,
                "acceptance",
            ))
        })
        .collect::<Result<_>>()?;
    let mut requirements = Vec::new();
    if let Some(brief) = work.settings["brief"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
    {
        requirements.push(row("project:brief".into(), brief, "project_brief"));
    }
    for decision in applicable_decisions(work)? {
        let id = text(&decision, "id", 512)?;
        requirements.push(row(
            format!("project:decision:{id}"),
            text(&decision, "body", 64_000)?,
            "approved_project_decision",
        ));
    }
    let instructions = manifest.details["evidence"]["source_capture"]["instruction_refs"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut policy = policy_for(&work.ticket, &work.settings["policy"]);
    if let Some(fields) = policy.as_object_mut() {
        fields.remove("review_requirements");
    }
    let (rubric, state) = super::requirements::applied(work, attempt)?;
    let rule = &rubric["requirement"];
    for check in input(array(rule, "checks", 20))? {
        let id = check["id"].as_str().ok_or(Error::Conflict)?;
        requirements.push(row(
            format!("project:review-check:{}", Digest::hash(id.as_bytes())),
            super::requirements::exact_text(&check["text"], 2_000)?,
            "review_check",
        ));
    }
    requirements.push(row(
        "project:review-reject-bar".into(),
        super::requirements::exact_text(&rule["reject_bar"], 4_000)?,
        "review_reject_bar",
    ));
    let mut value = json!({"version":2,"task_id":work.task,"manifest_id":manifest.id,
        "acceptance_revision":manifest.acceptance_revision,"acceptance":acceptance,"project_requirements":requirements,
        "project_instruction_refs":instructions,"review_policy":policy,"review_requirements":rubric,
        "review_requirements_state":state,"project_brief_revision":work.settings["brief_revision"],
        "project_decisions_revision":work.settings["decisions_revision"]});
    value["sha256"] = json!(Digest::canonical(&value).map_err(|_| Error::InvalidInput)?);
    Ok(value)
}

pub async fn context(
    db: &mut PgConnection,
    project_id: &str,
    request: &str,
    args: &Value,
    subject: &Subject<'_>,
) -> std::result::Result<Value, ReadError> {
    context_with_archives(db, project_id, request, args, subject, &super::Archives::default()).await
}

pub(crate) async fn context_with_archives(
    db: &mut PgConnection,
    p: &str,
    request: &str,
    args: &Value,
    subject: &Subject<'_>,
    archives: &super::Archives,
) -> std::result::Result<Value, ReadError> {
    Ok(context_for_actor(db, p, request, args, actor(subject), false, archives).await?)
}

pub(crate) async fn owner_context_with_archives(
    db: &mut PgConnection,
    p: &str,
    request: &str,
    args: &Value,
    principal: &str,
    archives: &super::Archives,
) -> std::result::Result<Value, ReadError> {
    let actor = crate::projects::Actor {
        principal: principal.into(),
        issuer: String::new(),
        generation: 0,
        key_version: 0,
        proof: None,
        command_id: String::new(),
    };
    Ok(context_for_actor(db, p, request, args, actor, true, archives).await?)
}

async fn context_for_actor(
    db: &mut PgConnection,
    p: &str,
    request: &str,
    args: &Value,
    actor: crate::projects::Actor,
    verified_owner_read: bool,
    archives: &super::Archives,
) -> Result<Value> {
    let request = load_request(db, p, request).await?;
    let mut work = Review::load(db, p, &request.task, actor).await?;
    work.archives = archives.clone();
    if !verified_owner_read {
        attempts::validate_actor(db, &work).await?;
    }
    if !matches!(request.state.as_str(), "queued" | "active" | "blocked")
        || args["task_id"] != request.task
        || args["target_manifest_id"] != request.manifest
        || args["gate"] != request.gate
        || request.gate == "human_approval"
    {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    let manifest = load_manifest(db, &work, &request.manifest).await?;
    let active = if let Some(id) = work.ticket["active_attempt_id"].as_str() {
        let attempt = attempts::load(db, p, id).await?;
        (attempt.phase == "review" && attempt.request.as_deref() == Some(&request.id))
            .then_some(attempt)
    } else {
        None
    };
    let contract = contract(&work, &manifest, active.as_ref())?;
    let mut requirement_state = json!({"state":if active.is_some() {"selection_required"} else {"claim_required"},
        "availability_evaluated":false});
    if args.get("evidence_refs").is_some() {
        let attempt = active.as_ref().ok_or_else(|| Fault::code("STALE_CLAIM"))?;
        attempt.live_top(&work, "review")?;
        if attempt.request.as_deref() != Some(&request.id)
            || attempt.session.as_deref() != Some(&work.actor.issuer)
            || attempt.generation != Some(work.actor.generation)
        {
            return Err(Fault::code("STALE_CLAIM"));
        }
        let refs = input(array(args, "evidence_refs", 100))?;
        requirement_state =
            super::verdicts::assess_rubric(db, &work, &manifest, attempt, &contract, refs).await?;
    }
    let source_relevance = manifest.details["evidence"]["source_capture"]
        .get("relevance")
        .cloned()
        .unwrap_or_else(|| json!({"mode":"whole"}));
    Ok(
        json!({"task":work.ticket,"review_request":request.view(p),"target_manifest":manifest.view(p,&request.task)?,
        "acceptance_evidence":manifest.details["evidence"]["acceptance_evidence"],"review_contract":contract,
        "review_evidence_requirements":requirement_state,"source_relevance":source_relevance,
        "findings":super::findings::list(db,&work).await?}),
    )
}
