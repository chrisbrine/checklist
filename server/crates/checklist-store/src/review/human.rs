//! Hooks for 3E's human-request transaction. A persisted, signed response
//! and exact inspected attachment are required before any owner verdict.

use super::{Result, Review, actor, attempt_id, evidence, input, targets, verdicts};
use crate::{
    Error, Store,
    admission::TransactionWork,
    authority::Subject,
    identity::VerifiedOwner,
    projects::{Fault, ReadError, new_id},
};
use checklist_domain::triages::WorkEvent;
use serde_json::{Value, json};
use sqlx::{Acquire, PgConnection};

#[derive(sqlx::FromRow)]
struct HumanRequest {
    task: String,
    manifest: String,
    attachment: String,
    digest: String,
    form: Value,
    details: Value,
}

async fn load(db: &mut PgConnection, p: &str, id: &str) -> Result<HumanRequest> {
    sqlx::query_as(
        "SELECT task_id::text AS task,target_manifest_id::text AS manifest,target_attachment_id::text AS attachment,
          encode(target_digest,'hex') AS digest,form,details FROM checklist.human_requests
         WHERE project_id=$1 AND id=$2 AND task_id IS NOT NULL AND target_manifest_id IS NOT NULL
           AND target_attachment_id IS NOT NULL AND target_digest IS NOT NULL FOR UPDATE",
    ).bind(p).bind(id).fetch_optional(db).await?.ok_or_else(|| Fault::code("REVIEW_TARGET_MISMATCH"))
}

fn system() -> crate::projects::Actor {
    crate::projects::Actor {
        principal: "service".into(),
        issuer: String::new(),
        generation: 0,
        proof: None,
        key_version: 0,
        command_id: String::new(),
    }
}

/// Run after inserting the human request, under the project work fence.
pub async fn bind_human_gate(
    db: &mut PgConnection,
    p: &str,
    human: &str,
    review: &str,
) -> std::result::Result<(), ReadError> {
    bind_human_gate_with_archives(db, p, human, review, &Default::default()).await
}

pub(crate) async fn bind_human_gate_with_archives(
    db: &mut PgConnection,
    p: &str,
    human: &str,
    review: &str,
    archives: &super::Archives,
) -> std::result::Result<(), ReadError> {
    let mut transaction = db.begin().await?;
    let output = bind(&mut transaction, p, human, review, archives).await;
    match output {
        Ok(()) => {
            transaction.commit().await?;
            Ok(())
        }
        Err(error) => {
            transaction.rollback().await?;
            Err(error.into())
        }
    }
}

async fn bind(
    db: &mut PgConnection, p: &str, human: &str, review: &str, archives: &super::Archives,
) -> Result<()> {
    let human_request = load(db, p, human).await?;
    super::lock_ticket(db, p, &human_request.task).await?;
    let mut work = Review::load(db, p, &human_request.task, system()).await?;
    work.write = true;
    work.archives = archives.clone();
    let request = targets::load_request(db, p, review).await?;
    if request.task != work.task
        || request.manifest != human_request.manifest
        || request.gate != "human_approval"
        || request.state != "queued"
    {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    if attempt_id(&work.ticket).is_some()
        || !work.ticket["active_verification_request_id"].is_null()
    {
        return Err(Fault::code("REVIEW_ALREADY_ACTIVE"));
    }
    let question = approval_question(&human_request)?;
    let manifest = targets::load_manifest(db, &work, &request.manifest).await?;
    let refs = input(super::validation::array(
        &manifest.details["evidence"],
        "artifact_refs",
        1_000,
    ))?;
    if !refs.iter().any(|r| {
        r["artifact_id"] == human_request.attachment && r["sha256"] == human_request.digest
    }) {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    sqlx::query(
        "UPDATE checklist.human_requests SET details=details || jsonb_build_object('review_request_id',$3::text,
         'approval_question_id',$4::text) WHERE project_id=$1 AND id=$2",
    ).bind(p).bind(human).bind(review).bind(question).execute(&mut *db).await?;
    sqlx::query(
        "UPDATE checklist.review_requests SET revision=revision+1,state='human_pending',
            details=details || jsonb_build_object('human_request_id',$3::text) WHERE project_id=$1 AND id=$2",
    ).bind(p).bind(review).bind(human).execute(&mut *db).await?;
    set_slot(db, &work, Some(human)).await?;
    Ok(())
}

fn approval_question(request: &HumanRequest) -> Result<&str> {
    let mut approvals = request.form["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|question| question["type"] == "approval");
    let id = approvals
        .next()
        .and_then(|question| question["id"].as_str())
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    if approvals.next().is_some() {
        return Err(Fault::code("INVALID_INPUT"));
    }
    Ok(id)
}

async fn set_slot(db: &mut PgConnection, work: &Review<'_>, human: Option<&str>) -> Result<()> {
    let changed = sqlx::query(
        "UPDATE checklist.tickets SET revision=revision+1, details=details || jsonb_build_object(
         'active_verification_request_id',$4::text), updated_at=statement_timestamp()
         WHERE project_id=$1 AND id=$2 AND revision=$3",
    )
    .bind(work.project)
    .bind(work.task)
    .bind(work.revision()?)
    .bind(human)
    .execute(db)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(Error::Conflict.into());
    }
    Ok(())
}

