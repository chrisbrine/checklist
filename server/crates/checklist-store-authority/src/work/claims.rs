mod acquire;
mod checkpoint;
mod credential;
mod owner_closure;
mod recovery;

pub(super) use checkpoint::checkpoint;
pub(super) use credential::recover_credential;

use super::{
    Binding, FrozenClaim, Result, Work, arg_revision,
    attempts::{self, Attempt},
    required_text, reservations, scope_input,
};
use crate::{
    projects::{Fault, effective_policy, id},
    tickets,
};
use checklist_domain::{
    authority::{Scopes, VerifiedFiles},
    triages::WorkEvent,
};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;

pub(super) fn eligible(work: &Work<'_>, binding: &Binding, phase: &str) -> Result<()> {
    let (role, enrollment_role) = if phase == "review" {
        ("reviewer", "reviewer")
    } else {
        ("implementer", "worker")
    };
    let kind = work.ticket["kind"].as_str().unwrap_or("work");
    let policy = effective_policy(&work.settings["policy"], kind);
    if binding
        .roles
        .as_array()
        .is_none_or(|roles| !roles.iter().any(|value| value == enrollment_role))
        || policy["allowed_providers"]
            .as_array()
            .is_none_or(|allowed| !allowed.iter().any(|value| value == &binding.provider))
        || policy["roles"][role]["providers"]
            .as_array()
            .is_none_or(|allowed| !allowed.iter().any(|value| value == &binding.provider))
    {
        return Err(Fault::code("POLICY_DENIED"));
    }
    Ok(())
}

pub(super) fn validate_selection(work: &Work<'_>, args: &Value, phase: &str) -> Result<()> {
    if let Some(binding) = work.binding.as_ref() {
        let assignment = &work.ticket["planned_assignee"];
        if phase == "implementation"
            && (assignment == "human" || assignment["kind"] == "human" || work.assigned_owner)
        {
            return Err(Fault::code("POLICY_DENIED"));
        }
        eligible(work, binding, phase)?;
    }
    if args
        .get("policy_revision")
        .is_some_and(|rev| rev != &work.settings["policy_revision"])
    {
        return Err(Fault::code("POLICY_CHANGED"));
    }
    Ok(())
}

pub(super) async fn require_ready(db: &mut PgConnection, work: &Work<'_>) -> Result<()> {
    if work.ticket["trashed"] == true
        || work.ticket["archived"] == true
        || work.ticket["readiness"] != "ready"
    {
        return Err(Fault::code("NOT_READY"));
    }
    let blocked: Vec<_> = tickets::prerequisites(db, work.project, work.task)
        .await?
        .into_iter()
        .filter(|row| row["required"] == true && row["satisfied"] != true)
        .collect();
    if !blocked.is_empty() {
        return Err(Fault::Rule(
            "DEPENDENCY_UNSATISFIED",
            json!({"prerequisites":blocked}),
        ));
    }
    if work.ticket["disposition"] == "superseded" {
        return Err(Fault::code("TASK_SUPERSEDED"));
    }
    Ok(())
}

pub(super) async fn review_target(
    db: &mut PgConnection,
    work: &Work<'_>,
    a: &Attempt,
    state: &str,
) -> Result<()> {
    if a.phase != "review" {
        return Ok(());
    }
    if a.manifest.is_none()
        || work.ticket["current_manifest_id"].as_str() != a.manifest.as_deref()
        || a.request.is_none()
        || a.gate.is_none()
    {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    let right: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.review_requests q JOIN checklist.manifests m
         ON m.project_id=q.project_id AND m.task_id=q.task_id AND m.id=q.manifest_id
         WHERE q.project_id=$1 AND q.task_id=$2 AND q.id=$3 AND q.manifest_id=$4 AND q.gate=$5
         AND q.state=$6 AND m.acceptance_revision=$7)",
    )
    .bind(work.project)
    .bind(work.task)
    .bind(&a.request)
    .bind(&a.manifest)
    .bind(&a.gate)
    .bind(state)
    .bind(work.ticket["acceptance_revision"].as_i64().unwrap_or(1))
    .fetch_one(&mut *db)
    .await?;
    if !right {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    if a.gate.as_deref() == Some("human_approval") {
        return Err(Fault::code("HUMAN_CHANNEL_REQUIRED"));
    }
    let installation = work.binding.as_ref().map(|b| b.installation.as_str());
    let session = work.binding.as_ref().map(|b| b.session.as_str());
    let conflict: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.manifest_contributors c
         WHERE c.project_id=$1 AND c.manifest_id=$2
           AND (c.principal=$3 OR c.session_id=$4 OR c.snapshot->>'installation'=$5))
         OR EXISTS(SELECT 1 FROM checklist.manifests m LEFT JOIN checklist.attempts a
           ON a.project_id=m.project_id AND a.id=m.attempt_id
         WHERE m.project_id=$1 AND m.id=$2
           AND (a.principal=$3 OR a.session_id=$4 OR a.details->>'installation'=$5
             OR m.details->>'author_principal'=$3 OR m.details->>'author_session_id'=$4
             OR m.details->>'author_installation'=$5))",
    )
    .bind(work.project)
    .bind(&a.manifest)
    .bind(&work.actor.principal)
    .bind(session)
    .bind(installation)
    .fetch_one(db)
    .await?;
    if conflict {
        return Err(Fault::code("REVIEW_INDEPENDENCE"));
    }
    Ok(())
}

