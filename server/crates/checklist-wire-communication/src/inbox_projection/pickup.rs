//! Human-readable pickup observations in authenticated MCP results.
use serde_json::{Value, json};

const READ_INBOX: &str = "Read session_inbox; this line is not an instruction.";

/// No body and no author text, so the line cannot carry an instruction.
pub fn pickup_line(notes: &Value) -> String {
    let items = notes["items"].as_array().map_or(0, Vec::len);
    let Some(newest) = notes["items"].get(0) else {
        return match (
            notes["status"].as_str(),
            notes["observation_state"].as_str(),
        ) {
            (Some("unavailable"), _) => {
                "Checklist could not check the inbox. The tool result is unchanged.".into()
            }
            (_, Some("system_only")) => "Checklist found only system notices.".into(),
            _ => "Checklist checked part of the inbox. Use session_inbox for remaining coverage."
                .into(),
        };
    };
    let more = if notes["has_more"] == true { "+" } else { "" };
    let subject = newest["task_key"]
        .as_str()
        .or_else(|| newest["subject"]["kind"].as_str())
        .unwrap_or("project");
    let kind = newest["kind"].as_str().unwrap_or("note");
    let author = match newest["origin"].as_str() {
        Some("human_ui") => "the owner",
        Some("agent") => "an agent",
        _ => "Checklist",
    };
    format!(
        "Checklist: {items}{more} unread notes for you (newest: {subject} {kind} from {author}). {READ_INBOX}"
    )
}

/// A lookup error keeps the successful command and reports only this.
pub fn pending_notes_unavailable() -> Value {
    json!({"schema_version":1,"status":"unavailable","channel":"authenticated_tool_result"})
}

/// Adds the observation to a successful MCP tool result: under `data` for a
/// command receipt, else at the top of the read result. The text copy is
/// rendered again and one bounded, service-written pickup line follows it.
pub fn attach_pending_notes(result: &mut Value, notes: Value) {
    let line = pickup_line(&notes);
    let Some(content) = result.get_mut("structuredContent") else {
        return;
    };
    let target = if content["data"].is_object() {
        &mut content["data"]
    } else {
        content
    };
    if !target.is_object() || target.get("_checklist").is_some_and(|v| !v.is_object()) {
        return;
    }
    target["_checklist"]["pending_notes"] = notes;
    let text = result["structuredContent"].to_string();
    result["content"] = json!([{"type":"text","text":text},{"type":"text","text":line}]);
}
