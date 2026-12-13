//! Target-bound verdicts, persisted outcome transitions and independent completion.
mod recording;
pub(super) use recording::record;
mod completion;
pub(in crate::review) use checklist_store_review::completion::accepted_verdicts;
pub(in crate::review) use completion::{
    complete, completion_blocker,
};
mod release_set;
pub(in crate::review) use release_set::{CompletionContext, complete_release_set};
mod assessment;
pub(in crate::review) use assessment::{
    AssessmentInput, assess_rubric, assessment, inspect_images, normalize_checks,
};

use super::{
    Result, Review, actor, attempts, directions, evidence, findings, input, targets, text,
    validation,
};
use checklist_domain::{review::Verdict, triages::WorkEvent};
use checklist_store_admission::TransactionWork;
use checklist_store_authority::Subject;
use checklist_store_core::Error;
use checklist_store_projects::{Actor, Fault, id, new_id, revision};
use checklist_store_tickets as tickets;
use serde_json::{Value, json};
use sqlx::{Acquire, PgConnection};
use std::collections::BTreeSet;

async fn pinned_policy(
    db: &mut PgConnection,
    work: &Review<'_>,
    attempt: &attempts::Attempt,
    manifest: &targets::Manifest,
) -> Result<Value> {
    if let Some(batch) = attempt.details["batch_id"].as_str() {
        let policy: Option<Value> = sqlx::query_scalar(
            "SELECT details->'policy_snapshot' FROM checklist.batches WHERE project_id=$1 AND id=$2",
        ).bind(work.project).bind(batch).fetch_optional(db).await?.flatten();
        if let Some(policy) = policy {
            return Ok(super::policy_for(&work.ticket, &policy));
        }
    }
    Ok(manifest.details["policy_snapshot"].clone())
}

fn release_hold(
    work: &Review<'_>,
    args: &Value,
    target: &targets::Manifest,
    verdict: Verdict,
    review: &str,
    policy: &Value,
) -> Result<Value> {
    if args.get("release_set").is_none() && args.get("hold_reason").is_none() {
        return Ok(work.ticket["release_hold"].clone());
    }
    if verdict != Verdict::Pass || args.get("release_set").is_none() {
        return Err(Fault::Rule(
            "INVALID_INPUT",
            json!({"field":"release_set","expected":"non-empty release_set on a pass verdict"}),
        ));
    }
    if policy["release_set_holds"] != true {
        return Err(Fault::code("POLICY_DENIED"));
    }
    let release_set = text(args, "release_set", 120)?;
    if work.ticket["release_hold"].is_object()
        && work.ticket["release_hold"]["release_set"] != release_set
    {
        return Err(Fault::code("RELEASE_HOLD_ACTIVE"));
    }
    Ok(
        json!({"release_set":release_set,"reason":text(args,"hold_reason",4_000)?,
        "review_id":review,"manifest_id":target.id,"held_by":work.actor.principal}),
    )
}

pub(super) async fn insert_verdict(
    db: &mut PgConnection,
    work: &Review<'_>,
    request: &targets::Request,
    review: &str,
    record: VerdictRecord<'_>,
) -> Result<()> {
    let VerdictRecord {
        verdict,
        supersedes,
        details,
    } = record;
    sqlx::query(
        "INSERT INTO checklist.reviews(project_id,id,revision,task_id,review_request_id,manifest_id,actor,gate,
           verdict,created_at,supersedes_verdict_id,details)
         VALUES($1,$2,1,$3,$4,$5,$6,$7,$8,statement_timestamp(),$9,$10)",
    ).bind(work.project).bind(review).bind(work.task).bind(&request.id).bind(&request.manifest)
      .bind(&work.actor.principal).bind(&request.gate).bind(verdict.label()).bind(supersedes)
      .bind(details).execute(db).await?;
    Ok(())
}

async fn save_result(
    db: &mut PgConnection,
    work: &Review<'_>,
    review: &str,
    details: &Value,
) -> Result<()> {
    sqlx::query(
        "UPDATE checklist.reviews SET details=$4 WHERE project_id=$1 AND task_id=$2 AND id=$3",
    )
    .bind(work.project)
    .bind(work.task)
    .bind(review)
    .bind(details)
    .execute(db)
    .await?;
    Ok(())
}

