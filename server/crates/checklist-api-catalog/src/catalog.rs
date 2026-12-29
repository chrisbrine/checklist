use crate::actions::agent_actions;
use crate::families::tools;
#[cfg(test)]
use crate::families::{self, Tool, find_tool};
#[cfg(test)]
use crate::schema;
#[cfg(test)]
use checklist_store_runtime::identity::AgentAction;
#[cfg(test)]
use serde_json::Value;
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

const MAX_CACHED_CATALOGS: usize = 64;

/// Capabilities required to observe the complete catalog for one role.
pub fn catalog_capabilities(role: &str) -> std::collections::BTreeSet<&'static str> {
    tools()
        .iter()
        .flat_map(|tool| &tool.actions)
        .filter(|action| action.role == role)
        .map(|action| action.capability)
        .collect()
}

pub fn known_agent_capability(name: &str) -> bool {
    name == checklist_domain::identity::CODEX_HANDOFF_REPORT_CAPABILITY
        || tools()
            .iter()
            .flat_map(|tool| &tool.actions)
            .chain(agent_actions(name).iter())
            .any(|action| action.capability == name)
}

fn permission_bitset(permitted: &[bool]) -> Vec<u64> {
    let registered = tools();
    let words = registered.len().div_ceil(64);
    let mut bits = vec![0u64; words];
    for (index, (tool, allowed)) in registered.iter().zip(permitted).enumerate() {
        if *allowed || tool.name == "service_info" {
            bits[index / 64] |= 1u64 << (index % 64);
        }
    }
    bits
}

fn assemble_tools_object(permitted: &[bool]) -> Arc<str> {
    let listed: Vec<&str> = tools()
        .iter()
        .zip(permitted)
        .filter(|(tool, allowed)| **allowed || tool.name == "service_info")
        .map(|(tool, _)| tool.published.as_str())
        .collect();
    let bytes: usize = listed.iter().map(|definition| definition.len() + 1).sum();
    let mut result = String::with_capacity(bytes + 16);
    result.push_str("{\"tools\":[");
    for (index, definition) in listed.into_iter().enumerate() {
        if index > 0 {
            result.push(',');
        }
        result.push_str(definition);
    }
    result.push_str("]}");
    Arc::from(result)
}

fn cached_base_catalog(bitset: &[u64], permitted: &[bool]) -> Arc<str> {
    static CACHE: OnceLock<RwLock<HashMap<Vec<u64>, Arc<str>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    if let Ok(guard) = cache.read()
        && let Some(hit) = guard.get(bitset)
    {
        return Arc::clone(hit);
    }
    let assembled = assemble_tools_object(permitted);
    if let Ok(mut guard) = cache.write() {
        if let Some(hit) = guard.get(bitset) {
            return Arc::clone(hit);
        }
        if guard.len() >= MAX_CACHED_CATALOGS {
            guard.clear();
        }
        guard.insert(bitset.to_vec(), Arc::clone(&assembled));
    }
    assembled
}

type ProjectCatalogCache = RwLock<HashMap<(Vec<u64>, String), Arc<str>>>;

/// The cached serialized `tools/list` result, keyed by the role permission bitset
/// (and optional workspace project). Avoids re-allocating and copying ~151 KiB on
/// every `tools/list` call.
pub fn catalog_result_shared(project: Option<String>, permitted: &[bool]) -> Arc<str> {
    let bitset = permission_bitset(permitted);
    let Some(project) = project else {
        return cached_base_catalog(&bitset, permitted);
    };
    static PROJECT_CACHE: OnceLock<ProjectCatalogCache> = OnceLock::new();
    let cache = PROJECT_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    let key = (bitset, project);
    if let Ok(guard) = cache.read()
        && let Some(hit) = guard.get(&key)
    {
        return Arc::clone(hit);
    }
    let base = cached_base_catalog(&key.0, permitted);
    let meta = json!({"checklist/workspace-project": &key.1}).to_string();
    let mut result = String::with_capacity(base.len() + meta.len() + 12);
    result.push_str("{\"_meta\":");
    result.push_str(&meta);
    result.push(',');
    result.push_str(&base[1..]);
    let shared: Arc<str> = Arc::from(result);
    if let Ok(mut guard) = cache.write() {
        if let Some(hit) = guard.get(&key) {
            return Arc::clone(hit);
        }
        if guard.len() >= MAX_CACHED_CATALOGS {
            guard.clear();
        }
        guard.insert(key, Arc::clone(&shared));
    }
    shared
}

#[cfg(test)]
pub(crate) fn catalog_result(project: Option<String>, permitted: &[bool]) -> String {
    catalog_result_shared(project, permitted).to_string()
}

#[cfg(test)]
#[test]
fn reviewer_communication_grants_match_dispatch() {
    let grants = |actions: &[AgentAction]| {
        actions
            .iter()
            .map(|action| {
                (
                    action.method,
                    action.capability,
                    action.role,
                    action.permission.as_str(),
                )
            })
            .collect::<Vec<_>>()
    };
    for name in [
        "message_mentions_prepare",
        "human_request_create",
        "human_request_revise",
        "human_request_cancel",
    ] {
        let tool = tools().iter().find(|tool| tool.name == name).unwrap();
        let expected = [
            (name, name, "worker", "write"),
            (name, name, "reviewer", "write"),
        ];
        assert_eq!(grants(&tool.actions), expected);
        assert_eq!(grants(&agent_actions(name)), expected);
    }
}

#[cfg(test)]
#[test]
fn source_submission_catalog_advertises_the_native_capture_digest() {
    let registered = tools();
    let submit = registered
        .iter()
        .find(|tool| tool.name == "work_submit")
        .unwrap();
    let definition = submit.definition();
    let source = &definition["inputSchema"]["properties"]["evidence_manifest"]["properties"]["source_capture"];
    assert_eq!(source["properties"]["sha256"]["type"], "string");
    assert_eq!(source["properties"]["sha256"]["pattern"], "^[a-f0-9]{64}$");
    assert_eq!(source["required"], json!(["capture_id"]));
}

#[cfg(test)]
#[test]
fn catalog_family_snapshot() {
    let registered = tools();
    assert!(
        registered
            .windows(2)
            .all(|pair| pair[0].name < pair[1].name)
    );
    let snapshot: Vec<_> = registered
        .iter()
        .map(|tool| {
            let mut definition = tool.definition();
            assert_eq!(definition["annotations"]["readOnlyHint"], tool.read_only);
            let fields = definition["inputSchema"]["properties"].as_object().unwrap();
            assert!(
                fields
                    .keys()
                    .all(|field| tool.schema["properties"].get(field).is_some())
            );
            definition["roles"] = json!(
                tool.actions
                    .iter()
                    .map(|action| action.role)
                    .collect::<Vec<_>>()
            );
            definition
        })
        .collect();
    println!("CATALOG_FAMILY_SNAPSHOT {}", json!(snapshot));
}

#[cfg(test)]
#[test]
fn every_pickup_role_can_list_and_acknowledge_deliveries() {
    for role in ["worker", "reviewer", "orchestrator"] {
        let capabilities = catalog_capabilities(role);
        assert!(capabilities.contains("session_inbox"), "{role} inbox");
        assert!(
            capabilities.contains("message_ack"),
            "{role} acknowledgment"
        );
    }
    assert!(!catalog_capabilities("assistant").contains("session_inbox"));
}

#[cfg(test)]
mod cached_catalog_tests;
#[cfg(test)]
mod discovery_tests;
#[cfg(test)]
mod rule_gate_tests;
#[cfg(test)]
mod visibility_tests;
