//! Scoped read-action helpers for MCP error recovery (CL-636).

use super::{
    CallHint,
    builders::{
        action, project_list_action, scoped_list, scoped_task_args, task_context_action,
        task_selector,
    },
    targets::safe_id,
};
use crate::receipt::ReceiptKind;
use serde_json::{Map, Value, json};

pub(in crate::mcp) fn receipt_resource_read(hint: &CallHint<'_>, data: &Value) -> Value {
    let kind = if hint.tool.is_empty()
        || matches!(
            hint.tool,
            "command_status" | "operation_get" | "operation_wait"
        ) {
        ReceiptKind::of_receipt(data)
    } else {
        ReceiptKind::of_method(hint.tool)
    };
    let Some(project) = safe_id(&hint.args["project_id"]) else {
        return project_list_action();
    };
    match kind {
        ReceiptKind::Batch => batch_read(project, hint.args, data, None),
        ReceiptKind::Ticket => task_or_batch_read(
            hint,
            "Read current ticket state directly to confirm the committed change.",
        ),
        ReceiptKind::Attachment => attachment_read(project, hint.args, "", None),
        ReceiptKind::Settings => scoped_list(
            "project_settings_get",
            project,
            "Read current project settings directly.",
        ),
        ReceiptKind::Identity => scoped_list(
            "session_list",
            project,
            "Read current project sessions directly.",
        ),
        ReceiptKind::Media => media_read(project, hint.args, None),
        ReceiptKind::Project => scoped_list(
            "taxonomy_get",
            project,
            "Read current project taxonomy or lists directly.",
        ),
        ReceiptKind::Command => scoped_list(
            "task_list",
            project,
            "Read the changed resource directly in this project.",
        ),
    }
}

pub(in crate::mcp) fn resource_read(
    hint: &CallHint<'_>,
    code: &str,
    details: &Value,
    data: &Value,
) -> Value {
    let Some(project) = safe_id(&hint.args["project_id"]) else {
        return project_list_action();
    };
    let bad = (code == "INVALID_INPUT")
        .then(|| details["field"].as_str())
        .flatten();
    let prefix = hint.tool.split('_').next().unwrap_or_default();
    if let Some((_, tool, desc)) = SCOPED_PREFIX_READS.iter().find(|(p, _, _)| *p == prefix) {
        return scoped_list(tool, project, desc);
    }
    match prefix {
        "task" | "work" | "finding" | "direction" | "human" | "release" => {
            task_or_list_read(project, hint.args, details, bad)
        }
        "review" => review_read(project, hint.args, details, bad),
        "batch" => batch_read(project, hint.args, data, bad),
        "epic" => group_read("epic_list", "epic_id", project, hint.args, bad),
        "group" if hint.args["kind"] == "epic" => {
            group_read("epic_list", "epic_id", project, hint.args, bad)
        }
        "triage" | "group" => group_read("triage_list", "triage_id", project, hint.args, bad),
        "attachment" | "storage" => attachment_read(project, hint.args, code, bad),
        "media" => media_read(project, hint.args, bad),
        _ => scoped_list(
            "task_list",
            project,
            "Read current project state before retrying.",
        ),
    }
}

const SCOPED_PREFIX_READS: &[(&str, &str, &str)] = &[
    (
        "status",
        "taxonomy_get",
        "Read current statuses and tags before retrying.",
    ),
    (
        "tag",
        "taxonomy_get",
        "Read current statuses and tags before retrying.",
    ),
    (
        "policy",
        "policy_get",
        "Read current project policy and revision before retrying.",
    ),
    (
        "project",
        "project_settings_get",
        "Read current project settings and revision before retrying.",
    ),
    (
        "message",
        "session_inbox",
        "Read current scoped inbox or sessions before retrying.",
    ),
    (
        "session",
        "session_inbox",
        "Read current scoped inbox or sessions before retrying.",
    ),
];

fn task_or_list_read(project: &str, args: &Value, details: &Value, bad: Option<&str>) -> Value {
    if let Some(task) = task_selector(args, details, bad) {
        task_context_action(
            project,
            task,
            "Read the current task context and revision before retrying as a new intent.",
        )
    } else {
        scoped_list(
            "task_list",
            project,
            "List tickets in this project to inspect current revisions.",
        )
    }
}

