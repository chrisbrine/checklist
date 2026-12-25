//! The next read after a round refused a media command (CL-883).

use super::super::{CallHint, builders::action, targets::safe_id};
use serde_json::{Map, Value, json};

/// The round has another state or manifest than the caller expects.
fn refused(code: &str) -> bool {
    matches!(
        code,
        "MEDIA_MANIFEST_CHANGED" | "MEDIA_ROUND_CLOSED" | "MEDIA_ROUND_NO_SUCCESSOR"
    )
}

/// The refusal's own step. Without one, nothing is left to do for the round in its state.
pub(in crate::mcp::recovery) fn advice(code: &str, details: &Value) -> Option<String> {
    let state = details["state"].as_str();
    match details["next_step"].as_str().filter(|step| !step.is_empty()) {
        _ if !refused(code) => None,
        Some(step) => Some(format!(
            "The write did not apply. {step} Omit command_id for the new command."
        )),
        None => state.map(|state| {
            format!("The write did not apply, and nothing is left to do: the round is {state}. Do not send this command again.")
        }),
    }
}

/// Read that round. After `operation_wait` only the details name it.
pub(super) fn next_action(hint: &CallHint<'_>, code: &str, details: &Value) -> Option<Value> {
    let args = hint.args;
    let named = [
        &details["round_id"],
        &args["source_round_id"],
        &args["round_id"],
    ];
    let round = named.into_iter().find_map(safe_id);
    let round = round.filter(|_| refused(code))?;
    let mut query = Map::new();
    query.insert("project_id".into(), json!(safe_id(&args["project_id"])?));
    query.insert("round_id".into(), json!(round));
    let description = "Read the round's current state, revision and manifest.";
    Some(action("media_round_get", "read", query, description))
}
