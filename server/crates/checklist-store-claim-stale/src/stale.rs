//! Cause-differentiated `STALE_CLAIM` details for work claims (CL-839).

use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::PgConnection;

/// Caller- and store-normalized metadata for classifying a stale or refused attempt.
pub struct StaleAttempt<'a> {
    pub id: &'a str,
    pub state: &'a str,
    pub session: Option<&'a str>,
    pub same_store: bool,
    pub caller_holds_session: bool,
    pub binding_changed: bool,
    pub caller_session: Option<&'a str>,
}

/// Build a cause-differentiated `STALE_CLAIM` fault distinguishing:
/// - `ended_attempt` (released, submitted, taken_over, or prior store generation)
/// - `same_conversation_new_session` (earlier generation/binding or distinct session of same verified conversation)
/// - `stale_token` (active holder supplied a rotated/wrong `claim_token`)
/// - `another_holder` (including `holder_is_owner`)
pub async fn stale_for_attempt(
    db: &mut PgConnection,
    ticket: &Value,
    task: &str,
    attempt: &StaleAttempt<'_>,
) -> Result<Fault, Fault> {
    let mut details = base_details(ticket, task, attempt);
    if attempt.state != "active" || !attempt.same_store {
        populate_ended(&mut details, ticket, attempt);
        return Ok(Fault::Rule("STALE_CLAIM", details));
    }
    if attempt.caller_holds_session {
        populate_caller_session(&mut details, attempt);
        return Ok(Fault::Rule("STALE_CLAIM", details));
    }
    if let (Some(caller), Some(holder)) = (attempt.caller_session, attempt.session)
        && same_native_conversation(db, holder, caller).await?
    {
        populate_same_conversation(&mut details, holder, caller);
        return Ok(Fault::Rule("STALE_CLAIM", details));
    }
    populate_another_holder(&mut details, attempt);
    Ok(Fault::Rule("STALE_CLAIM", details))
}

/// Build a `STALE_CLAIM` fault when `expected_attempt_revision` no longer matches.
pub async fn revision_mismatch_fault(
    db: &mut PgConnection,
    ticket: &Value,
    task: &str,
    attempt: &StaleAttempt<'_>,
) -> Result<Fault, Fault> {
    if attempt.state != "active" || !attempt.same_store {
        return stale_for_attempt(db, ticket, task, attempt).await;
    }
    Ok(Fault::Rule(
        "STALE_CLAIM",
        json!({
            "stale_reason": "ended_attempt",
            "task_id": task,
            "attempt_id": attempt.id,
            "attempt_state": attempt.state,
            "current_attempt_id": ticket["active_attempt_id"],
            "current_revision": ticket["revision"],
            "reason": "The supplied expected_attempt_revision no longer matches the attempt.",
            "next_step": "Inspect work_resume or task_context to refresh attempt state before retrying."
        }),
    ))
}

/// True when an owner-held attempt matches every precondition for credential rotation.
pub fn matches_owner_attempt(
    (attempt_task, work_task, state, principal, actor_principal): (
        &str,
        &str,
        &str,
        Option<&str>,
        &str,
    ),
    (has_parent, has_session, has_token_verifier, same_store): (bool, bool, bool, bool),
    (attempt_revision, expected_revision): (i64, i64),
) -> bool {
    attempt_task == work_task
        && state == "active"
        && !has_parent
        && !has_session
        && principal == Some(actor_principal)
        && has_token_verifier
        && same_store
        && attempt_revision == expected_revision
}

/// True when a returned implementation attempt can rotate its token in place on `work_claim`.
pub fn can_resume_returned(
    (phase, live_phase, state): (&str, &str, &str),
    (has_parent, same_store, bound_to_caller, has_frozen): (bool, bool, bool, bool),
    (details, args): (&Value, &Value),
) -> bool {
    phase == "implementation"
        && live_phase == phase
        && !has_parent
        && state == "active"
        && same_store
        && !details["returned_from_review_id"].is_null()
        && bound_to_caller
        && args.get("file_scopes").is_none()
        && args.get("lane_scopes").is_none()
        && !has_frozen
}

/// Build a `CLAIM_CONFLICT` fault for a live competing claim with fitting recovery guidance.
pub fn claim_conflict_fault(
    attempt_id: &str,
    holder_session: Option<&str>,
    self_held: bool,
) -> Fault {
    let (recovery, next_step) = if self_held {
        (
            "work_recover",
            "Call work_recover with project_id, task_id, expected_revision, action=\"confirm_stopped_revoke\", observation_refs, file_state_refs, and reason.",
        )
    } else {
        (
            "work_takeover",
            "Call work_takeover with project_id, task_id, current expected_revision, and a reason.",
        )
    };
    Fault::Rule(
        "CLAIM_CONFLICT",
        json!({
            "current_attempt_id": attempt_id,
            "holder_is_caller": self_held,
            "holder_session_id": holder_session,
            "recovery_tool": recovery,
            "next_step": next_step,
        }),
    )
}

/// Classify a credential-recovery mismatch into a structured `STALE_CLAIM` fault.
pub fn credential_stale_fault(
    ticket: &Value,
    task: &str,
    current: &Value,
    revision: Option<i64>,
    state_info: Option<(&str, bool, bool, bool)>,
) -> Fault {
    let stale_reason = match state_info {
        None => "ended_attempt",
        Some((state, same_store, _, _)) if state != "active" || !same_store => "ended_attempt",
        Some((_, _, has_session, same_principal)) if has_session || !same_principal => {
            "another_holder"
        }
        Some(_) => "stale_token",
    };
    Fault::Rule(
        "STALE_CLAIM",
        json!({
            "stale_reason": stale_reason,
            "task_id": task,
            "current_attempt_id": current,
            "current_attempt_revision": revision,
            "current_revision": ticket["revision"],
            "ticket_status_category": ticket["status_category"],
        }),
    )
}

