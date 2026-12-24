//! Read-only ticket `work_resume` assembly (CL-645).

mod db;

use super::state::{AttemptSnapshot, TicketStateInput, classify_ticket, holder_view};
use super::ticket_queries::{
    count_open_findings, load_evidence_refs, load_missed_notes, load_requests_for_tasks,
    load_waiting_tickets,
};
use super::{ResumeCaller, ResumeQuery, project_context_view};
use checklist_store_projects::ReadError;
use checklist_store_projects::checkpoint::load_open_directions;
use checklist_store_projects::context::{applicable_decisions, array, pins};
use db::{TicketRow, load_attempts, load_latest_checkpoint, load_scope, load_ticket};
use serde_json::{Value, json};
use sqlx::PgConnection;

struct TicketFacts {
    settings: Value,
    ticket: TicketRow,
    attempts: Vec<AttemptSnapshot>,
    scope: Value,
    last_checkpoint: Option<Value>,
    relevant_decisions: Vec<Value>,
    new_directions: Vec<Value>,
    missed_notes: Vec<Value>,
    pending_requests: Vec<Value>,
    answered_requests: Vec<Value>,
    evidence_refs: Vec<Value>,
    dependents: Vec<Value>,
    prerequisites: Vec<Value>,
    prereqs_ok: bool,
    open_findings: i64,
}

pub(super) async fn read_ticket_resume(
    db: &mut PgConnection,
    caller: ResumeCaller<'_>,
    query: ResumeQuery<'_>,
    task_id: &str,
) -> Result<Value, ReadError> {
    let facts = gather_ticket_facts(db, caller, query, task_id).await?;
    Ok(assemble_ticket_reply(caller, query, &facts))
}

async fn gather_ticket_facts(
    db: &mut PgConnection,
    caller: ResumeCaller<'_>,
    query: ResumeQuery<'_>,
    task_id: &str,
) -> Result<TicketFacts, ReadError> {
    let settings = checklist_store_projects::project(db, query.project_id).await?;
    let ticket = load_ticket(db, query.project_id, task_id).await?;
    let attempts = load_attempts(db, query.project_id, &ticket.id).await?;
    let (active, requested, previous) = select_attempts(&ticket, &attempts, query.attempt_id);
    let scope = load_scope(db, query.project_id, active.or(requested).or(previous)).await?;
    let last_checkpoint = load_latest_checkpoint(db, query.project_id, &ticket.id).await?;
    let tags = json!({"tag_ids": ticket.tag_ids});
    let relevant_decisions =
        applicable_decisions(pins(&settings)?, ticket.kind(), array(&tags, "tag_ids")?)?;
    load_ticket_activity(
        db,
        caller,
        query.project_id,
        (
            settings,
            ticket,
            attempts,
            scope,
            last_checkpoint,
            relevant_decisions,
        ),
    )
    .await
}

async fn load_ticket_activity(
    db: &mut PgConnection,
    caller: ResumeCaller<'_>,
    project_id: &str,
    (settings, ticket, attempts, scope, last_checkpoint, relevant_decisions): (
        Value,
        TicketRow,
        Vec<AttemptSnapshot>,
        Value,
        Option<Value>,
        Vec<Value>,
    ),
) -> Result<TicketFacts, ReadError> {
    let new_directions = load_open_directions(db, project_id, &ticket.id).await?;
    let missed_notes = load_missed_notes(db, project_id, &ticket.id, caller).await?;
    let (pending_requests, answered_requests) =
        load_requests_for_tasks(db, project_id, std::slice::from_ref(&ticket.id), false).await?;
    let evidence_refs = load_evidence_refs(
        db,
        project_id,
        &ticket.id,
        ticket.current_manifest_id.as_deref(),
        last_checkpoint.as_ref(),
    )
    .await?;
    let (dependents, prerequisites, prereqs_ok) =
        load_waiting_tickets(db, project_id, &ticket.id).await?;
    let open_findings = count_open_findings(db, project_id, &ticket.id).await?;
    Ok(TicketFacts {
        settings,
        ticket,
        attempts,
        scope,
        last_checkpoint,
        relevant_decisions,
        new_directions,
        missed_notes,
        pending_requests,
        answered_requests,
        evidence_refs,
        dependents,
        prerequisites,
        prereqs_ok,
        open_findings,
    })
}

