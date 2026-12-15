//! Claude Code skips every MCP tool whose `inputSchema` has a combinator at
//! its top level. The published catalog moves each such rule into the tool's
//! description; the handlers keep enforcing it (docs/server/api.md, "Top-level
//! schema rules in the published catalog").

pub use checklist_wire::catalog_contract::{
    ToolSet, ignored_field, ignored_revision, normalize_read, publish_input_contract, tool_set,
};

use crate::{
    authority::{FILE_SCOPE_LIMIT, PATH_BYTE_LIMIT},
    identity::identifier_valid,
};
use serde_json::{Value, json};

pub fn publish_file_scopes(name: &str, schema: &mut Value) {
    if let Some(files) = schema["properties"].get_mut("file_scopes") {
        *files = file_scope_array();
    }
    if name == "batch_prepare" {
        schema["properties"]["tasks"]["items"] = json!({
            "type":"object","required":["task_id","expected_revision"],"properties":{
                "task_id":{"type":"string"},"expected_revision":{"type":"integer"},
                "file_scopes":file_scope_array(),"lane_scopes":{"type":"array","items":{"type":"object"}}
            }
        });
    }
}

fn file_scope_array() -> Value {
    json!({
        "type":"array","maxItems":FILE_SCOPE_LIMIT,
        "items":{"type":"object","additionalProperties":false,
            "required":["path","access"],"properties":{
                "path":{"type":"string","minLength":1,"maxLength":PATH_BYTE_LIMIT},
                "access":{"type":"string","enum":["read","write"]}
            }}
    })
}

/// The first of `fields` that `args` omits. A handler checks its required
/// arguments with this before it loads a record, so a call without one is
/// refused as input rather than by an earlier lookup.
pub fn missing_argument<'a>(args: &Value, fields: &[&'a str]) -> Option<&'a str> {
    fields
        .iter()
        .copied()
        .find(|field| args.get(field).is_none())
}

pub fn validate_arguments(schema: &Value, args: &Value) -> Result<(), Value> {
    let Some(fields) = args.as_object() else {
        return Err(json!({"field":"arguments","expected":"JSON object"}));
    };
    if let Some(key) = fields
        .keys()
        .find(|key| schema["properties"].get(key).is_none())
    {
        return Err(json!({"field":key,"expected":"declared parameter of this tool"}));
    }
    if fields
        .get("project_id")
        .is_some_and(|v| !v.as_str().is_some_and(identifier_valid))
    {
        return Err(json!({"field":"project_id","expected":"valid project identifier"}));
    }
    Ok(())
}

/// Keywords that Claude Code refuses at the top level of `inputSchema`.
pub const TOP_LEVEL_COMBINATORS: [&str; 7] =
    ["oneOf", "anyOf", "allOf", "not", "if", "then", "else"];

/// One rule sentence for each tool whose top-level combinator the catalog lifts.
pub const LIFTED_RULES: &[(&str, &str)] = &[
    ("epic_list", "Give at most one of epic_id, key or cursor."),
    (
        "media_follow_up_record",
        "Give exactly one of task_id or reason.",
    ),
    (
        "media_intake_preview",
        "Give exactly one of sources, text or tsv.",
    ),
    (
        "triage_transition",
        "Give exactly one of triage_id or group_id, and exactly one of action or target_status_id.",
    ),
];

/// Removes top-level combinators from a published tool definition's
/// `inputSchema` and appends the tool's rule sentence to its description.
pub fn lift_top_level_combinators(name: &str, definition: &mut Value) {
    let Some(schema) = definition
        .get_mut("inputSchema")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    // Every combinator is removed; `any` would stop at the first one.
    let mut lifted = false;
    for keyword in TOP_LEVEL_COMBINATORS {
        lifted |= schema.remove(keyword).is_some();
    }
    let rule = LIFTED_RULES
        .iter()
        .find_map(|(tool, rule)| (*tool == name).then_some(*rule));
    if let (true, Some(rule), Some(description)) =
        (lifted, rule, definition["description"].as_str())
    {
        definition["description"] = Value::String(format!("{description} {rule}"));
    }
}
