//! Summary synthesis, missing-fact detection, and revalidation assembly for `work_handoff_prepare` (CL-656).

use super::db::{TargetSessionInfo, TicketHandoffFacts, TriageHandoffFacts};
use checklist_domain::identity::Digest;
use checklist_store_projects::{ReadError, checkpoint::strip_credentials};
use serde_json::{Value, json};

#[derive(Default)]
pub(super) struct SummaryOverrides {
    pub edited: bool,
    pub summary: Option<String>,
    pub completed_work: Option<String>,
    pub remaining_steps: Option<Vec<String>>,
    pub context_notes: Option<String>,
}

pub(super) fn assemble_ticket_handoff(
    caller_session: &str,
    project: &str,
    f: &TicketHandoffFacts,
    waits: &Value,
    target: Option<&TargetSessionInfo>,
    overrides: &SummaryOverrides,
) -> Result<Value, ReadError> {
    let cp_details = f.latest_checkpoint.as_ref().map(|(_, _, _, d)| d);
    let completed = overrides
        .completed_work
        .clone()
        .or_else(|| cp_details.and_then(|d| d["progress"].as_str()).map(str::to_owned))
        .or_else(|| f.attempt.as_ref().and_then(|a| a.details["progress"].as_str()).map(str::to_owned));
    let remaining: Vec<String> = overrides.remaining_steps.clone().unwrap_or_else(|| {
        cp_details
            .and_then(|d| d["remaining_steps"].as_array())
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default()
    });
    let next_step = cp_details.and_then(|d| d["next_step"].as_str()).map(str::to_owned);
    let (target_eligible, target_reason) = evaluate_target(
        target,
        f.attempt.as_ref().and_then(|a| a.session_id.as_deref()),
        &f.policy,
        "implementer",
    );
    let mut artifacts = f.attachments.clone();
    if let Some(refs) = cp_details.and_then(|d| d["evidence_refs"].as_array()) {
        artifacts.extend(refs.iter().cloned());
    }
    let missing = collect_ticket_missing(f, completed.as_deref(), &remaining, &artifacts, target);
    let mut draft = overrides.summary.clone().unwrap_or_else(|| {
        format_ticket_summary(f, completed.as_deref(), &remaining, next_step.as_deref(), &missing, overrides.context_notes.as_deref())
    });
    if draft.len() > 30_000 {
        let cut = draft.floor_char_boundary(30_000);
        draft.truncate(cut);
    }
    let revalidation = build_ticket_revalidation(f, target, target_eligible, target_reason, &draft)?;
    let active_attempt_id = f.attempt.as_ref().map(|a| a.id.as_str());
    let lifecycle = build_lifecycle(active_attempt_id, &f.handoffs, &f.recent_takeovers);
    let mut out = json!({
        "preview_only": true, "transfer_scope": "ticket_authority", "project_id": project,
        "ticket": {"id": f.ticket.id, "key": f.ticket.key, "title": f.ticket.title, "revision": f.ticket.revision, "status_name": f.ticket.status_name, "status_category": f.ticket.status_category, "current_manifest_id": f.ticket.current_manifest_id},
        "current_claim": f.attempt.as_ref().map(|a| json!({"attempt_id": a.id, "attempt_revision": a.revision, "phase": a.phase, "state": a.state, "session_id": a.session_id, "authorization_generation": a.authorization_generation, "holder_is_caller": a.session_id.as_deref() == Some(caller_session)})),
        "facts": ticket_facts_json(f, cp_details, (completed, remaining, next_step, artifacts, waits)),
        "missing_information": missing, "edited": overrides.edited, "draft_summary": draft,
        "revalidation": revalidation, "lifecycle_states": lifecycle,
        "authority_boundaries": {"transfers_ticket_claim": true, "transfers_triage_orchestration": false, "copies_holder_token": false, "infers_process_shutdown": false, "transfers_approval": false},
        "recommended_action": build_offer_action(project, f, target, target_eligible, &draft)
    });
    strip_credentials(&mut out);
    Ok(out)
}

fn ticket_facts_json(
    f: &TicketHandoffFacts, cp_details: Option<&Value>,
    (completed, remaining, next_step, artifacts, waits): (Option<String>, Vec<String>, Option<String>, Vec<Value>, &Value),
) -> Value {
    json!({
        "completed_work": completed, "remaining_steps": remaining, "next_step": next_step,
        "decisions": {"pinned_decisions": f.pinned_decisions, "owner_directions": f.owner_directions},
        "unresolved_findings": f.findings, "held_paths": {"file_scopes": f.held_files, "lane_scopes": f.held_lanes},
        "artifact_references": artifacts,
        "waiting_tickets": {"coordination_waits": waits, "dependent_tickets": f.dependent_tickets},
        "unanswered_messages": {"messages": f.unanswered_messages, "pending_requests": f.pending_requests},
        "responsible_roles": {
            "current_holder_role": f.attempt.as_ref().map(|a| if a.phase == "review" { "reviewer" } else { "implementer" }).unwrap_or("none"),
            "next_responsible_role": cp_details.and_then(|d| d["next_responsible_role"].as_str()).unwrap_or("implementer"),
            "assigned_owner": f.ticket.assigned_owner, "assigned_session_id": f.ticket.assigned_session_id, "triage": f.triage
        }
    })
}

