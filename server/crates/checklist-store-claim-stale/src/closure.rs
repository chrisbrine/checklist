//! Pure owner-closure reply validation and recovery continuation helpers (CL-839).

use checklist_store_core::Error;
use checklist_store_projects::Fault;
use serde_json::{Value, json};

/// Compact summary of the latest prior checkpoint record for delta reporting.
pub struct PriorCheckpoint {
    pub id: String,
    pub created_at: String,
    pub policy_revision: Option<i64>,
}

impl PriorCheckpoint {
    /// Construct a prior checkpoint summary from a persisted checkpoint record row.
    pub fn from_row((id, created_at, _, details): (String, String, Option<String>, Value)) -> Self {
        Self {
            id,
            created_at,
            policy_revision: details["policy_revision"].as_i64(),
        }
    }
}

/// Build the checkpoint or scope-adjust audit event payload.
pub fn checkpoint_event_payload(
    attempt_id: &str,
    checkpoint_id: Option<&str>,
    structured: Option<(&Option<String>, &Value, &String)>,
) -> Value {
    match structured {
        Some((waiting_for_resource, waits, next_responsible_role)) => json!({
            "attempt_id": attempt_id,
            "checkpoint_id": checkpoint_id,
            "waiting_for_resource": waiting_for_resource,
            "waits": waits,
            "next_responsible_role": next_responsible_role
        }),
        None => json!({"attempt_id": attempt_id}),
    }
}

/// Populate structured checkpoint fields onto the ordinary `work_checkpoint` reply.
pub fn populate_checkpoint_reply(
    value: &mut Value,
    (checkpoint_id, attempt_id, attempt_revision): (&str, &str, i64),
    parsed: &checklist_store_projects::checkpoint::StructuredCheckpoint,
    (coordination_waits, required_dependencies, changes_since_prior): (Value, Vec<Value>, Value),
) {
    checklist_store_projects::checkpoint::sanitize_ordinary_reply(value);
    value["checkpoint_id"] = json!(checkpoint_id);
    value["attempt_id"] = json!(attempt_id);
    value["attempt_revision"] = json!(attempt_revision);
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
}

/// Parse `original_command_id` and `expected_attempt_revision` for credential recovery.
pub fn parse_credential_args(args: &Value) -> Result<(&str, i64), Fault> {
    let original = args["original_command_id"]
        .as_str()
        .ok_or(Error::InvalidInput)?;
    let rev = args["expected_attempt_revision"]
        .as_i64()
        .filter(|rev| *rev > 0)
        .ok_or(Error::InvalidInput)?;
    Ok((original, rev))
}

/// Build the credential-rotation reply payload.
pub fn credential_reply(
    (id, project_id, task_id, revision, state): (&str, &str, &str, i64, &str),
    claim_token: String,
) -> Value {
    json!({
        "id": id,
        "project_id": project_id,
        "task_id": task_id,
        "revision": revision,
        "state": state,
        "claim_token": claim_token
    })
}

/// Extract and validate the host observation reference on an owner-closure recovery attempt.
pub fn closure_observation_ref<'a>(
    args: &Value,
    attempt_id: &str,
    details: &'a Value,
    same_store: bool,
) -> Result<&'a str, Fault> {
    let missing = || unproved(attempt_id, "host_process_and_registry_closure");
    let reference = details["native_closure_ref"]
        .as_str()
        .or_else(|| details["native_closure_pending"].as_str())
        .ok_or_else(missing)?;
    if args
        .get("observation_ref")
        .is_some_and(|claimed| claimed != reference)
        || !same_store
    {
        return Err(missing());
    }
    Ok(reference)
}

/// Attach a worker's final report metadata onto a release/takeover details object.
pub fn attach_final_report(details: &mut Value, report: &str, author: &str, digest: &str) {
    details["final_report"] = json!(report);
    details["final_report_author"] = json!(author);
    details["final_report_origin"] = json!("agent");
    details["final_report_sha256"] = json!(digest);
}

/// Build the durable JSON details payload for `work_recover` stopped-work confirmation.
pub fn recovery_details_json(
    (reason, origin, principal, session): (&str, &str, &str, Option<&str>),
    observations: Vec<&str>,
    file_state: Vec<&str>,
) -> Value {
    json!({
        "recovery_reason": reason,
        "recovery_origin": origin,
        "recovered_by": principal,
        "recovery_session_id": session,
        "stop_observation_refs": observations,
        "file_state_refs": file_state
    })
}

/// Inputs needed to assemble the `changes_since_prior` checkpoint summary JSON.
pub struct ChangesSincePriorInput<'a> {
    pub prior_id: Option<&'a str>,
    pub prior_created_at: Option<&'a str>,
    pub prior_policy_revision: Option<i64>,
    pub settings_policy_revision: Option<i64>,
    pub attempt_policy_revision: Option<i64>,
    pub attempt_state: &'a str,
    pub attempt_details: &'a Value,
    pub ticket: &'a Value,
    pub directions: Vec<Value>,
    pub requests: Vec<Value>,
}

/// Check an optional non-negative `expected_revision` argument against the attempt revision.
pub fn check_expected_revision(
    args: &Value,
    attempt_id: &str,
    attempt_revision: i64,
) -> Result<(), Fault> {
    let Some(raw) = args.get("expected_revision").filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let expected = raw.as_i64().filter(|&v| v >= 0).ok_or_else(|| {
        Fault::Rule(
            "INVALID_INPUT",
            json!({"field": "expected_revision", "expected": "nonnegative integer"}),
        )
    })?;
    if expected != attempt_revision {
        return Err(Fault::Rule(
            "REVISION_CONFLICT",
            json!({
                "field": "expected_revision",
                "attempt_id": attempt_id,
                "expected_revision": expected,
                "current_revision": attempt_revision
            }),
        ));
    }
    Ok(())
}

