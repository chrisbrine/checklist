use crate::ReaderRights;
use crate::tickets::requirements::effective_required_gates;
use checklist_domain::protocol::dto::{GateCounts, Holder, Step, TicketRef};
use checklist_store_core::Error;
use serde::Deserialize;
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::HashMap;

const STEP_SQL: &str = concat!(
    include_str!("step.sql"),
    include_str!("../../../checklist-store-core/src/readable_request.sql"),
    include_str!("step_tail.sql"),
);

#[derive(Deserialize)]
struct StepFacts {
    as_of: String,
    project_archived: bool,
    trashed: bool,
    archived: bool,
    raw_category: String,
    readiness: String,
    has_brief: bool,
    disposition: String,
    archived_at: Option<String>,
    closed_at: Option<String>,
    completed_at: Option<String>,
    updated_at: Option<String>,
    is_human_assigned: bool,
    has_active_verification: bool,
    release_hold: Option<String>,
    ticket_kind: String,
    project_policy: Value,
    owner_requests: Option<i64>,
    first_request_id: Option<String>,
    canonical: Option<TicketRef>,
    waits_for: Option<TicketRef>,
    waits_count: i64,
    holder: Option<Holder>,
    manifest_matches: bool,
    manifest_gates: Option<Vec<String>>,
    gate_states: Vec<GateState>,
    has_active_source_exec: bool,
    has_blocking_request: bool,
    has_unresolved_direction: bool,
    has_blocking_finding: bool,
    done_status_exists: bool,
}

#[derive(Deserialize)]
struct GateState {
    gate: String,
    state: String,
    verdict: Option<String>,
    closed: bool,
    accepted_pass: bool,
}

pub(crate) async fn load(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    rights: ReaderRights<'_>,
) -> Result<Step, Error> {
    let raw: Value = sqlx::query_scalar(STEP_SQL)
        .bind(project)
        .bind(task)
        .bind(rights.can_read_needs_you)
        .bind(rights.is_owner)
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)?;
    let facts: StepFacts = serde_json::from_value(raw).map_err(|_| Error::Conflict)?;
    Ok(build_step(facts, rights.can_read_needs_you))
}

fn build_step(facts: StepFacts, can_read_needs_you: bool) -> Step {
    let (life, closed_as, ended_at) = derive_life(&facts);
    let mut known = Vec::with_capacity(16);
    let (owner_requests, first_request_id) = match (can_read_needs_you, facts.owner_requests) {
        (true, Some(count)) => {
            known.push("owner_requests".to_owned());
            known.push("first_request_id".to_owned());
            (Some(count.to_string()), facts.first_request_id.clone())
        }
        _ => (None, None),
    };
    known.extend(BASE_KNOWN.iter().map(|name| (*name).to_owned()));
    let (gates, all_gates_passed) = evaluate_gates(&facts);
    let (owner_can_start, can_pick_up) = claim_flags(&facts);
    let can_complete = can_complete_flag(&facts, closed_as.is_some(), all_gates_passed);
    Step {
        as_of: facts.as_of,
        known,
        owner_requests,
        first_request_id,
        life: Some(life.to_owned()),
        closed_as: closed_as.map(str::to_owned),
        ended_at,
        readiness: Some(facts.readiness),
        has_brief: Some(facts.has_brief),
        canonical: facts.canonical,
        waits_for: (!facts.trashed).then_some(facts.waits_for).flatten(),
        waits_count: Some(if facts.trashed { 0 } else { facts.waits_count }.to_string()),
        holder: (!facts.trashed).then_some(facts.holder).flatten(),
        owner_can_start: Some(owner_can_start),
        release_hold: (!facts.trashed).then_some(facts.release_hold).flatten(),
        gates: Some(gates),
        can_complete: Some(can_complete),
        can_pick_up: Some(can_pick_up),
    }
}

