use super::samples::{add_optional, alternatives, example};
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
    let minimum = arguments(name, schema);
    check_shape(name, "<minimum>", &minimum, refusals);
    let base = call(mcp, name, tool, minimum.clone()).await;
    check_reply(name, "<minimum>", &base, refusals);
    for (field, property) in schema["properties"].as_object().unwrap() {
        if minimum.get(field).is_some()
            || (field == "command_id" && tool["annotations"]["readOnlyHint"] == false)
        {
            continue;
        }
        let mut with_field = minimum.clone();
        add_optional(name, field, property, &mut with_field);
        check_shape(name, field, &with_field, refusals);
        let result = call(mcp, name, tool, with_field).await;
        check_reply(name, field, &result, refusals);
    }
}

fn check_shape(name: &str, field: &str, args: &Value, refusals: &mut Vec<String>) {
    if check_attachment_parser(name, args) == Some(false)
        && justified_fixture_refusal(name, field).is_none()
    {
        refusals.push(format!("{name}.{field}: attachment parser refused"));
    }
}

fn check_reply(name: &str, field: &str, reply: &Value, refusals: &mut Vec<String>) {
    if matches!(
        reply["error"]["code"].as_str(),
        Some("INVALID_INPUT" | "REVISION_REQUIRED")
    ) && justified_fixture_refusal(name, field).is_none()
    {
        refusals.push(format!("{name}.{field}: {}", reply["error"]));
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
    if tool["annotations"]["readOnlyHint"] == true {
        mcp.fixture.call(mcp.worker, name, args, JSON, "").await
    } else {
        mcp.fixture
            .admitted_call(mcp.worker, name, args, (JSON, ""))
            .await
            .0
    }
}

fn arguments(name: &str, schema: &Value) -> Value {
    let mut fields = Map::new();
    for required in schema["required"].as_array().unwrap() {
        let key = required.as_str().unwrap();
        fields.insert(
            key.to_owned(),
            example(name, key, &schema["properties"][key]),
        );
    }
    for &(key, value) in alternatives(name) {
        fields.entry(key.to_owned()).or_insert_with(|| {
            if value.is_empty() {
                example(name, key, &schema["properties"][key])
            } else {
                json!(value)
            }
        });
    }
    Value::Object(fields)
}

fn check_attachment_parser(name: &str, fields: &Value) -> Option<bool> {
    use checklist_api::object_routes::AttachmentCommand;
    let mut args = fields.clone();
    let fields = args.as_object_mut().unwrap();
    fields.remove("command_id");
    fields.remove("project_id");
    match name {
        "attachment_add" => Some(AttachmentCommand::add(args, Uuid::new_v4()).is_ok()),
        "attachment_read" => Some(AttachmentCommand::read(args).is_ok()),
        "attachment_read_release" => {
            fields.remove("expected_revision");
            Some(AttachmentCommand::release(args).is_ok())
        }
        "attachment_missing_settle" => Some(AttachmentCommand::settle_original(args).is_ok()),
        "storage_missing_settle" => Some(AttachmentCommand::settle_storage(args).is_ok()),
        "attachment_update" => Some(AttachmentCommand::update(args).is_ok()),
        _ => None,
    }
}