pub(super) fn assemble_triage_handoff(
    caller_session: &str,
    project: &str,
    f: &TriageHandoffFacts,
    target: Option<&TargetSessionInfo>,
    overrides: &SummaryOverrides,
) -> Result<Value, ReadError> {
    let cur_orch = f.orchestration.as_ref().and_then(|o| o["session_id"].as_str());
    let (target_eligible, target_reason) = evaluate_target(target, cur_orch, &f.policy, "coordinator");
    let mut missing = Vec::new();
    if f.orchestration.is_none() { missing.push("no_active_orchestration"); }
    if f.orchestration.as_ref().and_then(|o| o["progress"].as_str()).is_none() && overrides.completed_work.is_none() {
        missing.push("orchestration_progress_missing");
    }
    if target.is_none() { missing.push("target_session_not_selected"); }
    let draft = overrides.summary.clone().unwrap_or_else(|| {
        format!(
            "Orchestration handoff for {} {:?} ({} members, {} unresolved ticket handoffs). Ticket claims remain with their current holders and transfer separately.",
            f.triage["key"].as_str().unwrap_or(""),
            f.triage["name"].as_str().unwrap_or(""),
            f.members.len(),
            f.pending_handoffs.len()
        )
    });
    let digest = Digest::canonical(&json!([f.triage["id"], f.triage["revision"], target.map(|t| (&t.session_id, t.authorization_generation)), &draft])).map_err(checklist_store_core::Error::from)?.to_string();
    let mut out = json!({
        "preview_only": true, "transfer_scope": "triage_orchestration", "project_id": project, "triage": f.triage,
        "current_orchestration": f.orchestration.as_ref().map(|o| { let mut v = o.clone(); v["holder_is_caller"] = json!(o["session_id"].as_str() == Some(caller_session)); v }),
        "facts": {
            "completed_work": overrides.completed_work.as_deref().or_else(|| f.orchestration.as_ref().and_then(|o| o["progress"].as_str())),
            "remaining_steps": overrides.remaining_steps.clone().unwrap_or_default(),
            "decisions": {"pinned_decisions": f.decisions, "owner_directions": f.open_directions},
            "members": f.members, "unanswered_messages": f.unanswered_messages, "unresolved_ticket_handoffs": f.pending_handoffs,
            "responsible_roles": {"current_orchestrator": cur_orch, "transfer_role": "coordinator"}
        },
        "missing_information": missing, "edited": overrides.edited, "draft_summary": draft,
        "revalidation": {"expected_triage_revision": f.triage["revision"], "target_session_id": target.map(|t| t.session_id.as_str()), "target_generation": target.map(|t| t.authorization_generation), "target_eligible": target_eligible, "target_ineligible_reason": target_reason, "prepare_digest": digest},
        "authority_boundaries": {"transfers_ticket_claim": false, "transfers_triage_orchestration": true, "copies_holder_token": false, "infers_process_shutdown": false, "transfers_approval": false},
        "recommended_action": {"tool": "triage_orchestrate", "note": "Finish or take over Triage orchestration separately from individual ticket claims.", "arguments": {"project_id": project, "triage_id": f.triage["id"], "expected_revision": f.triage["revision"], "action": "takeover"}}
    });
    strip_credentials(&mut out);
    Ok(out)
}

fn evaluate_target(target: Option<&TargetSessionInfo>, current_holder: Option<&str>, policy: &Value, role: &str) -> (bool, Option<&'static str>) {
    let Some(t) = target else { return (false, Some("target_session_not_selected")); };
    if current_holder == Some(t.session_id.as_str()) { return (false, Some("target_is_current_holder")); }
    if t.ended || !matches!(t.state.as_str(), "active" | "connected") { return (false, Some("target_session_ended_or_inactive")); }
    if !t.grant_active { return (false, Some("target_session_grant_revoked")); }
    let allowed = policy["roles"][role]["providers"].as_array().is_none_or(|ps| ps.iter().any(|p| p.as_str() == Some(t.provider.as_str())));
    if !allowed { return (false, Some("target_provider_not_eligible_by_policy")); }
    (true, None)
}

fn collect_ticket_missing(f: &TicketHandoffFacts, completed: Option<&str>, remaining: &[String], artifacts: &[Value], target: Option<&TargetSessionInfo>) -> Vec<&'static str> {
    let mut missing = Vec::new();
    if f.attempt.is_none() { missing.push("no_active_claim"); }
    if f.latest_checkpoint.is_none() { missing.push("no_checkpoint_recorded"); }
    if completed.is_none() { missing.push("completed_work_missing"); }
    if remaining.is_empty() { missing.push("remaining_steps_unspecified"); }
    if f.held_files.is_empty() && f.held_lanes.is_empty() { missing.push("no_held_paths_declared"); }
    if artifacts.is_empty() { missing.push("no_artifact_references"); }
    if target.is_none() { missing.push("target_session_not_selected"); }
    missing
}

