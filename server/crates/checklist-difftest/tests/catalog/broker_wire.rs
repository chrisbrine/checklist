//! CL-585 and CL-605 catalog differences from the recorded Swift catalog (a blank value is an absent field).
use super::exceptions::{WireException, reason};
use serde_json::{Value, json};
const CREATE: &str = "docs/mcp-contract.md#remaining-agent-project-commands-cl-135 (CL-585)";
const MODE: &str = "docs/mcp-contract.md:545 (worker attachment_add managed mode) and CL-607";
const SWIFT_ATTACHMENT: &str = r####""Attachment Add in the authenticated project scope. Potentially long work returns command_outcome=accepted with operation_id and state immediately; call operation_wait with that ID and project_id for the final reply (checklist call --wait on the command line), or read operation_get. Reuse the original command_id for replay.""####;
const RESOLVE: &str = "docs/mcp-contract.md (scope, authority and retry; CL-585)";
#[rustfmt::skip]
pub(super) const WIRE: &[WireException] = &[
    WireException::new(None, "project_create", "/description", r####""Create a project for this verified native conversation's actual unregistered workspace only. Omit root_path or use that same canonical folder. Commits worker enrollment/grant with the project; retry identical input with the same command_id to recover its receipt. Assistants cannot create projects.""####, r####""Create a project with agent provenance and no owner proof. Omit project_id: the command is admitted and journaled under your own project, so command_status for it uses that project_id. Only the owner sets root_path. caller_access says whether you hold a live write grant in the new project; continue setup there with its ID. Retry an unknown outcome with the same command_id.""####, CREATE),
    WireException::new(None, "project_create", "/inputSchema/properties/root_path", r#"{"maxLength":4000,"type":"string"}"#, "", CREATE),
    WireException::new(None, "project_create", "/inputSchema/properties/accent/maxLength", "4000", "", CREATE),
    WireException::new(None, "project_create", "/inputSchema/properties/accent/description", "", r#""Accent colour name or #RRGGBB, at most 100 bytes in UTF-8.""#, CREATE),
    WireException::new(None, "project_create", "/inputSchema/properties/icon/maxLength", "4000", "", CREATE),
    WireException::new(None, "project_create", "/inputSchema/properties/icon/description", "", r#""Icon symbol name, at most 100 bytes in UTF-8.""#, CREATE),
    WireException::new(None, "project_create", "/inputSchema/properties/key_prefix/maxLength", "4000", "12", CREATE),
    WireException::new(None, "project_create", "/inputSchema/properties/key_prefix/description", "", r#""Letters and digits starting with a letter, at most 12 ASCII characters after upper-casing; stored in upper case.""#, CREATE),
    WireException::new(None, "project_create", "/inputSchema/properties/name/maxLength", "4000", "", CREATE),
    WireException::new(None, "project_create", "/inputSchema/properties/name/description", "", r#""Project name, 1 to 200 bytes in UTF-8.""#, CREATE),
    WireException::new(None, "project_resolve", "/description", r####""Project Resolve in the authenticated project scope.""####, r####""List the projects your binding can see and report registered (one), unregistered (none) or ambiguous (several). An all-projects container session sees every project. The binding supplies the workspace, so the call takes no workspace path.""####, RESOLVE),
    WireException::new(None, "project_resolve", "/inputSchema/properties/workspace_path", r#"{"maxLength":4000,"type":"string"}"#, "", RESOLVE),
    WireException::new(None, "attachment_add", "/description", SWIFT_ATTACHMENT, r####""Attachment Add in the authenticated project scope. Potentially long work returns command_outcome=accepted with operation_id and state immediately; call operation_wait with that ID and project_id for the final reply (checklist call --wait on the command line), or read operation_get. Reuse the original command_id for replay. Workers use managed mode only, up to 500 MiB per file; worker external_reference comes with CL-607.""####, MODE),
    WireException::new(None, "attachment_add", "/inputSchema/properties/mode/enum", "", r#"["managed"]"#, MODE),
];

#[test]
fn catalog_exceptions_cover_the_workspace_free_attachment_add_page() {
    let swift = json!({"name":"attachment_add","annotations":{"readOnlyHint":false},
        "description":serde_json::from_str::<Value>(SWIFT_ATTACHMENT).unwrap(),
        "inputSchema":{"properties":{"mode":{"maxLength":4000,"type":"string"}}}});
    let mut rust = swift.clone();
    checklist_client_transport::mcp::asset::describe_attachment(&mut rust, false);
    let mut found = Vec::new();
    crate::catalog_differences("attachment_add", "", Some(&swift), Some(&rust), &mut found);
    assert_eq!(found.len(), 2, "{found:?}");
    let ours = Some(&rust);
    for difference in &found {
        assert_eq!(reason("enrolled", difference, ours), Some(MODE));
        assert_eq!(reason("setup", difference, ours), None);
    }
}
