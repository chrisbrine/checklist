//! Consistent MCP error recovery and write-outcome enrichment (CL-636).

mod actions;
pub(super) mod builders;
pub(super) mod reads;
pub(super) mod targets;

use serde_json::{Value, json};

pub struct CallHint<'a> {
    pub tool: &'a str,
    pub read_only: bool,
    pub args: &'a Value,
}

pub struct OutcomeSpec {
    pub code: String,
    pub write_outcome: Value,
    pub retryable: bool,
    pub intent_policy: Value,
}

/// Format an MCP tool error object while keeping existing `details` fields intact.
pub fn format_tool_error(code: &str, mut details: Value) -> Value {
    let message = details
        .get_mut("valid_fields")
        .and_then(Value::as_array_mut)
        .map(|fields| {
            fields.sort_unstable_by(|left, right| left.as_str().cmp(&right.as_str()));
            let valid = fields
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            format!("Unknown field name. Valid fields: {valid}.")
        });
    let mut error = json!({"code": code, "details": details});
    if let Some(message) = message {
        error["message"] = json!(message);
    }
    error
}

/// Prepend `"write_outcome":"applied"` to a raw succeeded command JSON object
/// without re-parsing exact numeric literals in `data`.
pub fn apply_applied_raw(raw: String) -> String {
    if !raw.starts_with('{') || raw.contains("\"write_outcome\"") {
        return raw;
    }
    raw.replacen('{', "{\"write_outcome\":\"applied\",", 1)
}

/// Extract reply fields, invoke `classify`, and decorate the MCP reply in place.
pub fn decorate_with(
    result: &mut Value,
    hint: &CallHint<'_>,
    applied: bool,
    classify: impl FnOnce(Option<&str>, Option<&str>, &Value, bool, bool) -> (Value, bool, Value),
) {
    if result.is_null() {
        return;
    }
    let is_error = result["isError"] == true;
    let data = &result["structuredContent"];
    let code = data["error"]["code"].as_str();
    let outcome =
        applied
            .then_some("succeeded")
            .or_else(|| match data["command_outcome"].as_str() {
                Some("historical") => match data["data"]["state"].as_str() {
                    Some("succeeded") => Some("succeeded"),
                    Some("failed" | "rejected") => Some("rejected"),
                    _ => Some("unknown"),
                },
                other => other,
            });
    let details = &data["error"]["details"];
    let has_id = data["command_id"].is_string();
    let (write_outcome, retryable, intent_policy) =
        classify(code, outcome, details, is_error, has_id);
    let eff_code = code.unwrap_or("OPERATION_ACCEPTED");
    decorate_tool_reply(
        result,
        hint,
        OutcomeSpec {
            code: eff_code.into(),
            write_outcome,
            retryable,
            intent_policy,
        },
    );
}

/// Decorate an MCP tool result in place with `write_outcome` and `recovery`,
/// preserving existing `error.code`, `error.details`, `command_id`, and `command_outcome`.
pub fn decorate_tool_reply(result: &mut Value, hint: &CallHint<'_>, spec: OutcomeSpec) {
    let (is_error, sync) = (
        result["isError"] == true,
        result.get("content").and_then(|c| c.get(0)).is_some(),
    );
    let Some(data) = result
        .get_mut("structuredContent")
        .filter(|v| v.is_object())
    else {
        return;
    };
    if !is_error {
        decorate_success(data, hint, &spec);
    } else {
        decorate_error(data, hint, &spec);
    }
    if let Some(text) = sync.then(|| data.to_string())
        && let Some(slot) = result.get_mut("content").and_then(|c| c.get_mut(0))
    {
        slot["text"] = json!(text);
    }
}

