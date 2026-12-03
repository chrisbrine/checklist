//! Target-bound verdicts, persisted outcome transitions and independent completion.

use super::{
    Result, Review, actor, attempts, directions, evidence, findings, input, targets, text,
    validation,
};
use crate::{
    Error,
    admission::TransactionWork,
    authority::Subject,
    projects::{Actor, Fault, id, new_id, revision},
    tickets,
};
use checklist_domain::{review::Verdict, triages::WorkEvent};
use serde_json::{Value, json};
use sqlx::{Acquire, PgConnection};
use std::collections::BTreeSet;

pub(super) async fn record(
    db: &mut PgConnection,
    work: &mut Review<'_>,
    args: &Value,
    draft: Option<(&attempts::Attempt, Value)>,
) -> Result<Value> {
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
    let loaded;
    let attempt = if let Some(attempt) = attempt.as_ref() {
        attempt
    } else {
        loaded = attempts::load(db, work.project, claim_id).await?;
        &loaded
    };
    if submitted_by.is_none() {
        directions::validate(db, work, args).await?;
    } else {
        directions::require_addressed(db, work).await?;
    }
    let verdict = input(validation::verdict(args))?;
    let (rubric, _) = super::requirements::applied(work, Some(attempt))?;
    let checks = normalize_checks(db, work, args).await?;
    let assessment = assessment(db, work, &manifest, attempt, args, verdict, &checks).await?;
    let images = inspect_images(db, work, &manifest, args, verdict).await?;
    let review = new_id();
    let policy = pinned_policy(db, work, attempt, &manifest).await?;
    let release_hold = release_hold(work, args, &manifest, verdict, &review, &policy)?;
    let supersedes = args.get("supersedes_verdict_id").map(id).transpose()?;
    if let Some(previous) = supersedes {
        let right: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM checklist.reviews WHERE project_id=$1 AND task_id=$2 AND id=$3 AND gate=$4)",
        ).bind(work.project).bind(work.task).bind(previous).bind(&request.gate).fetch_one(&mut *db).await?;
        if !right {
            return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
        }
    }
    let (new_findings, resolutions) =
        findings::apply(db, work, args, verdict, &manifest, &request.gate, &review).await?;
    let mut details = json!({"actor_session_id":work.actor.issuer,"review_attempt_id":attempt.id,
        "review_assessment":assessment,"checks":checks,"findings":new_findings,
        "finding_resolutions":resolutions,"reason":args["reason"],"check":args["check"],"review_requirement_snapshot":rubric,
        "blocked_on":verdict.blocked_on(),"submitted_by":submitted_by,"inspected_images":images});
    insert_verdict(db, work, &request, &review, verdict, supersedes, &details).await?;
    update_request(db, work, &request, &review, verdict, args).await?;
    let report = attempts::final_report(args, &work.actor)?;
    attempts::finish(db, work, attempt, "finished", &report).await?;

    let completion;
    let mut ticket_details = json!({});
    if verdict == Verdict::Reject || verdict.returns_implementation() {
        let previous = if let Some(id) = manifest.attempt.as_deref() {
            Some(attempts::load(db, work.project, id).await?)
        } else {
            None
        };
        let return_triage = previous.as_ref().and_then(|p| p.return_triage.as_deref());
        completion = json!({"completed":false});
        ticket_details["release_hold"] = Value::Null;
        targets::supersede_open(db, work, Some(&manifest.id)).await?;
        let next_attempt = if verdict.returns_implementation() {
            let mut result = attempts::restore(db, work, previous.as_ref(), &review).await?;
            result["review_id"] = json!(review);
            result["manifest_id"] = json!(manifest.id);
            let next = result["attempt_id"].as_str().map(str::to_owned);
            details["implementation_return"] = result;
            next
        } else {
            None
        };
        let category = if next_attempt.is_some() {
            "active"
        } else {
            "queued"
        };
        work.update(
            db,
            category,
            next_attempt.as_deref(),
            None,
            &ticket_details,
            &Value::Null,
        )
        .await?;
        work.reconcile_return(db, return_triage).await?;
        if verdict == Verdict::Reject {
            let body = format!(
                "Review {review} rejected this target and returned the ticket to Queued. \
                Any eligible implementer may claim it and submit a fresh target."
            );
            if let Some(message) = attempts::notice(db, work, &review, &body, None).await? {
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
            attempts::notice(db, work, &review, &body, Some(returned)).await?;
            work.event("review_returned_to_implementation", returned.clone())?;
        }
    } else {
        if verdict == Verdict::Pass {
            completion = if !release_hold.is_null() {
                ticket_details["release_hold"] = release_hold.clone();
                json!({"completed":false,"waiting_for":"RELEASE_SET",
                    "release_set":release_hold["release_set"],"reason":release_hold["reason"]})
            } else if policy["review_batch_policy"] == "hold_passing_for_batch" {
                json!({"completed":false,"waiting_for":"PROJECT_HOLD"})
            } else if let Some(code) =
                completion_blocker(db, work, &manifest, true, None, false).await?
            {
                json!({"completed":false,"waiting_for":code})
            } else {
                json!({"completed":true})
            };
        } else {
            completion = json!({"completed":false});
        }
        let category = if completion["completed"] == true {
            "done"
        } else {
            "review"
        };
        work.update(
            db,
            category,
            None,
            Some(&manifest.id),
            &ticket_details,
            &args["target_status_id"],
        )
        .await?;
        work.reconcile(db, WorkEvent::Status).await?;
    }
    details["completion"] = completion;
    save_result(db, work, &review, &details).await?;
    work.event(if verdict == Verdict::Reject { "review_reject" } else { "review_recorded" },
        json!({"review_id":review,"manifest_id":manifest.id,"gate":request.gate,"verdict":verdict.label()}))?;
    if details["completion"]["completed"] == true {
        work.event(
            "task_completed",
            json!({"origin":"review_pass","review_id":review}),
        )?;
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
        return Err(Fault::code("INVALID_INPUT"));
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
    verdict: Verdict,
    supersedes: Option<&str>,
    details: &Value,
) -> Result<()> {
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

pub(super) async fn accepted_verdicts(
    db: &mut PgConnection,
    p: &str,
    task: &str,
    manifest: &str,
    current_revision: i64,
) -> Result<Vec<String>> {
    let current: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.tickets t JOIN checklist.manifests m
          ON m.project_id=t.project_id AND m.task_id=t.id AND m.id=t.current_manifest_id
          WHERE t.project_id=$1 AND t.id=$2 AND m.id=$3 AND m.acceptance_revision=$4
           AND COALESCE((t.details->>'acceptance_revision')::bigint,1)=$4)",
    )
    .bind(p)
    .bind(task)
    .bind(manifest)
    .bind(current_revision)
    .fetch_one(&mut *db)
    .await?;
    if !current {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    Ok(sqlx::query_scalar(
        "WITH latest AS (
          SELECT DISTINCT ON (gate) id,gate,state,details
           FROM checklist.review_requests WHERE project_id=$1 AND task_id=$2 AND manifest_id=$3
           ORDER BY gate,created_at DESC,id DESC
         )
         SELECT v.id::text FROM latest q JOIN checklist.reviews v ON v.project_id=$1 AND v.task_id=$2
          AND v.manifest_id=$3 AND v.review_request_id=q.id AND v.gate=q.gate AND v.id=q.details->>'latest_verdict_id'
         JOIN checklist.manifests m ON m.project_id=$1 AND m.task_id=$2 AND m.id=$3
         WHERE q.state='pass' AND v.verdict='pass' AND m.details->'required_gates' ? q.gate
          AND (q.gate <> 'human_approval' OR EXISTS(
             SELECT 1 FROM checklist.request_responses rsp JOIN checklist.owner_proofs proof ON proof.challenge_id=rsp.proof_id
              JOIN checklist.human_requests h ON h.project_id=rsp.project_id AND h.id=rsp.request_id
              WHERE h.project_id=$1 AND h.task_id=$2 AND h.target_manifest_id=$3
                AND h.id=v.details->>'human_request_id' AND rsp.id=v.details->>'human_response_id'
                AND rsp.origin='owner_verified' AND proof.action='human_request_answer'
                AND proof.principal=v.actor AND proof.challenge_id::text=v.details->>'owner_proof_id'))
         ORDER BY q.gate",
    ).bind(p).bind(task).bind(manifest).fetch_all(db).await?)
}