fn select_attempts<'a>(
    ticket: &TicketRow,
    attempts: &'a [AttemptSnapshot],
    attempt_id: Option<&str>,
) -> (
    Option<&'a AttemptSnapshot>,
    Option<&'a AttemptSnapshot>,
    Option<&'a AttemptSnapshot>,
) {
    let active = ticket
        .active_attempt_id
        .as_deref()
        .and_then(|aid| attempts.iter().find(|a| a.id == aid && a.state == "active"))
        .or_else(|| attempts.iter().find(|a| a.state == "active"));
    let requested = attempt_id.and_then(|aid| attempts.iter().find(|a| a.id == aid));
    let previous = attempts
        .iter()
        .find(|a| active.is_none_or(|cur| cur.id != a.id));
    (active, requested, previous)
}

fn assemble_ticket_reply(
    caller: ResumeCaller<'_>,
    query: ResumeQuery<'_>,
    f: &TicketFacts,
) -> Value {
    let (active, requested, previous) = select_attempts(&f.ticket, &f.attempts, query.attempt_id);
    let policy_rev = f.settings["policy_revision"].as_i64().unwrap_or(1);
    let class = classify_ticket(&TicketStateInput {
        project_id: query.project_id,
        task_id: &f.ticket.id,
        task_key: &f.ticket.key,
        task_revision: f.ticket.revision,
        status_category: &f.ticket.status_category,
        readiness: &f.ticket.readiness,
        archived: f.ticket.archived || f.settings["archived"] == true,
        trashed: f.ticket.trashed,
        assigned_owner: f.ticket.assigned_owner,
        superseded: f.ticket.disposition == "superseded",
        policy_revision: policy_rev,
        prereqs_satisfied: f.prereqs_ok,
        open_findings: f.open_findings,
        caller_session: caller.session_id,
        caller_generation: caller.generation,
        caller_epoch: caller.authority_epoch,
        incarnation: caller.identity.incarnation,
        active,
        requested,
        previous,
        missed_notes: &f.missed_notes,
    });
    let changed_inputs = build_changed_inputs(
        &f.settings,
        &f.ticket,
        active,
        f.last_checkpoint.as_ref(),
        query,
        (&f.new_directions, &f.missed_notes, &f.answered_requests),
    );
    let mut reply = json!({
        "mode": "ticket", "read_only": true, "project_id": query.project_id,
        "resume_state": class.resume_state, "summary": class.summary,
        "target": ticket_target_view(&f.ticket, policy_rev),
        "holder": {"current": active.map(|a| holder_view(a, caller.session_id)), "previous": previous.map(|a| holder_view(a, caller.session_id))},
        "claim_state": build_claim_state(active, caller, f.open_findings),
        "evidence_workspace": build_evidence_workspace(&f.ticket.id, active.or(requested), caller.session_id),
        "scope": f.scope, "last_checkpoint": f.last_checkpoint, "relevant_decisions": f.relevant_decisions,
        "new_directions": f.new_directions, "missed_notes": f.missed_notes,
        "pending_requests": f.pending_requests, "answered_requests": f.answered_requests, "evidence_refs": f.evidence_refs,
        "waiting_tickets": {"dependents": f.dependents, "prerequisites": f.prerequisites},
        "changed_inputs": changed_inputs, "next_permitted_action": class.next_permitted_action, "recovery_actions": class.recovery_actions
    });
    if !caller.owner {
        reply["project"] = project_context_view(query.project_id, &f.settings, f.ticket.kind());
    }
    reply
}