/// Format the structured `changes_since_prior` checkpoint payload.
pub fn format_changes_since_prior(input: ChangesSincePriorInput<'_>) -> Value {
    let current_policy_rev = input.settings_policy_revision.unwrap_or(1);
    let baseline_policy_rev = input
        .prior_policy_revision
        .or(input.attempt_policy_revision)
        .unwrap_or(current_policy_rev);
    let pending_policy_rev = input.attempt_details["pending_policy_revision"].as_i64();
    let policy_revoked = input.attempt_details["policy_authority_revoked"] == true;
    let policy_changed =
        pending_policy_rev.is_some() || current_policy_rev != baseline_policy_rev || policy_revoked;
    let health_pending = input
        .ticket
        .get("health_due_at")
        .is_some_and(|v| !v.is_null());
    let work_control_changed = pending_policy_rev.is_some() || policy_revoked || health_pending;
    let has_changes = !input.directions.is_empty()
        || policy_changed
        || work_control_changed
        || !input.requests.is_empty();
    let mut out = json!({
        "prior_checkpoint_id": input.prior_id,
        "prior_checkpoint_at": input.prior_created_at,
        "has_changes": has_changes,
        "new_directions": input.directions,
        "policy_changed": policy_changed,
        "current_policy_revision": current_policy_rev,
        "pending_policy_revision": pending_policy_rev,
        "work_control_changed": work_control_changed,
        "work_control": {
            "claim_state": input.attempt_state,
            "pending_policy_revision": pending_policy_rev,
            "policy_authority_revoked": policy_revoked,
            "health_check_pending": health_pending
        },
        "request_updates": input.requests
    });
    if policy_changed
        && let Some(pending) = input
            .attempt_details
            .get("pending_policy_snapshot")
            .filter(|v| !v.is_null())
    {
        out["changed_policy"] = pending.clone();
    }
    out
}

/// Validate the `action` field on host-observed owner closure recovery calls.
pub fn check_closure_action(args: &Value) -> Result<(), Fault> {
    if matches!(
        args["action"].as_str(),
        Some("confirm_stopped_revoke" | "mark_uncertain")
    ) {
        Ok(())
    } else {
        Err(Error::InvalidInput.into())
    }
}

/// Shape the response or pending/unproved fault from a trusted host closure observation.
pub fn closure_reply(
    ticket: &Value,
    (attempt_id, attempt_state, blocker): (&str, &str, &Value),
    reference: &str,
    observation: &Value,
) -> Result<Value, Fault> {
    if attempt_state == "released"
        && observation_lists(observation, "released_attempt_ids", attempt_id)
    {
        return Ok(json!({
            "attempt_id": attempt_id,
            "state": "released",
            "observation_ref": reference,
            "task": ticket
        }));
    }
    if attempt_state == "active"
        && observation_lists(observation, "pending_attempt_ids", attempt_id)
    {
        return Err(Fault::Rule(
            "NATIVE_CLOSURE_PENDING",
            json!({
                "attempt_id": attempt_id,
                "state": "release_pending",
                "observation_ref": reference,
                "blocked_on": blocker
            }),
        ));
    }
    Err(unproved(attempt_id, "host_process_and_registry_closure"))
}

/// Build a `NATIVE_CLOSURE_UNPROVEN` fault for a missing host closure proof capability.
pub fn unproved(attempt_id: &str, missing_capability: &str) -> Fault {
    Fault::Rule(
        "NATIVE_CLOSURE_UNPROVEN",
        json!({
            "attempt_id": attempt_id,
            "state": "unknown",
            "missing_capability": missing_capability
        }),
    )
}

/// Validate or default the continuation state for a released/taken-over attempt phase.
pub fn continuation<'a>(phase: &str, args: &'a Value) -> Result<&'a str, Fault> {
    let review = phase == "review";
    match args.get("continuation") {
        None => Ok(if review { "review" } else { "queue" }),
        Some(value) => match (review, value.as_str()) {
            (true, Some("review")) => Ok("review"),
            (false, Some(next @ ("queue" | "changes_requested" | "blocked"))) => Ok(next),
            (_, Some("queue" | "changes_requested" | "blocked" | "review")) => {
                Err(Fault::code("INVALID_TRANSITION"))
            }
            _ => Err(Fault::code("INVALID_INPUT")),
        },
    }
}

fn observation_lists(observation: &Value, key: &str, attempt_id: &str) -> bool {
    observation[key]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|id| id == attempt_id))
}

#[cfg(test)]
mod tests {
    use super::continuation;
    use checklist_store_projects::Fault;
    use serde_json::json;

    #[test]
    fn omitted_continuation_preserves_phase_defaults() {
        let args = json!({});
        assert_eq!(continuation("implementation", &args).unwrap(), "queue");
        assert_eq!(continuation("review", &args).unwrap(), "review");
    }

    #[test]
    fn explicit_continuation_must_match_phase() {
        let queue = json!({"continuation": "queue"});
        let changes = json!({"continuation": "changes_requested"});
        let review = json!({"continuation": "review"});
        assert_eq!(
            continuation("implementation", &changes).unwrap(),
            "changes_requested"
        );
        assert!(matches!(
            continuation("review", &queue),
            Err(Fault::Rule("INVALID_TRANSITION", _))
        ));
        assert!(matches!(
            continuation("implementation", &review),
            Err(Fault::Rule("INVALID_TRANSITION", _))
        ));
    }
}