pub(super) async fn completion_blocker(
    db: &mut PgConnection,
    work: &Review<'_>,
    manifest: &targets::Manifest,
    closed_here: bool,
    answering: Option<&str>,
    releasing_hold: bool,
) -> Result<Option<&'static str>> {
    if !releasing_hold && work.ticket["release_hold"].is_object() {
        return Ok(Some("RELEASE_HOLD_ACTIVE"));
    }
    if work.ticket["readiness"] != "ready"
        || work.ticket["trashed"] == true
        || work.ticket["archived"] == true
        || work.ticket["disposition"] == "superseded"
    {
        return Ok(Some("NOT_READY"));
    }
    if (!closed_here && !work.ticket["active_attempt_id"].is_null())
        || (!work.ticket["active_verification_request_id"].is_null()
            && work.ticket["active_verification_request_id"].as_str() != answering)
    {
        return Ok(Some("CLAIM_CONFLICT"));
    }
    let source: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.workflow_records w WHERE project_id=$1 AND task_id=$2 AND family='source_execution'
           AND (state IN ('queued','running','interrupted') OR details->'process_stop_unverified'='true'::jsonb))",
    ).bind(work.project).bind(work.task).fetch_one(&mut *db).await?;
    if source {
        return Ok(Some("SOURCE_EXECUTION_ACTIVE"));
    }
    let blocking_request: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.human_requests WHERE project_id=$1 AND task_id=$2 AND blocking
          AND state NOT IN ('answered','resolved','canceled','cancelled','superseded') AND id IS DISTINCT FROM $3)",
    ).bind(work.project).bind(work.task).bind(answering).fetch_one(&mut *db).await?;
    if blocking_request
        || tickets::prerequisites(db, work.project, work.task)
            .await?
            .iter()
            .any(|r| r["required"] == true && r["satisfied"] != true)
    {
        return Ok(Some("DEPENDENCY_UNSATISFIED"));
    }
    if let Err(error) = directions::require_addressed(db, work).await {
        return match error {
            Fault::Rule(code, _) => Ok(Some(code)),
            error => Err(error),
        };
    }
    if findings::blockers(db, work, None).await? {
        return Ok(Some("FINDINGS_UNRESOLVED"));
    }
    let accepted = accepted_verdicts(
        db,
        work.project,
        work.task,
        &manifest.id,
        manifest.acceptance_revision,
    )
    .await?;
    if accepted.len() != manifest.gates()?.len() {
        return Ok(Some("DEPENDENCY_UNSATISFIED"));
    }
    let done_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.statuses WHERE project_id=$1 AND category='done' AND NOT retired)",
    ).bind(work.project).fetch_one(db).await?;
    Ok((!done_exists).then_some("INVALID_TRANSITION"))
}

