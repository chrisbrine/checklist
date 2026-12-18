use super::{AgentAction, Tool, json, read_roles, worker_read};

pub(super) fn extend(tools: &mut Vec<Tool>) {
    let start = tools.len();
    project_reads(tools);
    for tool in &mut tools[start..] {
        tool.actions = read_roles(tool.actions[0], ["worker", "reviewer"]).to_vec();
    }
    project_writes(tools);
    project_settings(tools);
    tasks(tools);
    links_and_bulk_edits(tools);
    triages(tools);
    triage_coordination(tools);
}

fn project_settings(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::workflow(
            "project_icon_import",
            &["expected_revision", "path", "staged_upload"],
        ),
        Tool::workflow(
            "project_settings_save",
            &[
                "expected_revision",
                "name",
                "key_prefix",
                "icon",
                "accent",
                "brief",
                "pinned_decisions",
                "default_view",
                "alert_override",
                "capture_defaults",
                "policy",
                "mode",
                "reason",
                "policy_proposal_id",
                "policy_digest",
                "work_health_settings",
                "ticket_cleanup",
            ],
        ),
    ]);
}

fn project_reads(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::read("project_list", &["include_archived"], &[]),
        Tool::read("project_resolve", &[], &[]),
        Tool::read(
            "project_settings_get",
            &["project_id", "revision"],
            &["project_id"],
        )
        .with_actions([AgentAction {
            capability: "settings_read",
            ..worker_read("project_settings_get")
        }]),
        Tool::read("taxonomy_get", &["project_id", "revision"], &["project_id"]),
        Tool::read(
            "task_list",
            &["project_id", "cursor", "limit", "archived"],
            &["project_id"],
        ),
        Tool::read(
            "task_get",
            &["project_id", "task_id", "key"],
            &["project_id"],
        ),
        Tool::read(
            "task_context",
            &["project_id", "task_id", "inspection_manifest_id"],
            &["project_id", "task_id"],
        ),
        Tool::read(
            "epic_list",
            &["project_id", "epic_id", "key", "cursor", "limit"],
            &["project_id"],
        ),
        Tool::read(
            "triage_list",
            &[
                "project_id",
                "triage_id",
                "key",
                "fields",
                "include_archived",
            ],
            &["project_id"],
        ),
        Tool::read(
            "relation_list",
            &["project_id", "revision"],
            &["project_id"],
        ),
    ]);
}

fn project_writes(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::write("project_create", &[], &["command_id", "name"]),
        Tool::command("project_icon_clear", &["expected_revision"], &[]),
        Tool::command(
            "project_edit",
            &["expected_revision"],
            &["name", "description", "rules", "policy"],
        ),
        Tool::command(
            "project_archive",
            &["expected_revision"],
            &["action", "reason"],
        ),
        Tool::command("epic_create", &["name"], &["description", "purpose"]),
        Tool::command(
            "epic_edit",
            &["epic_id", "expected_revision"],
            &["name", "purpose", "archived"],
        ),
        Tool::command(
            "epic_delete",
            &["epic_id", "expected_revision"],
            &["reason"],
        ),
        Tool::command(
            "status_create",
            &["name"],
            &["category", "color", "sort_order"],
        ),
        Tool::command(
            "status_edit",
            &["status_id", "expected_revision"],
            &["name", "color", "sort_order"],
        ),
        Tool::command(
            "status_retire",
            &["status_id", "expected_revision"],
            &["remap_target_status_id", "expected_task_revisions"],
        ),
        Tool::command("tag_create", &["name"], &["color", "sort_order"]),
        Tool::command(
            "tag_edit",
            &["tag_id", "expected_revision"],
            &["name", "color", "sort_order"],
        ),
        Tool::command("tag_retire", &["tag_id", "expected_revision"], &[]),
    ]);
}

fn tasks(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::workflow(
            "task_create",
            &[
                "title",
                "brief",
                "status_id",
                "epic_id",
                "kind",
                "readiness",
                "tag_ids",
            ],
        )
        .roles(&["worker", "reviewer"]),
        Tool::command(
            "task_edit",
            &["task_id", "expected_revision"],
            &[
                "title",
                "brief",
                "status_id",
                "epic_id",
                "kind",
                "readiness",
                "priority",
                "tag_ids",
            ],
        ),
        Tool::command(
            "task_transition",
            &["task_id", "expected_revision", "status_id"],
            &["reason"],
        ),
        Tool::command(
            "task_archive",
            &["task_id", "expected_revision"],
            &["action", "cleanup", "cleanup_preview_id", "reason"],
        ),
    ]);
}

fn links_and_bulk_edits(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::command(
            "task_link",
            &["expected_revision"],
            &[
                "task_id",
                "key",
                "action",
                "relation",
                "target_task_id",
                "relation_id",
                "reason",
            ],
        ),
        Tool::command(
            "relation_import",
            &["expected_revision"],
            &["relations", "aliases"],
        ),
        Tool::command("task_bulk_edit", &["tasks", "changes"], &["preview"])
            .property("changes", json!({"type":"object"})),
        Tool::command(
            "task_bulk_undo",
            &["tasks", "original_command_id"],
            &["preview"],
        ),
    ]);
}

fn triages(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::workflow("triage_create", &["name", "purpose"]),
        Tool::workflow(
            "triage_edit",
            &["triage_id", "name", "purpose", "expected_revision"],
        ),
        Tool::workflow(
            "triage_transition",
            &[
                "triage_id",
                "status_id",
                "expected_revision",
                "expected_member_revisions",
            ],
        ),
    ]);
}