/// Clear only the slot held by the scoped canceled request.
pub async fn cancel_human_gate(
    db: &mut PgConnection,
    p: &str,
    human: &str,
) -> std::result::Result<(), ReadError> {
    let mut transaction = db.begin().await?;
    let outcome = cancel(&mut transaction, p, human).await;
    match outcome {
        Ok(()) => {
            transaction.commit().await?;
            Ok(())
        }
        Err(error) => {
            transaction.rollback().await?;
            Err(error.into())
        }
    }
}

async fn cancel(db: &mut PgConnection, p: &str, human: &str) -> Result<()> {
    let human_request = load(db, p, human).await?;
    super::lock_ticket(db, p, &human_request.task).await?;
    let work = Review::load(db, p, &human_request.task, system()).await?;
    if work.ticket["active_verification_request_id"] != human {
        return Ok(());
    }
    let review = human_request.details["review_request_id"]
        .as_str()
        .ok_or_else(|| Fault::code("REVIEW_TARGET_MISMATCH"))?;
    sqlx::query(
        "UPDATE checklist.review_requests SET revision=revision+1,state=$4,details=details-'human_request_id'
         WHERE project_id=$1 AND id=$2 AND state='human_pending' AND details->>'human_request_id'=$3",
    ).bind(p).bind(review).bind(human)
      .bind(if work.ticket["current_manifest_id"] == human_request.manifest { "queued" } else { "superseded" })
      .execute(&mut *db).await?;
    set_slot(db, &work, None).await?;
    Ok(())
}

/// Invoke after persisting the response with the same verified owner proof, in
/// the caller's admitted transaction. Events must commit with that response.
pub async fn apply_human_answer(
    db: &mut PgConnection,
    p: &str,
    human: &str,
    response: &str,
    proof: &VerifiedOwner,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    apply_answer(db, p, human, response, proof, None).await
}

/// Use the cursor carried by the admitted, signed owner answer. This hook never
/// issues a fresh observation on the owner's behalf while recording the answer.
pub(crate) async fn apply_human_answer_with_context(
    db: &mut PgConnection,
    p: &str,
    human: &str,
    response: &str,
    proof: &VerifiedOwner,
    context: HumanAnswerContext<'_>,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    apply_answer(db, p, human, response, proof, Some(context)).await
}

pub(crate) struct HumanAnswerContext<'a> {
    pub store: &'a Store,
    pub args: &'a Value,
    pub archives: &'a super::Archives,
}

async fn apply_answer(
    db: &mut PgConnection,
    p: &str,
    human: &str,
    response: &str,
    proof: &VerifiedOwner,
    context: Option<HumanAnswerContext<'_>>,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    let mut transaction = db.begin().await?;
    let output = answer(&mut transaction, p, human, response, proof, context).await;
    match output {
        Ok(output) => {
            transaction.commit().await?;
            Ok(output)
        }
        Err(error) => {
            transaction.rollback().await?;
            Err(error.into())
        }
    }
}