const BASE_KNOWN: &[&str] = &[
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

fn derive_life(facts: &StepFacts) -> (&'static str, Option<&'static str>, Option<String>) {
    if facts.trashed {
        return ("trash", None, None);
    }
    let closed_as = match facts.raw_category.as_str() {
        "done" | "completed" => Some("done"),
        "canceled" | "cancelled" => Some("canceled"),
        "closed" => Some("other"),
        _ if facts.archived => Some("other"),
        _ => None,
    };
    if facts.archived {
        let ended = facts
            .archived_at
            .clone()
            .or_else(|| facts.closed_at.clone())
            .or_else(|| facts.updated_at.clone());
        return ("archived", closed_as, ended);
    }
    if closed_as.is_some() {
        let ended = facts
            .closed_at
            .clone()
            .or_else(|| facts.completed_at.clone())
            .or_else(|| facts.updated_at.clone());
        return ("closed", closed_as, ended);
    }
    ("open", None, None)
}

fn claim_flags(facts: &StepFacts) -> (bool, bool) {
    let claimable = !facts.project_archived
        && !facts.trashed
        && !facts.archived
        && facts.readiness == "ready"
        && facts.disposition != "superseded"
        && facts.waits_count == 0
        && facts.holder.is_none()
        && !facts.has_active_verification
        && matches!(facts.raw_category.as_str(), "queued" | "blocked");
    (
        claimable && facts.is_human_assigned,
        claimable && !facts.is_human_assigned,
    )
}

fn evaluate_gates(facts: &StepFacts) -> (GateCounts, bool) {
    // A matching manifest freezes the gate list, including an explicit empty list.
    let required = facts
        .manifest_gates
        .clone()
        .filter(|_| !facts.trashed && facts.manifest_matches)
        .unwrap_or_else(|| effective_required_gates(&facts.project_policy, &facts.ticket_kind));
    if facts.trashed || !facts.manifest_matches {
        return (
            GateCounts {
                required: required.len().to_string(),
                open: "0".to_owned(),
                passed: "0".to_owned(),
                failed: "0".to_owned(),
            },
            false,
        );
    }
    let by_gate: HashMap<&str, &GateState> = facts
        .gate_states
        .iter()
        .map(|row| (row.gate.as_str(), row))
        .collect();
    let (mut open, mut passed, mut failed) = (0_usize, 0_usize, 0_usize);
    for gate in &required {
        if let Some(row) = by_gate.get(gate.as_str()) {
            classify_gate(row, &mut open, &mut passed, &mut failed);
        }
    }
    let counts = GateCounts {
        required: required.len().to_string(),
        open: open.to_string(),
        passed: passed.to_string(),
        failed: failed.to_string(),
    };
    (counts, passed == required.len())
}

fn classify_gate(row: &GateState, open: &mut usize, passed: &mut usize, failed: &mut usize) {
    if row.accepted_pass {
        *passed += 1;
    } else if row.state == "reject"
        || matches!(
            row.verdict.as_deref(),
            Some("reject" | "evidence_missing" | "not_run" | "blocked")
        )
    {
        *failed += 1;
    } else if !row.closed && !matches!(row.state.as_str(), "canceled" | "cancelled" | "superseded")
    {
        *open += 1;
    }
}

fn can_complete_flag(facts: &StepFacts, is_closed: bool, all_gates_passed: bool) -> bool {
    ticket_state_completable(facts, is_closed)
        && completion_guards_clear(facts)
        && facts.manifest_matches
        && all_gates_passed
        && facts.done_status_exists
}

fn ticket_state_completable(facts: &StepFacts, is_closed: bool) -> bool {
    !facts.project_archived
        && !facts.trashed
        && !facts.archived
        && !is_closed
        && facts.readiness == "ready"
        && facts.disposition != "superseded"
}

fn completion_guards_clear(facts: &StepFacts) -> bool {
    facts.release_hold.is_none()
        && facts.holder.is_none()
        && !facts.has_active_verification
        && facts.waits_count == 0
        && !facts.has_active_source_exec
        && !facts.has_blocking_request
        && !facts.has_unresolved_direction
        && !facts.has_blocking_finding
}
