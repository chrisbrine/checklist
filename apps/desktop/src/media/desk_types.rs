//! Shared types, command classifiers, and sanitized event scripts for `RoundDesk` (`L347`).
use crate::capabilities::valid_id;
use anyhow::{Result, ensure};
use checklist_desktop_core::TransportReply;
use checklist_domain::identity::Digest;
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;

pub fn is_media_decision_command(method: &str) -> bool {
    matches!(
        method,
        "media_decide"
            | "media_adopt_suggestion"
            | "media_decision_withdraw"
            | "media_bulk_prepare"
            | "media_bulk_apply"
    )
}

pub fn is_media_broadcast_command(method: &str) -> bool {
    is_media_decision_command(method)
        || matches!(
            method,
            "media_suggestion_dismiss"
                | "media_round_publish"
                | "media_round_finish"
                | "media_round_cancel"
                | "media_round_archive"
                | "media_round_delete"
                | "media_item_update"
                | "media_item_create"
                | "media_intake_confirm"
        )
}

pub fn change_event_script(project: &str) -> Result<String> {
    ensure!(valid_id(project), "invalid project");
    let detail = json!({"project": project});
    crate::runtime::check_public(&detail)?;
    let encoded = serde_json::to_string(&detail.to_string())?;
    Ok(format!(
        "window.dispatchEvent(new CustomEvent(\"checklistChange\", {{detail: Object.freeze(JSON.parse({encoded}))}}))"
    ))
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct ItemTarget {
    pub project_id: String,
    pub round_id: String,
    pub item_id: String,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct ChunkKey {
    pub project_id: String,
    pub operation_id: String,
    pub chunk_id: String,
}

#[derive(Clone, Debug)]
pub(super) struct BulkChunkInfo {
    pub round_id: String,
    pub items: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CommandState {
    InFlight,
    Pending,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ObservedChange {
    Unchanged,
    Changed,
    RoundDeleted,
}

#[derive(Clone, Debug)]
pub(super) struct TrackedCommand {
    pub command_id: Uuid,
    pub view: Uuid,
    pub project_id: String,
    pub round_id: String,
    pub method: String,
    pub args_digest: Digest,
    pub targets: Vec<ItemTarget>,
    pub chunk: Option<ChunkKey>,
    pub state: CommandState,
    pub expected_round_rev: Option<i64>,
    pub expected_context_token: Option<String>,
    pub expected_item_revs: HashMap<String, i64>,
    pub observed_change: ObservedChange,
}

pub(super) fn is_definitive_reply(status: u16, body: Option<&Value>) -> bool {
    let ok_done = status < 300 && body.is_some_and(|v| v["status"] == "succeeded");
    let client_refusal =
        (400..500).contains(&status) && body.is_some_and(|v| v["error"]["code"].is_string());
    ok_done || client_refusal
}

pub(super) fn extract_item_revs(args: &Value) -> HashMap<String, i64> {
    args["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let id = row["item_id"].as_str()?.to_owned();
            let rev = row["expected_revision"].as_i64()?;
            Some((id, rev))
        })
        .collect()
}

pub(super) fn conflict_reply(command_id: Uuid, project: &str, method: &str) -> TransportReply {
    let body = json!({
        "command_id": command_id,
        "project_id": project,
        "method": method,
        "command_outcome": "rejected",
        "error": {"code": "MEDIA_DECISION_IN_FLIGHT"},
    });
    TransportReply {
        status: 409,
        content_type: "application/json".into(),
        etag: None,
        body: Some(body.to_string()),
    }
}
