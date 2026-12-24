//! Read-only Triage `work_resume` assembly (CL-645).

mod db;

use super::state::{TriageStateInput, classify_triage};
use super::ticket_queries::load_requests_for_tasks;
use super::{ResumeCaller, ResumeQuery, project_context_view};
use checklist_store_projects::ReadError;
use checklist_store_projects::context::pins;
use db::{
    MemberRow, OrchRow, TriageRow, load_members, load_orchestrations, load_triage,
    load_triage_directions, load_triage_evidence, load_triage_notes,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;

struct TriageFacts {
    settings: Value,
    triage: TriageRow,
    orchs: Vec<OrchRow>,
    members: Vec<MemberRow>,
    new_directions: Vec<Value>,
    missed_notes: Vec<Value>,
    pending_requests: Vec<Value>,
    answered_requests: Vec<Value>,
    evidence_refs: Vec<Value>,
}

pub(super) async fn read_triage_resume(
    db: &mut PgConnection,
    caller: ResumeCaller<'_>,
    query: ResumeQuery<'_>,
    triage_id: &str,
) -> Result<Value, ReadError> {
    let settings = checklist_store_projects::project(db, query.project_id).await?;
    let triage = load_triage(db, query.project_id, triage_id).await?;
    let orchs = load_orchestrations(db, query.project_id, &triage.id).await?;
    let members = load_members(db, query.project_id, &triage.id).await?;
    let task_ids: Vec<String> = members.iter().map(|m| m.task_id.clone()).collect();
    let new_directions =
        load_triage_directions(db, query.project_id, &triage.id, &task_ids).await?;
    let missed_notes =
        load_triage_notes(db, query.project_id, &triage.id, &task_ids, caller).await?;
    let (pending_requests, answered_requests) =
        load_requests_for_tasks(db, query.project_id, &task_ids, true).await?;
    let evidence_refs = load_triage_evidence(db, query.project_id, &task_ids).await?;
    let facts = TriageFacts {
        settings,
        triage,
        orchs,
        members,
        new_directions,
        missed_notes,
        pending_requests,
        answered_requests,
        evidence_refs,
    };
    assemble_triage_reply(caller, query, &facts)
}

fn summarize_members(
    members: &[MemberRow],
    caller_session: &str,
) -> (BTreeMap<String, usize>, usize, Vec<Value>, Vec<Value>) {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut open_members = 0usize;
    let mut waiting = Vec::new();
    let views = members
        .iter()
        .map(|m| {
            *counts.entry(m.status_category.clone()).or_default() += 1;
            if !matches!(m.status_category.as_str(), "done" | "canceled") {
                open_members += 1;
            }
            if m.waiting_for_resource.is_some()
                || m.status_category == "blocked"
                || m.pending_requests > 0
            {
                waiting.push(json!({
                    "task_id": m.task_id, "key": m.key, "title": m.title,
                    "status_category": m.status_category,
                    "waiting_for_resource": m.waiting_for_resource,
                    "pending_requests": m.pending_requests
                }));
            }
            json!({
                "task_id": m.task_id, "key": m.key, "title": m.title, "revision": m.revision,
                "status_category": m.status_category, "readiness": m.readiness,
                "active_attempt_id": m.active_attempt_id, "holder_session_id": m.holder_session_id,
                "holder_is_caller": m.holder_session_id.as_deref() == Some(caller_session),
                "waiting_for_resource": m.waiting_for_resource,
                "open_findings": m.open_findings, "pending_requests": m.pending_requests
            })
        })
        .collect();
    (counts, open_members, waiting, views)
}

fn assemble_triage_reply(
    caller: ResumeCaller<'_>,
    query: ResumeQuery<'_>,
    f: &TriageFacts,
) -> Result<Value, ReadError> {
    let active = f.orchs.iter().find(|o| o.ended_at.is_none());
    let previous = f.orchs.iter().find(|o| o.ended_at.is_some());
    let (counts, open_members, waiting_tickets, member_views) =
        summarize_members(&f.members, caller.session_id);
    let class = classify_triage(&TriageStateInput {
        project_id: query.project_id,
        triage_id: &f.triage.id,
        triage_revision: f.triage.revision,
        archived: f.triage.archived || f.settings["archived"] == true,
        open_members,
        total_members: f.members.len(),
        caller_session: caller.session_id,
        caller_generation: caller.generation,
        active_session: active.map(|o| o.session_id.as_str()),
        active_generation: active.map(|o| o.authorization_generation),
        active_state: active.map(|o| o.state.as_str()),
        connection_current: active.is_some_and(|o| o.connection_current),
        had_previous: previous.is_some(),
        missed_notes: &f.missed_notes,
    });
    let policy_rev = f.settings["policy_revision"].as_i64().unwrap_or(1);
    let changed_inputs = build_changed_inputs(query, f, active, policy_rev);
    let mut reply = json!({
        "mode": "triage", "read_only": true, "project_id": query.project_id,
        "resume_state": class.resume_state, "summary": class.summary,
        "target": {
            "kind": "triage", "id": f.triage.id, "key": f.triage.key, "name": f.triage.name,
            "revision": f.triage.revision, "archived": f.triage.archived, "plan": f.triage.plan,
            "purpose": f.triage.purpose, "member_count": f.members.len(), "policy_revision": policy_rev
        },
        "holder": {
            "current": active.map(|o| orch_view(o, caller.session_id)),
            "previous": previous.map(|o| orch_view(o, caller.session_id))
        },
        "claim_state": build_orch_state(active, caller),
        "scope": {"triage_id": f.triage.id, "key": f.triage.key, "member_count": f.members.len(), "member_counts_by_status": counts},
        "members": member_views, "relevant_decisions": pins(&f.settings)?,
        "new_directions": f.new_directions, "missed_notes": f.missed_notes,
        "pending_requests": f.pending_requests, "answered_requests": f.answered_requests,
        "evidence_refs": f.evidence_refs, "waiting_tickets": waiting_tickets,
        "changed_inputs": changed_inputs,
        "next_permitted_action": class.next_permitted_action,
        "recovery_actions": class.recovery_actions
    });
    if !caller.owner {
        reply["project"] = project_context_view(query.project_id, &f.settings, "work");
    }
    Ok(reply)
}

fn build_changed_inputs(
    query: ResumeQuery<'_>,
    f: &TriageFacts,
    active: Option<&OrchRow>,
    policy_rev: i64,
) -> Value {
    let rev_changed = query
        .expected_revision
        .is_some_and(|r| r != f.triage.revision);
    let pol_changed = query
        .expected_policy_revision
        .is_some_and(|r| r != policy_rev);
    let has_changes = rev_changed
        || pol_changed
        || !f.new_directions.is_empty()
        || !f.missed_notes.is_empty()
        || !f.answered_requests.is_empty();
    json!({
        "since_at": active.and_then(|o| o.last_checkpoint.as_deref().or(o.started_at.as_deref())),
        "has_changes": has_changes, "revision_changed": rev_changed, "policy_changed": pol_changed,
        "current_policy_revision": policy_rev, "context_revision": f.settings["context_revision"],
        "has_new_directions": !f.new_directions.is_empty(),
        "has_missed_notes": !f.missed_notes.is_empty(),
        "has_answered_requests": !f.answered_requests.is_empty()
    })
}

fn orch_view(o: &OrchRow, caller_session: &str) -> Value {
    json!({
        "orchestration_id": o.id, "orchestration_revision": o.revision,
        "session_id": o.session_id, "actor_display": o.actor_display,
        "authorization_generation": o.authorization_generation,
        "state": o.state, "started_at": o.started_at, "ended_at": o.ended_at,
        "progress": o.progress, "last_checkpoint_at": o.last_checkpoint,
        "is_caller": o.session_id == caller_session
    })
}

fn build_orch_state(active: Option<&OrchRow>, caller: ResumeCaller<'_>) -> Value {
    match active {
        Some(o) => json!({
            "state": o.state, "orchestration_id": o.id, "orchestration_revision": o.revision,
            "holder_is_caller": o.session_id == caller.session_id,
            "generation_matches": o.authorization_generation == caller.generation,
            "recovery_required": o.authorization_generation != caller.generation || !o.connection_current,
            "progress": o.progress, "last_checkpoint_at": o.last_checkpoint
        }),
        None => json!({
            "state": "unorchestrated", "orchestration_id": null, "orchestration_revision": null,
            "holder_is_caller": false, "generation_matches": false,
            "recovery_required": false, "progress": null, "last_checkpoint_at": null
        }),
    }
}
