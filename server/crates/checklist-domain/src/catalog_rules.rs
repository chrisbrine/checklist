//! Claude Code skips every MCP tool whose `inputSchema` has a combinator at
//! its top level. The published catalog moves each such rule into the tool's
//! description; the handlers keep enforcing it (docs/server/api.md, "Top-level
//! schema rules in the published catalog").

use serde_json::Value;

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
        "media_round_publish",
        "Give exactly one of items or selection.",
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
