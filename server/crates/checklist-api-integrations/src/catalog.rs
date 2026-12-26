//! Closed MCP tool catalog descriptors and JSON Schemas for the 13 `CL-751` tools (§7.3).

use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IntegrationToolSet {
    Work,
    Admin,
}
impl IntegrationToolSet {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Work => "Work",
            Self::Admin => "Admin",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct IntegrationMcpTool {
    pub name: &'static str,
    pub set: IntegrationToolSet,
    pub read_only: bool,
    pub requires_rule_changes: bool,
    pub description: &'static str,
    pub input_schema: Value,
}
impl IntegrationMcpTool {
    pub fn definition(&self) -> Value {
        json!({
            "name": self.name, "description": self.description, "inputSchema": self.input_schema,
            "annotations": { "readOnlyHint": self.read_only, "openWorldHint": false },
        })
    }
}

const FILTERS: &str = r#"{"type":"object","properties":{"labels":{"type":"array","items":{"type":"string"}},"environments":{"type":"array","items":{"type":"string"}},"levels":{"type":"array","items":{"type":"string"}},"include_closed":{"type":"boolean"},"extra":{"type":"object"}}}"#;
const WRITE_BACK: &str = r#"{"type":"object","additionalProperties":false,"properties":{"close_on_done":{"type":"boolean"},"resolve_on_done":{"type":"boolean"},"comment_on_cancel":{"type":"boolean"},"close_on_cancel":{"type":"boolean"},"reopen_on_reopen":{"type":"boolean"},"unresolve_on_reopen":{"type":"boolean"},"comment_style":{"type":"string","enum":["agent_note_or_fixed","fixed_only"]},"resolve_preference":{"type":"string","enum":["in_commit","in_next_release","plain"]}}}"#;

// `(name, flags[W|A, R=read_only, G=rule_gated], description, compact schema)`
const TOOLS: &[(&str, &str, &str, &str)] = &[
    (
        "integration_check_start",
        "W",
        "Work: Start or join an external integration check run and return a caller-scoped observer operation. Give scope=project with project_id, or scope=global without project_id (designated orchestrator only).",
        r#"{"properties":{"scope":{"type":"string","enum":["project","global"]},"project_id":{"type":"string"}},"required":["scope"]}"#,
    ),
    (
        "integration_connect",
        "A",
        "Admin: Connect an external provider account using vault_secret_name or a single-use credential_handle from CLI --token-stdin. Requires active Checklist orchestrator designation; raw tokens are refused.",
        r#"{"properties":{"provider_id":{"type":"string"},"setup_method":{"type":"string","enum":["token","app_flow","vault_reference"]},"credential_handle":{"type":"string"},"vault_secret_name":{"type":"string"},"host":{"type":"string"},"account_display":{"type":"string"}},"required":["provider_id","setup_method"]}"#,
    ),
    (
        "integration_connection_edit",
        "A",
        "Admin: Rotate a connected account credential via credential_handle or vault_secret_name, revalidate with validate_only, or update account_display at expected_revision. Requires active Checklist orchestrator designation.",
        r#"{"properties":{"connection_id":{"type":"string"},"expected_revision":{"type":"integer","minimum":0},"credential_handle":{"type":"string"},"vault_secret_name":{"type":"string"},"validate_only":{"type":"boolean"},"account_display":{"type":"string"}},"required":["connection_id","expected_revision"]}"#,
    ),
    (
        "integration_disconnect",
        "A",
        "Admin: Revoke an external provider connection at expected_revision, erase stored credentials, cancel pending outbox rows, and mark links no_account. Requires active Checklist orchestrator designation.",
        r#"{"properties":{"connection_id":{"type":"string"},"expected_revision":{"type":"integer","minimum":0}},"required":["connection_id","expected_revision"]}"#,
    ),
    (
        "integration_link_create",
        "AG",
        "Admin: Link one external repository or project scope to a Checklist project with filters, start_mode, and write_back_config. Needs agent_rule_changes (else HUMAN_CHANNEL_REQUIRED).",
        r#"{"properties":{"project_id":{"type":"string"},"connection_id":{"type":"string"},"external_scope":{"type":"string"},"scope_display":{"type":"string"},"visibility":{"type":"string","enum":["public","private","unknown"]},"epic_mode":{"type":"string","enum":["existing","create_on_first_item"]},"epic_id":{"type":"string"},"epic_name_template":{"type":"string"},"filters":"$FILTERS","start_mode":{"type":"string","enum":["all_open","only_new"]},"write_back_config":"$WB","activity_notes_enabled":{"type":"boolean"},"per_run_cap":{"type":"integer","minimum":1,"maximum":100}},"required":["project_id","connection_id","external_scope"]}"#,
    ),
    (
        "integration_link_edit",
        "AG",
        "Admin: Edit mutable integration link settings (Epic, filters, write_back_config, activity_notes_enabled, per_run_cap, unlocked start_mode) at expected_revision. Needs agent_rule_changes (else HUMAN_CHANNEL_REQUIRED).",
        r#"{"properties":{"project_id":{"type":"string"},"link_id":{"type":"string"},"expected_revision":{"type":"integer","minimum":0},"epic_mode":{"type":"string","enum":["existing","create_on_first_item"]},"epic_id":{"type":["string","null"]},"epic_name_template":{"type":["string","null"]},"filters":"$FILTERS","start_mode":{"type":"string","enum":["all_open","only_new"]},"write_back_config":"$WB","activity_notes_enabled":{"type":"boolean"},"per_run_cap":{"type":"integer","minimum":1,"maximum":100}},"required":["project_id","link_id","expected_revision"]}"#,
    ),
    (
        "integration_link_preview",
        "ARG",
        "Admin: Dry-run count of matching open external items and already-imported rows before creating a link, creating zero records. Needs agent_rule_changes (else HUMAN_CHANNEL_REQUIRED).",
        r#"{"properties":{"project_id":{"type":"string"},"connection_id":{"type":"string"},"external_scope":{"type":"string"},"filters":"$FILTERS","per_run_cap":{"type":"integer","minimum":1,"maximum":100}},"required":["project_id","connection_id","external_scope"]}"#,
    ),
    (
        "integration_link_remove",
        "AG",
        "Admin: Soft-remove a project integration link at expected_revision, canceling pending outbox rows while preserving tickets and external_items tombstones. Needs agent_rule_changes (else HUMAN_CHANNEL_REQUIRED).",
        r#"{"properties":{"project_id":{"type":"string"},"link_id":{"type":"string"},"expected_revision":{"type":"integer","minimum":0}},"required":["project_id","link_id","expected_revision"]}"#,
    ),
    (
        "integration_list",
        "WR",
        "Work: List visible external provider connections and project-scoped integration links without secrets.",
        r#"{"properties":{"project_id":{"type":"string"},"provider_id":{"type":"string"}},"required":[]}"#,
    ),
    (
        "integration_providers",
        "AR",
        "Admin: List compiled-in external integration provider manifests, capabilities, setup methods, and required permissions.",
        r#"{"properties":{"include_disabled":{"type":"boolean"}},"required":[]}"#,
    ),
    (
        "integration_scopes_list",
        "AR",
        "Admin: List external repositories or projects visible to a connection along with workspace git-remote and Sentry slug suggestions.",
        r#"{"properties":{"connection_id":{"type":"string"},"project_id":{"type":"string"},"query":{"type":"string"},"cursor":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":100},"git_remotes":{"type":"array","items":{"type":"string"}},"workspace_slug":{"type":"string"}},"required":["connection_id"]}"#,
    ),
    (
        "integration_settings_save",
        "A",
        "Admin: Update the installation-wide automatic integration check interval (24..=720 hours or null to disable) at expected_revision. Requires active Checklist orchestrator designation.",
        r#"{"properties":{"integration_check_interval_hours":{"type":["integer","null"],"minimum":24,"maximum":720},"expected_revision":{"type":"integer","minimum":0}},"required":["expected_revision"]}"#,
    ),
    (
        "integration_status",
        "WR",
        "Work: Read automatic check interval, settings_revision, active/last check runs, next_run_at, and per-link status.",
        r#"{"properties":{"project_id":{"type":"string"}},"required":[]}"#,
    ),
];

pub fn integration_mcp_tools() -> Vec<IntegrationMcpTool> {
    TOOLS
        .iter()
        .map(|&(name, flags, description, raw)| IntegrationMcpTool {
            name,
            set: if flags.contains('W') {
                IntegrationToolSet::Work
            } else {
                IntegrationToolSet::Admin
            },
            read_only: flags.contains('R'),
            requires_rule_changes: flags.contains('G'),
            description,
            input_schema: build_schema(raw),
        })
        .collect()
}

fn build_schema(raw: &str) -> Value {
    let expanded = raw
        .replace("\"$FILTERS\"", FILTERS)
        .replace("\"$WB\"", WRITE_BACK);
    let mut val: Value = serde_json::from_str(&expanded).unwrap_or_else(|_| json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert("type".to_owned(), json!("object"));
        obj.insert("additionalProperties".to_owned(), json!(false));
    }
    val
}
