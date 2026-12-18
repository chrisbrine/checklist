use super::checkpoint_details::{
    PriorCheckpoint, StructuredCheckpoint, check_expected_revision, load_changes_since_prior,
    load_prior_checkpoint, load_required_dependencies, prepare_report, sanitize_ordinary_reply,
};
use super::{Result, Work, attempts, eligible, reservations, scope_input};
use crate::WorkProofs;
use crate::directions::{self, DirectionProof};
use checklist_domain::authority::{Access, Scopes, VerifiedFiles};
use checklist_store_projects::{Fault, ReadError, new_id};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;

pub(in crate::work) async fn checkpoint(
    db: &mut PgConnection,
    work: &mut Work<'_>,
    method: &str,
    args: &Value,
    proofs: WorkProofs<'_>,
) -> Result<Value> {
    let mut attempt = attempts::authenticate(db, work, args).await?;
    check_expected_revision(args, &attempt)?;
    let scopes = maybe_adjust_scopes(db, work, &attempt, method, args, proofs.files).await?;
    let is_cp = method == "work_checkpoint";
    let (prior, structured) = prepare_checkpoint(db, work, &attempt, args, is_cp).await?;
    let report = structured.as_ref().map_or_else(|| json!({}), |s| s.report.clone());
    update_attempt(db, work, &mut attempt, &report, is_cp).await?;
    let mut value = attempt.view(work.project, &scopes);
    if let Some(parsed) = structured.as_ref() {
        record_checkpoint(db, work, &attempt, (args, parsed, prior.as_ref()), proofs.directions.as_ref(), &mut value).await?;
    }
    emit_checkpoint_event(
        work,
        &attempt,
        method,
        is_cp,
        (structured.as_ref(), value["checkpoint_id"].as_str()),
    );
    Ok(value)
}

async fn maybe_adjust_scopes(
    db: &mut PgConnection,
    work: &Work<'_>,
    attempt: &attempts::Attempt,
    method: &str,
    args: &Value,
    files: Option<&VerifiedFiles>,
) -> Result<Scopes> {
    let scopes = attempts::scopes(db, work.project, &attempt.id, false).await?;
    if method == "work_scope_adjust" || args.get("file_scopes").is_some() || args.get("lane_scopes").is_some() {
        return adjust_scopes(db, work, attempt, args, files, scopes).await;
    }
    Ok(scopes)
}

async fn prepare_checkpoint(
    db: &mut PgConnection,
    work: &Work<'_>,
    attempt: &attempts::Attempt,
    args: &Value,
    is_cp: bool,
) -> Result<(Option<PriorCheckpoint>, Option<StructuredCheckpoint>)> {
    if !is_cp {
        return Ok((None, None));
    }
    let prior = load_prior_checkpoint(db, work.project, work.task).await?;
    let parsed = prepare_report(args, attempt, &work.ticket)?;
    Ok((prior, Some(parsed)))
}

fn emit_checkpoint_event(
    work: &mut Work<'_>,
    attempt: &attempts::Attempt,
    method: &str,
    is_cp: bool,
    (structured, checkpoint_id): (Option<&StructuredCheckpoint>, Option<&str>),
) {
    let payload = match structured {
        Some(parsed) => json!({
            "attempt_id": attempt.id,
            "checkpoint_id": checkpoint_id,
            "waiting_for_resource": parsed.waiting_for_resource,
            "waits": parsed.waits,
            "next_responsible_role": parsed.next_responsible_role
        }),
        None => json!({"attempt_id": attempt.id}),
    };
    work.event(if is_cp { method } else { "work_scopes_adjusted" }, attempt.revision, payload);
}

async fn update_attempt(
    db: &mut PgConnection,
    work: &Work<'_>,
    attempt: &mut attempts::Attempt,
    report: &Value,
    checkpoint: bool,
) -> Result<()> {
    let updated: Option<(i64, Value)> = sqlx::query_as(
        "UPDATE checklist.attempts SET revision=revision+1,details=(details || $4::jsonb) ||
           CASE WHEN $5 THEN jsonb_build_object('last_checkpoint',statement_timestamp(),
             'waiting_since', CASE
                 WHEN ($4::jsonb)->>'waiting_for_resource' IS NULL THEN NULL
                 WHEN details->>'waiting_for_resource' IS DISTINCT FROM ($4::jsonb)->>'waiting_for_resource'
                    THEN statement_timestamp()
                 ELSE (details->>'waiting_since')::timestamptz END,
             'waiting_seconds', COALESCE((details->>'waiting_seconds')::bigint,0) +
               CASE WHEN details->>'waiting_since' IS NOT NULL AND
                    details->>'waiting_for_resource' IS DISTINCT FROM ($4::jsonb)->>'waiting_for_resource'
                 THEN GREATEST(0,EXTRACT(EPOCH FROM statement_timestamp()-(details->>'waiting_since')::timestamptz)::bigint)
                 ELSE 0 END)
           ELSE '{}'::jsonb END,
           health_progress_at=CASE WHEN $5 AND details->'progress' IS DISTINCT FROM ($4::jsonb)->'progress'
              THEN statement_timestamp() ELSE health_progress_at END
         WHERE project_id=$1 AND id=$2 AND revision=$3 RETURNING revision::bigint,details::jsonb",
    )
    .bind(work.project)
    .bind(&attempt.id)
    .bind(attempt.revision)
    .bind(report)
    .bind(checkpoint)
    .fetch_optional(&mut *db)
    .await?;
    let Some((revision, details)) = updated else {
        return Err(Fault::Rule(
            "REVISION_CONFLICT",
            json!({"attempt_id": attempt.id, "expected_revision": attempt.revision}),
        ));
    };
    attempt.revision = revision;
    attempt.details = details;
    Ok(())
}

