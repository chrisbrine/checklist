//! Project and ticket tool differences from the recorded Swift catalog (a blank value is an absent field).
use super::exceptions::WireException;
use serde_json::Value;
const CREATE: &str = "docs/mcp-contract.md#remaining-agent-project-commands-cl-135 (CL-585)";
const RESOLVE: &str = "docs/mcp-contract.md (scope, authority and retry; CL-585)";
const BULK_TRIAGE: &str = "docs/mcp-contract.md#saved-list-filters-and-bulk-changes (CL-593)";
const BULK_CHOICES: &str = r#"[
    {"additionalProperties":false,"allOf":[{"if":{"properties":{"action":{"enum":["cancel","reopen"]}}},"then":{"properties":{"reason":{"minLength":1,"pattern":"\\S"}},"required":["reason"]}}],"properties":{"action":{"enum":["queue","defer","block","cancel","reopen"]},"kind":{"const":"status"},"reason":{"maxLength":4000,"type":"string"}},"required":["kind","action"],"type":"object"},
    {"additionalProperties":false,"properties":{"add":{"items":{"maxLength":4000,"minLength":1,"type":"string"},"maxItems":200,"type":"array","uniqueItems":true},"kind":{"const":"tags"},"remove":{"items":{"maxLength":4000,"minLength":1,"type":"string"},"maxItems":200,"type":"array","uniqueItems":true}},"required":["kind"],"type":"object"},
    {"additionalProperties":false,"properties":{"assignment_reason":{"maxLength":2000,"type":"string"},"kind":{"const":"assignee"},"planned_assignee":{"oneOf":[{"enum":["human","unassigned"]},{"additionalProperties":false,"properties":{"kind":{"enum":["human","unassigned","agent"]},"provider":{"maxLength":4000,"minLength":1,"type":"string"},"session_id":{"maxLength":4000,"minLength":1,"type":"string"}},"required":["kind"],"type":"object"}]}},"required":["kind","planned_assignee"],"type":"object"},
    {"additionalProperties":false,"properties":{"epic_id":{"maxLength":4000,"minLength":1,"type":"string"},"kind":{"const":"epic"}},"required":["kind","epic_id"],"type":"object"},
    {"additionalProperties":false,"properties":{"action":{"enum":["add","remove"]},"kind":{"const":"triage"},"triage_id":{"maxLength":4000,"minLength":1,"type":"string"}},"required":["kind","triage_id","action"],"type":"object"},
    {"additionalProperties":false,"properties":{"action":{"enum":["archive","unarchive","trash","restore"]},"kind":{"const":"archive"}},"required":["kind","action"],"type":"object"}
]"#;
const BULK_TRIAGE_CHOICES: &str = r#"[
    {"additionalProperties":false,"allOf":[{"if":{"properties":{"action":{"enum":["cancel","reopen"]}}},"then":{"properties":{"reason":{"minLength":1,"pattern":"\\S"}},"required":["reason"]}}],"properties":{"action":{"enum":["queue","defer","block","cancel","reopen"]},"kind":{"const":"status"},"reason":{"maxLength":4000,"type":"string"}},"required":["kind","action"],"type":"object"},
    {"additionalProperties":false,"properties":{"add":{"items":{"maxLength":4000,"minLength":1,"type":"string"},"maxItems":200,"type":"array","uniqueItems":true},"kind":{"const":"tags"},"remove":{"items":{"maxLength":4000,"minLength":1,"type":"string"},"maxItems":200,"type":"array","uniqueItems":true}},"required":["kind"],"type":"object"},
    {"additionalProperties":false,"properties":{"assignment_reason":{"maxLength":2000,"type":"string"},"kind":{"const":"assignee"},"planned_assignee":{"oneOf":[{"enum":["human","unassigned"]},{"additionalProperties":false,"properties":{"kind":{"enum":["human","unassigned","agent"]},"provider":{"maxLength":4000,"minLength":1,"type":"string"},"session_id":{"maxLength":4000,"minLength":1,"type":"string"}},"required":["kind"],"type":"object"}]}},"required":["kind","planned_assignee"],"type":"object"},
    {"additionalProperties":false,"properties":{"epic_id":{"maxLength":4000,"minLength":1,"type":"string"},"kind":{"const":"epic"}},"required":["kind","epic_id"],"type":"object"},
    {"additionalProperties":false,"properties":{"action":{"enum":["add","remove"]},"kind":{"const":"triage"},"triage_id":{"description":"Project-scoped Triage ID or key.","maxLength":512,"minLength":1,"pattern":"\\S","type":"string"}},"required":["kind","triage_id","action"],"type":"object"},
    {"additionalProperties":false,"properties":{"action":{"enum":["archive","unarchive","trash","restore"]},"kind":{"const":"archive"}},"required":["kind","action"],"type":"object"}
]"#;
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
    WireException::new(None, "task_bulk_edit", "/description", r####""Preview or atomically apply one permitted change to up to 200 revision-checked tickets. Preview defaults true and reports every blocked row; apply (preview=false) changes nothing if any row conflicts. Retry an explicitly selected eligible subset with a new command ID. Status cancel/reopen require changes.reason (up to 4,000 bytes), recorded on every ticket. Status actions keep Triage membership; Done or cancel removes the ticket from its Triage. The returned command receipt supports guarded bulk Undo.""####, r####""Preview or atomically apply one permitted change to up to 200 revision-checked tickets. Preview defaults true and reports every blocked row; apply (preview=false) changes nothing if any row conflicts. Retry an explicitly selected eligible subset with a new command ID. Status cancel/reopen require changes.reason (up to 4,000 bytes), recorded on every ticket. Use changes.kind=triage with triage_id (ID or key) and action=add|remove. It uses the group_membership guards; add can move a ticket between Triages, and only ticket revisions are required. Status actions keep Triage membership; Done or cancel removes the ticket from its Triage. The returned command receipt supports guarded bulk Undo.""####, BULK_TRIAGE),
    WireException::new(None, "task_bulk_undo", "/description", r####""Preview or atomically compensate a bulk edit from this connection's original_command_id and current ticket revisions. Undo preserves newer field changes and refuses advanced ownership/review or active claims. Status compensation records a reason naming the original command, plus optional reason (combined limit 4,000 bytes). It adds history, never restores claims or cleaned files. Receipts expire under normal command-journal retention.""####, r####""Preview or atomically compensate a bulk edit from this connection's original_command_id and current ticket revisions. Undo preserves newer field changes and refuses advanced ownership/review or active claims. Triage compensation restores each prior membership under group_membership guards and can reopen a plan auto-archived by the edit if its archived revision still matches. Status compensation records a reason naming the original command, plus optional reason (combined limit 4,000 bytes). It adds history, never restores claims or cleaned files. Receipts expire under normal command-journal retention.""####, BULK_TRIAGE),
    WireException::new(None, "task_bulk_edit", "/inputSchema/properties/changes/oneOf", BULK_CHOICES, BULK_TRIAGE_CHOICES, BULK_TRIAGE),
];

#[test]
fn catalog_exceptions_cover_only_the_documented_bulk_triage_schema_change() {
    let swift: Value = serde_json::from_str(BULK_CHOICES).unwrap();
    let rust: Value = serde_json::from_str(BULK_TRIAGE_CHOICES).unwrap();
    let reason = |scope: &str, updated: &Value| {
        super::exceptions::reason(
            scope,
            &(
                "task_bulk_edit",
                "/inputSchema/properties/changes/oneOf".into(),
                Some(&swift),
                Some(updated),
            ),
            None,
        )
    };
    assert_eq!(reason("enrolled", &rust), Some(BULK_TRIAGE));
    assert_eq!(reason("setup", &rust), None);

    let mut unrelated_change = rust.clone();
    unrelated_change[0]["properties"]["reason"]["maxLength"] = serde_json::json!(100);
    assert_eq!(reason("enrolled", &unrelated_change), None);
}
