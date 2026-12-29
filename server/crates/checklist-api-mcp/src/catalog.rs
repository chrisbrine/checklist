use super::*;
use checklist_api_catalog::{catalog_result_shared, tool_actions};

impl McpService {
    /// The cached serialized `tools/list` result for `access`.
    pub(super) async fn catalog(&self, access: &str) -> Result<Arc<str>, AuthError> {
        let (project, permitted) = self
            .core
            .config()
            .identity
            .agent_catalog_permissions(access, tool_actions())
            .await?;
        Ok(catalog_result_shared(project, &permitted))
    }

    pub(super) async fn permitted_tool(
        &self,
        access: &str,
        tool: &Tool,
    ) -> Result<bool, AuthError> {
        if tool.name == "service_info" {
            return Ok(true);
        }
        let (_, permissions) = self
            .core
            .config()
            .identity
            .agent_catalog_permissions(access, std::slice::from_ref(&tool.actions))
            .await?;
        Ok(permissions[0])
    }
}
