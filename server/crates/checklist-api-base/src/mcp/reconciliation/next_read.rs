use super::classification::Classification;
use crate::mcp::recovery::{
    CallHint,
    builders::{action, command_status_action, operation_get_action, project_list_action},
    reads::{receipt_resource_read, resource_read},
    targets::{is_unscoped_tool, safe_id},
};
use serde_json::{Map, Value, json};

type Ids<'a> = (
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
);

pub(super) fn select_next_read(
    (cls, code, details): (&Classification, Option<&str>, &Value),
    (raw_method, method, project, cmd, op): Ids<'_>,
    (caller_args, data): (Option<&Value>, &Value),
) -> Value {
    if matches!(cls.reason, "authority_changed" | "not_found") {
        let projects = matches!(code, Some("FORBIDDEN" | "CAPABILITY_FORBIDDEN"))
            && raw_method.is_some_and(|m| !is_unscoped_tool(m));
        return if projects {
            project_list_action()
        } else {
            service_info_action()
        };
    }
    if cls.reason == "service_unavailable" {
        return cmd
            .map(|id| command_status_action(id, project))
            .or_else(|| op.map(|id| operation_get_action(id, project)))
            .unwrap_or_else(service_info_action);
    }
    if let Some(read) = pending_or_uncertain_read(cls, code, (project, cmd, op)) {
        return read;
    }
    let args = synthesize_args(method, project, caller_args, &data["data"]);
    let hint = CallHint {
        tool: method.unwrap_or_default(),
        read_only: false,
        args: &args,
    };
    if method.is_some() {
        resource_read(&hint, code.unwrap_or_default(), details, data)
    } else {
        receipt_resource_read(&hint, data)
    }
}

fn pending_or_uncertain_read(
    cls: &Classification,
    code: Option<&str>,
    (project, cmd, op): (Option<&str>, Option<&str>, Option<&str>),
) -> Option<Value> {
    if matches!(cls.outcome, "queued" | "accepted") {
        if code == Some("OPERATION_WAIT_BUSY")
            && let Some(id) = op
        {
            return Some(operation_get_action(id, project));
        }
        return op
            .map(|id| operation_wait_action(id, project))
            .or_else(|| cmd.map(|id| command_status_action(id, project)));
    }
    if code == Some("OPERATION_NOT_FOUND") {
        return Some(
            cmd.or(op)
                .map(|id| command_status_action(id, project))
                .unwrap_or_else(service_info_action),
        );
    }
    (cls.outcome == "uncertain" || (cls.outcome == "failed" && !cls.definitive))
        .then(|| {
            cmd.map(|id| command_status_action(id, project))
                .or_else(|| op.map(|id| operation_get_action(id, project)))
        })
        .flatten()
}

fn synthesize_args(
    method: Option<&str>,
    project: Option<&str>,
    caller_args: Option<&Value>,
    payload: &Value,
) -> Value {
    let mut map = Map::new();
    if let Some(p) = project {
        map.insert("project_id".into(), json!(p));
    }
    for &key in SAFE_KEYS {
        if key == "attachment_id" && method == Some("attachment_add") {
            continue;
        }
        let val = caller_args
            .and_then(|a| safe_id(&a[key]))
            .or_else(|| safe_id(&payload[key]));
        if let Some(v) = val {
            map.insert(key.into(), json!(v));
        }
    }
    if !map.contains_key("task_id")
        && let Some(t) = extract_task_id(method, payload)
    {
        map.insert("task_id".into(), json!(t));
    }
    Value::Object(map)
}

fn extract_task_id<'a>(method: Option<&str>, payload: &'a Value) -> Option<&'a str> {
    safe_id(&payload["task"]["id"])
        .or_else(|| safe_id(&payload["ticket"]["id"]))
        .or_else(|| {
            let single_task =
                method.is_some_and(|m| m.starts_with("task_") && !m.starts_with("task_bulk_"));
            single_task.then(|| safe_id(&payload["id"])).flatten()
        })
}

fn operation_wait_action(operation_id: &str, project: Option<&str>) -> Value {
    let mut args = Map::from_iter([("operation_id".into(), json!(operation_id))]);
    if let Some(p) = project {
        args.insert("project_id".into(), json!(p));
    }
    action(
        "operation_wait",
        "read",
        args,
        "Wait once for the operation to finish, or call operation_get for a snapshot.",
    )
}

fn service_info_action() -> Value {
    action(
        "service_info",
        "read",
        Map::new(),
        "Inspect active session scope, status, and grants.",
    )
}

const SAFE_KEYS: &[&str] = &[
    "task_id",
    "key",
    "attachment_id",
    "batch_id",
    "epic_id",
    "triage_id",
    "group_id",
    "round_id",
    "type_id",
    "intake_id",
    "review_request_id",
    "target_manifest_id",
    "gate",
    "kind",
];