fn triage_coordination(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::workflow(
            "triage_orchestrate",
            &[
                "triage_id",
                "action",
                "name",
                "progress",
                "reason",
                "expected_revision",
            ],
        )
        .roles(&["orchestrator"]),
        Tool::workflow(
            "group_membership",
            &[
                "group_id",
                "task_id",
                "action",
                "expected_revision",
                "expected_task_revision",
            ],
        ),
    ]);
}

#[cfg(test)]
mod capability_tests {
    macro_rules! reader_case {
        ($case:ident, $capability:literal) => {
            #[test]
            fn $case() {
                for role in ["worker", "reviewer"] {
                    assert!(
                        crate::registry::catalog_capabilities(role).contains($capability),
                        "{role}/{}",
                        $capability,
                    );
                }
                assert!(
                    !crate::registry::catalog_capabilities("orchestrator").contains($capability)
                );
            }
        };
    }

    #[test]
    fn project_list_reader_grants() {
        // Orchestration also uses this capability for receipt lookup. Tool visibility
        // is checked directly in the assembled role matrix.
        for role in ["worker", "reviewer"] {
            assert!(crate::registry::catalog_capabilities(role).contains("project_list"));
        }
    }

    reader_case!(project_resolve_reader_grants, "project_resolve");
    reader_case!(project_settings_reader_grants, "settings_read");
    reader_case!(taxonomy_reader_grants, "taxonomy_get");
    reader_case!(task_list_reader_grants, "task_list");
    reader_case!(task_get_reader_grants, "task_get");
    reader_case!(task_context_reader_grants, "task_context");
    reader_case!(epic_list_reader_grants, "epic_list");
    reader_case!(triage_list_reader_grants, "triage_list");
    reader_case!(relation_list_reader_grants, "relation_list");
    reader_case!(policy_reader_grants, "policy_get");
    #[test]
    fn reviewer_capture_is_separate_from_project_administration() {
        let capabilities = crate::registry::catalog_capabilities("reviewer");
        assert!(capabilities.contains("task_create"));
        assert!(!capabilities.contains("project_edit"));
    }

    #[test]
    fn task_context_mcp_advertises_worker_selectors_without_owner_inspection() {
        let tool = super::super::find_tool("task_context").expect("task_context");
        let definition = tool.definition();
        let fields = &definition["inputSchema"]["properties"];
        assert_eq!(fields["detail_level"]["enum"], serde_json::json!(["summary","full"]));
        assert!(fields["context_revision_id"].is_object());
        assert!(fields["history_cursor"].is_object());
        assert!(fields.get("inspection_manifest_id").is_none());
    }

    #[test]
    fn council_fields_are_discoverable_without_new_tools() {
        let fields = |name| super::super::find_tool(name).unwrap().definition()["inputSchema"]["properties"].clone();
        let profiles = serde_json::json!(["full", "mini", "small"]);
        let acceptance = &fields("task_create")["acceptance"]["items"]["oneOf"][1]["properties"];
        assert_eq!(acceptance["required_council"]["enum"], profiles);
        let checkpoint = fields("work_checkpoint");
        assert_eq!(checkpoint["council"]["properties"]["profile"]["enum"], profiles);
        assert_eq!(checkpoint["supersedes_council"]["type"], "string");
        let submit = fields("work_submit");
        let council = &submit["evidence_manifest"]["properties"]["council"];
        assert_eq!(council["required"], serde_json::json!(["round_id", "results"]));
    }

    #[test]
    fn ticket_catalog_publishes_create_key_and_guarded_epic_moves() {
        let create_tool = super::super::find_tool("task_create").unwrap();
        let create = create_tool.definition();
        let schema = &create["inputSchema"];
        assert_eq!(schema["properties"]["key"]["type"], "string");
        assert!(
            !schema["required"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("key"))
        );
        checklist_domain::catalog_rules::validate_arguments(
            &create_tool.schema,
            &serde_json::json!({
                "command_id":"a0000000-0000-4000-8000-000000000001", "project_id":"p",
                "epic_id":"e", "title":"Ticket", "key":"P-123", "owner_request_ref":{}
            }),
        )
        .unwrap();
        let edit = super::super::find_tool("task_edit").unwrap().definition();
        let patch = edit["inputSchema"]["properties"]["patch"]["description"]
            .as_str()
            .unwrap();
        assert!(patch.contains("group_membership with action=move and kind=epic"));
        assert!(!patch.contains("epic_id"));
    }

    #[test]
    fn project_schema_catalog_matches_the_icon_decoder_and_inline_policy() {
        let definition = |name| super::super::find_tool(name).unwrap().definition();
        let icon = definition("project_icon_import");
        assert!(
            icon["description"]
                .as_str()
                .unwrap()
                .contains("2,048 pixels per edge")
        );
        for tool in ["policy_preview", "policy_propose", "policy_apply"] {
            let def = definition(tool);
            assert!(def["description"].as_str().unwrap().contains("inline"));
        }
        assert_eq!(
            definition("project_edit")["inputSchema"]["properties"]["policy"]["type"],
            "object"
        );
    }

    #[test]
    fn triage_orchestrate_publishes_action_enum_and_description() {
        let tool = super::super::find_tool("triage_orchestrate").expect("triage_orchestrate");
        let def = tool.definition();
        assert_ne!(def["description"].as_str(), Some("triage_orchestrate"));
        assert_eq!(
            def["inputSchema"]["properties"]["action"]["enum"],
            serde_json::json!(["start", "checkpoint", "finish", "takeover", "resume"])
        );
    }
}
