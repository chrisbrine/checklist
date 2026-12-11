use super::{BrokerBinding, Digest, InvalidIdentity};
use serde::{Deserialize, Serialize};

pub const PROJECT_SETUP: &str = "agent_project_setup";
pub const PROJECT_SETUP_METHOD: &str = "POST /v1/auth/agents/enroll";

/// The machine supervisor supplies the actual native directory, separately
/// from the untrusted arguments of the model's first command.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceSetup {
    pub binding: BrokerBinding,
    pub workspace_path: String,
}

impl WorkspaceSetup {
    pub fn validate(&self) -> Result<(), InvalidIdentity> {
        self.binding.validate()?;
        let binding = &self.binding;
        if !matches!(
            (binding.provider.as_str(), binding.binding_scope.as_str()),
            ("codex", "codex_cli") | ("claude", "claude_cli")
        ) || binding.subagent.is_some()
            || !binding.roles.contains("worker")
            || !uuid::Uuid::parse_str(&binding.conversation)
                .is_ok_and(|id| !id.is_nil() && id.to_string() == binding.conversation)
            || !setup_path_valid(&self.workspace_path)
        {
            return Err(InvalidIdentity);
        }
        Ok(())
    }

    pub fn digest(&self, arguments: Option<&serde_json::Value>) -> Result<Digest, InvalidIdentity> {
        Digest::canonical(&serde_json::json!({"setup":self,"arguments":arguments}))
    }
}

fn setup_path_valid(workspace_path: &str) -> bool {
    use std::path::{Component, Path, PathBuf};

    let path = Path::new(workspace_path);
    path.is_absolute()
        && path.parent().is_some()
        && !path
            .components()
            .any(|part| matches!(part, Component::ParentDir))
        && path.components().collect::<PathBuf>().to_str() == Some(workspace_path)
        && workspace_path.len() <= 4000
        && !workspace_path.chars().any(char::is_control)
}
