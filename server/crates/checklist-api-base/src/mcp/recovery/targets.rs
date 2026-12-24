//! Affected-target classification, revision extraction, and safe-identifier helpers (CL-636).

use super::CallHint;
use serde_json::{Map, Value, json};

pub(super) fn affected_target(hint: &CallHint<'_>, code: &str, details: &Value) -> Value {
    if is_missing_scope(hint, code, details) {
        return target(Some("project_id"), Some("project"));
    }
    if is_auth_denied(code, details) {
        let resource = match code {
            "TOOL_UNAVAILABLE" | "METHOD_UNAVAILABLE" => "tool",
            "RECEIPT_UNAVAILABLE" => "receipt",
            _ => "authorization",
        };
        return target(None, Some(resource));
    }
    if let Some(field) = safe_field(&details["field"]) {
        return target(
            Some(field),
            Some(resource_for_field(field, hint.tool, code)),
        );
    }
    default_target(hint, code, details)
}

fn default_target(hint: &CallHint<'_>, code: &str, details: &Value) -> Value {
    if let Some((_, field, resource)) = STATIC_CODE_TARGETS.iter().find(|(c, _, _)| *c == code) {
        return target(Some(field), Some(resource));
    }
    match code {
        "REVISION_CONFLICT" | "REVISION_REQUIRED" => {
            let field = revision_field(hint.tool, hint.args);
            let res = safe_field(&details["target"]).unwrap_or_else(|| tool_resource(hint.tool));
            target(Some(field), Some(res))
        }
        "CLAIM_CONFLICT" | "CLAIM_RECOVERY_REQUIRED" => {
            let field = if details["review_request_id"].is_string() {
                "review_request_id"
            } else {
                "task_id"
            };
            target(Some(field), Some("claim"))
        }
        "CURSOR_RESET" => cursor_target(hint),
        "EVIDENCE_STALE" => {
            let field = if details["reason"] == "acceptance_revision_changed" {
                "acceptance_revision"
            } else {
                "evidence_manifest"
            };
            target(Some(field), Some("evidence"))
        }
        _ => target(None, Some(tool_resource(hint.tool))),
    }
}

const STATIC_CODE_TARGETS: &[(&str, &str, &str)] = &[
    ("STALE_CLAIM", "attempt_id", "claim"),
    ("CHECKPOINT_REQUIRED", "attempt_id", "claim"),
    ("RECEIPT_UNAVAILABLE", "command_id", "receipt"),
    ("COMMAND_RESULT_EXPIRED", "command_id", "receipt"),
    ("OPERATION_INTERRUPTED", "operation_id", "operation"),
    ("OPERATION_RESTORED", "operation_id", "operation"),
    ("OPERATION_WAIT_BUSY", "operation_id", "operation"),
    ("OPERATION_NOT_FOUND", "operation_id", "operation"),
    ("COMMAND_OUTCOME_UNKNOWN", "command_id", "command"),
    ("COMMAND_ADMISSION_REQUIRED", "command_id", "command"),
    ("EFFECT_REQUIRES_RECONCILIATION", "command_id", "command"),
    ("IDEMPOTENCY_CONFLICT", "command_id", "command"),
    ("OBJECT_TRANSFER_IN_FLIGHT", "command_id", "command"),
    ("POLICY_ACK_REQUIRED", "policy_revision", "policy"),
    ("POLICY_CHANGED", "policy_revision", "policy"),
    ("FILE_ACCESS_REQUIRED", "file_scopes", "workspace"),
    ("DEPENDENCY_UNSATISFIED", "task_id", "prerequisite"),
];

pub(super) fn current_revision(code: &str, details: &Value) -> Option<i64> {
    if is_auth_denied(code, details) || code == "NOT_FOUND" {
        return None;
    }
    if let Some(rev) = details["current_revision"].as_i64().filter(|&r| r >= 0) {
        return Some(rev);
    }
    if code == "EVIDENCE_STALE" {
        return details["expected"]["acceptance_revision"]
            .as_i64()
            .filter(|&r| r >= 0);
    }
    if code == "POLICY_ACK_REQUIRED" {
        return details["policy_revision"].as_i64().filter(|&r| r >= 0);
    }
    None
}

pub(super) fn is_missing_scope(hint: &CallHint<'_>, code: &str, details: &Value) -> bool {
    code == "INVALID_INPUT"
        && (details["field"] == "project_id"
            || (!is_unscoped_tool(hint.tool) && safe_id(&hint.args["project_id"]).is_none()))
}

