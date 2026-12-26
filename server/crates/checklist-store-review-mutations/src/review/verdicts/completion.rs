use super::*;

pub(in crate::review) async fn completion_blocker(
    db: &mut PgConnection,
    work: &Review<'_>,
    manifest: &targets::Manifest,
    closed_here: bool,
    answering: Option<&str>,
    releasing_hold: bool,
) -> Result<Option<&'static str>> {
    if let Some(code) = readiness(work, closed_here, answering, releasing_hold) {
        return Ok(Some(code));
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

pub(in crate::review) async fn complete(
    db: &mut PgConnection, work: &mut Review<'_>, args: &Value,
) -> Result<Value> {
    revision(args, work.revision()?)?;
    directions::validate(db, work, args).await?;
    let external_note = checklist_integration_writeback::parse_external_note_arg(args)
        .map_err(|reason| Fault::Rule("INVALID_INPUT", json!({"field":"external_note","reason":reason})))?;
    let manifest = targets::load_manifest(db, work, id(&args["current_manifest_id"])?).await?;
    if let Some(code) = completion_blocker(db, work, &manifest, false, None, false).await? {
        return Err(Fault::code(code));
    }
    verify_accepted_verdicts(db, work, &manifest, args).await?;
    finish_ticket(db, work, &manifest, &args["target_status_id"], external_note.as_deref()).await?;
    let mut ticket = work.ticket.clone();
    let viewer = work.actor.proof.is_none().then_some(work.actor.issuer.as_str());
    ticket["closeout"] = checklist_store_projects::closeout::load(db, work.project, work.task, "done", viewer).await?;
    Ok(ticket)
}

async fn verify_accepted_verdicts(
    db: &mut PgConnection, work: &Review<'_>, manifest: &targets::Manifest, args: &Value,
) -> Result<()> {
    if args.get("accepted_verdict_ids").is_none() { return Ok(()); }
    let required: BTreeSet<_> = accepted_verdicts(
        db, work.project, work.task, &manifest.id, manifest.acceptance_revision,
    ).await?.into_iter().collect();
    let ids = input(validation::array(args, "accepted_verdict_ids", 100))?;
    let supplied: BTreeSet<_> = ids
        .iter()
        .map(|value| Ok(id(value)?.to_owned()))
        .collect::<Result<_>>()?;
    if required != supplied || supplied.len() != ids.len() {
        return Err(Fault::stale_evidence(
            "verdict_ids_changed",
            json!({"manifest_id":manifest.id,"accepted_verdict_ids":required}),
            json!({"accepted_verdict_ids":ids}),
            "Read the current review verdicts and supply their IDs once each.",
        ));
    }
    Ok(())
}

pub(super) async fn finish_ticket(
    db: &mut PgConnection, work: &mut Review<'_>, manifest: &targets::Manifest, status: &Value, external_note: Option<&str>,
) -> Result<()> {
    work.update(db, crate::review::TicketTransition {
        category: "done", attempt: None, manifest: Some(&manifest.id), details: &json!({"release_hold":null}), target_status: status,
    }).await?;
    work.reconcile(db, WorkEvent::Status).await?;
    checklist_integration_writeback::enqueue_done_for_manifest(
        db, work.project, work.task, work.revision()?, &manifest.details, external_note,
    ).await.map_err(|_| Error::Conflict)?;
    work.event("task_completed", json!({"manifest_id":manifest.id}))?;
    Ok(())
}

fn readiness(
    work: &Review<'_>,
    closed_here: bool,
    answering: Option<&str>,
    releasing_hold: bool,
) -> Option<&'static str> {
    if !releasing_hold && work.ticket["release_hold"].is_object() {
        return Some("RELEASE_HOLD_ACTIVE");
    }
    if work.ticket["readiness"] != "ready"
        || work.ticket["trashed"] == true
        || work.ticket["archived"] == true
        || work.ticket["disposition"] == "superseded"
    {
        return Some("NOT_READY");
    }
    if (!closed_here && !work.ticket["active_attempt_id"].is_null())
        || (!work.ticket["active_verification_request_id"].is_null()
            && work.ticket["active_verification_request_id"].as_str() != answering)
    {
        return Some("CLAIM_CONFLICT");
    }

    None
}
