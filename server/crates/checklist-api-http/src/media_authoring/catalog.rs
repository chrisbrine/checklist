use checklist_store_media_authoring::{METHODS, Method};
use serde_json::Value;

/// Closed worker MCP schemas consumed by the 3I registry. The method table
/// is also the allowlist used by the authenticated HTTP fragment.
pub fn worker_tools() -> impl Iterator<Item = (Method, Value)> {
    METHODS
        .iter()
        .copied()
        .filter(|method| method.worker())
        .map(|method| {
            (
                method,
                checklist_api_catalog::media_schemas::authoring::schema(
                    method.name(),
                    method.read(),
                ),
            )
        })
}