pub(super) async fn complete(
    db: &mut PgConnection,
    work: &mut Review<'_>,
    args: &Value,
) -> Result<Value> {
    revision(args, work.revision()?)?;
    directions::validate(db, work, args).await?;
    let manifest = targets::load_manifest(db, work, id(&args["current_manifest_id"])?).await?;
    if let Some(code) = completion_blocker(db, work, &manifest, false, None, false).await? {
        return Err(Fault::code(code));
    }
    if args.get("accepted_verdict_ids").is_some() {
        let required: BTreeSet<_> = accepted_verdicts(
            db,
            work.project,
            work.task,
            &manifest.id,
            manifest.acceptance_revision,
        )
        .await?
        .into_iter()
        .collect();
        let ids = input(validation::array(args, "accepted_verdict_ids", 100))?;
        let supplied: BTreeSet<_> = ids
            .iter()
            .map(|value| Ok(id(value)?.to_owned()))
            .collect::<Result<_>>()?;
        if required != supplied || supplied.len() != ids.len() {
            return Err(Fault::code("EVIDENCE_STALE"));
        }
    }
    finish_ticket(db, work, &manifest, &args["target_status_id"]).await?;
    Ok(work.ticket.clone())
}

async fn finish_ticket(
    db: &mut PgConnection,
    work: &mut Review<'_>,
    manifest: &targets::Manifest,
    status: &Value,
) -> Result<()> {
    work.update(
        db,
        "done",
        None,
        Some(&manifest.id),
        &json!({"release_hold":null}),
        status,
    )
    .await?;
    work.reconcile(db, WorkEvent::Status).await?;
    work.event("task_completed", json!({"manifest_id":manifest.id}))?;
    Ok(())
}

