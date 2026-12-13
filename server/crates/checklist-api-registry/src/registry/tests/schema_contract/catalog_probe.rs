use super::samples::{add_optional, alternatives, example, legacy_fixture};
use super::*;

pub(super) async fn probe(mcp: &Mcp<'_>) {
    let mut refusals = Vec::new();
    for (name, tool) in &mcp.catalog {
        check_tool(mcp, name, tool, &mut refusals).await;
    }
    assert!(
        refusals.is_empty(),
        "Published arguments refused:\n{}",
        refusals.join("\n")
    );
}

async fn check_tool(mcp: &Mcp<'_>, name: &str, tool: &Value, refusals: &mut Vec<String>) {
    let schema = &tool["inputSchema"];
    let mut minimum = required_arguments(name, schema);
    add_sample_fields(name, schema, &mut minimum, alternatives(name));
    let base = call(mcp, name, tool, minimum.clone()).await;
    let mut guard = validation_guard(mcp, name, tool, &minimum).await;
    record_result(name, "<minimum>", &base, guard.is_some(), refusals);
    if justified_fixture_refusal(name, "<minimum>").is_some() && !legacy_fixture(name).is_empty() {
        add_sample_fields(name, schema, &mut minimum, legacy_fixture(name));
        let reply = call(mcp, name, tool, minimum.clone()).await;
        guard = validation_guard(mcp, name, tool, &minimum).await;
        record_result(name, "<legacy-fixture>", &reply, guard.is_some(), refusals);
    }
    for (field, property) in schema["properties"].as_object().unwrap() {
        if minimum.get(field).is_some()
            || (field == "command_id" && tool["annotations"]["readOnlyHint"] == false)
        {
            continue;
        }
        let mut args = minimum.clone();
        add_optional(name, field, property, &mut args);
        let reply = call(mcp, name, tool, args.clone()).await;
        let key = guard.as_deref().filter(|key| args.get(key).is_some());
        let validated = needs_control(&reply)
            && optional_control(mcp, name, tool, args, key.unwrap_or(field)).await;
        record_result(name, field, &reply, validated, refusals);
    }
}

async fn validation_guard(mcp: &Mcp<'_>, name: &str, tool: &Value, args: &Value) -> Option<String> {
    for field in args.as_object().unwrap().keys() {
        if field == "project_id" || (field == "command_id" && name != "command_status") {
            continue;
        }
        if rejects_omission(mcp, name, tool, args.clone(), field).await {
            return Some(field.clone());
        }
    }
    None
}

async fn rejects_omission(
    mcp: &Mcp<'_>,
    name: &str,
    tool: &Value,
    mut args: Value,
    field: &str,
) -> bool {
    args.as_object_mut().unwrap().remove(field);
    rejects_input(mcp, name, tool, args).await
}

async fn optional_control(
    mcp: &Mcp<'_>,
    name: &str,
    tool: &Value,
    mut args: Value,
    field: &str,
) -> bool {
    args[field] = if args[field].is_object() {
        json!(false)
    } else {
        json!({})
    };
    rejects_input(mcp, name, tool, args).await
}

async fn rejects_input(mcp: &Mcp<'_>, name: &str, tool: &Value, args: Value) -> bool {
    let admission = request(mcp, name, tool, args).await;
    let reply = if private_backup(name).is_some() {
        admission
    } else {
        mcp.operations.finish(mcp, &admission).await
    };
    input_refused(&reply)
}

fn input_refused(reply: &Value) -> bool {
    matches!(
        reply["error"]["code"].as_str(),
        Some("INVALID_INPUT" | "REVISION_REQUIRED")
    ) && reply["error"]["details"]["expected"] != "declared parameter of this tool"
}

fn record_result(
    name: &str,
    field: &str,
    reply: &Value,
    validated: bool,
    refusals: &mut Vec<String>,
) {
    let accepted = match reply["error"]["code"].as_str() {
        None => completed(name, reply),
        Some("INVALID_INPUT" | "REVISION_REQUIRED") => {
            justified_fixture_refusal(name, field).is_some()
        }
        Some("CURSOR_RESET") => matches!(field, "cursor" | "after"),
        Some("NOT_FOUND") if field != "<minimum>" => {
            reply["error"]["details"]["field"] == field || validated
        }
        Some("FORBIDDEN") => {
            validated
                && matches!(
                    (name, field),
                    ("message_ack", _)
                        | ("history_list", "conversation_id")
                        | ("session_update", "state")
                )
        }
        Some(_) => validated && needs_control(reply),
    };
    if !accepted {
        let outcome = &reply["command_outcome"];
        let error = &reply["error"];
        refusals.push(format!(
            "{name}.{field}: no handler validation demonstrated ({outcome}, {error})"
        ));
    }
}

