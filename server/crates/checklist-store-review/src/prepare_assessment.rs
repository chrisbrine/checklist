//! Read-only typed assessment template for an active independent review (`review_prepare_assessment`, CL-659).
mod build;
mod db;
#[cfg(test)]
mod tests;

use crate::submit_prepare::db as shared_db;
use crate::{claim, validation};
use checklist_store_projects::{
    Actor, Fault, effective_policy, id,
    keys::{KeyKind, resolve_id},
    project as load_project,
};
use serde_json::{Value, json};
use sqlx::PgConnection;

/// Verified active review claim and target bound to one exact manifest and gate.
pub struct VerifiedTarget {
    pub task_id: String,
    pub request_id: String,
    project_id: String,
    task_key: String,
    ticket_revision: i64,
    attempt_id: String,
    manifest_id: String,
    gate: String,
    acceptance_revision: i64,
}

impl VerifiedTarget {
    /// Arguments matching `review_context` for loading the exact post-claim contract and evidence.
    pub fn context_args(&self) -> Value {
        json!({
            "project_id": self.project_id, "task_id": self.task_id, "review_request_id": self.request_id,
            "target_manifest_id": self.manifest_id, "gate": self.gate,
        })
    }
}

struct OptionalSelectors<'a> {
    attempt_id: Option<&'a str>,
    review_request_id: Option<&'a str>,
    target_manifest_id: Option<&'a str>,
    gate: Option<&'a str>,
}

/// Strictly verify reviewer session, non-contributor independence, active review claim, and target match.
pub async fn verify_claim_and_target(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    actor: &Actor,
) -> Result<VerifiedTarget, Fault> {
    let task_id = resolve_task_id(db, project, args).await?;
    let selectors = parse_selectors(args)?;
    let (ticket, settings) = load_active_ticket(db, project, &task_id).await?;
    let binding = claim::verify_binding_for(db, (project, &task_id), &ticket, actor, false).await?;
    let current_manifest = ticket["current_manifest_id"].as_str().ok_or_else(|| {
        Fault::Rule(
            "REVIEW_TARGET_MISMATCH",
            json!({"task_id": task_id, "reason": "no_review_target"}),
        )
    })?;
    claim::independent(db, project, current_manifest, actor).await?;
    let attempt = verify_review_attempt(
        db,
        project,
        (&ticket, &settings),
        selectors.attempt_id,
        (actor, &binding),
    )
    .await?;
    let request = verify_review_request(
        db,
        project,
        &task_id,
        current_manifest,
        &attempt,
        &selectors,
    )
    .await?;
    Ok(VerifiedTarget {
        task_id,
        request_id: request.id,
        project_id: project.to_owned(),
        task_key: ticket["key"].as_str().unwrap_or_default().to_owned(),
        ticket_revision: ticket["revision"].as_i64().unwrap_or(1),
        attempt_id: attempt.id,
        manifest_id: request.manifest_id,
        gate: request.gate,
        acceptance_revision: ticket["acceptance_revision"].as_i64().unwrap_or(1),
    })
}

async fn resolve_task_id(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
) -> Result<String, Fault> {
    let raw_task = args["task_id"].as_str().ok_or_else(|| {
        Fault::Rule(
            "INVALID_INPUT",
            json!({"field": "task_id", "expected": "required field"}),
        )
    })?;
    resolve_id(db, project, KeyKind::Task, "task_id", raw_task).await
}

async fn load_active_ticket(
    db: &mut PgConnection,
    project: &str,
    task_id: &str,
) -> Result<(Value, Value), Fault> {
    let ticket = shared_db::load_ticket(db, project, task_id).await?;
    let settings = load_project(db, project).await?;
    if ticket["purged"] == true || settings["archived"] == true {
        return Err(Fault::code("NOT_FOUND"));
    }
    Ok((ticket, settings))
}

