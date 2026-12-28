//! External integration and external-item MCP tool family (`CL-751`, `CL-755`, §7.3).

mod catalog;

use super::{Tool, read_roles, worker_read};
use catalog::integration_mcp_tools;
use serde_json::json;

const WR: &[&str] = &["worker", "reviewer"];

pub(super) fn extend(tools: &mut Vec<Tool>) {
    for desc in integration_mcp_tools() {
        let mut tool = Tool::new(desc.name, desc.read_only, desc.input_schema);
        if desc.read_only {
            tool = tool.with_actions(read_roles(worker_read(desc.name), ["worker", "reviewer"]));
        }
        tools.push(tool);
    }
    tools.extend([
        Tool::read(
            "external_item_get",
            &[
                "project_id",
                "external_item_id",
                "task_id",
                "provider_id",
                "host",
                "external_scope",
                "external_id",
                "external_key",
                "refresh",
                "correlation_id",
            ],
            &["project_id"],
        )
        .property("refresh", json!({"type": "boolean"}))
        .roles(WR),
        Tool::command(
            "external_item_link",
            &["task_id", "provider_id", "external_id"],
            &[
                "link_id",
                "host",
                "external_scope",
                "external_key",
                "short_ref",
                "url",
                "normalized_state",
                "state_label",
                "visibility",
                "counts",
                "fetch_from_edge",
                "correlation_id",
            ],
        )
        .property("fetch_from_edge", json!({"type": "boolean"}))
        .property("counts", json!({"type": "object"})),
        Tool::command(
            "external_item_unlink",
            &["task_id"],
            &["external_item_id", "provider_id", "external_key", "reason"],
        ),
    ]);
}

#[cfg(test)]
mod tests {
    use crate::{find_tool, named_read_schema};
    use serde_json::json;

    #[test]
    fn external_item_get_schema_registers_refresh_as_boolean() {
        let schema = named_read_schema("external_item_get").expect("external_item_get schema");
        assert_eq!(schema["properties"]["refresh"]["type"], json!("boolean"));
        let published = find_tool("external_item_get").unwrap().definition();
        assert_eq!(
            published["inputSchema"]["properties"]["refresh"]["type"],
            json!("boolean")
        );
    }

    #[test]
    fn published_wire_definitions_include_webhook_props_refresh_and_setup_authority() {
        let item_get = find_tool("external_item_get").unwrap().definition();
        assert_eq!(
            item_get["inputSchema"]["properties"]["refresh"]["type"],
            json!("boolean")
        );

        let create = find_tool("integration_link_create").unwrap().definition();
        assert_eq!(
            create["inputSchema"]["properties"]["enable_webhook"]["type"],
            json!("boolean")
        );

        let edit = find_tool("integration_link_edit").unwrap().definition();
        assert_eq!(
            edit["inputSchema"]["properties"]["enable_webhook"]["type"],
            json!("boolean")
        );
        assert_eq!(
            edit["inputSchema"]["properties"]["rotate_webhook_secret"]["type"],
            json!("boolean")
        );

        for name in [
            "integration_connect",
            "integration_connection_edit",
            "integration_disconnect",
            "integration_settings_save",
            "integration_check_start",
        ] {
            let def = find_tool(name).unwrap().definition();
            let desc = def["description"].as_str().unwrap();
            assert!(
                desc.contains("agent_rule_changes=allowed") && desc.contains("orchestrator"),
                "published description for {name} drifted: {desc}"
            );
        }
    }

    #[test]
    fn external_item_link_and_unlink_schemas_match_wire_types() {
        let link = find_tool("external_item_link").unwrap().definition();
        let props = &link["inputSchema"]["properties"];
        assert_eq!(props["fetch_from_edge"]["type"], json!("boolean"));
        assert_eq!(props["counts"]["type"], json!("object"));
        assert_eq!(props["provider_id"]["type"], json!("string"));
        assert_eq!(props["external_id"]["type"], json!("string"));

        let unlink = find_tool("external_item_unlink").unwrap().definition();
        let uprops = &unlink["inputSchema"]["properties"];
        for field in [
            "project_id",
            "task_id",
            "external_item_id",
            "provider_id",
            "external_key",
            "reason",
        ] {
            assert_eq!(uprops[field]["type"], json!("string"), "{field}");
        }
    }

    #[test]
    fn closed_integration_catalog_meets_cl638_invariants_and_excludes_links_resume() {
        use super::catalog::integration_mcp_tools;
        use std::collections::BTreeSet;

        const WORK: &[&str] = &[
            "integration_check_start",
            "integration_list",
            "integration_status",
        ];
        const ADMIN: &[&str] = &[
            "integration_connect",
            "integration_connection_edit",
            "integration_disconnect",
            "integration_link_create",
            "integration_link_edit",
            "integration_link_preview",
            "integration_link_remove",
            "integration_writeback_done",
            "integration_providers",
            "integration_scopes_list",
            "integration_settings_save",
        ];

        let tools = integration_mcp_tools();
        assert_eq!(tools.len(), 14);
        assert!(tools.windows(2).all(|w| w[0].name < w[1].name));
        assert!(find_tool("integration_links_resume").is_none());
        let names: BTreeSet<&str> = tools.iter().map(|t| t.name).collect();
        let expected: BTreeSet<&str> = WORK.iter().chain(ADMIN.iter()).copied().collect();
        assert_eq!(names, expected);
        for tool in &tools {
            assert_tool_cl638_invariants(tool);
        }
    }

    fn assert_tool_cl638_invariants(tool: &super::catalog::IntegrationMcpTool) {
        const RULE_GATED: &[&str] = &[
            "integration_link_create",
            "integration_link_edit",
            "integration_link_preview",
            "integration_link_remove",
            "integration_writeback_done",
        ];
        const COMBINATORS: [&str; 7] = ["oneOf", "anyOf", "allOf", "not", "if", "then", "else"];
        const SHARED: [&str; 6] = [
            "Potentially long work",
            "Reuse the original command_id for replay",
            "Reuse the original command ID for replay",
            "owner_only refuses with HUMAN_CHANNEL_REQUIRED",
            "Recorded as an agent action",
            "in the authenticated project scope",
        ];

        let def = tool.definition();
        let desc = def["description"].as_str().unwrap();
        assert!(desc.starts_with(&format!("{}: ", tool.set.label())));
        assert!(desc.len() <= 900);
        assert!(SHARED.iter().all(|s| !desc.contains(s)));
        let gated = RULE_GATED.contains(&tool.name);
        assert_eq!(tool.requires_rule_changes, gated);
        assert_eq!(
            desc.contains("Needs agent_rule_changes (else HUMAN_CHANNEL_REQUIRED)."),
            gated
        );
        let schema = &def["inputSchema"];
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["additionalProperties"], false);
        assert!(COMBINATORS.iter().all(|c| schema.get(c).is_none()));
        assert!(schema["properties"].get("command_id").is_none());
        assert_eq!(def["annotations"]["readOnlyHint"], tool.read_only);
        assert_eq!(def["annotations"]["openWorldHint"], false);
    }
}
