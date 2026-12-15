//! CL-585 and CL-605 catalog differences from the recorded Swift catalog (a blank value is an absent field).
use super::exceptions::{WireException, reason};
use serde_json::json;
const CREATE: &str = "docs/mcp-contract.md#remaining-agent-project-commands-cl-135 (CL-585)";
const MODE: &str = "docs/mcp-contract.md:642 (worker attachment_add managed mode) and CL-607";
const RESOLVE: &str = "docs/mcp-contract.md (scope, authority and retry; CL-585)";
const BULK_TRIAGE: &str = "docs/mcp-contract.md#saved-list-filters-and-bulk-changes (CL-593)";
#[rustfmt::skip]
pub(super) const WIRE: &[WireException] = &[
    WireException::new(None, "project_create", "/inputSchema/properties/root_path", r#"{"maxLength":4000,"type":"string"}"#, "", CREATE),
    WireException::new(None, "project_create", "/inputSchema/properties/accent/maxLength", "4000", "", CREATE),
    WireException::new(None, "project_create", "/inputSchema/properties/accent/description", "", r#""Accent colour name or #RRGGBB, at most 100 bytes in UTF-8.""#, CREATE),
    WireException::new(None, "project_create", "/inputSchema/properties/icon/maxLength", "4000", "", CREATE),
    WireException::new(None, "project_create", "/inputSchema/properties/icon/description", "", r#""Icon symbol name, at most 100 bytes in UTF-8.""#, CREATE),
    WireException::new(None, "project_create", "/inputSchema/properties/key_prefix/maxLength", "4000", "12", CREATE),
    WireException::new(None, "project_create", "/inputSchema/properties/key_prefix/description", "", r#""Letters and digits starting with a letter, at most 12 ASCII characters after upper-casing; stored in upper case.""#, CREATE),
    WireException::new(None, "project_create", "/inputSchema/properties/name/maxLength", "4000", "", CREATE),
    WireException::new(None, "project_create", "/inputSchema/properties/name/description", "", r#""Project name, 1 to 200 bytes in UTF-8.""#, CREATE),
    WireException::new(None, "project_resolve", "/inputSchema/properties/workspace_path", r#"{"maxLength":4000,"type":"string"}"#, "", RESOLVE),
    WireException::new(None, "attachment_add", "/inputSchema/properties/mode/enum", "", r#"["managed"]"#, MODE),
    WireException::new(None, "task_bulk_edit", "/inputSchema/properties/tasks/items/properties/expected_membership", "", r#"{"description":"Only for changes.kind=triage, and required there when preview=false: the row's current_membership from the preview.","maxLength":128,"minLength":1,"type":"string"}"#, BULK_TRIAGE),
    WireException::new(None, "task_bulk_edit", "/inputSchema/properties/changes/oneOf", include_str!("../../fixtures/catalog/bulk-choices-swift.json"), include_str!("../../fixtures/catalog/bulk-choices-rust.json"), BULK_TRIAGE),
];

#[test]
fn catalog_exceptions_cover_the_workspace_free_attachment_add_page() {
    let labelled = "Work: Attach a file or report to the ticket named by task_id.";
    let registry = json!({"name":"attachment_add","annotations":{"readOnlyHint":false},
        "description":labelled,
        "inputSchema":{"properties":{"mode":{"maxLength":4000,"type":"string"}}}});
    let mut broker = registry.clone();
    checklist_client_transport::mcp::asset::describe_attachment(&mut broker, false);
    let text = broker["description"].as_str().unwrap();
    assert!(
        text.len() > labelled.len() && text.starts_with(labelled),
        "{text}"
    );
    let mut found = Vec::new();
    crate::catalog_differences(
        "attachment_add",
        "",
        Some(&registry),
        Some(&broker),
        &mut found,
    );
    assert_eq!(found.len(), 2, "{found:?}");
    for difference in &found {
        let expected = if difference.1 == "/description" {
            super::exceptions::discovery::SETS
        } else {
            MODE
        };
        assert_eq!(
            reason("enrolled", difference, Some(&broker)),
            Some(expected)
        );
        assert_eq!(reason("setup", difference, Some(&broker)), None);
    }
}
