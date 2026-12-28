//! Consistent MCP error recovery and write-outcome contract (CL-636).
use serde_json::{Value, json};
use {IntentPolicy::*, WriteOutcome::*, serde::Serialize};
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
    match code {
        "OPERATION_INTERRUPTED" => interrupted_outcome(out, rec),
        "NOT_FOUND" if !matches!(out, Some("rejected" | "failed")) => RejectedBeforeExecution,
        c if has(STALE, c) => StaleInputs,
        c if has(UNKNOWN, c) => Unknown,
        c if has(PRE, c) || unproven(c) => RejectedBeforeExecution,
        _ => TerminalFailure,
    }
}
fn interrupted_outcome(out: Option<&str>, rec: bool) -> WriteOutcome {
    if out.is_none() {
        Unknown
    } else if rec {
        RejectedBeforeExecution
    } else {
        TerminalFailure
    }
}
pub fn intent_policy(code: &str, out: WriteOutcome, d: &Value, id: bool) -> (bool, IntentPolicy) {
    match out {
        Applied => (false, DoNotRetry),
        Accepted => (true, WaitForOperation),
        StaleInputs => (true, NewIntentAfterChange),
        Unknown => unknown_policy(code, d),
        RejectedBeforeExecution => rejected_policy(code, id),
        TerminalFailure if code == "IDEMPOTENCY_CONFLICT" => (false, ReconcileOriginalIntent),
        TerminalFailure if has("REVIEW_INDEPENDENCE POLICY_DENIED", code) => (false, DoNotRetry),
        TerminalFailure => (false, NewIntentAfterChange),
    }
}
fn unknown_policy(code: &str, d: &Value) -> (bool, IntentPolicy) {
    match code {
        "RECEIPT_UNAVAILABLE" if d["reason"] == "authority_changed" => (false, DoNotRetry),
        "RECEIPT_UNAVAILABLE" => (d["retryable"] != false, ReconcileOriginalIntent),
        "OPERATION_INTERRUPTED" => (d["recoverable"] == true, ReconcileOriginalIntent),
        _ => (!has(NO_REC_RETRY, code), ReconcileOriginalIntent),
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
    let e = &data["error"];
    let code = e["code"].as_str().unwrap_or("INVALID_INPUT");
    let (d, msg) = (&e["details"], e["message"].as_str().unwrap_or(""));
    let cmd = command.or(data["command_id"].as_str()).map(str::to_owned);
    let out = write_outcome(Some(code), data["command_outcome"].as_str(), d, true);
    let (retry, pol) = intent_policy(code, out, d, cmd.is_some());
    let [f, res, t, advice, desc] = client_rule(code, msg, (out, pol, cmd.is_some()));
    let mut rec = json!({"code":code,"write_outcome":out,"affected":{"resource":res},
        "retry":{"retryable":retry,"intent_policy":pol,"advice":advice}});
    if let Some(f) = (!f.is_empty()).then_some(f).or_else(|| d["field"].as_str()) {
        rec["affected"]["field"] = json!(f);
    }
    if !t.is_empty() {
        let args = &[json!({}), json!({"command_id": cmd})][usize::from(t == "command_status")];
        rec["next_action"] = json!({"tool":t,"kind":"read","arguments":args,"description":desc});
    }
    (data["write_outcome"], data["recovery"]) = (json!(out), rec);
    reply
}
fn client_rule(c: &str, msg: &str, ctx: (WriteOutcome, IntentPolicy, bool)) -> [&'static str; 5] {
    let ((out, pol, cmd), f, cs, s) = (ctx, "command_id", "command_status", "service_info");
    let (u0, ut, ud) = if cmd { (cs, cs, D_CMD) } else { ("", s, D_SVC) };
    match c {
        "COMMAND_OUTCOME_UNKNOWN" | "OBJECT_TRANSFER_IN_FLIGHT" => [f, "command", u0, A_UNK, D_CMD],
        "OPERATION_NOT_FOUND" => ["operation_id", "operation", ut, A_OP_NF, ud],
        "COMMAND_ADMISSION_REQUIRED" if out == Unknown => [f, "command", ut, A_ADM, ud],
        "COMMAND_ADMISSION_REQUIRED" => [f, "command", s, A_ADM_PRE, D_SVC],
        "INVALID_INPUT" if msg.contains("original tool") => [f, "command", s, A_CHG, D_SVC],
        _ if out == Applied => [f, "command", "", A_APP_REC, ""],
        _ => fall(c, out, out == Unknown && pol == DoNotRetry, (ut, ud)),
    }
}
fn fall<'a>(c: &str, o: WriteOutcome, auth: bool, u: (&'a str, &'a str)) -> [&'a str; 5] {
    let adv = [A_DEF, A_AGAIN][usize::from(c == "CHECKLIST_UNAVAILABLE")];
    let loc = ["conversation", "channel"][usize::from(!has(PROOF, c))];
    let ch = [A_PROOF, A_RO][usize::from(c == "READ_ONLY_CLI_CHANNEL")];
    match c {
        "FILE_ACCESS_REQUIRED" => ["file_scopes", "workspace", "project_resolve", A_FILE, D_PRJ],
        "SOURCE_LIMIT_EXCEEDED" | "PAYLOAD_TOO_LARGE" => [
            "",
            ["request", "source_capture"][usize::from(c == "SOURCE_LIMIT_EXCEEDED")],
            "",
            [A_DEF, A_LIMIT][usize::from(c == "SOURCE_LIMIT_EXCEEDED")],
            "",
        ],
        c if unproven(c) => ["", loc, "", ch, ""],
        c if has(NO_RETRY, c) => ["", "workspace", "project_resolve", A_FILE, D_PRJ],
        c if auth || has(AUTH, c) => ["", "authorization", "service_info", A_AUTH, D_SVC],
        _ if o == Unknown => ["", "command", u.0, A_UNK, u.1],
        _ => ["", "request", "service_info", adv, D_SVC],
    }
}
fn unproven(code: &str) -> bool {
    has(PROOF, code) || has(CHANNEL, code) || code == "READ_ONLY_CLI_CHANNEL"
}
fn has(list: &str, code: &str) -> bool {
    list.split(' ').any(|item| item == code)
}
const D_CMD: &str = "Read the durable receipt for this command_id without duplicating the write.";
const D_PRJ: &str = "Resolve the bound workspace project before retrying as a new intent.";
const D_SVC: &str = "Inspect active session scope, status, and grants.";
const A_OP_NF: &str = "Operation handle was not found; the underlying command may already have applied. Check command_status with the original command_id before retrying instead of resubmitting a duplicate write.";
const A_UNK: &str = "Write outcome is unknown; it may have applied. Call command_status first, reuse command_id only with identical arguments, or omit command_id for a new intent only after confirming non-application.";
const A_ADM: &str = "Outcome is unknown because no valid command admission matched this command_id. Call command_status first; reuse command_id only with identical arguments and admission, or omit command_id for a new intent.";
const A_ADM_PRE: &str = "Rejected before execution; no write occurred. Omit client-supplied command_id on a fresh write so the broker obtains a server-issued admission.";
const A_FILE: &str = "Rejected before execution; no write occurred. Check your bound workspace and file or path scope with project_resolve, then submit a new intent (omit command_id).";
const A_CHG: &str = "Rejected before execution; no write occurred. Reusing a pending command_id requires identical tool and arguments; omit command_id to start a new intent.";
const A_AUTH: &str = "Do not retry with current credentials; retries cannot broaden authority. Inspect active access with service_info.";
const A_APP_REC: &str = "The write applied, but its receipt exceeded one reply. Do not resend command_id; inspect the changed resource directly, and omit command_id for any future change.";
const A_DEF: &str = "No write applied. Fix inputs, scope, or request size (check service_info if needed), then submit a new intent (omit command_id).";
const A_AGAIN: &str = "Rejected before execution; no write occurred. Send the identical call again. Check service_info if it is refused again.";
const A_PROOF: &str = "Rejected before execution; no write occurred. Follow the next step in the message, then send the identical call again.";
const A_RO: &str = "Rejected before execution; no write occurred. Repeating on this read-only CLI channel does not help; run mutating tools from an active agent MCP session instead.";
const A_LIMIT: &str = "Rejected before execution; no write occurred. Inspect error.details (dimension, measured, limit, next_action) and pass include_paths for a bounded scoped capture or reduce capture size, then submit a new intent (omit command_id).";
const PROOF: &str = "NO_SESSION_ID AMBIGUOUS_SESSION TRANSCRIPT_LIMIT CODEX_THREAD_REQUIRED CODEX_ROLLOUT_MISSING CODEX_ROLLOUT_UNPROVEN CODEX_WORKSPACE_MISMATCH";
/// Retryable refusals of a container channel. Their message names the next step.
const CHANNEL: &str = "HOST_UNAVAILABLE UNKNOWN_CONTAINER WRONG_CONTAINER WRONG_USER UNKNOWN_SHIM UNKNOWN_PROCESS EXTRA_HOLDER NO_WORKSPACE FOLDER_ROUTE_CHANGED CODEX_SHARED_MODE_DISABLED";
const STALE: &str = "REVISION_CONFLICT CURSOR_RESET CLAIM_CONFLICT STALE_CLAIM CLAIM_RECOVERY_REQUIRED EVIDENCE_STALE REVIEW_TARGET_MISMATCH POLICY_CHANGED POLICY_ACK_REQUIRED CHECKPOINT_REQUIRED RECIPIENT_CHANGED TARGET_CHANGED MEDIA_BASIS_CHANGED MEMBERSHIP_CONFLICT BULK_CONFLICT DEPENDENCY_UNSATISFIED IMPORT_ROLLBACK_CHANGED RECOVERY_REQUIRED";
const UNKNOWN: &str = "RECEIPT_UNAVAILABLE COMMAND_OUTCOME_UNKNOWN EFFECT_REQUIRES_RECONCILIATION OBJECT_TRANSFER_IN_FLIGHT COMMAND_RESULT_EXPIRED OPERATION_NOT_FOUND";
const NO_REC_RETRY: &str = "COMMAND_RESULT_EXPIRED COMMAND_ADMISSION_REQUIRED OPERATION_NOT_FOUND";
const TRANSIENT: &str = "BATCH_REVIEW_RETRY OPERATION_WAIT_BUSY PROJECTION_BUSY MCP_SESSIONS_BUSY STORE_UNAVAILABLE CHECKLIST_UNAVAILABLE";
const AUTH: &str = "FORBIDDEN CAPABILITY_FORBIDDEN NOT_AUTHORIZED UNAUTHENTICATED OWNER_PROOF_REFUSED HUMAN_CHANNEL_REQUIRED READ_ONLY_CLI_CHANNEL TOOL_UNAVAILABLE METHOD_UNAVAILABLE SESSION_REFRESH_FAILED PROJECT_SETUP_REFUSED";
const NO_RETRY: &str = "PAYLOAD_TOO_LARGE SOURCE_ATTESTATION_REFUSED SOURCE_LIMIT_EXCEEDED SOURCE_PATH_OUTSIDE_SCOPE";
const PRE: &str = "INVALID_INPUT REVISION_REQUIRED FORBIDDEN CAPABILITY_FORBIDDEN NOT_AUTHORIZED UNAUTHENTICATED OWNER_PROOF_REFUSED HUMAN_CHANNEL_REQUIRED READ_ONLY_CLI_CHANNEL TOOL_UNAVAILABLE METHOD_UNAVAILABLE FILE_ACCESS_REQUIRED BROKER_REQUIRED SOURCE_ATTESTATION_REFUSED SOURCE_LIMIT_EXCEEDED SOURCE_PATH_OUTSIDE_SCOPE SOURCE_CAPTURE_IN_PROGRESS SOURCE_CAPTURE_REPLAY_REQUIRED SESSION_REFRESH_FAILED PAYLOAD_TOO_LARGE OPERATION_WAIT_BUSY PROJECTION_BUSY MCP_SESSIONS_BUSY CHECKLIST_UNAVAILABLE STORE_UNAVAILABLE STORE_FENCED STORE_CONTINUITY_UNPROVED BATCH_REVIEW_RETRY COMMAND_ADMISSION_REQUIRED PROJECT_SETUP_REQUIRED WORKSPACE_MISMATCH PROJECT_SETUP_REFUSED";
#[cfg(test)]
mod tests;
#[cfg(test)]
#[test]
fn operation_not_found_classifies_unknown_and_guides_to_command_status() {
    assert_eq!(
        write_outcome(Some("OPERATION_NOT_FOUND"), None, &json!({}), true),
        Unknown
    );
    assert_eq!(
        intent_policy("OPERATION_NOT_FOUND", Unknown, &json!({}), true),
        (false, ReconcileOriginalIntent)
    );
    let cmd = "33333333-3333-4333-8333-333333333333";
    let reply = decorate_client_reply(
        json!({"jsonrpc":"2.0","id":9,"result":{"isError":true,"structuredContent":{"error":{"code":"OPERATION_NOT_FOUND","message":"missing","details":{}}}}}),
        Some(cmd),
    );
    let data = &reply["result"]["structuredContent"];
    assert_eq!(data["write_outcome"], "unknown");
    assert_eq!(
        data["recovery"]["affected"],
        json!({"field": "operation_id", "resource": "operation"})
    );
    assert_eq!(data["recovery"]["retry"]["retryable"], false);
    assert_eq!(
        data["recovery"]["retry"]["intent_policy"],
        "reconcile_original_intent"
    );
    assert_eq!(data["recovery"]["next_action"]["tool"], "command_status");
    assert_eq!(
        data["recovery"]["next_action"]["arguments"],
        json!({"command_id": cmd})
    );
}
#[cfg(test)]
#[test]
fn applied_receipt_unavailable_emits_applied_advice_without_service_info() {
    let cmd = "44444444-4444-4444-8444-444444444444";
    let reply = decorate_client_reply(
        json!({"jsonrpc":"2.0","id":10,"result":{"isError":true,"structuredContent":{"command_id":cmd,"command_outcome":"succeeded","error":{"code":"RECEIPT_UNAVAILABLE","message":"too large","details":{"reason":"result_too_large","retryable":false}}}}}),
        Some(cmd),
    );
    let data = &reply["result"]["structuredContent"];
    assert_eq!(data["write_outcome"], "applied");
    assert_eq!(
        data["recovery"],
        json!({
            "code": "RECEIPT_UNAVAILABLE",
            "write_outcome": "applied",
            "affected": {"field": "command_id", "resource": "command"},
            "retry": {
                "retryable": false,
                "intent_policy": "do_not_retry",
                "advice": A_APP_REC,
            }
        })
    );
}
#[cfg(test)]
#[test]
fn read_only_cli_channel_is_not_retryable_and_names_active_mcp_session() {
    let reply = decorate_client_reply(
        json!({"jsonrpc":"2.0","id":11,"result":{"isError":true,"structuredContent":{"error":{"code":"READ_ONLY_CLI_CHANNEL","message":"read-only","details":{}}}}}),
        None,
    );
    let data = &reply["result"]["structuredContent"];
    assert_eq!(data["write_outcome"], "rejected_before_execution");
    assert_eq!(
        data["recovery"],
        json!({
            "code": "READ_ONLY_CLI_CHANNEL",
            "write_outcome": "rejected_before_execution",
            "affected": {"resource": "channel"},
            "retry": {
                "retryable": false,
                "intent_policy": "do_not_retry",
                "advice": A_RO,
            }
        })
    );
}
