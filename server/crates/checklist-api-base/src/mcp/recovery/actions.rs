//! Safe scoped next-action builders with strict argument allowlists (CL-636).

mod filters;
pub(super) mod media_round;
mod policy;
mod templates;
mod triage;
use super::{
    CallHint,
    builders::{
        action, command_status_action, operation_get_action, project_list_action,
        scoped_project_list_or_tasks,
    },
    reads::{receipt_resource_read, resource_read, task_or_batch_read},
    targets::{is_auth_denied, is_missing_scope, is_unscoped_tool, safe_id, safe_uuid},
};
use filters::copy_cursor_filters;
use policy::policy_ack_next_action;
use serde_json::{Map, Value, json};
use templates::claim_next_action;

pub(super) fn accepted_next_action(hint: &CallHint<'_>, data: &Value) -> Option<Value> {
    let op = safe_uuid(&data["operation_id"]).or_else(|| safe_uuid(&data["data"]["id"]))?;
    let mut args = Map::new();
    args.insert("operation_id".into(), json!(op));
    if let Some(project) = safe_id(&hint.args["project_id"]) {
        args.insert("project_id".into(), json!(project));
    }
    Some(action(
        "operation_wait",
        "read",
        args,
        "Wait for the accepted operation to finish, or call operation_get for a snapshot.",
    ))
}

pub(super) fn next_action(
    hint: &CallHint<'_>,
    code: &str,
    details: &Value,
    data: &Value,
) -> Option<Value> {
    if is_auth_denied(code, details) {
        return Some(auth_next_action(hint, code));
    }
    if is_missing_scope(hint, code, details) {
        return Some(action(
            "project_resolve",
            "read",
            Map::new(),
            "Resolve the bound workspace project or call project_list to choose an authorized project_id.",
        ));
    }
    match code {
        "FILE_ACCESS_REQUIRED" => Some(action(
            "project_resolve",
            "read",
            Map::new(),
            "Inspect the bound workspace project, or retry without file_scopes as a new intent.",
        )),
        "CURSOR_RESET" => cursor_next_action(hint),
        "CLAIM_CONFLICT" | "CLAIM_RECOVERY_REQUIRED" | "STALE_CLAIM" => {
            claim_next_action(hint, code, details)
        }
        "POLICY_ACK_REQUIRED" | "CHECKPOINT_REQUIRED" => {
            policy_ack_next_action(hint, code, details)
        }
        "RECEIPT_UNAVAILABLE" => receipt_next_action(hint, details, data),
        "OPERATION_INTERRUPTED"
        | "OPERATION_RESTORED"
        | "OPERATION_WAIT_BUSY"
        | "OPERATION_NOT_FOUND" => operation_next_action(hint, code, details, data),
        "COMMAND_OUTCOME_UNKNOWN"
        | "COMMAND_ADMISSION_REQUIRED"
        | "EFFECT_REQUIRES_RECONCILIATION"
        | "OBJECT_TRANSFER_IN_FLIGHT"
        | "IDEMPOTENCY_CONFLICT" => command_next_action(hint, code, data),
        "COMMAND_RESULT_EXPIRED" => Some(scoped_project_list_or_tasks(hint.args)),
        "NOT_FOUND" => Some(not_found_next_action(hint, details)),
        _ => triage::next_action(hint, code, details)
            .or_else(|| media_round::next_action(hint, code, details))
            .or_else(|| Some(resource_read(hint, code, details, data))),
    }
}

fn auth_next_action(hint: &CallHint<'_>, code: &str) -> Value {
    if matches!(code, "FORBIDDEN" | "CAPABILITY_FORBIDDEN") && !is_unscoped_tool(hint.tool) {
        action(
            "project_list",
            "read",
            Map::new(),
            "List projects accessible to this session; omit unauthorized identifiers.",
        )
    } else {
        action(
            "service_info",
            "read",
            Map::new(),
            "Inspect current session scope, capabilities, and grants.",
        )
    }
}