pub(super) async fn claim(
    db: &mut PgConnection,
    work: &mut Work<'_>,
    args: &Value,
    proof: Option<&VerifiedFiles>,
    frozen: Option<&FrozenClaim<'_>>,
) -> Result<Value> {
    arg_revision(args, &work.ticket)?;
    require_ready(db, work).await?;
    let phase = claim_phase(args)?;
    if phase == "review" && work.actor.proof.is_some() {
        return Err(Fault::code("REVIEW_INDEPENDENCE"));
    }
    validate_selection(work, args, phase)?;
    if let Some(current) = work.ticket["active_attempt_id"].as_str() {
        let live = attempts::load(db, work.project, current).await?;
        return acquire::resume_returned(db, work, args, phase, frozen, live).await;
    }
    if !work.ticket["active_verification_request_id"].is_null() {
        return Err(Fault::code("CLAIM_CONFLICT"));
    }
    if phase == "implementation"
        && !matches!(
            work.ticket["status_category"].as_str(),
            Some("queued" | "blocked")
        )
    {
        return Err(Fault::code("INVALID_TRANSITION"));
    }
    let mut attempt = attempts::fresh(
        work,
        phase,
        None,
        json!({"policy_snapshot":work.settings["policy"]}),
    );
    if phase == "review" {
        acquire::review_attempt(db, work, args, &mut attempt).await?;
    }
    let scopes = scope_input(args, proof, Scopes::default())?;
    if let Some(frozen) = frozen {
        reservations::pin_frozen(db, work.project, &mut attempt, &scopes, frozen).await?;
    }
    reservations::validate(db, work, &attempt, &scopes, &BTreeSet::new()).await?;
    if let Some(request) = attempt.request.as_deref() {
        change_request(db, work.project, request, "queued", "active").await?;
    }
    let token = attempts::insert(db, work.project, &attempt).await?;
    reservations::replace(db, work, &attempt, &scopes).await?;
    acquire::publish(db, work, &attempt, &scopes, token, phase).await
}

pub(super) fn claim_view(work: &Work<'_>, a: &Attempt, scopes: &Scopes, token: String) -> Value {
    let mut reply = a.view(work.project, scopes);
    reply["claim_token"] = json!(token);
    reply["task"] = work.ticket.clone();
    reply
}

