use super::{Result, Work, attempts, eligible, required_text, reservations, scope_input};
use crate::WorkProofs;
use crate::directions::{self, DirectionProof, DirectionScope};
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
    let mut scopes = attempts::scopes(db, work.project, &attempt.id, false).await?;
    if method == "work_scope_adjust"
        || args.get("file_scopes").is_some()
        || args.get("lane_scopes").is_some()
    {
        scopes = adjust_scopes(db, work, &attempt, args, proofs.files, scopes).await?;
    }
    let report = if method == "work_checkpoint" {
        json!({"progress":required_text(args, "progress", 32000)?,
            "waiting_for_resource":args.get("waiting_for_resource").map(|_| required_text(args, "waiting_for_resource", 200)).transpose()?})
    } else {
        json!({})
    };
    update_attempt(db, work, &mut attempt, &report, method == "work_checkpoint").await?;
    let mut value = attempt.view(work.project, &scopes);
    if method == "work_checkpoint" {
        record_checkpoint(
            db,
            work,
            &attempt,
            args,
            proofs.directions.as_ref(),
            &mut value,
        )
        .await?;
    }
    work.event(
        if method == "work_checkpoint" {
            method
        } else {
            "work_scopes_adjusted"
        },
        attempt.revision,
        json!({"attempt_id":attempt.id}),
    );
    Ok(value)
}

async fn update_attempt(
    db: &mut PgConnection,
    work: &Work<'_>,
    attempt: &mut attempts::Attempt,
    report: &Value,
    checkpoint: bool,
) -> Result<()> {
    let (revision, details): (i64, Value) = sqlx::query_as(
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
    ).bind(work.project).bind(&attempt.id).bind(attempt.revision).bind(report)
      .bind(checkpoint).fetch_one(&mut *db).await?;
    attempt.revision = revision;
    attempt.details = details;
    Ok(())
}

async fn record_checkpoint(
    db: &mut PgConnection,
    work: &Work<'_>,
    attempt: &attempts::Attempt,
    args: &Value,
    proof: Option<&DirectionProof<'_>>,
    value: &mut Value,
) -> Result<()> {
    let scope = DirectionScope {
        project: work.project,
        task: work.task,
        actor: &work.actor,
        ticket: &work.ticket,
        settings: &work.settings,
    };
    directions::validate_checkpoint(proof, db, &scope, args).await?;
    let checkpoint = new_id();
    sqlx::query(
        "INSERT INTO checklist.workflow_records(project_id,id,task_id,family,revision,parent_id,actor,created_at,details)
         VALUES ($1,$2,$3,'checkpoint',1,$4,$5,statement_timestamp(),$6)",
    ).bind(work.project).bind(&checkpoint).bind(work.task).bind(&attempt.id).bind(&work.actor.principal)
      .bind(json!({"progress":value["progress"],"session_id":attempt.session,
          "direction_ids":args["direction_ids"],"waiting_for_resource":value["waiting_for_resource"]})).execute(&mut *db).await?;
    value["checkpoint_id"] = json!(checkpoint);
    if let Some(proof) = proof {
        let cursor = directions::mint(proof, db, &scope).await?;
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
    }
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
