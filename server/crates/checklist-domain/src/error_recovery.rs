//! Consistent MCP error recovery and write-outcome contract (CL-636).
use serde::Serialize;
use serde_json::{Value, json};
use {IntentPolicy::*, WriteOutcome::*};
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteOutcome {
    RejectedBeforeExecution,
    Accepted,
    Unknown,
    StaleInputs,
    TerminalFailure,
    Applied,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IntentPolicy {
    DoNotRetry,
    ReuseOriginalIntent,
    ReconcileOriginalIntent,
    NewIntentAfterChange,
    WaitForOperation,
}
pub fn write_outcome(code: Option<&str>, out: Option<&str>, d: &Value, err: bool) -> WriteOutcome {
    match out {
        Some("accepted") => Accepted,
        Some("unknown") => Unknown,
        Some("not_committed") => RejectedBeforeExecution,
        Some("rejected" | "failed") if !err => TerminalFailure,
        Some("succeeded") if code == Some("RECEIPT_UNAVAILABLE") => Applied,
        _ if !err => Applied,
        _ => error_write_outcome(code.unwrap_or_default(), out, d["recoverable"] == true),
    }
}
fn error_write_outcome(code: &str, out: Option<&str>, rec: bool) -> WriteOutcome {
    let rej = matches!(out, Some("rejected" | "failed"));
    match code {
        "OPERATION_INTERRUPTED" if rec => RejectedBeforeExecution,
        "OPERATION_INTERRUPTED" | "OPERATION_RESTORED" => TerminalFailure,
        "NOT_FOUND" if !rej => RejectedBeforeExecution,
        c if has(STALE, c) => StaleInputs,
        c if has(UNKNOWN, c) => Unknown,
        c if has(PRE, c) => RejectedBeforeExecution,
        _ => TerminalFailure,
    }
}
pub fn intent_policy(code: &str, out: WriteOutcome, d: &Value, id: bool) -> (bool, IntentPolicy) {
    match out {
        Applied => (false, DoNotRetry),
        Accepted => (true, WaitForOperation),
        StaleInputs => (true, NewIntentAfterChange),
        Unknown => unknown_policy(code, d),
        RejectedBeforeExecution => rejected_policy(code, id),
        TerminalFailure => match code {
            "IDEMPOTENCY_CONFLICT" => (false, ReconcileOriginalIntent),
            "REVIEW_INDEPENDENCE" | "POLICY_DENIED" => (false, DoNotRetry),
            _ => (false, NewIntentAfterChange),
        },
    }
}
fn unknown_policy(code: &str, d: &Value) -> (bool, IntentPolicy) {
    match code {
        "RECEIPT_UNAVAILABLE" if d["reason"] == "authority_changed" => (false, DoNotRetry),
        "RECEIPT_UNAVAILABLE" => (d["retryable"] != false, ReconcileOriginalIntent),
        "OPERATION_INTERRUPTED" => (d["recoverable"] == true, ReconcileOriginalIntent),
        _ => (!has(RECONCILE_NO_RETRY, code), ReconcileOriginalIntent),
    }
}
fn rejected_policy(code: &str, id: bool) -> (bool, IntentPolicy) {
    match code {
        "OPERATION_INTERRUPTED" => (true, ReuseOriginalIntent),
        c if has(TRANSIENT, c) && id => (true, ReuseOriginalIntent),
        c if has(AUTH, c) => (false, DoNotRetry),
        c => (!has(NO_RETRY, c), NewIntentAfterChange),
    }
}
pub fn decorate_client_reply(mut reply: Value, command: Option<&str>) -> Value {
    let is_err = reply["result"]["isError"] == true;
    let data = &mut reply["result"]["structuredContent"];
    if !is_err || !data.is_object() || data.get("recovery").is_some() {
        return reply;
    }
    let err = data["error"].clone();
    let d = &err["details"];
    let code = err["code"].as_str().unwrap_or("INVALID_INPUT");
    let msg = err["message"].as_str().unwrap_or_default();
    let cmd = command.or(data["command_id"].as_str()).map(str::to_owned);
    let out = write_outcome(Some(code), data["command_outcome"].as_str(), d, true);
    let (retry, policy) = intent_policy(code, out, d, cmd.is_some());
    let [field, res, tool, advice, desc] = client_rule(code, msg, cmd.is_some());
    let mut rec = json!({"code":code,"write_outcome":out,"affected":{"resource":res},
        "retry":{"retryable":retry,"intent_policy":policy,"advice":advice}});
    if !field.is_empty() {
        rec["affected"]["field"] = json!(field);
    }
    if !tool.is_empty() {
        let mut next = json!({"tool":tool,"kind":"read","arguments":{},"description":desc});
        if tool == "command_status" {
            next["arguments"]["command_id"] = json!(cmd);
        }
        rec["next_action"] = next;
    }
    data["write_outcome"] = json!(out);
    data["recovery"] = rec;
    reply
}
fn client_rule(code: &str, msg: &str, cmd: bool) -> [&'static str; 5] {
    let (f, c, s) = ("command_id", "command_status", "service_info");
    match code {
        "COMMAND_OUTCOME_UNKNOWN" => [f, "command", if cmd { c } else { "" }, A_UNK, D_CMD],
        "COMMAND_ADMISSION_REQUIRED" if cmd => [f, "command", c, A_ADM, D_CMD],
        "COMMAND_ADMISSION_REQUIRED" => [f, "command", s, A_ADM, D_SVC],
        "FILE_ACCESS_REQUIRED" => ["file_scopes", "workspace", "project_resolve", A_FILE, D_PRJ],
        "INVALID_INPUT" if msg.contains("original tool") => [f, "command", s, A_CHG, D_SVC],
        "NOT_AUTHORIZED" | "SESSION_REFRESH_FAILED" => ["", "authorization", s, A_AUTH, D_SVC],
        "PAYLOAD_TOO_LARGE" => ["", "request", "", A_BIG, ""],
        _ => ["", "request", s, A_DEF, D_SVC],
    }
}
fn has(list: &str, code: &str) -> bool {
    list.split(' ').any(|item| item == code)
}
const D_CMD: &str = "Read the durable receipt for this command_id without duplicating the write.";
const D_PRJ: &str = "Resolve the bound workspace project before retrying as a new intent.";
const D_SVC: &str = "Inspect active session scope, status, and grants.";
const A_UNK: &str = "Write outcome is unknown; it may have applied. Call command_status first, reuse command_id only with identical arguments, or omit command_id for a new intent only after confirming non-application.";
const A_ADM: &str = "Outcome is unknown because no valid command admission matched this command_id. Call command_status first; reuse command_id only with identical arguments and admission, or omit command_id for a new intent.";
const A_FILE: &str = "Rejected before execution; no write occurred. Check your bound workspace with project_resolve, or omit file_scopes and submit a new intent (omit command_id).";
const A_CHG: &str = "Rejected before execution; no write occurred. Reusing a pending command_id requires identical tool and arguments; omit command_id to start a new intent.";
const A_AUTH: &str = "Rejected before execution; no write occurred. Do not retry with current credentials; retries cannot broaden authority. Inspect active access with service_info.";
const A_BIG: &str = "Rejected before execution; no write occurred. Reduce request size and submit a new intent (omit command_id).";
const A_DEF: &str = "Rejected before execution; no write occurred. Fix the input or check service_info, then submit a new intent (omit command_id).";
const STALE: &str = "REVISION_CONFLICT CURSOR_RESET CLAIM_CONFLICT STALE_CLAIM CLAIM_RECOVERY_REQUIRED EVIDENCE_STALE REVIEW_TARGET_MISMATCH POLICY_CHANGED POLICY_ACK_REQUIRED CHECKPOINT_REQUIRED RECIPIENT_CHANGED TARGET_CHANGED MEDIA_BASIS_CHANGED MEMBERSHIP_CONFLICT BULK_CONFLICT DEPENDENCY_UNSATISFIED IMPORT_ROLLBACK_CHANGED RECOVERY_REQUIRED";
const UNKNOWN: &str = "RECEIPT_UNAVAILABLE COMMAND_OUTCOME_UNKNOWN EFFECT_REQUIRES_RECONCILIATION OBJECT_TRANSFER_IN_FLIGHT COMMAND_RESULT_EXPIRED";
const RECONCILE_NO_RETRY: &str = "COMMAND_RESULT_EXPIRED COMMAND_ADMISSION_REQUIRED";
const TRANSIENT: &str = "BATCH_REVIEW_RETRY OPERATION_WAIT_BUSY PROJECTION_BUSY MCP_SESSIONS_BUSY STORE_UNAVAILABLE CHECKLIST_UNAVAILABLE";
const AUTH: &str = "FORBIDDEN CAPABILITY_FORBIDDEN NOT_AUTHORIZED UNAUTHENTICATED OWNER_PROOF_REFUSED HUMAN_CHANNEL_REQUIRED TOOL_UNAVAILABLE METHOD_UNAVAILABLE SESSION_REFRESH_FAILED";
const NO_RETRY: &str = "PAYLOAD_TOO_LARGE SOURCE_ATTESTATION_REFUSED SOURCE_PATH_OUTSIDE_SCOPE";
const PRE: &str = "INVALID_INPUT REVISION_REQUIRED FORBIDDEN CAPABILITY_FORBIDDEN NOT_AUTHORIZED UNAUTHENTICATED OWNER_PROOF_REFUSED HUMAN_CHANNEL_REQUIRED TOOL_UNAVAILABLE METHOD_UNAVAILABLE FILE_ACCESS_REQUIRED BROKER_REQUIRED SOURCE_ATTESTATION_REFUSED SOURCE_PATH_OUTSIDE_SCOPE SOURCE_CAPTURE_IN_PROGRESS SOURCE_CAPTURE_REPLAY_REQUIRED SESSION_REFRESH_FAILED PAYLOAD_TOO_LARGE OPERATION_WAIT_BUSY PROJECTION_BUSY MCP_SESSIONS_BUSY CHECKLIST_UNAVAILABLE STORE_UNAVAILABLE STORE_FENCED STORE_CONTINUITY_UNPROVED BATCH_REVIEW_RETRY COMMAND_ADMISSION_REQUIRED";
#[cfg(test)]
mod tests;