async fn record_checkpoint(
    db: &mut PgConnection,
    work: &Work<'_>,
    attempt: &attempts::Attempt,
    (args, parsed, prior): (&Value, &StructuredCheckpoint, Option<&PriorCheckpoint>),
    proof: Option<&DirectionProof<'_>>,
    value: &mut Value,
) -> Result<()> {
    let scope = work.direction_scope();
    directions::validate_checkpoint(proof, db, &scope, args).await?;
    let checkpoint = new_id();
    let mut record = parsed.record.clone();
    record["attempt_revision"] = json!(attempt.revision);
    sqlx::query(
        "INSERT INTO checklist.workflow_records(project_id,id,task_id,family,revision,parent_id,actor,created_at,details)
         VALUES ($1,$2,$3,'checkpoint',1,$4,$5,statement_timestamp(),$6)",
    )
    .bind(work.project)
    .bind(&checkpoint)
    .bind(work.task)
    .bind(&attempt.id)
    .bind(&work.actor.principal)
    .bind(&record)
    .execute(&mut *db)
    .await?;
    let required_dependencies = load_required_dependencies(db, work.project, work.task).await?;
    let coordination_waits =
        checklist_store_projects::waits::load_task_waits(db, work.project, work.task).await?;
    let changes_since_prior = load_changes_since_prior(db, work, attempt, prior).await?;
    sanitize_ordinary_reply(value);
    value["checkpoint_id"] = json!(checkpoint);
    value["attempt_id"] = json!(attempt.id);
    value["attempt_revision"] = json!(attempt.revision);
    value["next_step"] = parsed.next_step.clone();
    value["next_responsible_role"] = json!(parsed.next_responsible_role);
    value["remaining_steps"] = parsed.remaining_steps.clone();
    value["open_issues"] = parsed.open_issues.clone();
    value["waits"] = parsed.waits.clone();
    value["coordination_waits"] = coordination_waits;
    value["required_dependencies"] = json!(required_dependencies);
    value["evidence_refs"] = parsed.evidence_refs.clone();
    value["handoff"] = parsed.handoff.clone();
    value["changes_since_prior"] = changes_since_prior;
    attach_direction_context(db, work, proof, &scope, value).await
}

async fn attach_direction_context(
    db: &mut PgConnection,
    work: &Work<'_>,
    proof: Option<&DirectionProof<'_>>,
    scope: &directions::DirectionScope<'_>,
    value: &mut Value,
) -> Result<()> {
    let Some(proof) = proof else {
        return Ok(());
    };
    let cursor = directions::mint(proof, db, scope).await?;
    let ticket = crate::tickets::projection(db, work.project, work.ticket.clone()).await?;
    let open = checklist_store_review::preparation::open_requests(db, work.project, &ticket)
        .await
        .map_err(|error| match error {
            ReadError::Auth(error) => Fault::from(checklist_store_core::Error::from(error)),
            ReadError::Rule(code, details) => Fault::Rule(code, details),
        })?;
    value["context"] = json!({"task":ticket,"project_id":work.project,
        "direction_cursor":cursor,"open_review_requests":open});
    value["direction_cursor"] = json!(cursor);
    Ok(())
}

async fn adjust_scopes(
    db: &mut PgConnection,
    work: &Work<'_>,
    attempt: &attempts::Attempt,
    args: &Value,
    proof: Option<&VerifiedFiles>,
    mut scopes: Scopes,
) -> Result<Scopes> {
    attempt.policy_current()?;
    if let Some(b) = &work.binding {
        eligible(work, b, &attempt.phase)?;
    }
    let ancestors = attempts::live_ancestors(db, work, attempt).await?;
    attempts::require_no_source(db, work.project, attempt).await?;
    scopes = scope_input(args, proof, scopes)?;
    if let Some(parent) = ancestors.first() {
        let bound = attempts::scopes(db, work.project, &parent.id, false).await?;
        if !bound.encloses(&scopes) {
            return Err(Fault::code("SCOPE_CONFLICT"));
        }
    }
    let children = attempts::descendants(db, work.project, attempt).await?;
    let mut delegated = BTreeMap::<String, i32>::new();
    for child in &children {
        let reserved = attempts::scopes(db, work.project, &child.id, false).await?;
        if reserved
            .files
            .iter()
            .any(|file| file.access == Access::Write && !scopes.encloses_file(file))
        {
            return Err(Fault::code("CHILD_WRITERS_ACTIVE"));
        }
        if child.parent.as_deref() == Some(&attempt.id) {
            for lane in reserved.lanes {
                *delegated.entry(lane.lane_id).or_default() += lane.units;
            }
        }
    }
    if delegated
        .iter()
        .any(|(lane, units)| scopes.units(lane) < *units)
    {
        return Err(Fault::code("CHILD_WRITERS_ACTIVE"));
    }
    let exempt = children
        .into_iter()
        .chain(ancestors)
        .map(|a| a.id)
        .collect();
    reservations::validate(db, work, attempt, &scopes, &exempt).await?;
    reservations::replace(db, work, attempt, &scopes).await?;
    Ok(scopes)
}
