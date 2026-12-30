//! CL-638: unit tests of the catalog comparison rules for tool set labels and hidden
//! compatibility arguments. The `catalog` target uses the same rules on full catalogs.
#[path = "catalog/exceptions/discovery.rs"]
mod discovery;

use discovery::{HIDDEN, SETS, reason};
use serde_json::json;

#[test]
fn set_labels_explain_only_a_labelled_description_of_a_listed_tool() {
    let old = json!("Task Get in the authenticated project scope.");
    let description = |tool, text: &str| {
        let rust = json!(text);
        reason(true, tool, "/description", (Some(&old), Some(&rust)), None)
    };
    assert_eq!(
        description("task_get", "Work: Read one ticket."),
        Some(SETS)
    );
    assert_eq!(description("task_get", "Admin: Read one ticket."), None);
    assert_eq!(description("task_get", "Work:"), None);
    assert_eq!(description("task_get", "Read one ticket."), None);
    assert_eq!(description("agent_resolve", "Work: x"), None);
    let labelled = json!("Work: Read one ticket.");
    let setup = reason(
        false,
        "task_get",
        "/description",
        (Some(&old), Some(&labelled)),
        None,
    );
    assert_eq!(setup, None);
}

#[test]
fn hidden_arguments_explain_only_an_ignored_field_that_is_gone() {
    let read = json!({"annotations":{"readOnlyHint":true}});
    let write = json!({"annotations":{"readOnlyHint":false}});
    let property = json!({"type":"string"});
    let hidden = |tool, field: &str, definition| {
        let path = format!("/inputSchema/properties/{field}");
        reason(true, tool, &path, (Some(&property), None), Some(definition))
    };
    assert_eq!(hidden("task_get", "command_id", &read), Some(HIDDEN));
    assert_eq!(hidden("task_get", "expected_revision", &read), Some(HIDDEN));
    assert_eq!(
        hidden("message_send", "expected_revision", &write),
        Some(HIDDEN)
    );
    assert_eq!(hidden("command_status", "command_id", &read), None);
    assert_eq!(hidden("message_send", "command_id", &write), None);
    assert_eq!(hidden("task_edit", "expected_revision", &write), None);
    let field = "/inputSchema/properties/command_id";
    let kept = reason(
        true,
        "task_get",
        field,
        (Some(&property), Some(&property)),
        Some(&read),
    );
    assert_eq!(kept, None);
}

#[path = "pass40_cl729/mod.rs"]
mod suite_pass40_cl729;