fn review_read(project: &str, args: &Value, details: &Value, bad: Option<&str>) -> Value {
    let mut query = Map::new();
    query.insert("project_id".into(), json!(project));
    for key in ["review_request_id", "target_manifest_id", "gate"] {
        if bad != Some(key)
            && let Some(val) = safe_id(&args[key])
        {
            query.insert(key.into(), json!(val));
        }
    }
    if bad != Some("task_id")
        && let Some(task) = task_selector(args, details, bad)
    {
        query.insert("task_id".into(), json!(task));
    }
    if query.len() == 5 {
        return action(
            "review_context",
            "read",
            query,
            "Read current review target and revision before retrying as a new intent.",
        );
    }
    if let Some(task) = task_selector(args, details, bad) {
        return task_context_action(
            project,
            task,
            "Read current task and review requests before retrying as a new intent.",
        );
    }
    let mut list = scoped_list(
        "task_list",
        project,
        "List project tickets to inspect review targets.",
    );
    list["arguments"]["fields"] = json!(REVIEW_TARGET_FIELDS);
    list
}

/// The ticket fields a review-target hint names; compact `task_list` rows omit them (CL-639).
const REVIEW_TARGET_FIELDS: [&str; 5] = [
    "title",
    "status_name",
    "active_attempt_id",
    "current_manifest_id",
    "active_verification_request_id",
];

/// The Triage fields a group hint names; compact `triage_list` rows omit members (CL-639).
const TRIAGE_STATE_FIELDS: [&str; 5] = ["name", "status_name", "plan", "orchestrator", "task_ids"];

fn batch_read(project: &str, args: &Value, data: &Value, bad: Option<&str>) -> Value {
    let batch = (bad != Some("batch_id"))
        .then(|| safe_id(&args["batch_id"]))
        .flatten()
        .or_else(|| safe_id(&data["data"]["batch_id"]));
    if let Some(batch) = batch {
        let mut query = Map::new();
        query.insert("project_id".into(), json!(project));
        query.insert("batch_id".into(), json!(batch));
        return action(
            "batch_get",
            "read",
            query,
            "Read current batch state and member outcomes.",
        );
    }
    scoped_list("batch_list", project, "List batches in this project.")
}

fn group_read(tool: &str, key: &str, project: &str, args: &Value, bad: Option<&str>) -> Value {
    let mut query = Map::new();
    query.insert("project_id".into(), json!(project));
    let id = (bad != Some(key))
        .then(|| safe_id(&args[key]))
        .flatten()
        .or_else(|| {
            (bad != Some("group_id"))
                .then(|| safe_id(&args["group_id"]))
                .flatten()
        });
    if let Some(id) = id {
        query.insert(key.into(), json!(id));
    }
    if tool == "triage_list" {
        query.insert("fields".into(), json!(TRIAGE_STATE_FIELDS));
    }
    action(
        tool,
        "read",
        query,
        "Read current group state and revision before retrying as a new intent.",
    )
}

fn attachment_read(project: &str, args: &Value, code: &str, bad: Option<&str>) -> Value {
    if code != "NOT_FOUND"
        && bad != Some("attachment_id")
        && let Some(attachment_id) = safe_id(&args["attachment_id"])
    {
        let mut query = Map::new();
        query.insert("project_id".into(), json!(project));
        query.insert("attachment_id".into(), json!(attachment_id));
        query.insert("representation".into(), json!("metadata"));
        return action(
            "attachment_read",
            "read",
            query,
            "Read current attachment metadata, availability, and revision before retrying as a new intent.",
        );
    }
    if bad != Some("task_id")
        && let Some(task) = safe_id(&args["task_id"])
    {
        return action(
            "attachment_list",
            "read",
            scoped_task_args(project, task),
            "List current ticket attachments.",
        );
    }
    scoped_list(
        "task_list",
        project,
        "List tickets in this project to locate the attachment.",
    )
}

fn media_read(project: &str, args: &Value, bad: Option<&str>) -> Value {
    for (field, tool) in [
        ("round_id", "media_round_get"),
        ("type_id", "media_type_get"),
        ("intake_id", "media_intake_get"),
    ] {
        if bad != Some(field)
            && let Some(id) = safe_id(&args[field])
        {
            let mut query = Map::new();
            query.insert("project_id".into(), json!(project));
            query.insert(field.into(), json!(id));
            return action(
                tool,
                "read",
                query,
                "Read current media record state and revision.",
            );
        }
    }
    scoped_list(
        "media_round_list",
        project,
        "List media rounds in this project.",
    )
}

