//! Live and fixture MCP catalog snapshots plus structured drift findings for CL-662.

use checklist_client_transport::mcp::{instructions, source_tool};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FindingKind {
    MissingLink,
    UnsupportedMethod,
    StaleArgument,
    HiddenCapability,
    MismatchedRetryRule,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Finding {
    pub(crate) kind: FindingKind,
    pub(crate) file: String,
    pub(crate) command: String,
    pub(crate) detail: String,
}

impl Finding {
    pub(crate) fn new(
        kind: FindingKind,
        file: impl Into<String>,
        command: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            file: file.into(),
            command: command.into(),
            detail: detail.into(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ToolSpec {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) read_only: bool,
    pub(crate) properties: BTreeSet<String>,
    pub(crate) required: BTreeSet<String>,
    pub(crate) input_schema: Option<Value>,
}

#[derive(Clone, Debug)]
pub(crate) struct CatalogSnapshot {
    pub(crate) instructions: String,
    pub(crate) tools: BTreeMap<String, ToolSpec>,
    pub(crate) role_tools: BTreeMap<String, BTreeSet<String>>,
}

impl CatalogSnapshot {
    pub(crate) fn from_live_lists(
        init_instructions: String,
        combined: &[Value],
        per_role: Vec<(&str, Vec<Value>)>,
    ) -> Self {
        let mut tools = BTreeMap::new();
        for spec in combined.iter().filter_map(parse_tool_spec) {
            tools.insert(spec.name.clone(), spec);
        }
        insert_broker_tools(&mut tools);
        let role_tools = per_role
            .into_iter()
            .map(|(role, list)| (role.to_owned(), role_tool_names(role, &list)))
            .collect();
        Self {
            instructions: init_instructions,
            tools,
            role_tools,
        }
    }

    pub(crate) fn offline_fixture() -> Self {
        super::catalog_offline::build_offline_fixture()
    }

    pub(crate) fn role_allows(&self, role: &str, tool: &str) -> bool {
        self.role_tools
            .get(role)
            .is_some_and(|set| set.contains(tool))
    }
}

fn role_tool_names(role: &str, list: &[Value]) -> BTreeSet<String> {
    let mut names: BTreeSet<String> = list
        .iter()
        .filter_map(|v| v["name"].as_str().map(str::to_owned))
        .collect();
    if matches!(role, "worker" | "coordinator") {
        names.insert("work_source_capture".into());
        names.insert("project_workspace_bind".into());
    }
    names
}

fn parse_tool_spec(def: &Value) -> Option<ToolSpec> {
    let name = def["name"].as_str()?.to_owned();
    let description = def["description"].as_str().unwrap_or_default().to_owned();
    let read_only = def["annotations"]["readOnlyHint"]
        .as_bool()
        .unwrap_or(false);
    let properties = def["inputSchema"]["properties"]
        .as_object()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    let required = def["inputSchema"]["required"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let input_schema = def.get("inputSchema").cloned();
    Some(ToolSpec {
        name,
        description,
        read_only,
        properties,
        required,
        input_schema,
    })
}

pub(crate) fn insert_broker_tools(tools: &mut BTreeMap<String, ToolSpec>) {
    if let Some(spec) = parse_tool_spec(&source_tool()) {
        tools.insert(spec.name.clone(), spec);
    }
    let bind = json!({
        "name": "project_workspace_bind",
        "description": instructions::labelled(
            "project_workspace_bind",
            "Bind this conversation's top-level /workspaces folder to a project you can access (project_id)."
        ),
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "required": ["project_id"],
            "properties": {"project_id": {"type": "string", "format": "uuid"}}
        },
        "annotations": {"readOnlyHint": false}
    });
    if let Some(spec) = parse_tool_spec(&bind) {
        tools.insert(spec.name.clone(), spec);
    }
}

/// Locate the repository root both inside containers (`/workspaces/checklist`) and
/// when executing prebuilt binaries on `nalgrove` (`/srv/ai/workspaces/checklist`).
pub(crate) fn repo_root() -> PathBuf {
    if let Ok(cwd) = env::current_dir()
        && let Some(found) = cwd
            .ancestors()
            .find(|a| a.join("skills/checklist/SKILL.md").is_file())
    {
        return found.to_path_buf();
    }
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("workspace root from CARGO_MANIFEST_DIR")
        .to_path_buf()
}

pub(crate) fn trash_root(repo: &Path) -> PathBuf {
    if let Some(parent) = repo.parent() {
        let candidate = parent.join(".trash");
        if candidate.is_dir() {
            return candidate;
        }
    }
    PathBuf::from("/workspaces/.trash")
}

/// Move a disposable test folder into the workspace Trash; never delete permanently.
pub(crate) fn retire_to_trash(path: &Path, label: &str) {
    if !path.exists() {
        return;
    }
    let trash = trash_root(&repo_root());
    if fs::create_dir_all(&trash).is_err() {
        return;
    }
    let dest = trash.join(format!("cl662-{label}-{}", uuid::Uuid::new_v4().simple()));
    if fs::rename(path, &dest).is_err() {
        let _ = std::process::Command::new("mv")
            .arg(path)
            .arg(&dest)
            .status();
    }
}