fn decorate_success(data: &mut Value, hint: &CallHint<'_>, spec: &OutcomeSpec) {
    let has_outcome = data.get("command_outcome").is_some();
    if hint.read_only && !has_outcome {
        return;
    }
    data["write_outcome"] = spec.write_outcome.clone();
    let Some(outcome) = spec.write_outcome.as_str() else {
        return;
    };
    if !matches!(outcome, "accepted" | "unknown") {
        super::reconciliation::attach_for_mcp(data, hint, false, &spec.code);
        return;
    }
    let next = actions::accepted_next_action(hint, data).or_else(|| {
        (outcome == "unknown")
            .then(|| actions::next_action(hint, "COMMAND_OUTCOME_UNKNOWN", &Value::Null, data))
            .flatten()
    });
    let (code, resource, advice) = if outcome == "accepted" {
        ("OPERATION_ACCEPTED", "operation", advice_for_accepted())
    } else {
        (
            "COMMAND_OUTCOME_UNKNOWN",
            if data.get("operation_id").is_some() {
                "operation"
            } else {
                "command"
            },
            unknown_advice("COMMAND_OUTCOME_UNKNOWN", &Value::Null),
        )
    };
    let mut recovery = json!({
        "code": code,
        "write_outcome": outcome,
        "affected": {"resource": resource},
        "retry": {
            "retryable": spec.retryable,
            "intent_policy": spec.intent_policy,
            "advice": advice,
        }
    });
    if let Some(action) = next {
        recovery["next_action"] = action;
    }
    data["recovery"] = recovery;
    super::reconciliation::attach_for_mcp(data, hint, false, code);
}

fn decorate_error(data: &mut Value, hint: &CallHint<'_>, spec: &OutcomeSpec) {
    let details = data["error"]["details"].clone();
    let has_id = data["command_id"].is_string();
    let affected = targets::affected_target(hint, &spec.code, &details);
    let current_rev = targets::current_revision(&spec.code, &details);
    let advice = retry_advice(
        &spec.code,
        spec.write_outcome.as_str().unwrap_or_default(),
        &details,
        has_id,
    );
    let next = actions::next_action(hint, &spec.code, &details, data);
    let mut recovery = json!({
        "code": spec.code,
        "write_outcome": spec.write_outcome,
        "affected": affected,
        "retry": {
            "retryable": spec.retryable,
            "intent_policy": spec.intent_policy,
            "advice": advice,
        }
    });
    if let Some(rev) = current_rev {
        recovery["current_revision"] = json!(rev);
    }
    if let Some(action) = next {
        recovery["next_action"] = action;
    }
    data["write_outcome"] = spec.write_outcome.clone();
    data["recovery"] = recovery;
    super::reconciliation::attach_for_mcp(data, hint, true, &spec.code);
}

fn advice_for_accepted() -> &'static str {
    "Operation is accepted and in flight. Call operation_wait or operation_get with operation_id; reuse the original command_id only with identical arguments to recover this intent, and omit command_id for a different write."
}
fn retry_advice(code: &str, outcome: &str, details: &Value, has_id: bool) -> String {
    let step = details["next_step"].as_str().filter(|s| !s.is_empty());
    match outcome {
        "terminal_failure"
            if let Some(step) = step.filter(|_| actions::media_round::refused(code)) =>
        {
            format!("The write did not apply. {step} Omit command_id for the new command.")
        }
        "applied" => applied_advice(code).into(),
        "accepted" => advice_for_accepted().into(),
        "unknown" => unknown_advice(code, details).into(),
        "stale_inputs" => stale_advice(code, details),
        "rejected_before_execution" => rejected_advice(code, has_id).into(),
        _ => terminal_advice(code).into(),
    }
}
fn applied_advice(code: &str) -> &'static str {
    if code == "RECEIPT_UNAVAILABLE" {
        "The write applied, but its receipt exceeded one reply. Do not resend command_id; inspect the changed resource with the suggested read, and omit command_id for any future change."
    } else {
        "Write applied. Do not retry this command_id; omit command_id to start a new intent for any further change."
    }
}

fn unknown_advice(code: &str, details: &Value) -> &'static str {
    match code {
        "COMMAND_RESULT_EXPIRED" => {
            "The receipt body expired and cannot confirm the prior outcome. Do not reuse this command_id; inspect the target resource first and omit command_id only if a new write is still needed."
        }
        "RECEIPT_UNAVAILABLE" if details["reason"] == "authority_changed" => {
            "Current credentials no longer hold the access that admitted this command. Do not resend the command; verify active access with service_info first."
        }
        "RECEIPT_UNAVAILABLE" if details["retryable"] == false => {
            "The receipt cannot be projected on retry. Do not resend the command; inspect the target resource first and omit command_id for a new intent only after confirming the prior write did not apply."
        }
        "COMMAND_ADMISSION_REQUIRED" => {
            "Outcome is unknown because no valid command admission matched this command_id. Call command_status or inspect the target resource first; reuse command_id only with identical arguments and its original admission, or omit command_id to start a new intent."
        }
        "OPERATION_INTERRUPTED" => {
            "The running operation was interrupted and its outcome is unknown. Check command_status and target state first; reuse command_id only with identical arguments if recoverable and unapplied, or omit command_id for a changed intent after confirming non-application."
        }
        _ => {
            "Write outcome is unknown; it may have applied. Reconcile with command_status or the target read first. Reuse the original command_id only with identical tool and arguments to recover without duplicating the write; any changed argument requires a new intent (omit command_id) after confirming non-application."
        }
    }
}