async fn answer(
    db: &mut PgConnection,
    p: &str,
    human: &str,
    response: &str,
    proof: &VerifiedOwner,
    context: Option<HumanAnswerContext<'_>>,
) -> Result<TransactionWork<Value>> {
    let source = load(db, p, human).await?;
    super::lock_ticket(db, p, &source.task).await?;
    let mut work = Review::load(db, p, &source.task, actor(&Subject::Owner(proof))).await?;
    work.write = true;
    if let Some(context) = &context {
        work.store = Some(context.store);
        work.archives = context.archives.clone();
    }
    let request = targets::load_request(
        db,
        p,
        source.details["review_request_id"]
            .as_str()
            .ok_or_else(|| Fault::code("REVIEW_TARGET_MISMATCH"))?,
    )
    .await?;
    if work.ticket["active_verification_request_id"] != human
        || attempt_id(&work.ticket).is_some()
        || request.task != source.task
        || request.state != "human_pending"
        || request.gate != "human_approval"
        || request.manifest != source.manifest
        || request.details["human_request_id"] != human
    {
        return Err(Fault::code("REQUEST_CHANGED"));
    }
    let manifest = targets::load_manifest(db, &work, &source.manifest).await?;
    let sha = json!(source.digest);
    evidence::attachment(db, &work, &source.attachment, &sha).await?;
    let payload: Value = sqlx::query_scalar(
        "SELECT response.payload FROM checklist.request_responses response
         JOIN checklist.human_requests request ON request.project_id=response.project_id AND request.id=response.request_id
         JOIN checklist.owner_proofs proof ON proof.challenge_id=response.proof_id
         JOIN checklist.installation installation ON installation.singleton
         WHERE response.project_id=$1 AND response.request_id=$2 AND response.id=$3 AND response.proof_id=$4
           AND proof.principal=$5 AND proof.action='human_request_answer' AND proof.incarnation=installation.incarnation
           AND response.origin='owner_verified' AND request.form_revision=response.form_revision",
    ).bind(p).bind(human).bind(response).bind(proof.proof_id()).bind(proof.principal()).fetch_optional(&mut *db).await?
        .ok_or_else(|| Fault::code("HUMAN_CHANNEL_REQUIRED"))?;
    let question = approval_question(&source)?;
    let answers = input(super::validation::array(&payload, "answers", 100))?;
    let mut matching = answers
        .iter()
        .filter(|answer| answer["question_id"] == question);
    let selected = matching
        .next()
        .ok_or_else(|| Fault::code("ANSWER_INCOMPLETE"))?;
    if matching.next().is_some() {
        return Err(Fault::code("ANSWER_INCOMPLETE"));
    }
    let verdict = match selected["result"]
        .as_str()
        .or_else(|| selected["value"].as_str())
    {
        Some("approved") => checklist_domain::review::Verdict::Pass,
        Some("changes_requested" | "declined") => checklist_domain::review::Verdict::Reject,
        _ => return Err(Fault::code("ANSWER_INCOMPLETE")),
    };
    if payload["target_sha256"] != sha {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    let args = context.map_or(&payload, |context| context.args);
    super::directions::validate(db, &work, args).await?;
    let review = new_id();
    let details = json!({"human_request_id":human,"human_response_id":response,
        "target_attachment_id":source.attachment,"target_sha256":sha,"origin":"human_ui","owner_proof_id":proof.proof_id()});
    verdicts::insert_verdict(db, &work, &request, &review, verdict, None, &details).await?;
    verdicts::update_request(db, &work, &request, &review, verdict, &json!({})).await?;
    let pass = verdict == checklist_domain::review::Verdict::Pass;
    let complete = pass
        && manifest.details["policy_snapshot"]["review_batch_policy"] != "hold_passing_for_batch"
        && verdicts::completion_blocker(db, &work, &manifest, false, Some(human), false)
            .await?
            .is_none();
    let category = if complete {
        "done"
    } else if pass {
        "review"
    } else {
        "queued"
    };
    let mut ticket_details = json!({"active_verification_request_id":null});
    if !pass {
        ticket_details["release_hold"] = Value::Null;
    }
    work.update(
        db,
        category,
        None,
        pass.then_some(manifest.id.as_str()),
        &ticket_details,
        &Value::Null,
    )
    .await?;
    if pass {
        work.reconcile(db, WorkEvent::Status).await?;
    } else {
        targets::supersede_open(db, &work, Some(&manifest.id)).await?;
        let return_triage = if let Some(id) = &manifest.attempt {
            super::attempts::load(db, p, id).await?.return_triage
        } else {
            None
        };
        work.reconcile_return(db, return_triage.as_deref()).await?;
    }
    work.event(
        if pass {
            "human_approval_pass"
        } else {
            "human_approval_reject"
        },
        json!({"review_id":review,"manifest_id":manifest.id,"attachment_id":source.attachment}),
    )?;
    if complete {
        work.event(
            "task_completed",
            json!({"origin":"review_pass","review_id":review}),
        )?;
    }
    let mut output = TransactionWork::new(
        json!({"id":review,"task_id":work.task,"manifest_id":manifest.id,
        "verdict":verdict.label(),"completion":{"completed":complete}}),
    );
    output.events = work.events;
    Ok(output)
}