fn build_evidence_workspace(
    task_id: &str,
    candidate: Option<&AttemptSnapshot>,
    caller_session: &str,
) -> Value {
    let attempt_id = candidate
        .filter(|a| a.session_id.as_deref() == Some(caller_session))
        .map(|a| a.id.as_str());
    checklist_domain::evidence_workspace_baseline(task_id, attempt_id)
}

fn ticket_target_view(t: &TicketRow, policy_rev: i64) -> Value {
    json!({
        "kind": "ticket", "id": t.id, "key": t.key, "title": t.title, "task_kind": t.kind(), "tag_ids": t.tag_ids,
        "revision": t.revision, "acceptance_revision": t.acceptance_revision,
        "status": t.status_name, "status_category": t.status_category,
        "readiness": t.readiness, "priority": t.priority(),
        "epic_id": t.epic_id, "epic_key": t.epic_key, "policy_revision": policy_rev
    })
}

fn build_claim_state(
    active: Option<&AttemptSnapshot>,
    caller: ResumeCaller<'_>,
    findings: i64,
) -> Value {
    match active {
        Some(a) => json!({
            "state": a.state,
            "active_attempt_id": a.id,
            "attempt_revision": a.revision,
            "phase": a.phase,
            "holder_is_caller": a.session_id.as_deref() == Some(caller.session_id),
            "generation_matches": a.generation == Some(caller.generation),
            "store_generation_matches": a.incarnation == Some(caller.identity.incarnation)
                && a.authority_epoch == Some(caller.authority_epoch),
            "pending_policy_revision": a.details["pending_policy_revision"],
            "policy_authority_revoked": a.details["policy_authority_revoked"] == true,
            "waiting_for_resource": a.details["waiting_for_resource"],
            "last_checkpoint_at": a.details["last_checkpoint"],
            "open_findings": findings
        }),
        None => json!({
            "state": "unclaimed",
            "active_attempt_id": null,
            "attempt_revision": null,
            "phase": null,
            "holder_is_caller": false,
            "generation_matches": false,
            "store_generation_matches": true,
            "pending_policy_revision": null,
            "policy_authority_revoked": false,
            "waiting_for_resource": null,
            "last_checkpoint_at": null,
            "open_findings": findings
        }),
    }
}

fn build_changed_inputs(
    settings: &Value,
    ticket: &TicketRow,
    active: Option<&AttemptSnapshot>,
    checkpoint: Option<&Value>,
    query: ResumeQuery<'_>,
    (directions, notes, answered): (&[Value], &[Value], &[Value]),
) -> Value {
    let policy_rev = settings["policy_revision"].as_i64().unwrap_or(1);
    let pending_policy = active.and_then(|a| a.details["pending_policy_revision"].as_i64());
    let base_policy = query
        .expected_policy_revision
        .or_else(|| checkpoint.and_then(|c| c["policy_revision"].as_i64()))
        .or_else(|| active.and_then(|a| a.policy_revision))
        .unwrap_or(policy_rev);
    let policy_changed = pending_policy.is_some() || policy_rev != base_policy;
    let revision_changed = query
        .expected_revision
        .is_some_and(|r| r != ticket.revision);
    let since_at = checkpoint
        .and_then(|c| c["created_at"].as_str())
        .or_else(|| active.and_then(|a| a.started_at.as_deref()));
    let has_changes = revision_changed
        || policy_changed
        || !directions.is_empty()
        || !notes.is_empty()
        || !answered.is_empty();
    json!({
        "since_checkpoint_id": checkpoint.and_then(|c| c["checkpoint_id"].as_str()),
        "since_at": since_at,
        "has_changes": has_changes,
        "revision_changed": revision_changed,
        "policy_changed": policy_changed,
        "current_policy_revision": policy_rev,
        "pending_policy_revision": pending_policy,
        "acceptance_revision": ticket.acceptance_revision,
        "context_revision": settings["context_revision"],
        "brief_revision": settings["brief_revision"],
        "decisions_revision": settings["decisions_revision"],
        "has_new_directions": !directions.is_empty(),
        "has_missed_notes": !notes.is_empty(),
        "has_answered_requests": !answered.is_empty()
    })
}
