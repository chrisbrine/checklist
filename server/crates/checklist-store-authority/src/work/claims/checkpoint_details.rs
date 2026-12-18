//! Checkpoint revision guards, prior lookup, and change summary helpers (CL-644).

use super::{Result, Work, attempts};
pub(super) use checklist_store_projects::checkpoint::{
    AttemptMeta, StructuredCheckpoint, load_required_dependencies, sanitize_ordinary_reply,
};
use checklist_store_projects::{Fault, checkpoint};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(super) struct PriorCheckpoint {
    pub id: String,
    pub created_at: String,
    pub policy_revision: Option<i64>,
}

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

pub(super) fn check_expected_revision(args: &Value, attempt: &attempts::Attempt) -> Result<()> {
    let Some(raw) = args.get("expected_revision").filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let expected = raw.as_i64().filter(|&v| v >= 0).ok_or_else(|| {
        Fault::Rule(
            "INVALID_INPUT",
            json!({"field": "expected_revision", "expected": "nonnegative integer"}),
        )
    })?;
    if expected != attempt.revision {
        return Err(Fault::Rule(
            "REVISION_CONFLICT",
            json!({
                "field": "expected_revision", "attempt_id": attempt.id,
                "expected_revision": expected, "current_revision": attempt.revision
            }),
        ));
    }
    Ok(())
}

pub(super) async fn load_prior_checkpoint(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Option<PriorCheckpoint>> {
    let row = checkpoint::load_latest_checkpoint_record(db, project, task).await?;
    Ok(row.map(|(id, created_at, _, details)| PriorCheckpoint {
        id,
        created_at,
        policy_revision: details["policy_revision"].as_i64(),
    }))
}

pub(super) async fn load_changes_since_prior(
    db: &mut PgConnection,
    work: &Work<'_>,
    attempt: &attempts::Attempt,
    prior: Option<&PriorCheckpoint>,
) -> Result<Value> {
    let directions = checkpoint::load_open_directions(db, work.project, work.task).await?;
    let requests = load_task_requests(db, work.project, work.task).await?;
    let current_policy_rev = work.settings["policy_revision"].as_i64().unwrap_or(1);
    let baseline_policy_rev = prior
        .and_then(|p| p.policy_revision)
        .or(attempt.policy_revision)
        .unwrap_or(current_policy_rev);
    let pending_policy_rev = attempt.details["pending_policy_revision"].as_i64();
    let policy_revoked = attempt.details["policy_authority_revoked"] == true;
    let policy_changed =
        pending_policy_rev.is_some() || current_policy_rev != baseline_policy_rev || policy_revoked;
    let health_pending = work
        .ticket
        .get("health_due_at")
        .is_some_and(|v| !v.is_null());
    let work_control_changed = pending_policy_rev.is_some() || policy_revoked || health_pending;
    let has_changes =
        !directions.is_empty() || policy_changed || work_control_changed || !requests.is_empty();
    let mut out = json!({
        "prior_checkpoint_id": prior.map(|p| p.id.as_str()),
        "prior_checkpoint_at": prior.map(|p| p.created_at.as_str()),
        "has_changes": has_changes,
        "new_directions": directions,
        "policy_changed": policy_changed,
        "current_policy_revision": current_policy_rev,
        "pending_policy_revision": pending_policy_rev,
        "work_control_changed": work_control_changed,
        "work_control": {
            "claim_state": attempt.state,
            "pending_policy_revision": pending_policy_rev,
            "policy_authority_revoked": policy_revoked,
            "health_check_pending": health_pending
        },
        "request_updates": requests
    });
    if policy_changed
        && let Some(pending) = attempt
            .details
            .get("pending_policy_snapshot")
            .filter(|v| !v.is_null())
    {
        out["changed_policy"] = pending.clone();
    }
    Ok(out)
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
