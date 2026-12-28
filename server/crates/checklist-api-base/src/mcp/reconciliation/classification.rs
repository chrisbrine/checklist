use crate::mcp::recovery::targets::is_auth_denied;
use serde_json::Value;

pub(super) struct Classification {
    pub(super) outcome: &'static str,
    pub(super) definitive: bool,
    pub(super) stop: bool,
    pub(super) reason: &'static str,
    pub(super) action: &'static str,
}

pub(super) fn classify(
    is_error: bool,
    code: Option<&str>,
    cmd_out: Option<&str>,
    details: &Value,
    state: Option<&str>,
) -> Classification {
    let code_str = code.unwrap_or_default();
    if code == Some("COMMAND_RESULT_EXPIRED") {
        return cls("expired", false, true, "receipt_expired", ACT_EXPIRED);
    }
    if is_auth_denied(code_str, details) {
        return cls("unavailable", false, true, "authority_changed", ACT_AUTH);
    }
    if code == Some("NOT_FOUND") {
        return cls("unavailable", false, true, "not_found", ACT_NOT_FOUND);
    }
    if matches!(code, Some("STORE_FENCED" | "STORE_CONTINUITY_UNPROVED")) {
        return cls(
            "unavailable",
            false,
            false,
            "service_unavailable",
            ACT_SVC_UNAVAIL,
        );
    }
    if code == Some("OPERATION_RESTORED") {
        return cls(
            "unavailable",
            false,
            true,
            "receipt_unavailable",
            ACT_UNAVAIL,
        );
    }
    if code == Some("RECEIPT_UNAVAILABLE") {
        return classify_receipt_unavailable(details);
    }
    classify_command_state(is_error, code, cmd_out, details, state)
}

fn classify_receipt_unavailable(details: &Value) -> Classification {
    if details["retryable"] == true || details["replayable"] == true {
        uncertain(ACT_UNCERTAIN)
    } else {
        cls(
            "unavailable",
            false,
            true,
            "receipt_unavailable",
            ACT_UNAVAIL,
        )
    }
}

fn classify_command_state(
    is_error: bool,
    code: Option<&str>,
    cmd_out: Option<&str>,
    details: &Value,
    state: Option<&str>,
) -> Classification {
    if code == Some("OPERATION_WAIT_BUSY") {
        return cls("accepted", false, false, "await_terminal", ACT_AWAIT);
    }
    if code == Some("OPERATION_NOT_FOUND") {
        return uncertain(ACT_OP_NOT_FOUND);
    }
    if code == Some("OPERATION_INTERRUPTED") {
        return classify_interrupted(cmd_out, details);
    }
    if is_uncertain_state(code, cmd_out) {
        return uncertain(ACT_UNCERTAIN);
    }
    if cmd_out == Some("accepted") && !is_error {
        return cls(
            if state == Some("queued") {
                "queued"
            } else {
                "accepted"
            },
            false,
            false,
            "await_terminal",
            ACT_AWAIT,
        );
    }
    if cmd_out == Some("historical") {
        return classify_historical(state);
    }
    if !is_error {
        cls("applied", true, true, "terminal_applied", ACT_APPLIED)
    } else {
        cls("failed", true, true, "terminal_failed", ACT_FAILED)
    }
}

fn classify_interrupted(cmd_out: Option<&str>, details: &Value) -> Classification {
    if matches!(cmd_out, None | Some("unknown")) {
        uncertain(ACT_UNCERTAIN)
    } else if details["recoverable"] == true {
        cls(
            "failed",
            false,
            false,
            "reconcile_before_retry",
            ACT_RECOVERABLE,
        )
    } else {
        cls("failed", true, true, "terminal_failed", ACT_FAILED)
    }
}

fn is_uncertain_state(code: Option<&str>, cmd_out: Option<&str>) -> bool {
    cmd_out == Some("unknown")
        || matches!(
            code,
            Some(
                "COMMAND_OUTCOME_UNKNOWN"
                    | "COMMAND_ADMISSION_REQUIRED"
                    | "EFFECT_REQUIRES_RECONCILIATION"
                    | "OBJECT_TRANSFER_IN_FLIGHT"
                    | "STORE_UNAVAILABLE"
                    | "CHECKLIST_UNAVAILABLE"
                    | "PROJECTION_BUSY"
                    | "MCP_SESSIONS_BUSY"
            )
        )
}

fn classify_historical(state: Option<&str>) -> Classification {
    match state {
        Some("succeeded") => cls("applied", true, true, "terminal_applied", ACT_APPLIED),
        Some("failed" | "rejected") => cls("failed", true, true, "terminal_failed", ACT_FAILED),
        _ => uncertain(ACT_UNCERTAIN),
    }
}

fn uncertain(action: &'static str) -> Classification {
    cls("uncertain", false, false, "reconcile_before_retry", action)
}

fn cls(
    outcome: &'static str,
    definitive: bool,
    stop: bool,
    reason: &'static str,
    action: &'static str,
) -> Classification {
    Classification {
        outcome,
        definitive,
        stop,
        reason,
        action,
    }
}

const ACT_APPLIED: &str = "The write applied definitively. Stop reconciling and do not retry this command_id; omit command_id for any new write.";
const ACT_FAILED: &str = "The command failed definitively without applying. Stop reconciling this command_id; inspect target state and omit command_id for any new intent.";
const ACT_AWAIT: &str = "Wait once for the operation to settle using operation_wait or operation_get; do not schedule background polling or resubmit with changed arguments.";
const ACT_UNCERTAIN: &str = "Reconcile once with command_status or the target read before retrying. Reuse command_id only with identical arguments; omit command_id for a new intent only after confirming non-application. Do not schedule background polling.";
const ACT_RECOVERABLE: &str = "The queued operation was interrupted before execution. Inspect with command_status and reuse command_id with identical arguments to readmit; do not schedule background polling.";
const ACT_EXPIRED: &str = "The receipt body expired and cannot confirm the prior outcome. Stop checking this command_id, inspect the target resource directly, and omit command_id if a new write is still needed.";
const ACT_UNAVAIL: &str = "The receipt cannot be projected on retry. Stop retrying this command_id and inspect the target resource directly; do not schedule background polling.";
const ACT_AUTH: &str = "Current credentials do not authorize this scope or receipt. Stop retrying with this session and inspect active access with service_info or project_list.";
const ACT_NOT_FOUND: &str = "No matching receipt exists in the active scope. Stop checking this identifier and inspect accessible scope with service_info.";
const ACT_OP_NOT_FOUND: &str = "Operation handle was not found; the underlying command may already have applied. Check command_status with the original command_id before retrying, and do not resubmit a duplicate capture or write without confirming non-application.";
const ACT_SVC_UNAVAIL: &str = "Service is temporarily fenced or unverified. Do not start a duplicate write; check service_info and command_status before retrying.";