fn cursor_next_action(hint: &CallHint<'_>) -> Option<Value> {
    if !hint.read_only {
        return Some(task_or_batch_read(
            hint,
            "Read task_context to fetch the current direction_cursor and owner directions before retrying as a new intent.",
        ));
    }
    let mut args = Map::new();
    for key in [
        "project_id",
        "task_id",
        "key",
        "epic_id",
        "triage_id",
        "conversation_id",
        "entity",
        "scope",
        "detail_level",
        "attempt_id",
        "view",
        "delivery_id",
        "message_id",
        "round_id",
        "type_id",
    ] {
        if let Some(val) = safe_id(&hint.args[key]) {
            args.insert(key.into(), json!(val));
        }
    }
    copy_cursor_filters(hint.args, &mut args);
    Some(action(
        hint.tool,
        "read",
        args,
        "Restart this read from the first page without the stale cursor.",
    ))
}

fn receipt_next_action(hint: &CallHint<'_>, details: &Value, data: &Value) -> Option<Value> {
    let retryable = details["retryable"] == true || details["replayable"] == true;
    if retryable {
        if matches!(hint.tool, "operation_get" | "operation_wait")
            && let Some(op) =
                safe_uuid(&hint.args["operation_id"]).or_else(|| safe_uuid(&data["operation_id"]))
        {
            return Some(operation_get_action(op, safe_id(&hint.args["project_id"])));
        }
        if let Some(cmd) =
            safe_uuid(&data["command_id"]).or_else(|| safe_uuid(&hint.args["command_id"]))
        {
            return Some(command_status_action(
                cmd,
                safe_id(&hint.args["project_id"]),
            ));
        }
    }
    Some(receipt_resource_read(hint, data))
}

fn operation_next_action(
    hint: &CallHint<'_>,
    code: &str,
    details: &Value,
    data: &Value,
) -> Option<Value> {
    let project = safe_id(&hint.args["project_id"]);
    if code == "OPERATION_NOT_FOUND" {
        return Some(super::builders::operation_not_found_action(
            hint.args, data, project,
        ));
    }
    if code == "OPERATION_WAIT_BUSY"
        && let Some(op) =
            safe_uuid(&hint.args["operation_id"]).or_else(|| safe_uuid(&data["operation_id"]))
    {
        return Some(operation_get_action(op, project));
    }
    let can_reconcile = code == "OPERATION_INTERRUPTED"
        && (details["recoverable"] == true
            || matches!(data["command_outcome"].as_str(), None | Some("unknown")));
    if can_reconcile {
        if let Some(cmd) =
            safe_uuid(&data["command_id"]).or_else(|| safe_uuid(&hint.args["command_id"]))
        {
            return Some(command_status_action(cmd, project));
        }
        if let Some(op) =
            safe_uuid(&data["operation_id"]).or_else(|| safe_uuid(&hint.args["operation_id"]))
        {
            return Some(operation_get_action(op, project));
        }
    }
    Some(resource_read(hint, code, details, data))
}

fn command_next_action(hint: &CallHint<'_>, code: &str, data: &Value) -> Option<Value> {
    if let Some(cmd) =
        safe_uuid(&data["command_id"]).or_else(|| safe_uuid(&hint.args["command_id"]))
    {
        let project = (code != "IDEMPOTENCY_CONFLICT")
            .then(|| safe_id(&hint.args["project_id"]))
            .flatten();
        return Some(command_status_action(cmd, project));
    }
    Some(action(
        "service_info",
        "read",
        Map::new(),
        "Check session status, then omit command_id so the broker mints a fresh command admission.",
    ))
}

fn not_found_next_action(hint: &CallHint<'_>, details: &Value) -> Value {
    let field = details["field"].as_str();
    let Some(project) = safe_id(&hint.args["project_id"]) else {
        return project_list_action();
    };
    if field == Some("project_id") {
        return project_list_action();
    }
    if matches!(
        hint.tool,
        "command_status" | "operation_get" | "operation_wait"
    ) {
        return super::builders::receipt_not_found_action(hint.tool);
    }
    let list_tool = match field {
        Some("epic_id" | "from_epic_id") => "epic_list",
        Some("group_id") if hint.args["kind"] == "epic" => "epic_list",
        Some("triage_id" | "group_id") => "triage_list",
        Some("batch_id") => "batch_list",
        Some("round_id") => "media_round_list",
        Some("type_id") => "media_type_list",
        _ => "task_list",
    };
    super::builders::scoped_list(
        list_tool,
        project,
        "List accessible records in this project; omit missing or foreign identifiers.",
    )
}
