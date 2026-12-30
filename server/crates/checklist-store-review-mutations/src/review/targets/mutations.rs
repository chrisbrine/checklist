use super::*;
use checklist_store_review::evidence_target::{
    acceptance_revision_changed, require_acceptance_revision,
};

fn resolve_submit_policy(work: &Review<'_>, attempt: &attempts::Attempt) -> Result<(Value, Vec<String>)> {
    let snapshot = attempt.details.get("policy_snapshot").filter(|v| v.is_object()).unwrap_or(&work.settings["policy"]);
    let policy = policy_for(&work.ticket, snapshot);
    let gates: Vec<String> = input(array(&policy, "required_gates", 100))?
        .iter().map(|gate| Ok(input(super::super::validation::text(gate, 100))?.to_owned())).collect::<Result<_>>()?;
    if gates.iter().collect::<BTreeSet<_>>().len() != gates.len() {
        return Err(Fault::code("POLICY_DENIED"));
    }
    Ok((policy, gates))
}

fn build_manifest_details(
    work: &Review<'_>, attempt: &attempts::Attempt, policy: &Value, gates: &[String],
    evidence: &Value, extras: (Vec<Value>, Option<String>),
) -> Value {
    let (inspection_snapshots, external_note) = extras;
    let mut details = json!({"author_principal":work.actor.principal,"author_session_id":attempt.session,
        "author_installation":attempt.details["installation"],"policy_snapshot":policy,"required_gates":gates,
        "evidence":evidence,"inspection_snapshots":inspection_snapshots});
    if let Some(note) = external_note { details["external_note"] = json!(note); }
    details
}

pub(in crate::review) async fn submit(db: &mut PgConnection, work: &mut Review<'_>, args: &Value) -> Result<Value> {
    let attempt = attempts::authenticate(db, work, args, "implementation").await?;
    let acceptance = work.ticket["acceptance_revision"].as_i64().unwrap_or(1);
    require_acceptance_revision(args, acceptance)?;
    directions::validate(db, work, args).await?;
    let (policy, gates) = resolve_submit_policy(work, &attempt)?;
    let external_note = checklist_store_core::integration_hooks::parse_external_note_arg(args)
        .map_err(|reason| Fault::Rule("INVALID_INPUT", json!({"field":"external_note","reason":reason})))?;
    let contributors = authority::implementation_contributors(db, work.project, work.task).await?;
    let evidence = evidence::submission(db, work, args, &attempt, &contributors, &policy).await?;
    bind_acceptance_to_capture(db, work, args, &evidence, acceptance).await?;
    let digest = Digest::canonical(&evidence).map_err(|_| Error::InvalidInput)?;
    let manifest = new_id();
    let mut report = attempts::final_report(args, &work.actor)?;
    report["manifest_id"] = json!(manifest);
    attempts::finish(db, work, &attempt, "submitted", &report).await?;
    let snapshots = checklist_store_projects::inspection_snapshot::capture(
        db, work.project, work.task, &evidence["artifact_refs"],
    ).await?;
    let details = build_manifest_details(work, &attempt, &policy, &gates, &evidence, (snapshots, external_note));
    sqlx::query(
        "INSERT INTO checklist.manifests(project_id,id,revision,task_id,attempt_id,digest,acceptance_revision,
            policy_revision,created_at,details) VALUES($1,$2,1,$3,$4,$5,$6,$7,statement_timestamp(),$8)",
    ).bind(work.project).bind(&manifest).bind(work.task).bind(&attempt.id).bind(digest.as_bytes())
      .bind(acceptance).bind(attempt.policy_revision).bind(&details).execute(&mut *db).await?;
    publish_contributors(db, work, &manifest, &contributors).await?;
    sqlx::query("UPDATE checklist.attempts SET manifest_id=$3,health_progress_at=statement_timestamp() WHERE project_id=$1 AND id=$2")
        .bind(work.project).bind(&attempt.id).bind(&manifest).execute(&mut *db).await?;
    let gate_refs: Vec<&str> = gates.iter().map(String::as_str).collect();
    finish_submission(db, work, args, &manifest, gate_refs, &attempt).await
}

