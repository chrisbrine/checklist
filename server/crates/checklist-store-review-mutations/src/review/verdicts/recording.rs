use super::*;
struct Target {
    attempt: attempts::Attempt,
    request: targets::Request,
    manifest: targets::Manifest,
    submitted_by: Option<Value>,
}
struct PreparedReview<'a> {
    verdict: Verdict,
    review: String,
    policy: Value,
    release_hold: Value,
    supersedes: Option<&'a str>,
    details: Value,
}
#[derive(Clone, Copy)]
struct Transition<'a> {
    args: &'a Value,
    manifest: &'a targets::Manifest,
    review: &'a str,
    verdict: Verdict,
    policy: &'a Value,
    release_hold: &'a Value,
}
pub(in crate::review) async fn record(
    db: &mut PgConnection,
    work: &mut Review<'_>,
    args: &Value,
    draft: Option<(&attempts::Attempt, Value)>,
) -> Result<Value> {
    let target = target(db, work, args, draft).await?;
    let mut prepared = prepare(db, work, args, &target).await?;
    insert_verdict(
        db,
        work,
        &target.request,
        &prepared.review,
        VerdictRecord {
            verdict: prepared.verdict,
            supersedes: prepared.supersedes,
            details: &prepared.details,
        },
    )
    .await?;
    update_request(
        db,
        work,
        &target.request,
        &prepared.review,
        prepared.verdict,
        args,
    )
    .await?;
    let report = attempts::final_report(args, &work.actor)?;
    attempts::finish(db, work, &target.attempt, "finished", &report).await?;
    let transition = Transition {
        args,
        manifest: &target.manifest,
        review: &prepared.review,
        verdict: prepared.verdict,
        policy: &prepared.policy,
        release_hold: &prepared.release_hold,
    };
    let completion = transition_ticket(db, work, transition, &mut prepared.details).await?;
    publish(db, work, &target, prepared, completion).await
}
async fn target(
    db: &mut PgConnection,
    work: &Review<'_>,
    args: &Value,
    draft: Option<(&attempts::Attempt, Value)>,
) -> Result<Target> {
    let (attempt, request, manifest, submitted_by);
    if let Some((selected, submitter)) = draft {
        let (target, evidence) = targets::review_target(db, work, args, selected, true).await?;
        attempt = None;
        request = target;
        manifest = evidence;
        submitted_by = Some(submitter);
    } else {
        let (claim, target, evidence) = targets::review_claim(db, work, args, true).await?;
        attempt = Some(claim);
        request = target;
        manifest = evidence;
        submitted_by = None;
    }
    let claim_id = id(&args["attempt_id"])?;
    let attempt = if let Some(attempt) = attempt {
        attempt
    } else {
        attempts::load(db, work.project, claim_id).await?
    };
    if submitted_by.is_none() {
        directions::validate(db, work, args).await?;
    } else {
        directions::require_addressed(db, work).await?;
    }

    Ok(Target {
        attempt,
        request,
        manifest,
        submitted_by,
    })
}
async fn prepare<'a>(
    db: &mut PgConnection,
    work: &Review<'_>,
    args: &'a Value,
    target: &Target,
) -> Result<PreparedReview<'a>> {
    let Target { attempt, request, manifest, submitted_by } = target;
    let verdict = input(validation::verdict(args))?;
    let (rubric, _) = crate::review::requirements::applied(work, Some(attempt))?;
    let checks = normalize_checks(db, work, args).await?;
    let assessment = assessment(
        db,
        work,
        manifest,
        AssessmentInput {
            attempt,
            args,
            verdict,
            checks: &checks,
            publishing_saved_draft: submitted_by.is_some(),
        },
    )
    .await?;
    let images = inspect_images(db, work, manifest, args, verdict).await?;
    let review = new_id();
    let policy = pinned_policy(db, work, attempt, manifest).await?;
    let release_hold = release_hold(work, args, manifest, verdict, &review, &policy)?;
    let supersedes = checklist_store_review::completion::superseded_verdict(db, work.project, work.task, args, &request.gate).await?;
    let (new_findings, resolutions) = findings::apply(
        db,
        work,
        args,
        verdict,
        findings::FindingTarget {
            manifest,
            gate: &request.gate,
            review: &review,
        },
    )
    .await?;
    let mut details = json!({"actor_session_id":work.actor.issuer,"review_attempt_id":attempt.id,
        "review_assessment":assessment,"checks":checks,"findings":new_findings,
        "finding_resolutions":resolutions,"reason":args["reason"],"check":args["check"],"review_requirement_snapshot":rubric,
        "blocked_on":verdict.blocked_on(),"submitted_by":submitted_by,"inspected_images":images});

    let scope = checklist_store_review::evidence_attachment::AttachmentScope {
        project: work.project, task: work.task, write: work.write,
    };
    let bundle = &manifest.details["evidence"]["playtest_bundle"];
    if let Some(retained) = checklist_store_review::playtest::retain(db, scope, bundle, args, &details, verdict).await? {
        details["retained_artifact_refs"] = json!(retained);
    }

    Ok(PreparedReview {
        verdict,
        review,
        policy,
        release_hold,
        supersedes,
        details,
    })
}
async fn transition_ticket(
    db: &mut PgConnection,
    work: &mut Review<'_>,
    input: Transition<'_>,
    details: &mut Value,
) -> Result<Value> {
    if input.verdict == Verdict::Reject || input.verdict.returns_implementation() {
        return return_implementation(db, work, input, details).await;
    }
    review_status(db, work, input).await
}
async fn return_implementation(
    db: &mut PgConnection,
    work: &mut Review<'_>,
    input: Transition<'_>,
    details: &mut Value,
) -> Result<Value> {
    let Transition { manifest, review, verdict, .. } = input;
    let mut ticket_details = json!({});

    let previous = if let Some(id) = manifest.attempt.as_deref() {
        Some(attempts::load(db, work.project, id).await?)
    } else {
        None
    };
    let return_triage = previous.as_ref().and_then(|p| p.return_triage.as_deref());
    ticket_details["release_hold"] = Value::Null;
    targets::supersede_open(db, work, Some(&manifest.id)).await?;
    let next_attempt = if verdict.returns_implementation() {
        let mut result = attempts::restore(db, work, previous.as_ref(), review).await?;
        result["review_id"] = json!(review);
        result["manifest_id"] = json!(manifest.id);
        let next = result["attempt_id"].as_str().map(str::to_owned);
        details["implementation_return"] = result;
        next
    } else {
        None
    };
    let category = if next_attempt.is_some() { "active" } else { "queued" };
    work.update(
        db,
        crate::review::TicketTransition {
            category,
            attempt: next_attempt.as_deref(),
            manifest: None,
            details: &ticket_details,
            target_status: &Value::Null,
        },
    )
    .await?;
    work.reconcile_return(db, return_triage).await?;
    return_notice(db, work, input, details).await?;
    Ok(json!({"completed":false}))
}
async fn return_notice(
    db: &mut PgConnection,
    work: &mut Review<'_>,
    input: Transition<'_>,
    details: &mut Value,
) -> Result<()> {
    let Transition { args, review, verdict, .. } = input;
    if verdict == Verdict::Reject {
        let body = format!(
            "Review {review} rejected this target and returned the ticket to Queued. \
                Any eligible implementer may claim it and submit a fresh target."
        );
        if let Some(message) = attempts::notice(db, work, review, &body, None).await? {
            details["return_notice_message_id"] = json!(message);
        }
    } else {
        let returned = &mut details["implementation_return"];
        let state = returned["state"].as_str().ok_or(Error::Conflict)?;
        let reason = text(args, "reason", 8_000)?;
        let body = format!(
            "Review {review} ({}) returned this ticket to implementation ({state}). {reason}",
            verdict.label()
        );
        attempts::notice(db, work, review, &body, Some(returned)).await?;
        work.event("review_returned_to_implementation", returned.clone())?;
    }

    Ok(())
}
async fn review_status(
    db: &mut PgConnection,
    work: &mut Review<'_>,
    input: Transition<'_>,
) -> Result<Value> {
    let Transition { args, manifest, verdict, policy, release_hold, .. } = input;
    let mut ticket_details = json!({});

    let completion = if verdict == Verdict::Pass {
        if !release_hold.is_null() {
            ticket_details["release_hold"] = release_hold.clone();
            json!({"completed":false,"waiting_for":"RELEASE_SET",
                    "release_set":release_hold["release_set"],"reason":release_hold["reason"]})
        } else if policy["review_batch_policy"] == "hold_passing_for_batch" {
            json!({"completed":false,"waiting_for":"PROJECT_HOLD"})
        } else if let Some(code) = completion_blocker(db, work, manifest, true, None, false).await?
        {
            json!({"completed":false,"waiting_for":code})
        } else {
            json!({"completed":true})
        }
    } else {
        json!({"completed":false})
    };
    let category = if completion["completed"] == true { "done" } else { "review" };
    work.update(
        db,
        crate::review::TicketTransition {
            category,
            attempt: None,
            manifest: Some(&manifest.id),
            details: &ticket_details,
            target_status: &args["target_status_id"],
        },
    )
    .await?;
    work.reconcile(db, WorkEvent::Status).await?;

    Ok(completion)
}
async fn publish(
    db: &mut PgConnection,
    work: &mut Review<'_>,
    target: &Target,
    prepared: PreparedReview<'_>,
    completion: Value,
) -> Result<Value> {
    let PreparedReview { verdict, review, mut details, .. } = prepared;
    let (request, manifest) = (&target.request, &target.manifest);
    details["completion"] = completion;
    save_result(db, work, &review, &details).await?;
    work.event(if verdict == Verdict::Reject { "review_reject" } else { "review_recorded" },
        json!({"review_id":review,"manifest_id":manifest.id,"gate":request.gate,"verdict":verdict.label()}))?;
    if details["completion"]["completed"] == true {
        checklist_integration_writeback::enqueue_done_for_manifest(
            db, work.project, work.task, work.revision()?, &manifest.details, None,
        ).await.map_err(|_| Error::Conflict)?;
        work.event("task_completed", json!({"origin":"review_pass","review_id":review}))?;
        let viewer = work.actor.proof.is_none().then_some(work.actor.issuer.as_str());
        details["closeout"] = checklist_store_projects::closeout::load(db, work.project, work.task, "done", viewer).await?;
    }
    details["id"] = json!(review);
    details["revision"] = 1.into();
    details["review_request_id"] = json!(request.id);
    details["manifest_id"] = json!(manifest.id);
    details["project_id"] = json!(work.project);
    details["task_id"] = json!(work.task);
    details["gate"] = json!(request.gate);
    details["verdict"] = json!(verdict.label());
    details["actor"] = json!(work.actor.principal);
    Ok(details)
}