/// Build the typed assessment template from the authoritative post-claim review context and ticket history.
pub async fn build(
    db: &mut PgConnection,
    target: &VerifiedTarget,
    review_ctx: &Value,
    direction_cursor: String,
) -> Result<Value, Fault> {
    let artifact_ids: Vec<String> = review_ctx["target_manifest"]["evidence"]["artifact_refs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row["artifact_id"].as_str().map(str::to_owned))
        .collect();
    let image_rows =
        db::load_artifact_attachments(db, &target.project_id, &target.task_id, &artifact_ids)
            .await?;
    let prior_manifests =
        shared_db::load_prior_manifests(db, &target.project_id, &target.task_id).await?;
    let prior_reviews =
        shared_db::load_prior_reviews(db, &target.project_id, &target.task_id).await?;
    let view = build::TemplateTarget {
        project_id: &target.project_id,
        task_id: &target.task_id,
        task_key: &target.task_key,
        ticket_revision: target.ticket_revision,
        attempt_id: &target.attempt_id,
        request_id: &target.request_id,
        manifest_id: &target.manifest_id,
        gate: &target.gate,
        acceptance_revision: target.acceptance_revision,
    };
    Ok(build::build_template(
        &view,
        review_ctx,
        direction_cursor,
        &image_rows,
        &prior_manifests,
        &prior_reviews,
    ))
}

fn parse_selectors(args: &Value) -> Result<OptionalSelectors<'_>, Fault> {
    Ok(OptionalSelectors {
        attempt_id: parse_opt_id(args, "attempt_id")?,
        review_request_id: parse_opt_id(args, "review_request_id")?,
        target_manifest_id: parse_opt_id(args, "target_manifest_id")?,
        gate: parse_opt_gate(args)?,
    })
}

fn parse_opt_id<'a>(args: &'a Value, field: &'static str) -> Result<Option<&'a str>, Fault> {
    let Some(value) = args.get(field) else {
        return Ok(None);
    };
    id(value).map(Some).map_err(|_| {
        Fault::Rule(
            "INVALID_INPUT",
            json!({"field": field, "expected": "non-empty valid identifier"}),
        )
    })
}

fn parse_opt_gate(args: &Value) -> Result<Option<&str>, Fault> {
    let Some(value) = args.get("gate") else {
        return Ok(None);
    };
    validation::text(value, 100).map(Some).map_err(|_| {
        Fault::Rule(
            "INVALID_INPUT",
            json!({"field": "gate", "expected": "non-empty gate name up to 100 bytes"}),
        )
    })
}

async fn verify_review_attempt(
    db: &mut PgConnection,
    project: &str,
    records: (&Value, &Value),
    explicit_attempt: Option<&str>,
    caller: (&Actor, &claim::Binding),
) -> Result<claim::Attempt, Fault> {
    let ((ticket, settings), (actor, binding)) = (records, caller);
    let (task_id, active_id) = (
        ticket["id"].as_str().unwrap_or_default(),
        ticket["active_attempt_id"].as_str(),
    );
    let claim_ctx = claim::Claim {
        task: task_id,
        ticket,
        current_attempt: active_id,
        actor,
    };
    let attempt = claim::load_owned_top(
        db,
        (project, "review", false),
        &claim_ctx,
        explicit_attempt,
        Some(binding),
    )
    .await?;
    if !attempt.details["pending_policy_revision"].is_null() {
        return Err(Fault::policy_ack_required(&attempt.details));
    }
    let effective = effective_policy(
        &settings["policy"],
        ticket["kind"].as_str().unwrap_or("work"),
    );
    if !claim::allowed(&effective, binding, true) {
        return Err(Fault::code("POLICY_DENIED"));
    }
    Ok(attempt)
}

async fn verify_review_request(
    db: &mut PgConnection,
    project: &str,
    task_id: &str,
    current_manifest: &str,
    attempt: &claim::Attempt,
    selectors: &OptionalSelectors<'_>,
) -> Result<db::ReviewRequestRow, Fault> {
    let req_id = attempt
        .request
        .as_deref()
        .ok_or_else(|| Fault::code("REVIEW_TARGET_MISMATCH"))?;
    let request = db::load_review_request(db, project, req_id).await?;
    let matches_attempt = request.task_id == task_id
        && request.state == "active"
        && Some(request.gate.as_str()) == attempt.gate.as_deref()
        && Some(request.manifest_id.as_str()) == attempt.manifest.as_deref()
        && request.manifest_id == current_manifest;
    let matches_explicit = selectors.review_request_id.is_none_or(|v| v == request.id)
        && selectors
            .target_manifest_id
            .is_none_or(|v| v == request.manifest_id)
        && selectors.gate.is_none_or(|v| v == request.gate);
    if !matches_attempt || !matches_explicit {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    if request.gate == "human_approval" {
        return Err(Fault::code("HUMAN_CHANNEL_REQUIRED"));
    }
    Ok(request)
}
