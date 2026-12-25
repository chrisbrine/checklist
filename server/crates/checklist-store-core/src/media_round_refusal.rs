//! What a media command answers when its round is in the wrong state (CL-882, CL-883).

use serde_json::{Value, json};

const PUBLISH: &str = "Publish this Draft with media_round_publish.";
const DAMAGED: &str = "This round has no manifest: cancel it with media_round_cancel and create a new round with media_round_create.";
const SUCCESSOR: &str =
    "To go on with these items, create a Draft successor with media_round_successor.";
const NEW_ROUND: &str = "To go on with these items, create a new round with media_round_create and add its files with media intake.";
const TICKET: &str = "If the change is still needed, create an ordinary ticket with task_create.";
const REPORT: &str =
    "Read the decisions with media_decision_list and report them in an ordinary note.";

/// The details of the refusal: the round, its state and manifest, the states that `command`
/// accepts, and the step that helps. The step is null when nothing is left to do.
pub fn details(command: &str, round: &Value, allowed: &[&str]) -> Value {
    let state = round["state"].as_str().unwrap_or_default();
    json!({"round_id":round["id"],"state":state,"manifest_id":round["manifest_id"],
        "allowed_states":allowed,"next_step":next_step(command, state)})
}

/// An Open round is refused only when it has lost its manifest.
fn next_step(command: &str, state: &str) -> Option<&'static str> {
    match (command, state) {
        (_, "open") => Some(DAMAGED),
        // A Draft has no decision.
        ("media_decision_withdraw", "draft") => None,
        (_, "draft") => Some(PUBLISH),
        // The round has ended, and the command would only end it or change its records.
        (
            "media_round_finish"
            | "media_round_cancel"
            | "media_round_link_task"
            | "media_item_link_task"
            | "media_follow_up_record"
            | "media_suggestion_dismiss",
            _,
        ) => None,
        ("media_rework_preview" | "media_rework_create", _) => Some(TICKET),
        ("media_round_send_result", _) => Some(REPORT),
        // A closed round has a successor, except when it has lost its manifest.
        ("media_round_successor", _) => Some(NEW_ROUND),
        (_, "closed") => Some(SUCCESSOR),
        _ => Some(NEW_ROUND),
    }
}
