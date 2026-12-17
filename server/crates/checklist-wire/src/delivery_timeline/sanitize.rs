//! Public sanitization of transport route receipts for `route_receipts` and `timeline` (CL-440).

use serde_json::{Value, json};

const CONTAINER_ROUTE: &str = "t3_thread_send";
const CODEX_ROUTE: &str = "codex_app_queue";
const CLAUDE_DESKTOP_ROUTE: &str = "claude_desktop";

const CONTAINER_REASONS: &[&str] = &[
    "no_thread_id",
    "thread_not_found",
    "thread_missing",
    "provider_unsupported",
    "provider_unavailable",
    "session_inactive",
    "session_closed",
    "relay_disabled",
    "relay_unavailable",
    "relay_failed",
    "delivery_expired",
    "pre_activation",
    "generation_changed",
    "grant_changed",
    "recipient_changed",
    "rate_limited",
    "timeout",
    "unknown",
];

/// Sanitize a stored transport receipt for public projection inside `route_receipts` and `timeline`.
pub fn sanitize_route_receipt(receipt: &Value) -> Option<Value> {
    let route = receipt["route"].as_str()?;
    let mut public = match route {
        CONTAINER_ROUTE => sanitize_container(receipt)?,
        CODEX_ROUTE => sanitize_codex_receipt(receipt)?,
        CLAUDE_DESKTOP_ROUTE => sanitize_claude_desktop(receipt)?,
        _ => return None,
    };
    if let Some(ts) = valid_timestamp(receipt.get("recorded_at")) {
        public["recorded_at"] = ts;
    }
    Some(public)
}

fn sanitize_container(receipt: &Value) -> Option<Value> {
    let result = receipt["result"].as_str()?;
    if !matches!(result, "relayed" | "refused" | "uncertain" | "failed") {
        return None;
    }
    let mut out = json!({"route": CONTAINER_ROUTE, "result": result});
    if let Some(reason) = receipt["reason"].as_str()
        && (CONTAINER_REASONS.contains(&reason) || valid_code(reason))
    {
        out["reason"] = json!(reason);
    }
    Some(out)
}

/// Sanitize a stored `codex_app_queue` route receipt to its public allowlisted fields.
pub fn sanitize_codex_receipt(receipt: &Value) -> Option<Value> {
    let mut public = json!({"route": CODEX_ROUTE});
    for (field, allowed) in [
        ("result", "provider_accepted refused failed uncertain"),
        ("observer", "codex_state_5_threads_source"),
        ("source", "vscode exec mcp subagent unknown"),
        (
            "reason_code",
            "source_vscode source_exec source_mcp source_subagent source_unknown thread_missing
             database_missing database_version_unsupported database_locked schema_unrecognized
             database_read_error database_unsafe recipient_invalid route_disabled
             registration_unproven queue_command_failed queue_outcome_unknown queue_occupied",
        ),
        (
            "queue_poll_result",
            "not_started item_unconfirmed removed removed_exec_holder pending_after_20s
             database_missing database_version_unsupported database_locked schema_unrecognized
             database_read_error database_unsafe authorization_changed acknowledged
             service_restarted queue_occupied",
        ),
        (
            "open_result",
            "not_started not_needed loaded_pending state_unknown exec_holder disabled refused
             authorization_changed exited_zero failed outcome_unknown cooldown fence_not_recorded
             multiple_items",
        ),
    ] {
        if let Some(val) = receipt[field]
            .as_str()
            .filter(|val| allowed.split_whitespace().any(|v| v == *val))
        {
            public[field] = json!(val);
        }
    }
    if let Some(item) = receipt["queued_item_id"]
        .as_str()
        .filter(|s| valid_token(s, 160))
    {
        public["queued_item_id"] = json!(item);
    }
    if let Some(status) = receipt["open_exit_status"]
        .as_i64()
        .filter(|status| (-1..=255).contains(status))
    {
        public["open_exit_status"] = json!(status);
    }
    Some(public)
}

fn sanitize_claude_desktop(receipt: &Value) -> Option<Value> {
    let result = receipt["result"].as_str()?;
    if !matches!(
        result,
        "transport_written" | "refused" | "uncertain" | "failed"
    ) {
        return None;
    }
    let mut out = json!({"route": CLAUDE_DESKTOP_ROUTE, "result": result});
    if let Some(obs) = receipt["observation"].as_str().filter(|s| valid_code(s)) {
        out["observation"] = json!(obs);
    }
    if let Some(reason) = receipt["reason"].as_str().filter(|s| valid_code(s)) {
        out["reason"] = json!(reason);
    }
    Some(out)
}

fn valid_code(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn valid_token(s: &str, max: usize) -> bool {
    (1..=max).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn valid_timestamp(value: Option<&Value>) -> Option<Value> {
    let val = value?;
    if val.is_number() {
        return Some(val.clone());
    }
    let s = val.as_str()?;
    ((1..=64).contains(&s.len()) && !s.chars().any(char::is_control)).then(|| json!(s))
}
