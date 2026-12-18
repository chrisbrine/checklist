//! Reusable scoped action builders for MCP error recovery (CL-636).

use super::targets::safe_id;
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
    json!({"tool": tool, "kind": kind, "arguments": arguments, "description": description})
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