pub(super) async fn update_request(
    db: &mut PgConnection,
    work: &Review<'_>,
    request: &targets::Request,
    review: &str,
    verdict: Verdict,
    args: &Value,
) -> Result<()> {
    let mut details = request.details.clone();
    details["latest_verdict_id"] = json!(review);
    if let Some(side) = verdict.blocked_on() {
        let mut blocked = details["blocked_verdict_ids"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        blocked.push(json!(review));
        details["blocked_verdict_ids"] = json!(blocked);
        details["blocked_on"] = json!(side);
    }
    if verdict == Verdict::NotRun {
        let mut checks = details["not_run_checks"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        checks.push(json!({"check":args["check"],"reason":args["reason"],"review_id":review}));
        details["not_run_checks"] = json!(checks);
    }
    if verdict == Verdict::EvidenceMissing {
        details["evidence_request"] = json!({"reason":args["reason"],"review_id":review});
    }
    if verdict.returns_implementation() {
        details["return_verdict"] = json!(verdict.label());
    }
    let updated = sqlx::query(
        "UPDATE checklist.review_requests SET state=$5, revision=revision+1,details=$6,
           closed_at=CASE WHEN $5='queued' THEN NULL ELSE statement_timestamp() END
         WHERE project_id=$1 AND task_id=$2 AND id=$3 AND revision=$4",
    )
    .bind(work.project)
    .bind(work.task)
    .bind(&request.id)
    .bind(request.revision)
    .bind(verdict.request_state())
    .bind(details)
    .execute(db)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(Error::Conflict.into());
    }
    Ok(())
}

pub(super) async fn save_draft(
    db: &mut PgConnection,
    work: &mut Review<'_>,
    args: &Value,
) -> Result<Value> {
    let attempt = attempts::authenticate(db, work, args, "review").await?;
    let mut rehearsal = db.begin().await?;
    let mut dry_work =
        Review::load(&mut rehearsal, work.project, work.task, work.actor.clone()).await?;
    dry_work.store = work.store;
    dry_work.archives = work.archives.clone();
    dry_work.write = true;
    let result = record(&mut rehearsal, &mut dry_work, args, None).await;
    rehearsal.rollback().await?;
    result?;
    let mut saved = args
        .as_object()
        .cloned()
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    for key in [
        "claim_token",
        "command_id",
        "direction_cursor",
        "expected_revision",
        "project_id",
    ] {
        saved.remove(key);
    }
    let draft = json!({"author":work.actor.principal,"session_id":work.actor.issuer,"generation":work.actor.generation,
        "token_epoch":attempt.epoch,"params":saved,"verdict":args["verdict"]});
    let rev: i64 = sqlx::query_scalar(
        "UPDATE checklist.attempts SET details=details || jsonb_build_object('review_draft',$4::jsonb),revision=revision+1
         WHERE project_id=$1 AND task_id=$2 AND id=$3 RETURNING revision::bigint",
    ).bind(work.project).bind(work.task).bind(&attempt.id).bind(draft).fetch_one(db).await?;
    work.event(
        "review_draft_saved",
        json!({"attempt_id":attempt.id,"verdict":args["verdict"]}),
    )?;
    Ok(json!({"id":attempt.id,"revision":rev,"draft_verdict":args["verdict"]}))
}

pub(super) async fn submit_draft(
    db: &mut PgConnection,
    work: &mut Review<'_>,
    args: &Value,
) -> Result<Value> {
    let id = id(args.get("attempt_id").unwrap_or(&args["review_attempt_id"]))?;
    let attempt = attempts::load(db, work.project, id).await?;
    attempt.live_top(&work.claim(), "review")?;
    if args.get("expected_revision").is_some() {
        revision(args, attempt.revision)?;
    }
    let draft = &attempt.details["review_draft"];
    let params = draft
        .get("params")
        .ok_or_else(|| Fault::code("REVIEW_DRAFT_REQUIRED"))?;
    if attempt.principal.as_deref() == Some(&work.actor.principal) {
        return Err(Fault::code("INVALID_TRANSITION"));
    }
    if work.actor.proof.is_none() {
        let may_submit: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM checklist.triage_memberships m JOIN checklist.triage_orchestrations o
               ON o.project_id=m.project_id AND o.triage_id=m.triage_id
              WHERE m.project_id=$1 AND m.task_id=$2 AND m.exited_at IS NULL AND o.ended_at IS NULL AND o.state='active'
                AND o.session_id=$3 AND o.authorization_generation=$4)",
        ).bind(work.project).bind(work.task).bind(&work.actor.issuer).bind(work.actor.generation).fetch_one(&mut *db).await?;
        if !may_submit {
            return Err(Fault::code("FORBIDDEN"));
        }
    }
    let (reviewer, session, generation) = draft_author(db, work, &attempt, draft).await?;
    directions::validate(db, work, args).await?;
    let original = work.actor.clone();
    let submitted_by = json!({"principal":original.principal,"origin":original.origin(),
        "session_id":original.proof.is_none().then_some(&original.issuer),"owner_proof_id":original.proof});
    work.actor = Actor {
        principal: reviewer.into(),
        issuer: session.into(),
        generation,
        proof: None,
        key_version: 0,
        command_id: String::new(),
    };
    let result = record(db, work, params, Some((&attempt, submitted_by))).await;
    work.actor = original;
    result
}

pub(in crate::review) struct VerdictRecord<'a> {
    pub verdict: Verdict,
    pub supersedes: Option<&'a str>,
    pub details: &'a Value,
}

async fn draft_author<'a>(
    db: &mut PgConnection,
    work: &Review<'_>,
    attempt: &'a attempts::Attempt,
    draft: &Value,
) -> Result<(&'a str, &'a str, i64)> {
    let reviewer = attempt
        .principal
        .as_deref()
        .ok_or_else(|| Fault::code("STALE_CLAIM"))?;
    let session = attempt
        .session
        .as_deref()
        .ok_or_else(|| Fault::code("STALE_CLAIM"))?;
    let generation = attempt
        .generation
        .ok_or_else(|| Fault::code("STALE_CLAIM"))?;
    let live = attempts::binding(db, work.project, session)
        .await?
        .ok_or_else(|| Fault::code("STALE_CLAIM"))?;
    if !attempt.bound_to(&live)
        || draft["author"] != reviewer
        || draft["generation"] != generation
        || draft["session_id"] != session
        || draft["token_epoch"] != attempt.epoch
    {
        return Err(Fault::code("STALE_CLAIM"));
    }

    Ok((reviewer, session, generation))
}
