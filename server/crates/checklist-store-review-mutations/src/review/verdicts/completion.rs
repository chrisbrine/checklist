use super::*;

pub(in crate::review) async fn accepted_verdicts(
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
            return Err(Fault::stale_evidence(
                "verdict_ids_changed",
                json!({"manifest_id":manifest.id,"accepted_verdict_ids":required}),
                json!({"accepted_verdict_ids":ids}),
                "Read the current review verdicts and supply their IDs once each.",
            ));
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
        crate::review::TicketTransition {
            category: "done",
            attempt: None,
            manifest: Some(&manifest.id),
            details: &json!({"release_hold":null}),
            target_status: status,
        },
    )
    .await?;
    work.reconcile(db, WorkEvent::Status).await?;
    work.event("task_completed", json!({"manifest_id":manifest.id}))?;
    Ok(())
}

pub(in crate::review) async fn complete_release_set(
    db: &mut PgConnection,
    p: &str,
    tasks: &[String],
    args: &Value,
    context: CompletionContext<'_>,
) -> Result<TransactionWork<Value>> {
    let CompletionContext {
        subject,
        store,
        archives,
    } = context;
    if tasks.is_empty() {
        return Err(Fault::code("NOT_FOUND"));
    }
    super::super::authorize(db, p, subject).await?;
    let supplied = args
        .get("expected_task_revisions")
        .ok_or_else(|| checklist_store_projects::revision_required("expected_task_revisions", "Read each task's current revision and pass expected_task_revisions."))?
        .as_object()
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    if supplied.len() != tasks.len() || tasks.iter().any(|task| !supplied.contains_key(task)) {
        return Err(Fault::code("REVISION_CONFLICT"));
    }
    let mut events = Vec::new();
    for task in tasks {
        super::super::lock_ticket(db, p, task).await?;
        let mut work = Review::load(db, p, task, actor(subject)).await?;
        work.store = store.copied();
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

pub(in crate::review) struct CompletionContext<'a> {
    pub subject: &'a Subject<'a>,
    pub store: Option<&'a crate::review::DirectionProof<'a>>,
    pub archives: &'a crate::review::Archives,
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