pub(super) async fn complete_release_set(
    db: &mut PgConnection,
    p: &str,
    tasks: &[String],
    args: &Value,
    subject: &Subject<'_>,
    store: Option<&crate::Store>,
    archives: &super::Archives,
) -> Result<TransactionWork<Value>> {
    if tasks.is_empty() {
        return Err(Fault::code("NOT_FOUND"));
    }
    super::authorize(db, p, subject).await?;
    let supplied = args
        .get("expected_task_revisions")
        .ok_or_else(|| Fault::code("REVISION_REQUIRED"))?
        .as_object()
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    if supplied.len() != tasks.len() || tasks.iter().any(|task| !supplied.contains_key(task)) {
        return Err(Fault::code("REVISION_CONFLICT"));
    }
    let mut events = Vec::new();
    for task in tasks {
        super::lock_ticket(db, p, task).await?;
        let mut work = Review::load(db, p, task, actor(subject)).await?;
        work.store = store;
        work.archives = archives.clone();
        work.write = true;
        let input = args["direction_cursors"]
            .get(task)
            .map_or_else(|| json!({}), |cursor| json!({"direction_cursor":cursor}));
        directions::validate(db, &work, &input).await?;
        if supplied.get(task) != Some(&work.ticket["revision"]) {
            return Err(Fault::code("REVISION_CONFLICT"));
        }
        let target = id(&work.ticket["release_hold"]["manifest_id"])?;
        let manifest = targets::load_manifest(db, &work, target).await?;
        if let Some(code) = completion_blocker(db, &work, &manifest, false, None, true).await? {
            return Err(Fault::Rule(code, json!({"task_id":task})));
        }
        finish_ticket(db, &mut work, &manifest, &Value::Null).await?;
        events.extend(work.events);
    }
    let mut result =
        TransactionWork::new(json!({"release_set":args["release_set"],"completed_task_ids":tasks}));
    result.events = events;
    Ok(result)
}

async fn normalize_checks(
    db: &mut PgConnection,
    work: &Review<'_>,
    args: &Value,
) -> Result<Vec<Value>> {
    let mut output = Vec::new();
    for check in input(validation::array(args, "checks", 100))? {
        let mut check = check.clone();
        if !check.is_object() {
            return Err(Fault::code("INVALID_INPUT"));
        }
        if let Some(cause) = check.get("failure_cause") {
            if !matches!(check["result"].as_str(), Some("fail" | "failed")) {
                return Err(Fault::code("INVALID_INPUT"));
            }
            match cause.as_str() {
                Some("defect" | "environment") if check.get("cause_task_id").is_none() => (),
                Some("other_ticket") => {
                    let id = id(&check["cause_task_id"])?;
                    if id == work.task {
                        return Err(Fault::code("INVALID_INPUT"));
                    }
                    let other = tickets::raw(db, work.project, id).await?;
                    if other["purged"] == true {
                        return Err(Fault::code("NOT_FOUND"));
                    }
                    check["cause_task_key"] = other["key"].clone();
                    check["cause_task_title"] = other["title"].clone();
                }
                _ => return Err(Fault::code("INVALID_INPUT")),
            }
        } else if check.get("cause_task_id").is_some() {
            return Err(Fault::code("INVALID_INPUT"));
        }
        output.push(check);
    }
    Ok(output)
}