async fn bind_acceptance_to_capture(
    db: &mut PgConnection,
    work: &Review<'_>,
    args: &Value,
    evidence: &Value,
    acceptance: i64,
) -> Result<()> {
    let explicit = args.get("acceptance_revision").is_some();
    let capture = &evidence["source_capture"];
    if capture["format"] != checklist_store_native::source_capture::FORMAT {
        return if explicit {
            Ok(())
        } else {
            Err(acceptance_revision_changed(acceptance, None))
        };
    }
    let current = work.revision()?;
    if !explicit {
        revision(args, current)?;
    }
    checklist_store_native::source_capture::bind_capture_revision(
        db,
        work.project,
        work.task,
        capture,
        (current, acceptance),
        explicit,
    )
    .await
}

pub(in crate::review) async fn request(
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
    supplemental_evidence(db, work, args, prior.as_ref(), &mut details).await?;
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
    designate_reviewer(db, work, args, &manifest, &mut details).await?;
    let request = insert_request(db, work, &manifest.id, gate, prior_id, &details).await?;
    work.update(
        db,
        crate::review::TicketTransition {
            category: "review",
            attempt: None,
            manifest: Some(&manifest.id),
            details: &json!({}),
            target_status: &Value::Null,
        },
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

async fn publish_contributors(
    db: &mut PgConnection,
    work: &Review<'_>,
    manifest: &str,
    contributors: &[Value],
) -> Result<()> {
    for (ordinal, contributor) in contributors.iter().enumerate() {
        sqlx::query(
            "INSERT INTO checklist.manifest_contributors(project_id,manifest_id,ordinal,principal,session_id,execution_domain,snapshot)
             VALUES($1,$2,$3,$4,$5,$6,$7)",
        ).bind(work.project).bind(manifest).bind(i32::try_from(ordinal).map_err(|_| Error::InvalidInput)?)
          .bind(contributor["principal"].as_str()).bind(contributor["session_id"].as_str())
          .bind(contributor["execution_domain"].as_str()).bind(contributor).execute(&mut *db).await?;
    }
    Ok(())
}
async fn finish_submission(
    db: &mut PgConnection,
    work: &mut Review<'_>,
    args: &Value,
    manifest: &str,
    gates: Vec<&str>,
    attempt: &attempts::Attempt,
) -> Result<Value> {
    supersede_open(db, work, None).await?;
    let mut requests = Vec::with_capacity(gates.len());
    for gate in gates {
        requests.push(insert_request(db, work, manifest, gate, None, &json!({})).await?);
    }
    work.update(
        db,
        crate::review::TicketTransition {
            category: "review",
            attempt: None,
            manifest: Some(manifest),
            details: &json!({"release_hold":null}),
            target_status: &args["target_status_id"],
        },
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
async fn supplemental_evidence(
    db: &mut PgConnection,
    work: &Review<'_>,
    args: &Value,
    prior: Option<&(String, String, Value)>,
    details: &mut Value,
) -> Result<()> {
    if args.get("supplemental_evidence_refs").is_some() {
        if prior.is_none_or(|(_, state, _)| state != "evidence_requested") {
            return Err(Fault::code("INVALID_INPUT"));
        }
        let refs = input(array(args, "supplemental_evidence_refs", 50))?;
        if refs.is_empty() {
            return Err(Fault::code("INVALID_INPUT"));
        }
        evidence::refs(db, work, refs).await?;
        details["supplemental_evidence_refs"] = json!(refs);
    }
    Ok(())
}
async fn designate_reviewer(
    db: &mut PgConnection,
    work: &Review<'_>,
    args: &Value,
    manifest: &Manifest,
    details: &mut Value,
) -> Result<()> {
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
                Some(&manifest.id),
                &binding.principal,
                Some(session),
                &json!([]),
            )
            .await?
        {
            return Err(Fault::code("REVIEW_INDEPENDENCE"));
        }
        details["reviewer_session_id"] = json!(session);
    }
    Ok(())
}
