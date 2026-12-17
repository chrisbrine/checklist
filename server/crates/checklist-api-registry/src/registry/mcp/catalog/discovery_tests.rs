//! CL-638: concise, set-labelled descriptions and hidden compatibility arguments.
use super::*;
use checklist_domain::catalog_rules::{
    ToolSet, ignored_field, normalize_read, tool_set, validate_arguments,
};

/// Tools that a broker adds to the catalog itself; the registry never publishes them.
const BROKER_TOOLS: [&str; 2] = ["project_workspace_bind", "work_source_capture"];
/// Route text that the session instructions hold once (shim `instructions.rs`).
const SHARED_TEXT: [&str; 6] = [
    "Potentially long work",
    "Reuse the original command_id for replay",
    "Reuse the original command ID for replay",
    "owner_only refuses with HUMAN_CHANNEL_REQUIRED",
    "Recorded as an agent action",
    "in the authenticated project scope",
];
const DESCRIPTION_BYTES: usize = 900;

#[test]
fn every_published_tool_starts_with_its_set_label() {
    for tool in tools() {
        let set = tool_set(tool.name).unwrap_or_else(|| panic!("{} has no set", tool.name));
        let definition = tool.definition();
        let description = definition["description"].as_str().unwrap();
        let rest = description
            .strip_prefix(&format!("{}: ", set.label()))
            .unwrap_or_else(|| panic!("{}: {description}", tool.name));
        assert!(!rest.is_empty(), "{}", tool.name);
    }
    for set in ToolSet::ALL {
        for name in set.tools() {
            assert!(
                find_tool(name).is_some() || BROKER_TOOLS.contains(name),
                "{name} is in a set but not published"
            );
        }
    }
}

#[test]
fn descriptions_leave_shared_route_text_to_the_session() {
    for tool in tools() {
        let definition = tool.definition();
        let description = definition["description"].as_str().unwrap();
        for text in SHARED_TEXT {
            assert!(!description.contains(text), "{}: {text}", tool.name);
        }
        assert!(
            description.len() <= DESCRIPTION_BYTES,
            "{} has {} bytes",
            tool.name,
            description.len()
        );
    }
}

#[test]
fn routine_work_set_is_small_and_covers_the_worker_loop() {
    let work = ToolSet::Work.tools();
    assert!(work.len() <= 45, "{} Work tools", work.len());
    for name in [
        "task_context",
        "work_claim",
        "work_checkpoint",
        "work_source_capture",
        "work_submit",
        "message_send",
        "attachment_add",
        "operation_wait",
    ] {
        assert!(work.contains(&name), "{name}");
    }
    for name in [
        "backup_create",
        "policy_apply",
        "review_record",
        "batch_claim",
    ] {
        assert!(!work.contains(&name), "{name}");
    }
}

#[test]
fn ignored_compatibility_arguments_are_hidden_but_still_parsed() {
    let hidden: usize = tools().iter().map(check_hidden_arguments).sum();
    assert!(hidden >= 60, "only {hidden} hidden arguments");
    let mut args = json!({"project_id":"p","command_id":"c","expected_revision":1,"task_id":"t"});
    normalize_read("task_context", &mut args);
    assert_eq!(args, json!({"project_id":"p","task_id":"t"}));
}

/// Check that each ignored argument of `tool` is unpublished, yet admitted by the
/// argument validation, and return how many the tool accepts that way.
fn check_hidden_arguments(tool: &Tool) -> usize {
    let definition = tool.definition();
    let published = definition["inputSchema"]["properties"].as_object().unwrap();
    assert!(
        published
            .values()
            .all(|field| field.get("deprecated").is_none()),
        "{} publishes a deprecated argument",
        tool.name
    );
    let samples = [
        ("command_id", json!("a0000000-0000-4000-8000-000000000001")),
        ("expected_revision", json!(3)),
    ];
    let ignored = samples
        .into_iter()
        .filter(|(field, _)| ignored_field(tool.name, tool.read_only, field));
    let mut accepted = 0;
    for (field, value) in ignored {
        assert!(
            !published.contains_key(field),
            "{} publishes {field}",
            tool.name
        );
        let admitted = tool.schema["properties"].get(field).is_some();
        let args = json!({field: value});
        assert!(
            !admitted || validate_arguments(&tool.schema, &args).is_ok(),
            "{} {field}",
            tool.name
        );
        accepted += usize::from(admitted);
    }
    accepted
}
