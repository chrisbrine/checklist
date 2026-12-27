use super::*;
pub(super) async fn answer(
    db: &mut PgConnection,
    p: &str,
    human: &str,
    response: &str,
    proof: &VerifiedOwner,
    context: Option<HumanAnswerContext<'_>>,
) -> Result<TransactionWork<Value>> {
    let source = load(db, p, human).await?;
    crate::review::lock_ticket(db, p, &source.task).await?;
    let mut work = Review::load(
        db,
        p,
        &source.task,
        actor(&Subject::Owner {
            principal: proof.principal(),
            proof: proof.proof_id(),
        }),
    )
    .await?;
    work.write = true;
    if let Some(context) = &context {
        work.store = Some(*context.store);
        work.archives = context.archives.clone();
    }
    let (request, manifest, sha) = target(db, p, &work, &source, human).await?;
    let payload = payload(db, p, human, response, proof).await?;
    let verdict = answer_verdict(&source, &payload, &sha)?;
    let images = if payload["inspected_images"]
        .as_array()
        .is_some_and(|items| !items.is_empty())
    {
        verdicts::inspect_images(db, &work, &manifest, &payload, verdict).await?
    } else {
        Vec::new()
    };
    let args = context.map_or(&payload, |context| context.args);
    crate::review::directions::validate(db, &work, args).await?;
    let outcome = publish(
        db,
        &mut work,
        &source,
        &request,
        &manifest,
        Answer {
            human,
            response,
            proof,
            verdict,
            images: &images,
        },
    )
    .await?;
    let mut output = TransactionWork::new(outcome);
    output.events = work.events;
    Ok(output)
}
async fn target(
    db: &mut PgConnection,
    p: &str,
    work: &Review<'_>,
    source: &HumanRequest,
    human: &str,
) -> Result<(targets::Request, targets::Manifest, Value)> {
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
    let manifest = targets::load_manifest(db, work, &source.manifest).await?;
    let sha = json!(source.digest);
    evidence::attachment(db, work, &source.attachment, &sha).await?;

    Ok((request, manifest, sha))
}
async fn payload(
    db: &mut PgConnection,
    p: &str,
    human: &str,
    response: &str,
    proof: &VerifiedOwner,
) -> Result<Value> {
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

    Ok(payload)
}
struct Answer<'a> {
    human: &'a str,
    response: &'a str,
    proof: &'a VerifiedOwner,
    verdict: checklist_domain::review::Verdict,
    images: &'a [Value],
}
async fn publish(
    db: &mut PgConnection,
    work: &mut Review<'_>,
    source: &HumanRequest,
    request: &targets::Request,
    manifest: &targets::Manifest,
    answer: Answer<'_>,
) -> Result<Value> {
    let Answer {
        human,
        response,
        proof,
        verdict,
        images,
    } = answer;
    let review = new_id();
    let details = json!({"human_request_id":human,"human_response_id":response,
        "target_attachment_id":source.attachment,"target_sha256":source.digest,"inspected_images":images,
        "origin":"human_ui","owner_proof_id":proof.proof_id()});
    verdicts::insert_verdict(
        db,
        work,
        request,
        &review,
        verdicts::VerdictRecord {
            verdict,
            supersedes: None,
            details: &details,
        },
    )
    .await?;
    verdicts::update_request(db, work, request, &review, verdict, &json!({})).await?;
    let pass = verdict == checklist_domain::review::Verdict::Pass;
    let complete = transition(db, work, manifest, human, pass).await?;
    work.event(
        if pass {
            "human_approval_pass"
        } else {
            "human_approval_reject"
        },
        json!({"review_id":review,"manifest_id":manifest.id,"attachment_id":source.attachment}),
    )?;
    if complete {
        finish_human_completion(db, work, manifest, &review).await?;
    }

    Ok(
        json!({"id":review,"task_id":work.task,"manifest_id":manifest.id,
        "verdict":verdict.label(),"completion":{"completed":complete}}),
    )
}
async fn finish_human_completion(
    db: &mut PgConnection,
    work: &mut Review<'_>,
    manifest: &targets::Manifest,
    review: &str,
) -> Result<()> {
    checklist_integration_writeback::enqueue_done_for_manifest(
        db,
        work.project,
        work.task,
        work.revision()?,
        &manifest.details,
        None,
    )
    .await
    .map_err(|_| Error::Conflict)?;
    work.event(
        "task_completed",
        json!({"origin":"review_pass","review_id":review}),
    )
}
async fn transition(
    db: &mut PgConnection,
    work: &mut Review<'_>,
    manifest: &targets::Manifest,
    human: &str,
    pass: bool,
) -> Result<bool> {
    let p = work.project;
    let complete = pass
        && manifest.details["policy_snapshot"]["review_batch_policy"] != "hold_passing_for_batch"
        && verdicts::completion_blocker(db, work, manifest, false, Some(human), false)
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
        crate::review::TicketTransition {
            category,
            attempt: None,
            manifest: pass.then_some(manifest.id.as_str()),
            details: &ticket_details,
            target_status: &Value::Null,
        },
    )
    .await?;
    if pass {
        work.reconcile(db, WorkEvent::Status).await?;
    } else {
        targets::supersede_open(db, work, Some(&manifest.id)).await?;
        let return_triage = if let Some(id) = &manifest.attempt {
            crate::review::attempts::load(db, p, id)
                .await?
                .return_triage
        } else {
            None
        };
        work.reconcile_return(db, return_triage.as_deref()).await?;
    }

    Ok(complete)
}