async fn assessment(
    db: &mut PgConnection,
    work: &Review<'_>,
    manifest: &targets::Manifest,
    attempt: &attempts::Attempt,
    args: &Value,
    verdict: Verdict,
    checks: &[Value],
) -> Result<Value> {
    let required = verdict == Verdict::Pass
        || (verdict == Verdict::Reject
            && manifest.details["evidence"]["playtest_bundle"].is_object());
    if !required && args.get("review_assessment").is_none() {
        return Ok(Value::Null);
    }
    let assessment = &args["review_assessment"];
    let contract = targets::contract(work, manifest, Some(attempt))?;
    if assessment["target_manifest_id"] != manifest.id
        || assessment["contract_sha256"] != contract["sha256"]
    {
        return Err(Fault::code("REVIEW_ASSESSMENT_REQUIRED"));
    }
    let fields = [
        "target_manifest_id",
        "contract_sha256",
        "acceptance",
        "project_requirements",
        "evidence_refs",
        "instruction_coverage",
        "all_applicable_project_requirements_assessed",
        "additional_requirements",
    ];
    if assessment.as_object().is_none_or(|input| {
        input.len() != fields.len() || !fields.iter().all(|key| input.contains_key(*key))
    }) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let refs = input(validation::array(assessment, "evidence_refs", 100))?;
    let owned = evidence::selected_refs(db, work, manifest, refs).await?;
    if required && !owned {
        return Err(Fault::code("REVIEW_ASSESSMENT_INCOMPLETE"));
    }
    for check in checks {
        if !evidence::selected_refs(
            db,
            work,
            manifest,
            input(validation::array(check, "evidence_refs", 100))?,
        )
        .await?
        {
            return Err(Fault::code("REVIEW_ASSESSMENT_INCOMPLETE"));
        }
    }
    let rubric_state = assess_rubric(db, work, manifest, attempt, &contract, refs).await?;
    if verdict == Verdict::Pass
        && (!rubric_state["missing_evidence_types"]
            .as_array()
            .is_some_and(Vec::is_empty)
            || rubric_state["ambiguous_reference_count"] != 0)
    {
        return Err(Fault::Rule("REVIEW_EVIDENCE_MISSING", rubric_state));
    }
    for section in ["acceptance", "project_requirements"] {
        let rows = input(validation::array(assessment, section, 1_000))?;
        let expected = input(validation::distinct(
            input(validation::array(&contract, section, 1_000))?,
            "id",
        ))?;
        if input(validation::distinct(rows, "requirement_id"))? != expected {
            return Err(Fault::code("REVIEW_ASSESSMENT_INCOMPLETE"));
        }
        for row in rows {
            assess_row(db, work, manifest, row, verdict).await?;
        }
    }
    let instructions = input(validation::array(
        &contract,
        "project_instruction_refs",
        1_000,
    ))?;
    let coverage = input(validation::array(assessment, "instruction_coverage", 1_000))?;
    let covered: BTreeSet<_> = coverage.iter().map(Value::to_string).collect();
    let expected: BTreeSet<_> = instructions.iter().map(Value::to_string).collect();
    let additional = input(validation::array(
        assessment,
        "additional_requirements",
        100,
    ))?;
    if assessment["all_applicable_project_requirements_assessed"] != true
        || expected != covered
        || coverage.len() != instructions.len()
        || (!instructions.is_empty() && additional.is_empty())
    {
        return Err(Fault::code("REVIEW_ASSESSMENT_INCOMPLETE"));
    }
    for row in additional {
        text(row, "requirement", 16_000)?;
        text(row, "source", 4_000)?;
        assess_row(db, work, manifest, row, verdict).await?;
    }
    let mut result = assessment.clone();
    result["contract"] = contract;
    result["review_evidence_requirements"] = rubric_state;
    Ok(result)
}