fn needs_control(reply: &Value) -> bool {
    matches!(
        reply["error"]["code"].as_str(),
        Some(
            "BACKUP_RETENTION_ANSWER_REFUSED"
                | "BLOCKING_REQUEST_EXISTS"
                | "BULK_CONFLICT"
                | "EPIC_HAS_TICKETS"
                | "FORBIDDEN"
                | "IMPORT_SOURCE_UNAVAILABLE"
                | "INVALID_CONTENT"
                | "KEY_CONFLICT"
                | "MANAGED_FILE_NOT_SETTLEABLE"
                | "MANAGED_ORIGINAL_NOT_SETTLEABLE"
                | "NOT_FOUND"
                | "ORCHESTRATOR_DESIGNATION_ANSWER_REFUSED"
                | "RECIPIENT_CHANGED"
                | "REVIEW_TARGET_MISMATCH"
                | "REVISION_CONFLICT"
                | "STALE_CLAIM"
                | "TARGET_CHANGED"
                | "TRIAGE_ORCHESTRATOR_CONFLICT"
                | "UNDO_UNAVAILABLE"
        )
    )
}

fn completed(name: &str, reply: &Value) -> bool {
    reply.is_object()
        && match reply["command_outcome"].as_str() {
            None | Some("succeeded") => true,
            Some("accepted") => private_backup(name).is_some() && reply["operation_id"].is_string(),
            _ => false,
        }
}

fn justified_fixture_refusal(name: &str, field: &str) -> Option<&'static str> {
    match (name, field) {
        ("service_info", "project_id") => {
            Some("CL-599: direct service diagnostics do not select a project")
        }
        ("attachment_read", "expected_revision") => {
            Some("CL-596: lease parser rejects legacy revision")
        }
        ("codex_thread_start", "expected_revision") => Some("CL-599: strict native handoff parser"),
        ("review_record", "reason") => Some("CL-594: reason on verdicts other than pass or fail"),
        ("policy_acknowledge", "<minimum>" | "expected_revision" | "task_id")
        | (
            "project_archive" | "project_edit" | "project_settings_save" | "policy_apply",
            "<minimum>",
        ) => Some("CL-600: required project and policy inputs"),
        ("task_edit", "<minimum>") | ("task_create", "planned_assignee") => {
            Some("CL-603: task create and edit input shapes")
        }
        ("human_request_create", "supersedes_answer_id" | "supersede_reason") => {
            Some("Requires a matching earlier owner answer and the paired field")
        }
        ("attachment_add", "path" | "source") | ("project_icon_import", "path") => {
            Some("Broker stages local paths before server dispatch")
        }
        _ => None,
    }
}

async fn call(mcp: &Mcp<'_>, name: &str, tool: &Value, args: Value) -> Value {
    let backup = private_backup(name);
    if let Some(method) = backup {
        validate_backup_arguments(name, method, &args);
    }
    let reply = request(mcp, name, tool, args).await;
    if backup.is_some() {
        return reply;
    }
    mcp.operations.finish(mcp, &reply).await
}

async fn request(mcp: &Mcp<'_>, name: &str, tool: &Value, args: Value) -> Value {
    if tool["annotations"]["readOnlyHint"] == true {
        mcp.fixture.call(mcp.worker, name, args, JSON, "").await
    } else {
        mcp.fixture
            .admitted_call(mcp.worker, name, args, (JSON, ""))
            .await
            .0
    }
}

fn private_backup(name: &str) -> Option<checklist_domain::backup_records::Method> {
    use checklist_domain::backup_records::Method;
    match name {
        "backup_create" => Some(Method::Create),
        "backup_incomplete_preview" => Some(Method::IncompletePreview),
        "backup_incomplete_retire" => Some(Method::IncompleteRetire),
        _ => None,
    }
}

fn validate_backup_arguments(
    name: &str,
    method: checklist_domain::backup_records::Method,
    args: &Value,
) {
    // Snapshot and object maintenance run outside this registry fixture. Check
    // the private worker's actual argument parser before treating admission as evidence.
    let raw = serde_json::to_vec(args).unwrap();
    let ignore_revision = checklist_domain::catalog_rules::ignored_revision(name, false);
    let args = crate::registry::commands::Input::decode_mcp(name, &raw, None, ignore_revision)
        .unwrap()
        .args;
    checklist_store_backup_records::validation::validate(method, &args).unwrap();
}

fn required_arguments(name: &str, schema: &Value) -> Value {
    let fields: Map<_, _> = schema["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|required| {
            let key = required.as_str().unwrap();
            (
                key.to_owned(),
                example(name, key, &schema["properties"][key]),
            )
        })
        .collect();
    Value::Object(fields)
}

fn add_sample_fields(name: &str, schema: &Value, args: &mut Value, samples: &[(&str, &str)]) {
    let fields = args.as_object_mut().unwrap();
    for &(key, value) in samples {
        assert!(schema["properties"].get(key).is_some(), "{name}.{key}");
        fields.entry(key.to_owned()).or_insert_with(|| {
            if value.is_empty() {
                example(name, key, &schema["properties"][key])
            } else {
                json!(value)
            }
        });
    }
}
