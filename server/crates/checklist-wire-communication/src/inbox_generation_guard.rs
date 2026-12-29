//! Defense-in-depth authorization-generation guards, resume guidance envelopes,
//! and stale-ack refusal payloads for `session_inbox` and `pending_notes` (CL-1024).

use crate::{
    expected_response::session_owes_reply,
    inbox_projection::{InboxView, matches_filters, pending_counts, read_route},
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const RESUME_STEP: &str = "Run resume_command without command_id on a fresh MCP write so the broker obtains a server-issued ID; if a reply is lost, check command_status and reuse the original command_id only with identical arguments.";
const UNAVAILABLE_STEP: &str = "A verified resumption is unavailable. The owner may finish the Triage, or another eligible conversation may take it over.";

#[derive(Default)]
pub struct ResumeGuidance {
    pub next_actions: Vec<Value>,
    pub resumable_stale_count: i64,
    pub recovery_entries: Vec<Value>,
}

/// Returns true iff `delivery` targets the caller's exact current authorization generation.
pub fn is_current_generation_delivery(delivery: &Value, caller_gen: i64) -> bool {
    delivery["recipient_authorization_generation"]
        .as_str()
        .and_then(|raw| raw.parse::<i64>().ok())
        == Some(caller_gen)
}

fn is_ackable_delivery(
    delivery: &Value,
    caller_gen: i64,
    ack_projects: Option<&BTreeSet<String>>,
) -> bool {
    delivery["state"] == "queued"
        && delivery["acknowledged_at"].is_null()
        && is_current_generation_delivery(delivery, caller_gen)
        && ack_projects.is_none_or(|allowed| {
            delivery["project_id"]
                .as_str()
                .is_some_and(|project| allowed.contains(project))
        })
}

/// Strip guaranteed-403 `message_ack` actions and stale-generation unread reasons
/// from a deduplicated inbox item while keeping current-generation actions intact.
pub fn sanitize_item(
    item: &mut Value,
    reasons: &mut Vec<String>,
    caller_gen: i64,
    ack_projects: Option<&BTreeSet<String>>,
) {
    let ackable_id = item["deliveries"]
        .as_array()
        .and_then(|ds| {
            ds.iter()
                .find(|d| is_ackable_delivery(d, caller_gen, ack_projects))
        })
        .and_then(|d| d["id"].as_str())
        .map(str::to_owned);
    if ackable_id.is_none() {
        reasons.retain(|r| r != "unread" && r != "human_answer");
        item["action_reasons"] = json!(reasons);
    }
    let project_id = item["project_id"].as_str().unwrap_or_default().to_owned();
    let existing = item["next_actions"].as_array().cloned().unwrap_or_default();
    let mut actions = Vec::with_capacity(existing.len() + 1);
    if let Some(delivery_id) = ackable_id {
        actions.push(json!({
            "tool": "message_ack",
            "kind": "command",
            "arguments": {"project_id": project_id, "delivery_id": delivery_id},
            "reason": "Acknowledge receipt of this delivery after reading.",
        }));
    }
    actions.extend(existing.into_iter().filter(|a| a["tool"] != "message_ack"));
    item["next_actions"] = json!(actions);
}

/// Recompute `pending_counts` counting only current-generation ackable deliveries as unread.
fn guarded_pending_counts(
    items: &[(&[Value], &[String])],
    caller_gen: i64,
    ack_projects: Option<&BTreeSet<String>>,
    (hit_bound, bound_limit): (bool, i64),
    resumable_stale: i64,
) -> Value {
    let filtered: Vec<Vec<Value>> = items
        .iter()
        .map(|(ds, _)| {
            ds.iter()
                .filter(|d| is_ackable_delivery(d, caller_gen, ack_projects))
                .cloned()
                .collect()
        })
        .collect();
    let refs: Vec<(&[Value], &[String])> = filtered
        .iter()
        .zip(items.iter())
        .map(|(ds, (_, reasons))| (ds.as_slice(), *reasons))
        .collect();
    let mut out = pending_counts(&refs, hit_bound, bound_limit);
    if resumable_stale > 0 {
        out["stale_generation_pending_resume"] = json!(resumable_stale);
    }
    out
}

/// Structured refusal details for a caller's own prior-generation `message_ack`.
pub fn stale_ack_refusal_details(
    project: &str,
    prior_gen: i64,
    caller_gen: i64,
    carried_to: Option<&str>,
) -> Value {
    let arguments = match carried_to {
        Some(id) => json!({"project_id": project, "delivery_id": id}),
        None => json!({"project_id": project, "view": "actionable"}),
    };
    let mut details = json!({
        "reason": "stale_authorization_generation",
        "delivery_authorization_generation": prior_gen.to_string(),
        "caller_authorization_generation": caller_gen.to_string(),
        "next_action": {
            "tool": "session_inbox",
            "kind": "read",
            "arguments": arguments,
            "reason": "Read current-generation deliveries or resume guidance before calling message_ack.",
        },
    });
    if let Some(carried) = carried_to {
        details["carried_to_delivery_id"] = json!(carried);
    }
    details
}

/// Complete a `recovery_required` Triage object with resume command and step.
pub fn recovery_triage_entry(mut triage: Value, resume_args: &Value, resumable: bool) -> Value {
    triage["resume_available"] = json!(resumable);
    triage["resume_command"] = if resumable {
        json!({"method": "triage_orchestrate", "arguments": resume_args})
    } else {
        Value::Null
    };
    triage["recovery_step"] = json!(if resumable {
        RESUME_STEP
    } else {
        UNAVAILABLE_STEP
    });
    triage
}

pub struct ActionablePage {
    pub items: Vec<Value>,
    pub counts: Value,
    pub has_more: bool,
    pub watermark: i64,
}

/// Filter deduplicated inbox items, compute generation-guarded counts, and slice one page.
pub fn prepare_actionable_page(
    grouped: Vec<(Value, Vec<String>, i64)>,
    (view, action_types, limit): (InboxView, Option<&[String]>, usize),
    (caller_gen, ack_projects, resumable_stale): (i64, &BTreeSet<String>, i64),
    (hit_bound, count_bound, after, last_scanned): (bool, i64, i64, i64),
) -> ActionablePage {
    let actionable_only = view == InboxView::Actionable;
    let filtered: Vec<_> = grouped
        .into_iter()
        .filter(|(_, r, _)| matches_filters(r, action_types, actionable_only))
        .collect();
    let count_refs: Vec<(&[Value], &[String])> = filtered
        .iter()
        .map(|(it, r, _)| {
            (
                it["deliveries"].as_array().map_or(&[][..], Vec::as_slice),
                r.as_slice(),
            )
        })
        .collect();
    let counts = guarded_pending_counts(
        &count_refs,
        caller_gen,
        Some(ack_projects),
        (hit_bound, count_bound),
        resumable_stale,
    );
    let page_full = filtered.len() > limit;
    let has_more = page_full || hit_bound;
    let page: Vec<_> = filtered.into_iter().take(limit).collect();
    let watermark = if page_full {
        page.last().map_or(after, |(_, _, ord)| *ord)
    } else {
        last_scanned
    };
    let items = page.into_iter().map(|(item, _, _)| item).collect();
    ActionablePage {
        items,
        counts,
        has_more,
        watermark,
    }
}

/// Attach top-level `resume_required` and `next_actions` to an actionable inbox payload.
pub fn apply_actionable_guidance(
    payload: &mut Value,
    actionable_only: bool,
    next_actions: Vec<Value>,
) {
    if !actionable_only {
        return;
    }
    if !next_actions.is_empty() {
        payload["resume_required"] = json!(true);
    }
    payload["next_actions"] = json!(next_actions);
}

/// Build the `_checklist.pending_notes` observation payload, or `None` if nothing applies.
pub fn pending_notes_envelope(
    items: Vec<Value>,
    has_more: bool,
    (skipped_malformed, count_system): (usize, usize),
    guidance: &ResumeGuidance,
) -> Option<Value> {
    let has_resume_pending =
        guidance.resumable_stale_count > 0 && !guidance.next_actions.is_empty();
    let observation_state = classify_observation_state(
        !items.is_empty(),
        has_more,
        (skipped_malformed, count_system),
        has_resume_pending,
    )?;
    let mut out = json!({
        "observation_state": observation_state,
        "coverage_complete": !has_more && skipped_malformed == 0,
        "schema_version": 1,
        "status": "pending_pickup",
        "channel": "authenticated_tool_result",
        "observation": "live_recipient_delivery_state_not_cached_command_outcome",
        "native_codex_wake_qualified": false,
        "items": items,
        "has_more": has_more,
        "skipped_malformed": skipped_malformed,
        "count_system": count_system,
    });
    if has_resume_pending {
        out["resume_required"] = json!(true);
        out["stale_generation_pending_resume"] = json!(guidance.resumable_stale_count);
        out["next_actions"] = json!(guidance.next_actions);
    }
    Some(out)
}

fn classify_observation_state(
    has_items: bool,
    has_more: bool,
    (skipped_malformed, count_system): (usize, usize),
    has_resume_pending: bool,
) -> Option<&'static str> {
    if has_items {
        return Some("unread");
    }
    if has_more || skipped_malformed > 0 {
        return Some("incomplete");
    }
    if count_system > 0 {
        return Some("system_only");
    }
    has_resume_pending.then_some("resume_required")
}

/// Decorate one pending-note item with `expects_reply`, `read_route`, and sealed pointer.
pub fn decorate_pending_item(
    item: &mut Value,
    caller_id: &str,
    roles: &[&str],
    (project_id, delivery_id): (&str, &str),
    token: Option<String>,
) {
    let exp = item
        .as_object_mut()
        .and_then(|obj| obj.remove("_expected_response"));
    if exp.is_some_and(|e| session_owes_reply(&e, caller_id, roles)) {
        item["expects_reply"] = json!(true);
    }
    // CL-735: the route names the delivery; the sealed pointer appears once, on the item.
    item["read_route"] = read_route(project_id, delivery_id, None);
    if let Some(token) = token {
        item["notification_ref"] = json!(token);
    }
}

#[cfg(test)]
mod tests;
