use super::{check_tool_arguments, is_read_only_call, receipt_wait};
use crate::output::{decorate_reply, tool_failure, tool_result};
use checklist_api_catalog::find_tool;
use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use std::time::Duration;

#[test]
fn metadata_attachment_read_is_read_only_and_never_stamped_applied() {
    let dec = |a: &Value, r| {
        let ro = is_read_only_call("attachment_read", a);
        decorate_reply("attachment_read", ro, a, r, false)["structuredContent"].take()
    };
    let meta = json!({"project_id": "p", "representation": "metadata"});
    for a in [json!({"project_id": "p"}), meta] {
        assert!(is_read_only_call("attachment_read", &a));
        assert!(
            dec(&a, tool_result(false, json!({})))
                .get("write_outcome")
                .is_none()
        );
        let nf = tool_failure(ReadError::Rule("NOT_FOUND", json!({"field": "id"})));
        assert_eq!(dec(&a, nf)["write_outcome"], "rejected_before_execution");
    }
    let orig = json!({"project_id": "p", "representation": "original"});
    let ok = tool_result(false, json!({"command_outcome": "succeeded"}));
    assert!(!is_read_only_call("attachment_read", &orig));
    assert_eq!(dec(&orig, ok)["write_outcome"], "applied");
}

#[test]
fn every_scoped_tool_rejects_present_invalid_projects() {
    let bad = json!([null, 7, true, {}, [], "", "a\n", "p".repeat(513)]);
    for tool in checklist_api_catalog::tools()
        .iter()
        .filter(|t| t.schema["properties"].get("project_id").is_some())
    {
        assert!(check_tool_arguments(tool, &json!({"project_id":"old-project-id"})).is_ok());
        assert!(check_tool_arguments(tool, &json!({})).is_ok());
        for project in bad.as_array().unwrap() {
            let err = check_tool_arguments(tool, &json!({"project_id":project})).unwrap_err();
            assert_eq!(err["field"], "project_id", "{}", tool.name);
        }
    }
}

#[test]
fn deletion_example_uses_the_mcp_wait_parameter() {
    let example: Value = serde_json::from_str(include_str!(
        "../../../../../examples/media-round-deletion.json"
    ))
    .unwrap();
    let mut args = example["operation_wait"]["params"].clone();
    let wait = find_tool("operation_wait").unwrap();
    assert!(check_tool_arguments(wait, &args).is_ok());
    args["timeout_seconds"] = json!(0.25);
    assert_eq!(
        receipt_wait("operation_wait", &args).unwrap(),
        Some(Duration::from_millis(250))
    );
}
