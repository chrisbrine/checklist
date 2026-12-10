//! Exact requests, immutable submission publication and review context.
mod context;
mod mutations;
pub(in crate::review) use context::{applicable_decisions, contract};
pub use context::{context, context_with_archives, owner_context_with_archives};
pub(super) use mutations::{request, submit};

use super::validation::array;
use super::{Result, Review, actor, attempts, directions, evidence, input, policy_for, text};
use checklist_domain::{identity::Digest, triages::WorkEvent};
use checklist_store_authority::{self as authority, Subject};
use checklist_store_core::Error;
use checklist_store_projects::{Fault, ReadError, id, new_id, revision};
use checklist_store_review::preparation::prepare_review_reply;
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
    let acceptance = work.ticket["acceptance_revision"].as_i64().unwrap_or(1);
    if acceptance != manifest.acceptance_revision {
        return Err(
            checklist_store_review::evidence_target::acceptance_revision_changed(
                acceptance,
                Some(manifest.acceptance_revision),
            ),
        );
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
    attempts::independent(db, work.project, &manifest.id, &work.actor).await?;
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

pub async fn validate_claim_target_with_archives(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    subject: &Subject<'_>,
    archives: &super::Archives,
) -> std::result::Result<(), ReadError> {
    let fallback;
    let task = if let Some(task) = args.get("task_id") {
        id(task)?
    } else {
        fallback = checklist_store_tickets::task_ref(db, p, text(args, "key", 512)?).await?;
        id(&fallback["id"])?
    };
    let mut work = Review::load(db, p, task, actor(subject)).await?;
    work.write = true;
    work.archives = archives.clone();
    let request = load_request(db, p, id(&args["review_request_id"])?).await?;
    check_claim_request(db, p, task, &request, args, subject).await?;
    load_manifest(db, &work, &request.manifest).await?;
    Ok(())
}

async fn check_claim_request(
    db: &mut PgConnection,
    p: &str,
    task: &str,
    request: &Request,
    args: &Value,
    subject: &Subject<'_>,
) -> std::result::Result<(), ReadError> {
    if request.task != task || request.manifest != args["target_manifest_id"] || request.gate != args["gate"] {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH").into());
    }
    if request.state == "active" {
        return Err(checklist_store_review::helpers::active_review_conflict(db, p, task, &request.id, &actor(subject).issuer).await?);
    }
    if request.state != "queued" {
        return Err(Fault::Rule("REVIEW_TARGET_MISMATCH", json!({"review_request_id":request.id,"request_state":request.state,"expected_state":"queued"})).into());
    }
    if request.gate == "human_approval" {
        return Err(Fault::code("HUMAN_CHANNEL_REQUIRED").into());
    }
    Ok(())
}

pub async fn validate_takeover_target(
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
    attempt.live_top(&work.claim(), "review")?;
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

pub async fn prepare_review_with_archives(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    subject: &Subject<'_>,
    archives: &super::Archives,
) -> std::result::Result<Value, ReadError> {
    let request = id(&args["review_request_id"])?;
    let prepared = context_with_archives(db, p, request, args, subject, archives).await?;
    prepare_review_reply(prepared, args)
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