fn base_details(ticket: &Value, task: &str, attempt: &StaleAttempt<'_>) -> Value {
    json!({
        "task_id": task,
        "attempt_id": attempt.id,
        "attempt_state": attempt.state,
        "current_attempt_id": ticket["active_attempt_id"],
        "current_revision": ticket["revision"],
        "ticket_status_category": ticket["status_category"],
    })
}

fn populate_ended(details: &mut Value, ticket: &Value, attempt: &StaleAttempt<'_>) {
    details["stale_reason"] = json!("ended_attempt");
    details["same_store"] = json!(attempt.same_store);
    if !attempt.same_store && attempt.state == "active" {
        details["reason"] =
            json!("Attempt belongs to a prior store generation and requires explicit recovery.");
        details["recovery_tool"] = json!("work_recover");
        details["next_step"] = json!(
            "Inspect work_resume and call work_recover with project_id, task_id, current expected_revision, action=\"confirm_stopped_revoke\", observation_refs, file_state_refs, and a reason."
        );
        return;
    }
    details["reason"] = json!(format!(
        "Attempt {} already ended with state '{}'.",
        attempt.id, attempt.state
    ));
    let open = ticket["active_attempt_id"].is_null()
        && matches!(
            ticket["status_category"].as_str(),
            Some("queued" | "blocked")
        );
    details["next_step"] = if open {
        json!(
            "Inspect work_resume or task_context, then call work_claim with project_id, task_id, and current expected_revision if work should continue."
        )
    } else if !ticket["active_attempt_id"].is_null() {
        json!(
            "Inspect work_resume or task_context to see the current active attempt and ticket state before taking further action."
        )
    } else {
        json!(
            "Inspect task_context; this attempt ended and the ticket is no longer open for pickup."
        )
    };
}

fn populate_caller_session(details: &mut Value, attempt: &StaleAttempt<'_>) {
    details["holder_is_caller"] = json!(true);
    details["holder_session_id"] = json!(attempt.session);
    details["same_conversation"] = json!(true);
    details["recovery_tool"] = json!("work_takeover");
    if attempt.binding_changed {
        details["stale_reason"] = json!("same_conversation_new_session");
        details["reason"] = json!(
            "This active claim belongs to an earlier session generation or workspace binding of your same conversation."
        );
        details["next_step"] = json!(
            "Inspect work_resume and recover your claim with work_takeover using project_id, task_id, current expected_revision, and a reason."
        );
    } else {
        details["stale_reason"] = json!("stale_token");
        details["reason"] = json!(
            "Your current session still holds this claim, but the supplied claim_token is stale or rotated."
        );
        details["next_step"] = json!(
            "Retry with your current claim_token, or inspect work_resume and recover a fresh token with work_takeover."
        );
    }
}

fn populate_same_conversation(details: &mut Value, holder: &str, caller: &str) {
    details["stale_reason"] = json!("same_conversation_new_session");
    details["same_conversation"] = json!(true);
    details["holder_is_caller"] = json!(false);
    details["holder_session_id"] = json!(holder);
    details["caller_session_id"] = json!(caller);
    details["recovery_tool"] = json!("work_takeover");
    details["reason"] =
        json!("This active claim is held by an earlier session of your same conversation.");
    details["next_step"] = json!(
        "Inspect work_resume, then recover your claim with work_takeover using project_id, task_id, current expected_revision, and a reason."
    );
}

fn populate_another_holder(details: &mut Value, attempt: &StaleAttempt<'_>) {
    let owner_held = attempt.session.is_none();
    details["stale_reason"] = json!("another_holder");
    details["same_conversation"] = json!(false);
    details["holder_is_caller"] = json!(false);
    details["holder_session_id"] = json!(attempt.session);
    if owner_held {
        details["holder_is_owner"] = json!(true);
        details["reason"] = json!("This active claim is held by the owner.");
        details["next_step"] =
            json!("Read task_context; an owner-held claim cannot be taken over by an agent.");
    } else {
        details["reason"] = json!("This active claim is held by another session.");
        details["next_step"] = json!(
            "Read task_context to inspect the current holder and coordinate; use work_takeover with a reason only if takeover is warranted."
        );
    }
}

async fn same_native_conversation(
    db: &mut PgConnection,
    holder_session: &str,
    caller_session: &str,
) -> Result<bool, Fault> {
    let matched: Option<bool> = sqlx::query_scalar(
        "SELECT COALESCE(
            h.provider = c.provider
            AND h.native_subagent_id IS NOT DISTINCT FROM c.native_subagent_id
            AND (
                (h.native_conversation_id IS NOT NULL AND h.native_conversation_id = c.native_conversation_id)
                OR (
                    h.reported_conversation_uuid IS NOT NULL
                    AND h.conversation_proof_location IS NOT NULL
                    AND c.conversation_proof_location IS NOT NULL
                    AND h.reported_conversation_uuid = c.reported_conversation_uuid
                )
            ),
            false
        )
        FROM checklist.sessions h
        JOIN checklist.sessions c ON c.id = $2
        WHERE h.id = $1",
    )
    .bind(holder_session)
    .bind(caller_session)
    .fetch_optional(&mut *db)
    .await?;
    Ok(matched.unwrap_or(false))
}