pub(super) fn task_or_batch_read(hint: &CallHint<'_>, description: &str) -> Value {
    let Some(project) = safe_id(&hint.args["project_id"]) else {
        return project_list_action();
    };
    if let Some(task) = task_selector(hint.args, &Value::Null, None) {
        return task_context_action(project, task, description);
    }
    if let Some(batch) = safe_id(&hint.args["batch_id"]) {
        let mut args = Map::new();
        args.insert("project_id".into(), json!(project));
        args.insert("batch_id".into(), json!(batch));
        return action("batch_get", "read", args, description);
    }
    scoped_list("task_list", project, description)
}

#[cfg(test)]
mod tests {
    use super::super::{OutcomeSpec, decorate_tool_reply};
    use super::*;

    fn next_for(args: Value, code: &str, details: Value, outcome: &str, retryable: bool) -> Value {
        let data = json!({"error": {"code": code, "details": details}});
        let mut reply = json!({
            "isError": true,
            "content": [{"type": "text", "text": data.to_string()}],
            "structuredContent": data,
        });
        decorate_tool_reply(
            &mut reply,
            &CallHint {
                tool: "attachment_read",
                read_only: false,
                args: &args,
            },
            OutcomeSpec {
                code: code.into(),
                write_outcome: json!(outcome),
                retryable,
                intent_policy: json!("new_intent_after_change"),
            },
        );
        reply["structuredContent"]["recovery"]["next_action"].clone()
    }

    #[test]
    fn attachment_read_recovery_targets_metadata_for_cleaned_conflict_and_lease_mismatch() {
        let args = json!({
            "project_id": "proj-1",
            "attachment_id": "att-42",
            "representation": "original",
            "object_version": 2
        });
        let expected = json!({
            "project_id": "proj-1",
            "attachment_id": "att-42",
            "representation": "metadata"
        });
        for code in [
            "ORIGINAL_CLEANED",
            "REVISION_CONFLICT",
            "ATTACHMENT_LEASE_MISMATCH",
        ] {
            let next = next_for(args.clone(), code, json!({}), "stale_inputs", true);
            assert_eq!(next["tool"], "attachment_read", "{code}");
            assert_eq!(next["arguments"], expected, "{code}");
        }
    }

    #[test]
    fn attachment_read_recovery_handles_forbidden_not_found_and_invalid_attachment_id() {
        let args = json!({
            "project_id": "proj-1",
            "attachment_id": "att-missing",
            "representation": "original"
        });
        let forbidden = next_for(
            args.clone(),
            "FORBIDDEN",
            json!({}),
            "rejected_before_execution",
            false,
        );
        assert_eq!(forbidden["tool"], "project_list");
        assert_eq!(forbidden["arguments"], json!({}));
        assert!(!forbidden.to_string().contains("att-missing"));

        let missing = next_for(
            args.clone(),
            "NOT_FOUND",
            json!({}),
            "rejected_before_execution",
            true,
        );
        assert_eq!(missing["tool"], "task_list");
        assert_eq!(missing["arguments"], json!({"project_id": "proj-1"}));
        assert!(!missing.to_string().contains("att-missing"));

        let bad_id = next_for(
            args,
            "INVALID_INPUT",
            json!({"field": "attachment_id"}),
            "rejected_before_execution",
            true,
        );
        assert_eq!(bad_id["tool"], "task_list");
        assert_eq!(bad_id["arguments"], json!({"project_id": "proj-1"}));

        let with_task =
            json!({"project_id": "proj-1", "attachment_id": "att-missing", "task_id": "CL-562"});
        let hint = CallHint {
            tool: "attachment_read",
            read_only: false,
            args: &with_task,
        };
        let fallback = resource_read(&hint, "NOT_FOUND", &json!({}), &Value::Null);
        assert_eq!(fallback["tool"], "attachment_list");
        assert_eq!(
            fallback["arguments"],
            json!({"project_id": "proj-1", "task_id": "CL-562"})
        );
    }
}
