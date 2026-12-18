//! Pure destination selection, message argument building, and receipt formatting for `wait_notice_send` (CL-652).

use super::db::PlannedDestination;
use super::store::VerifiedPlan;
use checklist_store_projects::{Fault, checkpoint::invalid};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// Aggregate counts returned by `wait_notice_send`.
#[derive(Default)]
pub struct DispatchCounts {
    pub sent: usize,
    pub saved_for_pickup: usize,
    pub history_only: usize,
    pub deduplicated: usize,
}

/// Filter planned destinations by optional caller-selected `destination_keys`.
pub fn select_destinations<'a>(
    plan: &'a VerifiedPlan,
    filter: Option<&BTreeSet<String>>,
) -> Result<Vec<&'a PlannedDestination>, Fault> {
    let Some(keys) = filter else {
        return Ok(plan.planned.iter().collect());
    };
    let mut out = Vec::with_capacity(keys.len());
    for dest in &plan.planned {
        if keys.contains(&dest.target.destination_key) {
            out.push(dest);
        }
    }
    if out.len() != keys.len() {
        return Err(invalid("destination_keys", "destination keys present in notice_plan_id"));
    }
    Ok(out)
}

/// Build authorized `message_send` arguments for one planned destination.
pub fn build_send_args(plan: &VerifiedPlan, dest: &PlannedDestination, body: &str, is_owner: bool) -> Value {
    let mut args = json!({
        "body": body,
        "purpose": dest.purpose,
        "action_requested": dest.action_requested,
        "related_task_ids": dest.related_task_ids,
        "evidence_refs": plan.evidence_refs
    });
    if dest.target.destination_kind == "exact_session"
        && let Some(sid) = dest.target.exact_session_id.as_deref()
    {
        args["recipient"] = json!({"kind": "session", "session_id": sid});
        if is_owner && let Some(gen_num) = dest.target.exact_session_generation {
            args["expected_recipient_generation"] = json!(gen_num.to_string());
        }
        if let Some(tid) = dest.target.waiting_task_id.as_deref() {
            args["task_id"] = json!(tid);
        }
    } else if let Some(tid) = dest.target.waiting_task_id.as_deref() {
        args["task_id"] = json!(tid);
    }
    args
}

/// Format a per-destination dispatch receipt and update aggregate counts.
pub fn build_dispatch_receipt(
    dest: &PlannedDestination,
    sent: &Value,
    counts: &mut DispatchCounts,
) -> Value {
    let status = sent["delivery_status"].as_str().unwrap_or("saved_for_pickup");
    let outcome = match status {
        "saved_for_pickup" => {
            counts.saved_for_pickup += 1;
            "saved_for_pickup"
        }
        "history_only" => {
            counts.history_only += 1;
            "history_only"
        }
        _ => {
            counts.sent += 1;
            "sent"
        }
    };
    json!({
        "destination_key": dest.target.destination_key,
        "destination_kind": dest.target.destination_kind,
        "waiting_task_id": dest.target.waiting_task_id,
        "waiting_task_key": dest.target.waiting_task_key,
        "exact_session_id": dest.target.exact_session_id,
        "wait_ids": dest.target.wait_ids,
        "dedup_key": dest.dedup_key,
        "outcome": outcome,
        "deduplicated": false,
        "message_id": sent["id"],
        "delivery_status": status,
        "deliveries": sent["deliveries"],
        "recipients": dest.current_recipients,
        "next_allowed_step": dest.next_allowed_step
    })
}

/// Format the top-level `wait_notice_send` response envelope.
pub fn format_send_response(
    project: &str,
    plan: &VerifiedPlan,
    receipts: Vec<Value>,
    counts: &DispatchCounts,
) -> Value {
    json!({
        "project_id": project,
        "notice_plan_id": plan.plan_id,
        "event_key": plan.event_key,
        "event_kind": plan.event_kind,
        "source_id": plan.source_id,
        "source_key": plan.source_key,
        "receipts": receipts,
        "unresolved_cases": plan.unresolved,
        "counts": {
            "sent": counts.sent,
            "saved_for_pickup": counts.saved_for_pickup,
            "history_only": counts.history_only,
            "deduplicated": counts.deduplicated,
            "unresolved": plan.unresolved.len()
        },
        "grants_authority": false,
        "claims_created": 0,
        "completions_performed": 0,
        "turns_started": 0
    })
}
