use crate::families;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
mod compatibility;

pub(crate) fn input_schema(fields: &[&str], required: &[&str]) -> Value {
    let mut properties = Map::new();
    for field in fields {
        let value = match *field {
            "command_id" | "operation_id" => json!({"type":"string","format":"uuid"}),
            "object_version" => json!({"type":"integer","minimum":1}),
            "offset" => json!({"type":"integer","minimum":0}),
            "sort_order" => json!({"type":"integer"}),
            "timeout_seconds" => json!({"type":"number","minimum":0}),
            "limit"
            | "expected_revision"
            | "expected_policy_revision"
            | "expected_task_revision"
            | "revision"
            | "settings_revision"
            | "acceptance_revision" => json!({"type":"integer","minimum":0}),
            "include_archived"
            | "include_suggestions"
            | "cleanup"
            | "archived"
            | "blocking"
            | "include_unrecorded"
            | "required"
            | "preview" => json!({"type":"boolean"}),
            "fields" | "tag_ids" | "direction_ids" => {
                json!({"type":"array","items":{"type":"string"}})
            }
            "members" | "file_scopes" | "lane_scopes" | "findings" | "questions"
            | "file_requests" | "relations" | "aliases" | "tasks" | "changes" => {
                json!({"type":"array","items":{"type":"object"}})
            }
            "content"
            | "context_versions"
            | "expected_member_revisions"
            | "expected_task_revisions"
            | "view"
            | "archive_storage"
            | "evidence_manifest"
            | "evidence"
            | "policy" => json!({"type":"object"}),
            _ => json!({"type":"string"}),
        };
        properties.insert((*field).into(), value);
    }
    json!({
        "type":"object","properties":properties,"required":required,"additionalProperties":false
    })
}

// The paired catalog audit records complete compatibility definitions. They are data,
// kept verbatim in `schema/wire_definitions.json`. Keep each JSON row intact so changes
// to the published descriptions and schemas are visible together. Authorization and
// dispatch continue to come from the typed families.
const WIRE_DEFINITIONS: &str = include_str!("schema/wire_definitions.json");

/// The wire and compatibility definitions by tool name; a later definition of a name
/// replaces an earlier one.
pub(crate) fn parse_wire_definitions() -> BTreeMap<String, Value> {
    let mut definitions: Vec<Value> =
        serde_json::from_str(WIRE_DEFINITIONS).expect("valid catalog compatibility definitions");
    definitions.extend(compatibility::definitions());
    definitions
        .into_iter()
        .map(|definition| {
            let name = definition["name"]
                .as_str()
                .expect("a catalog tool name")
                .to_owned();
            (name, definition)
        })
        .collect()
}

/// The definition of a tool that is no longer published, such as `agent_resolve`.
pub(crate) fn wire_definition(name: &str) -> Option<&'static Value> {
    families::retired_wire_definition(name)
}
