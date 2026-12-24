//! Compiled runtime catalog builder and registry/media cross-checks for CL-729.

use checklist_api::{media_authoring, media_decisions, media_intake};
use checklist_api_registry::registry::catalog_capabilities;
use checklist_client_transport::mcp::{instructions::labelled, source_tool};
use checklist_domain::{
    catalog_rules::{
        ToolSet, lift_top_level_combinators, publish_file_scopes, publish_input_contract, tool_set,
    },
    evidence_wire::describe_project_files,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug)]
pub(crate) struct CompiledTool {
    pub(crate) tool_set: ToolSet,
    pub(crate) read_only: bool,
    pub(crate) required: Vec<String>,
    pub(crate) description: String,
}

pub(crate) fn repo_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(root) = manifest_dir
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        && root.join("skills/checklist/SKILL.md").is_file()
    {
        return root.to_path_buf();
    }
    env::current_dir()
        .expect("current working directory")
        .ancestors()
        .find(|dir| dir.join("scripts/generate_tool_index.py").is_file())
        .map(Path::to_path_buf)
        .expect("locate checklist repository root")
}

fn load_wire_map(repo: &Path) -> BTreeMap<String, Value> {
    let base = repo.join("server/crates/checklist-api-registry/src/registry/mcp/schema");
    let wire_raw = fs::read_to_string(base.join("wire_definitions.json")).expect("wire json");
    let mut list: Vec<Value> = serde_json::from_str(&wire_raw).expect("parse wire");
    let compat_src = fs::read_to_string(base.join("compatibility.rs")).expect("compat rs");
    let start = compat_src.find("r###\"").expect("compat start") + 5;
    let end = compat_src[start..].find("\"###;").expect("compat end") + start;
    let compat: Vec<Value> = serde_json::from_str(&compat_src[start..end]).expect("parse compat");
    list.extend(compat);
    list.into_iter()
        .map(|d| (d["name"].as_str().expect("tool name").to_owned(), d))
        .collect()
}