fn stale_advice(code: &str, details: &Value) -> String {
    match code {
        "CURSOR_RESET" => "The cursor is stale or bound to a different scope or state. Restart the read without the stale cursor; for a write with a stale direction_cursor, read task_context and submit updated arguments as a new intent (omit command_id).".into(),
        "EVIDENCE_STALE" => {
            if let Some(step) = details["next_step"].as_str().filter(|s| !s.is_empty()) {
                format!("The write did not apply because evidence is stale. {step} Submit the updated arguments as a new intent (omit command_id); reusing an old command_id with changed arguments causes IDEMPOTENCY_CONFLICT.")
            } else {
                "The write did not apply because evidence is stale. Refresh target state and evidence using the next action, then submit a new intent (omit command_id); changing arguments requires a new intent.".into()
            }
        }
        "CLAIM_CONFLICT" | "CLAIM_RECOVERY_REQUIRED" => {
            "The write did not apply because an active claim holds this target. Follow the next action to inspect or recover claim authority, then submit updated arguments as a new intent (omit command_id); changing tool or arguments requires a new intent.".into()
        }
        _ => "The write did not apply because supplied inputs are stale. Refresh current state with the next action, then submit updated arguments as a new intent (omit command_id); reusing an old command_id with changed arguments causes IDEMPOTENCY_CONFLICT.".into(),
    }
}

fn rejected_advice(code: &str, has_id: bool) -> &'static str {
    match code {
        "OPERATION_NOT_FOUND" => {
            "Operation handle was not found; the underlying command may already have applied. Check command_status with the original command_id and project_id first instead of resubmitting a duplicate capture or write."
        }
        "OPERATION_INTERRUPTED" => {
            "The queued operation was interrupted before execution and did not apply. Reuse the original command_id with identical tool and arguments to readmit the same operation without duplicating the write; changing any argument requires omitting command_id for a new intent."
        }
        "BATCH_REVIEW_RETRY"
        | "OPERATION_WAIT_BUSY"
        | "PROJECTION_BUSY"
        | "MCP_SESSIONS_BUSY"
        | "STORE_UNAVAILABLE"
        | "CHECKLIST_UNAVAILABLE" => {
            if has_id {
                "Rejected before execution due to temporary unavailability. Reuse the original command_id with identical arguments after a short wait; changing arguments requires omitting command_id for a new intent."
            } else {
                "Rejected before execution due to temporary unavailability. Retry after a short wait; omit command_id for any new write."
            }
        }
        "FORBIDDEN"
        | "CAPABILITY_FORBIDDEN"
        | "NOT_AUTHORIZED"
        | "UNAUTHENTICATED"
        | "OWNER_PROOF_REFUSED"
        | "HUMAN_CHANNEL_REQUIRED"
        | "TOOL_UNAVAILABLE"
        | "METHOD_UNAVAILABLE"
        | "SESSION_REFRESH_FAILED" => {
            "Rejected before execution; no write occurred. Do not retry with current authority; retries cannot broaden authority. Inspect active scope and grants with the suggested read."
        }
        _ => {
            "Rejected before execution; no write occurred. Fix the affected field or scope using the suggested next action, then submit a new intent (omit command_id); reusing a prior command_id with changed arguments is rejected."
        }
    }
}

fn terminal_advice(code: &str) -> &'static str {
    match code {
        "IDEMPOTENCY_CONFLICT" => {
            "This command_id is already bound to a different intent. Call command_status to inspect the original command; to submit changed arguments, omit command_id to start a new intent."
        }
        "REVIEW_INDEPENDENCE" | "POLICY_DENIED" => {
            "Command failed terminally under policy or authority rules and did not apply. Do not retry with the same session; inspect current state with the suggested read."
        }
        _ => {
            "Command failed terminally and did not apply. Repeating the same command_id returns this same failure; inspect current state with the suggested read and omit command_id for a new intent if a different valid action is needed."
        }
    }
}

#[cfg(test)]
mod media_round_tests;
#[cfg(test)]
mod tests;
