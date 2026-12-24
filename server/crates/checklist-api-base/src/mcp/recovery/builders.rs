//! Reusable scoped action builders for MCP error recovery (CL-636).

use super::targets::{safe_id, safe_uuid};
use serde_json::{Map, Value, json};

pub(in crate::mcp) fn command_status_action(command_id: &str, project: Option<&str>) -> Value {
    id_read_action(
        "command_status",
        "command_id",
        command_id,
        project,
        "Read the durable command receipt without re-executing or duplicating the write.",
    )
}

pub(in crate::mcp) fn operation_get_action(operation_id: &str, project: Option<&str>) -> Value {
    id_read_action(
        "operation_get",
        "operation_id",
        operation_id,
        project,
        "Read the current durable operation state without holding a wait slot or duplicating work.",
    )
}

fn id_read_action(
    tool: &str,
    key: &str,
    id: &str,
    project: Option<&str>,
    description: &str,
) -> Value {
    let mut args = Map::new();
    args.insert(key.into(), json!(id));
    if let Some(project) = project {
        args.insert("project_id".into(), json!(project));
    }
    action(tool, "read", args, description)
}

pub(super) fn task_context_action(project: &str, task: &str, description: &str) -> Value {
    let mut args = scoped_task_args(project, task);
    args.insert("detail_level".into(), json!("full"));
    action("task_context", "read", args, description)
}

pub(super) fn scoped_task_args(project: &str, task: &str) -> Map<String, Value> {
    let mut args = Map::new();
    args.insert("project_id".into(), json!(project));
    args.insert("task_id".into(), json!(task));
    args
}

pub(super) fn scoped_list(tool: &str, project: &str, description: &str) -> Value {
    let mut args = Map::new();
    args.insert("project_id".into(), json!(project));
    action(tool, "read", args, description)
}

pub(super) fn scoped_project_list_or_tasks(args: &Value) -> Value {
    match safe_id(&args["project_id"]) {
        Some(project) => scoped_list(
            "task_list",
            project,
            "Inspect current records in this project before deciding on a new intent.",
        ),
        None => project_list_action(),
    }
}

pub(in crate::mcp) fn project_list_action() -> Value {
    action(
        "project_list",
        "read",
        Map::new(),
        "List projects accessible to this session.",
    )
}

pub(in crate::mcp) fn action(
    tool: &str,
    kind: &str,
    arguments: Map<String, Value>,
    description: &str,
) -> Value {
    json!({
        "tool": tool,
        "kind": kind,
        "callable": kind == "read",
        "arguments": arguments,
        "description": description,
    })
}

pub(super) fn operation_not_found_action(
    args: &Value,
    data: &Value,
    project: Option<&str>,
) -> Value {
    let id = safe_uuid(&data["command_id"])
        .or_else(|| safe_uuid(&data["error"]["details"]["command_id"]))
        .or_else(|| safe_uuid(&args["command_id"]))
        .or_else(|| safe_uuid(&args["operation_id"]));
    let project = project.or_else(|| safe_id(&data["error"]["details"]["project_id"]));
    if let Some(cmd) = id {
        return command_status_action(cmd, project);
    }
    action(
        "service_info",
        "read",
        Map::new(),
        "Verify active session scope, then call command_status with the original command_id before retrying so you do not duplicate an applied write or capture.",
    )
}

pub(super) fn receipt_not_found_action(tool: &str) -> Value {
    let description = if tool == "command_status" {
        "Verify active session scope before checking a receipt identifier."
    } else {
        "Verify active session scope, or check command_status with the original command_id before retrying so you do not duplicate an applied write or source capture."
    };
    action("service_info", "read", Map::new(), description)
}

pub(super) fn task_selector<'a>(
    args: &'a Value,
    details: &'a Value,
    bad: Option<&str>,
) -> Option<&'a str> {
    (bad != Some("task_id"))
        .then(|| safe_id(&args["task_id"]))
        .flatten()
        .or_else(|| {
            (bad != Some("key"))
                .then(|| safe_id(&args["key"]))
                .flatten()
        })
        .or_else(|| safe_id(&details["task_id"]))
}

#[cfg(test)]
mod tests {
    use super::super::{CallHint, OutcomeSpec, decorate_tool_reply};
    use serde_json::{Value, json};

    fn decorate_op_wait(args: &Value, code: &str, policy: &str) -> Value {
        let sc = json!({"error": {"code": code, "details": {}}});
        let mut reply = json!({"isError": true, "content": [{"type": "text", "text": ""}], "structuredContent": sc});
        let hint = CallHint {
            tool: "operation_wait",
            read_only: true,
            args,
        };
        let spec = OutcomeSpec {
            code: code.into(),
            write_outcome: json!("rejected_before_execution"),
            retryable: false,
            intent_policy: json!(policy),
        };
        decorate_tool_reply(&mut reply, &hint, spec);
        reply["structuredContent"]["recovery"].take()
    }

    #[test]
    fn operation_not_found_guides_to_command_status() {
        let op = "33333333-3333-4333-8333-333333333333";
        let args = json!({"project_id": "proj-1", "operation_id": op});
        let rec = decorate_op_wait(&args, "OPERATION_NOT_FOUND", "reconcile_original_intent");
        assert_eq!(
            rec["affected"],
            json!({"field": "operation_id", "resource": "operation"})
        );
        assert_eq!(rec["next_action"]["tool"], "command_status");
        assert_eq!(
            rec["next_action"]["arguments"],
            json!({"command_id": op, "project_id": "proj-1"})
        );
        assert!(
            rec["retry"]["advice"]
                .as_str()
                .unwrap()
                .contains("command_status")
        );
    }

    #[test]
    fn operation_read_not_found_guides_to_command_status_without_leaks() {
        let op = "33333333-3333-4333-8333-333333333333";
        let foreign = json!({"project_id": "foreign-proj", "operation_id": op});
        let rec = decorate_op_wait(&foreign, "NOT_FOUND", "do_not_retry");
        let nf = &rec["next_action"];
        assert_eq!(nf["tool"], "service_info");
        assert_eq!(nf["arguments"], json!({}));
        assert!(
            nf["description"]
                .as_str()
                .unwrap()
                .contains("command_status")
        );
        assert!(!nf.to_string().contains("foreign-proj"));
        assert!(!nf.to_string().contains(op));
    }
}
