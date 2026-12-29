//! Static MCP tool catalog, compatibility schemas, and agent action metadata.

mod actions;
mod catalog;
mod families;
mod schema;

pub use actions::{COMPATIBILITY_COMMANDS, PROJECT_COMMANDS, agent_actions};
pub use catalog::{catalog_capabilities, catalog_result_shared, known_agent_capability};
pub use checklist_api_integrations::registry::{edge_client_for_store, shared_provider_registry};
#[cfg(feature = "difftest-fixture")]
pub fn tools() -> &'static [Tool] {
    families::tools()
}
pub use families::{Tool, find_tool, tool_actions, worker_read};

use serde_json::Value;

pub fn named_read_schema(method: &str) -> Option<&'static Value> {
    families::find_tool(method)
        .filter(|tool| tool.read_only)
        .map(|tool| &tool.schema)
        .or_else(|| {
            (method == "agent_resolve")
                .then(|| schema::wire_definition(method))
                .flatten()
                .and_then(|definition| definition.get("inputSchema"))
        })
}
