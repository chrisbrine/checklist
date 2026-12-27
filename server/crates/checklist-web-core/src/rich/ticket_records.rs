//! Validation helpers for the shared Tickets, Epics and Triages contract (CL-913).
use super::*;

pub(super) const MAX_STATUS_COUNTS: usize = 64;
pub(super) const MAX_WAITS_IDS: usize = 20;
pub(super) const MAX_EARLIER_KEYS: usize = 100;
pub(super) const MAX_RELATED: usize = 50;
pub(super) const MAX_REVISIONS: usize = 100;
pub(super) const MAX_RICH_BLOCKS: usize = 32;
pub(super) const MAX_CHECKS: usize = 200;
pub(super) const MAX_MEASURES: usize = 200;
pub(super) const MAX_SUBMISSION_FILES: usize = 1_000;
pub(super) const MAX_SOURCE_RUNS: usize = 50;
pub(super) const MAX_CONVERSATIONS: usize = 100;
pub(super) const MAX_WARNINGS: usize = 100;
pub(super) const MAX_FACTS: usize = 40;
pub(super) const MAX_DELIVERY_STEPS: usize = 100;

const STEP_KNOWN_FIELDS: &[&str] = &[
    "owner_requests",
    "first_request_id",
    "life",
    "closed_as",
    "ended_at",
    "readiness",
    "has_brief",
    "canonical",
    "waits_for",
    "waits_count",
    "holder",
    "owner_can_start",
    "release_hold",
    "gates",
    "can_complete",
    "can_pick_up",
];

pub(super) fn timestamp_valid(ts: &str) -> bool {
    !ts.is_empty() && ts.len() <= 64 && !ts.contains('\0')
}

pub(super) fn optional_timestamp(ts: &Option<String>) -> bool {
    ts.as_deref().is_none_or(timestamp_valid)
}

pub(super) fn ticket_ref_valid(r: &TicketRef, project: &str) -> bool {
    id_valid(&r.id)
        && r.project_id == project
        && id_valid(&r.key)
        && rows::category_valid(&r.status_category)
}

pub(super) fn related_tickets_valid(rows: &[TicketRef], project: &str) -> bool {
    bounded_unique(rows.iter().map(|t| t.id.as_str()), MAX_RELATED)
        && rows.iter().all(|t| ticket_ref_valid(t, project))
}

pub(super) fn waits_ids_valid(ids: &[String]) -> bool {
    bounded_unique(ids.iter().map(String::as_str), MAX_WAITS_IDS)
}

pub(super) fn earlier_keys_valid(keys: &[String]) -> bool {
    bounded_unique(keys.iter().map(String::as_str), MAX_EARLIER_KEYS)
}

pub(super) fn status_counts_valid(counts: &[StatusCount], total_str: &str, exact: bool) -> bool {
    let Ok(total) = total_str.parse::<u64>() else {
        return false;
    };
    if counts.len() > MAX_STATUS_COUNTS {
        return false;
    }
    let mut sum = 0_u64;
    for item in counts {
        if !(rows::category_valid(&item.category) || item.category == "other")
            || !decimal(&item.count)
        {
            return false;
        }
        let Some(next) = item
            .count
            .parse::<u64>()
            .ok()
            .and_then(|v| sum.checked_add(v))
        else {
            return false;
        };
        sum = next;
    }
    if exact { sum == total } else { sum <= total }
}

pub(super) fn step_valid(step: &Step, project: &str) -> bool {
    timestamp_valid(&step.as_of)
        && bounded_unique(
            step.known.iter().map(String::as_str),
            STEP_KNOWN_FIELDS.len(),
        )
        && step
            .known
            .iter()
            .all(|name| STEP_KNOWN_FIELDS.contains(&name.as_str()))
        && step.owner_requests.as_deref().is_none_or(decimal)
        && optional_id(&step.first_request_id)
        && step
            .life
            .as_deref()
            .is_none_or(|v| matches!(v, "open" | "closed" | "archived" | "trash"))
        && step
            .closed_as
            .as_deref()
            .is_none_or(|v| matches!(v, "done" | "canceled" | "other"))
        && optional_timestamp(&step.ended_at)
        && optional_id(&step.readiness)
        && step_refs_valid(step, project)
}

fn step_refs_valid(step: &Step, project: &str) -> bool {
    step.canonical
        .as_ref()
        .is_none_or(|r| ticket_ref_valid(r, project))
        && step
            .waits_for
            .as_ref()
            .is_none_or(|r| ticket_ref_valid(r, project))
        && step.waits_count.as_deref().is_none_or(decimal)
        && step.holder.as_ref().is_none_or(holder_valid)
        && step.gates.as_ref().is_none_or(gate_counts_valid)
}

fn holder_valid(h: &Holder) -> bool {
    id_valid(&h.phase) && optional_timestamp(&h.last_sign_at) && optional_timestamp(&h.quiet_after)
}

fn gate_counts_valid(g: &GateCounts) -> bool {
    decimal(&g.required) && decimal(&g.open) && decimal(&g.passed) && decimal(&g.failed)
}

pub(super) fn requirements_valid(req: &ReviewRequirements) -> bool {
    req.checks.len() <= 100
        && req.required_evidence.len() <= 32
        && req.policy_revision.as_deref().is_none_or(revision)
}

pub(super) fn reason_valid(r: &Reason) -> bool {
    optional_timestamp(&r.at)
}

pub(super) fn facts_valid(facts: &[Fact]) -> bool {
    facts.len() <= MAX_FACTS
}

pub(super) fn file_pointer_valid(f: &FilePointer) -> bool {
    optional_id(&f.attachment_id)
        && f.version.as_deref().is_none_or(revision)
        && f.sha256.as_deref().is_none_or(digest)
        && id_valid(&f.availability)
        && f.role
            .as_deref()
            .is_none_or(|r| matches!(r, "build" | "state" | "screenshot" | "log"))
}

pub(super) fn content_json_valid(raw: &str) -> bool {
    if raw.len() > PAGE_BYTES {
        return false;
    }
    let Ok(val) = json_input::decode::<serde_json::Value>(raw.as_bytes()) else {
        return false;
    };
    match val.get("blocks") {
        Some(serde_json::Value::Array(blocks)) => blocks.len() <= MAX_RICH_BLOCKS,
        Some(_) => false,
        None => true,
    }
}

pub(super) fn delivery_state_valid(state: &str) -> bool {
    AnswerRecipient::known_state(state) || matches!(state, "waived" | "pending")
}