pub(in crate::mcp) fn is_auth_denied(code: &str, details: &Value) -> bool {
    matches!(
        code,
        "FORBIDDEN"
            | "CAPABILITY_FORBIDDEN"
            | "NOT_AUTHORIZED"
            | "UNAUTHENTICATED"
            | "OWNER_PROOF_REFUSED"
            | "HUMAN_CHANNEL_REQUIRED"
            | "TOOL_UNAVAILABLE"
            | "METHOD_UNAVAILABLE"
            | "SESSION_REFRESH_FAILED"
    ) || (code == "RECEIPT_UNAVAILABLE" && details["reason"] == "authority_changed")
}

pub(in crate::mcp) fn is_unscoped_tool(tool: &str) -> bool {
    matches!(
        tool,
        "" | "service_info"
            | "project_list"
            | "project_resolve"
            | "project_create"
            | "command_status"
            | "operation_get"
            | "operation_wait"
            | "session_inbox"
            | "my_work"
            | "changes_list"
            | "storage_status"
            | "backup_create"
            | "backup_retention_status"
            | "backup_incomplete_preview"
            | "backup_incomplete_retire"
            | "backup_retention_apply_answer"
            | "archive_storage_settings"
    )
}

pub(in crate::mcp) fn safe_id(value: &Value) -> Option<&str> {
    let s = value.as_str()?;
    let valid = !s.is_empty()
        && s.len() <= 512
        && s.trim() == s
        && !s.bytes().any(|b| b < 0x20 || b == 0x7f);
    valid.then_some(s)
}

pub(in crate::mcp) fn safe_uuid(value: &Value) -> Option<&str> {
    let s = value.as_str()?;
    let valid = s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        });
    valid.then_some(s)
}

fn safe_field(value: &Value) -> Option<&str> {
    safe_id(value).filter(|s| s.len() <= 128 && !s.contains(char::is_whitespace))
}

fn target(field: Option<&str>, resource: Option<&str>) -> Value {
    let mut map = Map::new();
    if let Some(field) = field {
        map.insert("field".into(), json!(field));
    }
    if let Some(resource) = resource {
        map.insert("resource".into(), json!(resource));
    }
    Value::Object(map)
}

fn cursor_target(hint: &CallHint<'_>) -> Value {
    if !hint.read_only {
        target(Some("direction_cursor"), Some("direction"))
    } else if hint.tool == "task_context" {
        target(Some("history_cursor"), Some("cursor"))
    } else {
        target(Some("cursor"), Some("cursor"))
    }
}

fn revision_field(tool: &str, args: &Value) -> &'static str {
    if matches!(tool, "status_retire" | "release_set_complete")
        && args.get("expected_task_revisions").is_some()
    {
        "expected_task_revisions"
    } else if tool == "triage_transition" && args.get("expected_member_revisions").is_some() {
        "expected_member_revisions"
    } else {
        "expected_revision"
    }
}

fn resource_for_field(field: &str, tool: &str, code: &str) -> &'static str {
    if code == "CURSOR_RESET" || field.contains("cursor") {
        return "cursor";
    }
    FIELD_RESOURCES
        .iter()
        .find_map(|(k, v)| (*k == field).then_some(*v))
        .unwrap_or_else(|| tool_resource(tool))
}

fn tool_resource(tool: &str) -> &'static str {
    let prefix = tool.split('_').next().unwrap_or_default();
    TOOL_RESOURCES
        .iter()
        .find_map(|(k, v)| (*k == prefix).then_some(*v))
        .unwrap_or("service")
}

const FIELD_RESOURCES: &[(&str, &str)] = &[
    ("project_id", "project"),
    ("task_id", "task"),
    ("key", "task"),
    ("target_task_id", "task"),
    ("epic_id", "epic"),
    ("triage_id", "triage"),
    ("group_id", "triage"),
    ("batch_id", "batch"),
    ("command_id", "command"),
    ("operation_id", "operation"),
    ("attempt_id", "claim"),
    ("review_request_id", "review_request"),
    ("file_scopes", "workspace"),
    ("lane_scopes", "workspace"),
];

const TOOL_RESOURCES: &[(&str, &str)] = &[
    ("task", "task"),
    ("work", "task"),
    ("my", "task"),
    ("changes", "task"),
    ("finding", "task"),
    ("direction", "task"),
    ("human", "task"),
    ("release", "task"),
    ("review", "review_request"),
    ("batch", "batch"),
    ("epic", "epic"),
    ("triage", "triage"),
    ("group", "triage"),
    ("project", "project"),
    ("policy", "policy"),
    ("status", "taxonomy"),
    ("tag", "taxonomy"),
    ("taxonomy", "taxonomy"),
    ("attachment", "attachment"),
    ("storage", "attachment"),
    ("media", "media"),
    ("message", "session"),
    ("session", "session"),
    ("command", "command"),
    ("operation", "operation"),
    ("backup", "backup"),
    ("archive", "backup"),
];