fn broker_bind_definition(repo: &Path) -> Value {
    let path = repo.join("server/crates/checklist-cli-container-relay/src/workspace_bind.rs");
    let src = fs::read_to_string(path).expect("workspace_bind.rs");
    let desc_after = src
        .split_once("labelled(TOOL, \"")
        .expect("workspace_bind description")
        .1;
    let desc_text = desc_after.split_once("\")").expect("description end").0;
    let req_after = src
        .split_once("\"required\":[")
        .expect("workspace_bind required")
        .1;
    let req_raw = req_after.split_once(']').expect("required end").0;
    let required: Vec<String> = req_raw
        .split(',')
        .map(|s| s.trim().trim_matches('"').to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    let mut schema = serde_json::Map::new();
    schema.insert("required".into(), json!(required));
    let mut def = serde_json::Map::new();
    def.insert("name".into(), json!("project_workspace_bind"));
    def.insert(
        "description".into(),
        json!(labelled("project_workspace_bind", desc_text)),
    );
    def.insert("inputSchema".into(), Value::Object(schema));
    Value::Object(def)
}

fn work_handoff_raw_definition() -> Value {
    json!({
        "name": "work_handoff",
        "description": "Withdraw your offered handoff: action=withdraw with offer_id, its expected_revision and a reason. Offer and accept use work_handoff_offer and work_handoff_accept.",
        "inputSchema": {
            "type": "object", "additionalProperties": false,
            "required": ["project_id", "action", "offer_id", "expected_revision", "reason"],
            "properties": {
                "command_id": {"type": "string"}, "project_id": {"type": "string"},
                "action": {"type": "string"}, "offer_id": {"type": "string"},
                "expected_revision": {"type": "integer"}, "reason": {"type": "string"}
            }
        },
        "annotations": {"readOnlyHint": false}
    })
}

fn sorted_required(def: &Value, read_only: bool) -> Vec<String> {
    let mut fields: BTreeSet<String> = def["inputSchema"]["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    if !read_only {
        fields.remove("command_id");
    }
    let mut out: Vec<String> = fields.into_iter().collect();
    out.sort_by(|a, b| (a != "project_id", a).cmp(&(b != "project_id", b)));
    out
}

fn publish_server_definition(name: &str, mut def: Value) -> (bool, Value) {
    let read_only = def["annotations"]["readOnlyHint"]
        .as_bool()
        .unwrap_or(false);
    publish_input_contract(name, read_only, &mut def);
    if !read_only {
        publish_file_scopes(name, &mut def["inputSchema"]);
    }
    lift_top_level_combinators(name, &mut def);
    (read_only, def)
}

pub(crate) fn build_compiled_catalog(repo: &Path) -> BTreeMap<String, CompiledTool> {
    let mut wire = load_wire_map(repo);
    wire.insert("work_handoff".into(), work_handoff_raw_definition());
    let mut catalog = BTreeMap::new();
    for set in ToolSet::ALL {
        for &name in set.tools() {
            catalog.insert(
                name.to_owned(),
                compile_single_tool(repo, set, name, &mut wire),
            );
        }
    }
    catalog
}

fn compile_single_tool(
    repo: &Path,
    set: ToolSet,
    name: &str,
    wire: &mut BTreeMap<String, Value>,
) -> CompiledTool {
    let (read_only, published) = match name {
        "work_source_capture" => (false, source_tool()),
        "project_workspace_bind" => (false, broker_bind_definition(repo)),
        _ => {
            let raw = wire
                .remove(name)
                .unwrap_or_else(|| panic!("missing wire def for {name}"));
            publish_server_definition(name, raw)
        }
    };
    let description = published["description"]
        .as_str()
        .expect("description")
        .to_owned();
    assert!(
        description.starts_with(&format!("{}: ", set.label())),
        "{name}: {description}"
    );
    CompiledTool {
        tool_set: set,
        read_only,
        required: sorted_required(&published, read_only),
        description,
    }
}

pub(crate) fn verify_compiled_media_and_registry(
    repo: &Path,
    catalog: &BTreeMap<String, CompiledTool>,
) {
    assert!(catalog_capabilities("assistant").is_empty());
    let mut server_caps = BTreeSet::new();
    for role in ["worker", "reviewer", "orchestrator"] {
        server_caps.extend(catalog_capabilities(role));
    }
    for cap in server_caps {
        let tool = if cap == "settings_read" {
            "project_settings_get"
        } else {
            cap
        };
        assert!(
            catalog.contains_key(tool),
            "unclassified capability `{cap}`"
        );
        assert!(tool_set(tool).is_some(), "missing ToolSet for `{tool}`");
    }
    verify_media_and_import_adaptation(repo, catalog);
}

fn verify_media_and_import_adaptation(repo: &Path, catalog: &BTreeMap<String, CompiledTool>) {
    let media_iter = media_authoring::worker_tools()
        .map(|(m, s)| (m.name(), m.read(), s))
        .chain(
            media_intake::worker_tools()
                .map(|(m, s)| (m.name(), m.name() == "media_intake_get", s)),
        )
        .chain(media_decisions::worker_tools().map(|(m, s)| (m.name(), m.read(), s)));
    for (name, read_only, schema) in media_iter {
        let entry = catalog
            .get(name)
            .unwrap_or_else(|| panic!("unclassified compiled media tool `{name}`"));
        assert_eq!(entry.tool_set, ToolSet::Admin, "{name}");
        assert_eq!(entry.read_only, read_only, "{name}");
        let compiled_req = sorted_required(&json!({"inputSchema": schema}), read_only);
        assert_eq!(entry.required, compiled_req, "media selector drift: {name}");
    }
    for tool_name in ["import_preview", "import_commit"] {
        let mut wire = load_wire_map(repo).remove(tool_name).expect(tool_name);
        let (_, mut published) = publish_server_definition(tool_name, wire.take());
        describe_project_files(&mut published, true);
        let adapted = sorted_required(&published, false);
        assert!(
            !adapted.contains(&"staged_upload".to_owned()),
            "{tool_name}"
        );
    }
}
