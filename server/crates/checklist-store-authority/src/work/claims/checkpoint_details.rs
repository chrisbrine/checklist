//! Checkpoint revision guards, prior lookup, and change summary helpers (CL-644).

use super::{Result, Work, attempts};
pub(super) use checklist_store_claim_stale::PriorCheckpoint;
pub(super) use checklist_store_projects::checkpoint::{
    AttemptMeta, StructuredCheckpoint, load_required_dependencies,
};
use checklist_store_projects::{Fault, checkpoint};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(super) fn prepare_report(
    args: &Value,
    attempt: &attempts::Attempt,
    ticket: &Value,
) -> Result<StructuredCheckpoint> {
    let mut parsed = checkpoint::parse_checkpoint(
        args,
        AttemptMeta {
            id: &attempt.id,
            session: attempt.session.as_deref(),
            phase: &attempt.phase,
            policy_revision: attempt.policy_revision,
        },
    )?;
    let supersedes = args.get("supersedes_council");
    if args.get("council").is_some() || supersedes.is_some() {
        if attempt.phase != "implementation" || attempt.parent.is_some() {
            return Err(Fault::code("STALE_CLAIM"));
        }
        let raw = args["council"].to_string();
        checkpoint::reject_credentials_with_token(&raw, "council", args["claim_token"].as_str())?;
        let round = checklist_domain::council::pin(
            ticket,
            &attempt.details["council"],
            &args["council"],
            supersedes,
            checklist_store_projects::new_id(),
        )
        .map_err(checklist_store_review::council::invalid)?;
        parsed.report["council"] = round.clone();
        parsed.record["council"] = round;
    }
    Ok(parsed)
}

pub(super) fn stale_snapshot<'a>(
    work: &'a Work<'_>,
    attempt: &'a attempts::Attempt,
) -> checklist_store_claim_stale::StaleAttempt<'a> {
    let caller_holds_session = work.binding.as_ref().map_or_else(
        || attempt.session.is_none() && attempt.principal.as_deref() == Some(&work.actor.principal),
        |b| b.holds(attempt),
    );
    checklist_store_claim_stale::StaleAttempt {
        id: &attempt.id,
        state: &attempt.state,
        session: attempt.session.as_deref(),
        same_store: attempt.same_store(work.generation),
        caller_holds_session,
        binding_changed: work.binding.as_ref().is_some_and(|b| !attempt.bound_to(b)),
        caller_session: work.binding.as_ref().map(|b| b.session.as_str()),
    }
}

pub(super) async fn stale_for_attempt(
    db: &mut PgConnection,
    work: &Work<'_>,
    attempt: &attempts::Attempt,
) -> Result<Fault> {
    let snap = stale_snapshot(work, attempt);
    checklist_store_claim_stale::stale_for_attempt(db, &work.ticket, work.task, &snap).await
}

pub(super) async fn authenticate_checkpoint(
    db: &mut PgConnection,
    work: &Work<'_>,
    args: &Value,
) -> Result<attempts::Attempt> {
    match attempts::authenticate(db, work, args).await {
        Ok(attempt) => Ok(attempt),
        Err(Fault::Rule("STALE_CLAIM", _)) => {
            let attempt =
                attempts::load(db, work.project, crate::projects::id(&args["attempt_id"])?).await?;
            Err(stale_for_attempt(db, work, &attempt).await?)
        }
        Err(other) => Err(other),
    }
}

pub(super) fn check_expected_revision(args: &Value, attempt: &attempts::Attempt) -> Result<()> {
    checklist_store_claim_stale::check_expected_revision(args, &attempt.id, attempt.revision)
}

pub(super) async fn load_prior_checkpoint(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Option<PriorCheckpoint>> {
    let row = checkpoint::load_latest_checkpoint_record(db, project, task).await?;
    Ok(row.map(PriorCheckpoint::from_row))
}

pub(super) async fn load_changes_since_prior(
    db: &mut PgConnection,
    work: &Work<'_>,
    attempt: &attempts::Attempt,
    prior: Option<&PriorCheckpoint>,
) -> Result<Value> {
    let directions = checkpoint::load_open_directions(db, work.project, work.task).await?;
    let requests = load_task_requests(db, work.project, work.task).await?;
    Ok(checklist_store_claim_stale::format_changes_since_prior(
        checklist_store_claim_stale::ChangesSincePriorInput {
            prior_id: prior.map(|p| p.id.as_str()),
            prior_created_at: prior.map(|p| p.created_at.as_str()),
            prior_policy_revision: prior.and_then(|p| p.policy_revision),
            settings_policy_revision: work.settings["policy_revision"].as_i64(),
            attempt_policy_revision: attempt.policy_revision,
            attempt_state: &attempt.state,
            attempt_details: &attempt.details,
            ticket: &work.ticket,
            directions,
            requests,
        },
    ))
}

async fn load_task_requests(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Vec<Value>> {
    let rows: Vec<(String, String, bool, String, Option<String>)> = sqlx::query_as(
        "SELECT r.id::text, r.state, r.blocking,
                COALESCE(r.form->>'title', r.details->>'title', 'Owner request'),
                (SELECT to_char(rr.created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
                 FROM checklist.request_responses rr
                 WHERE rr.project_id=r.project_id AND rr.request_id=r.id
                 ORDER BY rr.created_at DESC, rr.id DESC LIMIT 1)
         FROM checklist.human_requests r
         WHERE r.project_id=$1 AND r.task_id=$2 AND r.state IN ('pending','answered')
         ORDER BY r.created_at DESC, r.id DESC
         LIMIT 10",
    )
    .bind(project)
    .bind(task)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, state, blocking, title, answered_at)| {
            json!({"request_id": id, "state": state, "blocking": blocking, "title": title, "answered_at": answered_at})
        })
        .collect())
}
