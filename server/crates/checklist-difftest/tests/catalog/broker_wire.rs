//! CL-585 and CL-605 catalog differences from the recorded Swift catalog (a blank value is an absent field).
use super::exceptions::{WireException, reason};
use serde_json::{Value, json};
const CREATE: &str = "docs/mcp-contract.md#remaining-agent-project-commands-cl-135 (CL-585)";
const MODE: &str = "docs/mcp-contract.md:545 (worker attachment_add managed mode) and CL-607";
const SWIFT_ATTACHMENT: &str = r####""Attachment Add in the authenticated project scope. Potentially long work returns command_outcome=accepted with operation_id and state immediately; call operation_wait with that ID and project_id for the final reply (checklist call --wait on the command line), or read operation_get. Reuse the original command_id for replay.""####;
const RESOLVE: &str = "docs/mcp-contract.md (scope, authority and retry; CL-585)";
const BULK_TRIAGE: &str = "docs/mcp-contract.md#saved-list-filters-and-bulk-changes (CL-593)";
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
    WireException::new(None, "task_bulk_edit", "/description", r####""Preview or atomically apply one permitted change to up to 200 revision-checked tickets. Preview defaults true and reports every blocked row; apply (preview=false) changes nothing if any row conflicts. Retry an explicitly selected eligible subset with a new command ID. Status cancel/reopen require changes.reason (up to 4,000 bytes), recorded on every ticket. Status actions keep Triage membership; Done or cancel removes the ticket from its Triage. The returned command receipt supports guarded bulk Undo.""####, r####""Preview or atomically apply one permitted change to up to 200 revision-checked tickets. Preview defaults true and reports every blocked row; apply (preview=false) changes nothing if any row conflicts. Retry an explicitly selected eligible subset with a new command ID. Status cancel/reopen require changes.reason (up to 4,000 bytes), recorded on every ticket. Use changes.kind=triage with triage_id (ID or key) and action=add|remove. It uses the group_membership guards; add can move a ticket between Triages. Preview reports each row's current_membership; apply must pass it back as tasks[].expected_membership, and a row whose membership changed since the preview refuses as MEMBERSHIP_CONFLICT inside BULK_CONFLICT. Status actions keep Triage membership; Done or cancel removes the ticket from its Triage. The returned command receipt supports guarded bulk Undo.""####, BULK_TRIAGE),
    WireException::new(None, "task_bulk_undo", "/description", r####""Preview or atomically compensate a bulk edit from this connection's original_command_id and current ticket revisions. Undo preserves newer field changes and refuses advanced ownership/review or active claims. Status compensation records a reason naming the original command, plus optional reason (combined limit 4,000 bytes). It adds history, never restores claims or cleaned files. Receipts expire under normal command-journal retention.""####, r####""Preview or atomically compensate a bulk edit from this connection's original_command_id and current ticket revisions. Undo preserves newer field changes and refuses advanced ownership/review or active claims. Triage compensation restores each prior membership under group_membership guards and can reopen a plan auto-archived by the edit if its archived revision still matches. Undo restores membership in a previously archived plan when the receipt records that state. The plan stays archived. An archived prior plan without a matching receipt state gives an UNDO_TRIAGE_ARCHIVED row reason. Status compensation records a reason naming the original command, plus optional reason (combined limit 4,000 bytes). It adds history, never restores claims or cleaned files. Receipts expire under normal command-journal retention.""####, BULK_TRIAGE),
    WireException::new(None, "task_bulk_edit", "/inputSchema/properties/tasks/items/properties/expected_membership", "", r#"{"description":"Only for changes.kind=triage, and required there when preview=false: the row's current_membership from the preview.","maxLength":128,"minLength":1,"type":"string"}"#, BULK_TRIAGE),
    WireException::new(None, "task_bulk_edit", "/inputSchema/properties/changes/oneOf", include_str!("../../fixtures/catalog/bulk-choices-swift.json"), include_str!("../../fixtures/catalog/bulk-choices-rust.json"), BULK_TRIAGE),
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