async fn assess_row(
    db: &mut PgConnection,
    work: &Review<'_>,
    manifest: &targets::Manifest,
    row: &Value,
    verdict: Verdict,
) -> Result<()> {
    let result = text(row, "result", 30)?;
    if !matches!(result, "pass" | "fail" | "not_applicable")
        || (verdict == Verdict::Pass && result == "fail")
    {
        return Err(Fault::code("REVIEW_ASSESSMENT_INCOMPLETE"));
    }
    text(row, "rationale", 8_000)?;
    evidence::selected_refs(
        db,
        work,
        manifest,
        input(validation::array(row, "evidence_refs", 100))?,
    )
    .await?;
    Ok(())
}

pub(super) async fn assess_rubric(
    db: &mut PgConnection,
    work: &Review<'_>,
    manifest: &targets::Manifest,
    attempt: &attempts::Attempt,
    contract: &Value,
    refs: &[Value],
) -> Result<Value> {
    let mut coverage = BTreeSet::new();
    let mut ambiguous = 0;
    for reference in refs {
        if reference.get("source_capture_id").is_some() {
            evidence::check_source_ref(manifest, reference)?;
            coverage.insert(String::from("source_capture"));
            continue;
        }
        let row = evidence::attachment(
            db,
            work,
            text(reference, "artifact_id", 512)?,
            &reference["sha256"],
        )
        .await?;
        match row.details["evidence_class"].as_str() {
            Some("reviewer_report")
                if row.details["review_attempt_id"] == attempt.id
                    && row.details["target_manifest_id"] == manifest.id
                    && row.details["author_session_id"] == work.actor.issuer =>
            {
                coverage.insert(String::from("reviewer_report"));
                coverage.insert(String::from("text_record"));
            }
            Some("image" | "text_record")
                if row.details["target_manifest_id"] == manifest.id
                    || manifest.details["evidence"]["artifact_refs"]
                        .as_array()
                        .is_some_and(|rows| rows.iter().any(|r| r == reference)) =>
            {
                if let Some(class) = row.details["evidence_class"].as_str() {
                    coverage.insert(class.to_owned());
                }
            }
            _ => {
                ambiguous += 1;
            }
        }
    }
    let rubric = &contract["review_requirements"]["requirement"];
    let missing: Vec<_> = rubric["required_evidence_types"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|class| !coverage.contains(*class))
        .collect();
    Ok(
        json!({"state":"evaluated","availability_evaluated":true,"missing_evidence_types":missing,
        "ambiguous_reference_count":ambiguous,"covered_evidence_types":coverage}),
    )
}

async fn inspect_images(
    db: &mut PgConnection,
    work: &Review<'_>,
    manifest: &targets::Manifest,
    args: &Value,
    verdict: Verdict,
) -> Result<Vec<Value>> {
    let proposed = input(validation::array(args, "inspected_images", 1_000))?;
    let distinct = input(validation::distinct(proposed, "artifact_id"))?;
    let mut images = BTreeSet::new();
    for row in input(validation::array(
        &manifest.details["evidence"],
        "artifact_refs",
        1_000,
    ))? {
        let id = text(row, "artifact_id", 512)?;
        let attachment = evidence::attachment(db, work, id, &row["sha256"]).await?;
        if attachment.details["evidence_class"] == "image"
            || attachment.details["content_type"]
                .as_str()
                .is_some_and(|mime| mime.starts_with("image/"))
        {
            images.insert(id);
            if let Some(inspection) = proposed.iter().find(|r| r["artifact_id"] == id)
                && (inspection["sha256"] != row["sha256"]
                    || inspection["target_manifest_id"] != manifest.id)
            {
                return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
            }
        }
    }
    if !distinct.is_subset(&images) {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    if verdict == Verdict::Pass && distinct != images {
        return Err(Fault::code("IMAGE_INSPECTION_REQUIRED"));
    }
    Ok(proposed.to_vec())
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
    attempt.live_top(work, "review")?;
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