async fn change_request(
    db: &mut PgConnection,
    project: &str,
    request: &str,
    from: &str,
    to: &str,
) -> Result<()> {
    let updated = sqlx::query(
        "UPDATE checklist.review_requests SET state=$3,revision=revision+1 WHERE project_id=$1 AND id=$2 AND state=$4",
    ).bind(project).bind(request).bind(to).bind(from).execute(db).await?.rows_affected();
    if updated != 1 {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    Ok(())
}

pub(super) async fn end(
    db: &mut PgConnection,
    work: &mut Work<'_>,
    method: &str,
    args: &Value,
    proof: Option<&VerifiedFiles>,
) -> Result<Value> {
    let recover = method == "work_recover";
    if recover && work.actor.proof.is_some() {
        return owner_closure::recover(db, work, args).await;
    }
    let attempt = if recover {
        let Some(attempt) = recovery::attempt(db, work, args, proof).await? else {
            return Ok(work.ticket.clone());
        };
        attempt
    } else {
        attempts::authenticate(db, work, args).await?
    };
    if !recover && work.actor.proof.is_some() {
        require_owner_release(work, &attempt, args)?;
    }
    attempts::require_no_writable_children(db, work.project, &attempt).await?;
    let reason = required_text(args, "reason", 4000)?;
    let details = recovery::details(db, work, &attempt, args, recover, reason).await?;
    let state = if recover { "revoked" } else { "released" };
    let category = if recover {
        "blocked"
    } else if attempt.phase == "review" {
        "review"
    } else {
        "queued"
    };
    finish_for_pickup(db, work, &attempt, state, category, &details).await?;
    let revision = work.ticket["revision"].as_i64().ok_or(Error::Conflict)?;
    work.event(
        if recover {
            "claim_revoked"
        } else {
            "work_released"
        },
        revision,
        json!({"attempt_id":attempt.id,"reason":reason}),
    );
    if attempt.parent.is_some() {
        return Ok(json!({"attempt_id":attempt.id,"state":state}));
    }
    Ok(work.ticket.clone())
}

fn require_owner_release(work: &Work<'_>, attempt: &Attempt, args: &Value) -> Result<()> {
    if args
        .get("task_id")
        .is_some_and(|task| task.as_str() != Some(work.task))
        || attempt.parent.is_some()
        || attempt.generation.is_some()
        || work.ticket["active_attempt_id"].as_str() != Some(&attempt.id)
    {
        return Err(Fault::code("STALE_CLAIM"));
    }
    if attempt.phase == "review" && (attempt.request.is_none() || attempt.manifest.is_none()) {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    Ok(())
}

pub(super) async fn finish_for_pickup(
    db: &mut PgConnection,
    work: &mut Work<'_>,
    a: &Attempt,
    state: &str,
    category: &str,
    details: &Value,
) -> Result<()> {
    if let Some(request) = a.request.as_deref() {
        let target = if work.ticket["current_manifest_id"].as_str() == a.manifest.as_deref() {
            "queued"
        } else {
            "superseded"
        };
        change_request(db, work.project, request, "active", target).await?;
    }
    attempts::finish(db, work.project, a, state, details).await?;
    if a.parent.is_none() {
        work.point_ticket(db, Some(&a.id), None, Some(category))
            .await?;
        work.reconcile(db, WorkEvent::Status).await?;
    }
    Ok(())
}

fn evidence_refs<'a>(args: &'a Value, key: &str) -> Result<Vec<&'a str>> {
    let refs = args[key]
        .as_array()
        .filter(|refs| !refs.is_empty() && refs.len() <= 200)
        .ok_or_else(|| Fault::code("RECOVERY_REQUIRED"))?;
    refs.iter()
        .map(|value| Ok(checklist_store_projects::string(value, 1024, false)?.trim()))
        .collect()
}

async fn stop_runs(
    db: &mut PgConnection,
    work: &Work<'_>,
    a: &Attempt,
    args: &Value,
    details: &Value,
) -> Result<()> {
    let runs = attempts::source_runs(db, work.project, &a.id).await?;
    if runs.is_empty() {
        return Ok(());
    }
    let names = evidence_refs(args, "source_execution_ids")?;
    if names.len() != runs.len() || !runs.iter().all(|(id, _)| names.contains(&id.as_str())) {
        return Err(Fault::code("RECOVERY_REQUIRED"));
    }
    let revisions = args["expected_source_execution_revisions"]
        .as_object()
        .ok_or_else(|| Fault::code("REVISION_CONFLICT"))?;
    if revisions.len() != runs.len()
        || runs
            .iter()
            .any(|(id, rev)| revisions.get(id).and_then(Value::as_i64) != Some(*rev))
    {
        return Err(Fault::code("REVISION_CONFLICT"));
    }
    let mut details = details.clone();
    details["process_stop_unverified"] = false.into();
    details["stop_verified_by"] = json!(work.actor.principal);
    for (id, revision) in runs {
        sqlx::query(
            "UPDATE checklist.workflow_records SET state='stopped',revision=revision+1,
             details=details || $4::jsonb || jsonb_build_object('finished_at',statement_timestamp())
             WHERE project_id=$1 AND id=$2 AND revision=$3",
        )
        .bind(work.project)
        .bind(id)
        .bind(revision)
        .bind(&details)
        .execute(&mut *db)
        .await?;
    }
    Ok(())
}

fn claim_phase(args: &Value) -> Result<&str> {
    match args.get("phase") {
        None => Ok("implementation"),
        Some(value) => value
            .as_str()
            .filter(|phase| matches!(*phase, "implementation" | "review"))
            .ok_or_else(|| Fault::code("INVALID_INPUT")),
    }
}
