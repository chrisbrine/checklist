//! External integration and external-item MCP tool family (`CL-751`, `CL-755`, §7.3).

use super::{Tool, read_roles, worker_read};
use checklist_api_integrations::catalog::integration_mcp_tools;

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
        ),
        Tool::command(
            "external_item_unlink",
            &["task_id"],
            &["external_item_id", "provider_id", "external_key", "reason"],
        ),
    ]);
}
