//! Explicit anchor metadata, unavailable-anchor refusals, and safe refresh guidance (CL-720).

use crate::changes::{ChangesAnchor, ChangesScopeTarget, RETENTION_MODE, ResolvedAnchorInfo};
use serde_json::{Value, json};

const CLIENT_RETENTION_GUIDANCE: &str = "Checklist keeps change-feed positions client-retained and side-effect-free so reading or losing a reply never acknowledges deliveries or advances another reader. Retain next_cursor or changes_continuation.cursor only after receiving and processing a reply, then pass it back with cursor (optionally with start_from=\"last_resume\").";

/// Build the `anchor` metadata object included in every successful `changes_list` reply.
pub(crate) fn anchor_metadata(info: &ResolvedAnchorInfo) -> Value {
    let mut out = json!({
        "requested": info.requested.map(ChangesAnchor::as_str),
        "resolved": info.resolved,
        "default_applied": info.default_applied,
        "snapshot_at": info.snapshot_at,
        "available_anchors": ChangesAnchor::ALL,
        "retention": RETENTION_MODE
    });
    if let Some(origin) = info.cursor_origin {
        out["cursor_origin"] = json!(origin.as_str());
    }
    if let Some(ref cid) = info.checkpoint_id {
        out["checkpoint_id"] = json!(cid);
    }
    if let Some(ref at) = info.checkpoint_at {
        out["checkpoint_at"] = json!(at);
    }
    if let Some(ref aid) = info.attempt_id {
        out["attempt_id"] = json!(aid);
    }
    if info.pre_creation_project_history_excluded {
        out["pre_creation_project_history_excluded"] = json!(true);
    }
    out
}

/// Build the `refresh_hint` block on `changes_list` replies with explicit safe-refresh anchors.
pub(crate) fn refresh_hint_block(target: ChangesScopeTarget<'_>) -> Value {
    let snapshot_args = anchored_args(target, ChangesAnchor::CurrentSnapshot);
    let historical_args = anchored_args(target, ChangesAnchor::BeginningOfHistory);
    json!({
        "tool": "changes_list",
        "arguments": snapshot_args,
        "historical_arguments": historical_args,
        "snapshot_read": snapshot_read_hint(target)
    })
}

/// Build explicit `ANCHOR_UNAVAILABLE` details naming why the anchor failed and how to refresh safely.
pub(crate) fn unavailable_anchor_details(
    anchor: ChangesAnchor,
    reason: &str,
    message: &str,
    target: ChangesScopeTarget<'_>,
    available_anchors: &[ChangesAnchor],
) -> Value {
    let anchors: Vec<&'static str> = available_anchors
        .iter()
        .copied()
        .map(ChangesAnchor::as_str)
        .collect();
    let mut details = json!({
        "anchor": anchor.as_str(),
        "reason": reason,
        "message": message,
        "scope": target.scope_descriptor(),
        "available_anchors": anchors,
        "safe_refresh": safe_refresh_options(target, available_anchors)
    });
    if anchor == ChangesAnchor::LastResume {
        details["client_retention"] = json!(CLIENT_RETENTION_GUIDANCE);
    }
    details
}

/// Build explicit `CURSOR_RESET` details with scope-preserving safe refresh alternatives.
pub(crate) fn cursor_reset_details(
    target: ChangesScopeTarget<'_>,
    requested_anchor: Option<ChangesAnchor>,
    reason: &str,
) -> Value {
    let available = [
        ChangesAnchor::CurrentSnapshot,
        ChangesAnchor::LatestCheckpoint,
        ChangesAnchor::BeginningOfHistory,
    ];
    let mut details = json!({
        "reason": reason,
        "scope": target.scope_descriptor(),
        "available_anchors": available.map(ChangesAnchor::as_str),
        "safe_refresh": safe_refresh_options(target, &available),
        "client_retention": CLIENT_RETENTION_GUIDANCE
    });
    if let Some(anchor) = requested_anchor {
        details["anchor"] = json!(anchor.as_str());
    }
    details
}

fn safe_refresh_options(target: ChangesScopeTarget<'_>, available: &[ChangesAnchor]) -> Value {
    let mut options = json!({
        "current_snapshot": {
            "tool": "changes_list",
            "arguments": anchored_args(target, ChangesAnchor::CurrentSnapshot)
        },
        "beginning_of_history": {
            "tool": "changes_list",
            "arguments": anchored_args(target, ChangesAnchor::BeginningOfHistory)
        },
        "snapshot_read": snapshot_read_hint(target)
    });
    if available.contains(&ChangesAnchor::LatestCheckpoint) {
        options["latest_checkpoint"] = json!({
            "tool": "changes_list",
            "arguments": anchored_args(target, ChangesAnchor::LatestCheckpoint)
        });
    }
    if let Some(resume) = resume_read_hint(target) {
        options["resume_read"] = resume;
    }
    options
}

fn anchored_args(target: ChangesScopeTarget<'_>, anchor: ChangesAnchor) -> Value {
    let mut args = target.changes_list_args();
    args["start_from"] = json!(anchor.as_str());
    args
}

fn snapshot_read_hint(target: ChangesScopeTarget<'_>) -> Value {
    match target {
        ChangesScopeTarget::Task {
            project_id,
            task_id,
        } => json!({
            "tool": "task_context",
            "arguments": {"project_id": project_id, "task_id": task_id}
        }),
        ChangesScopeTarget::Triage {
            project_id,
            triage_id,
        } => json!({
            "tool": "work_resume",
            "arguments": {"project_id": project_id, "triage_id": triage_id}
        }),
        ChangesScopeTarget::MyWork {
            project_id: Some(project_id),
            ..
        } => json!({
            "tool": "my_work",
            "arguments": {"project_id": project_id}
        }),
        ChangesScopeTarget::MyWork {
            project_id: None, ..
        } => json!({
            "tool": "my_work",
            "arguments": {}
        }),
    }
}

fn resume_read_hint(target: ChangesScopeTarget<'_>) -> Option<Value> {
    match target {
        ChangesScopeTarget::Task {
            project_id,
            task_id,
        } => Some(json!({
            "tool": "work_resume",
            "arguments": {"project_id": project_id, "task_id": task_id}
        })),
        ChangesScopeTarget::Triage { .. } | ChangesScopeTarget::MyWork { .. } => None,
    }
}