fn format_ticket_summary(f: &TicketHandoffFacts, completed: Option<&str>, remaining: &[String], next_step: Option<&str>, missing: &[&str], notes: Option<&str>) -> String {
    let mut lines = vec![format!("Handoff for {} {:?} (rev {})", f.ticket.key, f.ticket.title, f.ticket.revision), format!("Completed: {}", completed.unwrap_or("[missing]"))];
    if let Some(next) = next_step { lines.push(format!("Next step: {next}")); }
    lines.push(if remaining.is_empty() { "Remaining steps: [missing]".into() } else { format!("Remaining steps: {}", remaining.join("; ")) });
    if !f.findings.is_empty() { lines.push(format!("Unresolved findings: {}", f.findings.len())); }
    if !f.held_files.is_empty() || !f.held_lanes.is_empty() { lines.push(format!("Held reservations: {} file(s), {} lane(s)", f.held_files.len(), f.held_lanes.len())); }
    if !f.unanswered_messages.is_empty() || !f.pending_requests.is_empty() { lines.push(format!("Unanswered: {} message(s), {} pending request(s)", f.unanswered_messages.len(), f.pending_requests.len())); }
    if let Some(extra) = notes { lines.push(format!("Notes: {extra}")); }
    if !missing.is_empty() { lines.push(format!("Missing info: {}", missing.join(", "))); }
    lines.join("\n")
}

fn build_ticket_revalidation(f: &TicketHandoffFacts, target: Option<&TargetSessionInfo>, target_eligible: bool, target_reason: Option<&'static str>, draft: &str) -> Result<Value, ReadError> {
    let digest = Digest::canonical(&json!([f.ticket.id, f.ticket.revision, f.attempt.as_ref().map(|a| (&a.id, a.revision)), target.map(|t| (&t.session_id, t.authorization_generation)), draft])).map_err(checklist_store_core::Error::from)?.to_string();
    Ok(json!({
        "expected_revision": f.ticket.revision, "expected_attempt_id": f.attempt.as_ref().map(|a| a.id.as_str()),
        "expected_attempt_revision": f.attempt.as_ref().map(|a| a.revision), "target_session_id": target.map(|t| t.session_id.as_str()),
        "expected_target_generation": target.map(|t| t.authorization_generation), "target_workspace_id": target.and_then(|t| t.workspace_id.as_deref()),
        "target_actor_display": target.and_then(|t| t.actor_display.as_deref()), "target_eligible": target_eligible,
        "target_ineligible_reason": target_reason, "prepare_digest": digest
    }))
}

fn build_lifecycle(active_attempt_id: Option<&str>, handoffs: &[Value], takeovers: &[Value]) -> Value {
    let pending: Vec<&Value> = handoffs.iter().filter(|h| h["state"] == "offered").collect();
    let stale: Vec<&Value> = pending.iter().copied().filter(|h| h["stale"] == true).collect();
    let latest_handoff = handoffs.first();
    let latest_takeover = takeovers.first();
    let takeover_is_latest = latest_takeover.is_some_and(|tk| {
        let tk_at = tk["created_at"].as_str().unwrap_or("");
        latest_handoff.is_none_or(|h| {
            let h_at = h["created_at"].as_str().unwrap_or("");
            tk_at > h_at
                || (tk_at == h_at
                    && active_attempt_id.is_some_and(|aid| tk["attempt_id"].as_str() == Some(aid)))
                || (h["state"] == "accepted"
                    && active_attempt_id.is_some_and(|aid| tk["attempt_id"].as_str() == Some(aid)))
        })
    });
    let current_state = if !pending.is_empty() {
        "proposed_transfer"
    } else if takeover_is_latest {
        "takeover"
    } else if latest_handoff.is_some_and(|h| h["state"] == "accepted") {
        "accepted_transfer"
    } else if latest_handoff.is_some_and(|h| h["state"] == "withdrawn") {
        "withdrawn_transfer"
    } else if latest_takeover.is_some() {
        "takeover"
    } else {
        "none"
    };
    json!({"current_transfer_state": current_state, "pending_offers": pending, "stale_offers": stale, "recent_handoffs": handoffs, "recent_takeovers": takeovers})
}

fn build_offer_action(project: &str, f: &TicketHandoffFacts, target: Option<&TargetSessionInfo>, target_eligible: bool, draft: &str) -> Value {
    let (Some(attempt), Some(t)) = (f.attempt.as_ref(), target) else { return Value::Null; };
    if !target_eligible || attempt.phase != "implementation" { return Value::Null; }
    json!({
        "tool": "work_handoff_offer", "requires_holder_credential": true,
        "arguments": {"project_id": project, "attempt_id": attempt.id, "expected_revision": f.ticket.revision, "expected_attempt_revision": attempt.revision, "target_session_id": t.session_id, "expected_target_generation": t.authorization_generation, "summary": draft}
    })
}
