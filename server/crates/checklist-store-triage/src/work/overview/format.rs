//! Member projection, summary aggregation, and scoped-cursor delta logic for `triage_overview` (CL-653).

mod header;
use header::MemberFlags;
pub(super) use header::{MemberSummaryCounts, build_triage_header};

use super::db::{
    CheckpointRow, LatestVerdictRow, OpenReviewRow, OutstandingReplyRow, OverviewDb,
    OverviewMemberRow,
};
use super::delta::member_fingerprint;
use checklist_store_projects::ReadError;
use serde_json::{Value, json};

pub(super) fn build_member_view(
    m: &OverviewMemberRow,
    loaded: &OverviewDb,
    waits: (&[Value], &[Value], &[Value]),
    caller_session: &str,
    counts: &mut MemberSummaryCounts,
) -> Result<(Value, String, bool), ReadError> {
    let open_reqs = loaded
        .open_reviews
        .get(&m.task_id)
        .map_or(&[][..], Vec::as_slice);
    let latest_v = loaded.latest_verdicts.get(&m.task_id);
    let req_blockers: Vec<&Value> = waits
        .2
        .iter()
        .filter(|p| p["required"] == true && p["satisfied"] != true)
        .collect();
    let replies = loaded
        .replies
        .get(&m.task_id)
        .map_or(&[][..], Vec::as_slice);
    let deps = loaded.owner_deps.get(&m.task_id).map_or((0, 0, 0), |d| {
        (
            d.pending_requests,
            d.pending_blocking_requests,
            d.unresolved_directions,
        )
    });
    let flags = compute_member_flags(m, open_reqs, latest_v, (&req_blockers, waits.0, deps.1));
    counts.tally(m, &flags);
    let cp = loaded.checkpoints.get(&m.task_id);
    let next_role = next_responsible_role(
        m,
        open_reqs,
        (deps.1, deps.2),
        replies,
        cp.and_then(|c| c.next_responsible_role.as_deref()),
    );
    let mut view = build_member_json(
        m,
        loaded.orchestrator.is_none(),
        (open_reqs, latest_v, replies, cp),
        (waits.0, waits.1, &req_blockers),
        (deps, &flags, caller_session, next_role),
    );
    if loaded.replies_at_bound {
        view["outstanding_reply"]["complete"] = json!(false);
        view["outstanding_reply"]["continuation"] = json!({
            "tool":"history_list","arguments":{"project_id":loaded.project_id,"task_id":m.task_id}
        });
    }
    let prereqs: Vec<_> = waits
        .2
        .iter()
        .map(|item| (&item["task_id"], &item["required"], &item["satisfied"]))
        .collect();
    let fp = member_fingerprint(&json!([view, m.current_manifest_id, prereqs]))?;
    Ok((view, fp, flags.is_active))
}

fn compute_member_flags(
    m: &OverviewMemberRow,
    open_reqs: &[OpenReviewRow],
    latest_v: Option<&LatestVerdictRow>,
    (req_blockers, out_waits, blocking_req): (&[&Value], &[Value], i64),
) -> MemberFlags {
    let is_active = m.status_category == "active";
    let returned = is_returned_from_review(m, open_reqs, latest_v);
    let accepted = is_accepted(m, open_reqs, latest_v);
    let is_waiting = !req_blockers.is_empty()
        || !out_waits.is_empty()
        || m.waiting_for_resource.is_some()
        || blocking_req > 0;
    let pickup_eligible = m.status_category == "queued"
        && m.readiness == "ready"
        && req_blockers.is_empty()
        && m.active_attempt_id.is_none()
        && !m.assigned_owner;
    MemberFlags {
        is_active,
        is_waiting,
        returned,
        accepted,
        pickup_eligible,
    }
}

fn build_member_json(
    m: &OverviewMemberRow,
    is_plan: bool,
    (open_reqs, latest_v, replies, cp): (
        &[OpenReviewRow],
        Option<&LatestVerdictRow>,
        &[OutstandingReplyRow],
        Option<&CheckpointRow>,
    ),
    (out_waits, in_waits, req_blockers): (&[Value], &[Value], &[&Value]),
    ((pending_req, blocking_req, open_dirs), f, caller_session, next_role): (
        (i64, i64, i64),
        &MemberFlags,
        &str,
        &str,
    ),
) -> Value {
    json!({
        "task_id": m.task_id, "key": m.key, "title": m.title, "revision": m.revision,
        "epic_id": m.epic_id, "priority": m.priority.as_deref().unwrap_or("normal"),
        "readiness": m.readiness, "pickup_eligible": f.pickup_eligible,
        "status": {"id": m.status_id, "name": m.status_name, "category": m.status_category},
        "is_active_work": f.is_active,
        "membership_kind": membership_kind(is_plan, m, f.is_active, f.returned, f.accepted, f.is_waiting),
        "holder": build_holder(m, caller_session), "planned_assignee": build_planned_assignee(m),
        "last_meaningful_progress": cp.map(|c| json!({"checkpoint_id": c.checkpoint_id, "progress": c.progress, "next_step": c.next_step, "attempt_id": c.attempt_id, "recorded_at": c.created_at})),
        "review_gate": build_review_gate(m, open_reqs, latest_v, f.returned, f.accepted),
        "current_waits": {"coordination_waits": out_waits, "incoming_waits": in_waits, "resource_wait": m.waiting_for_resource, "prerequisite_blockers": req_blockers},
        "owner_dependency": {"has_pending_request": pending_req > 0, "pending_requests": pending_req, "pending_blocking_requests": blocking_req, "unresolved_directions": open_dirs},
        "outstanding_reply": {"count": replies.len(), "items": replies.iter().map(|r| json!({"message_id": r.message_id, "state": r.state, "responsible_role": r.responsible_role, "recipients": r.recipients})).collect::<Vec<_>>()},
        "next_responsible_role": next_role, "returned_from_review": f.returned,
        "accepted_gate_state": if m.status_category == "done" { "done" } else if f.accepted { "passed_held" } else { "none" },
        "changed_since_cursor": false
    })
}

fn build_holder(m: &OverviewMemberRow, caller_session: &str) -> Value {
    let Some(ref aid) = m.active_attempt_id else {
        return Value::Null;
    };
    json!({
        "attempt_id": aid, "attempt_revision": m.attempt_revision,
        "phase": m.attempt_phase, "state": m.attempt_state,
        "session_id": m.holder_session_id, "actor_display": m.holder_display,
        "provider": m.holder_provider, "authorization_generation": m.holder_generation,
        "is_caller": m.holder_session_id.as_deref() == Some(caller_session)
    })
}

fn build_planned_assignee(m: &OverviewMemberRow) -> Value {
    if m.assigned_owner {
        json!({"kind": "owner"})
    } else if let Some(ref sid) = m.assigned_session_id {
        json!({"kind": "agent", "session_id": sid})
    } else {
        Value::Null
    }
}

fn is_returned_from_review(
    m: &OverviewMemberRow,
    open_reqs: &[OpenReviewRow],
    latest_v: Option<&LatestVerdictRow>,
) -> bool {
    if !open_reqs.is_empty() || matches!(m.status_category.as_str(), "done" | "canceled" | "review")
    {
        return false;
    }
    latest_v.is_some_and(|v| {
        matches!(
            v.verdict.as_str(),
            "reject" | "evidence_missing" | "not_run"
        ) || (v.verdict == "blocked" && v.blocked_on.as_deref() == Some("implementation"))
    })
}

fn is_accepted(
    m: &OverviewMemberRow,
    open_reqs: &[OpenReviewRow],
    latest_v: Option<&LatestVerdictRow>,
) -> bool {
    if m.status_category == "done" {
        return true;
    }
    open_reqs.is_empty()
        && m.current_manifest_id.is_some()
        && latest_v.is_some_and(|v| {
            v.verdict == "pass" && m.current_manifest_id.as_deref() == Some(v.manifest_id.as_str())
        })
}

fn build_review_gate(
    m: &OverviewMemberRow,
    open_reqs: &[OpenReviewRow],
    latest_v: Option<&LatestVerdictRow>,
    returned: bool,
    accepted: bool,
) -> Value {
    let state = if accepted {
        "passed"
    } else if returned {
        "returned"
    } else if !open_reqs.is_empty() {
        if open_reqs.iter().any(|r| r.reviewer_session_id.is_some()) {
            "in_review"
        } else {
            "pending_claim"
        }
    } else if latest_v.is_some_and(|v| v.verdict == "blocked") {
        "blocked"
    } else {
        "none"
    };
    json!({
        "state": state,
        "open_blocking_findings": m.open_blocking_findings,
        "open_requests": open_reqs.iter().map(|r| json!({
            "review_request_id": r.review_request_id, "gate": r.gate,
            "state": r.state, "manifest_id": r.manifest_id, "reviewer_session_id": r.reviewer_session_id
        })).collect::<Vec<_>>(),
        "latest_verdict": latest_v.map(|v| json!({
            "review_id": v.review_id, "manifest_id": v.manifest_id, "gate": v.gate,
            "verdict": v.verdict, "blocked_on": v.blocked_on, "created_at": v.created_at
        }))
    })
}

fn next_responsible_role(
    m: &OverviewMemberRow,
    open_reqs: &[OpenReviewRow],
    (blocking_req, open_dirs): (i64, i64),
    replies: &[super::db::OutstandingReplyRow],
    cp_role: Option<&str>,
) -> &'static str {
    if matches!(m.status_category.as_str(), "done" | "canceled") {
        return "none";
    }
    if blocking_req > 0 || m.assigned_owner || open_reqs.iter().any(|r| r.gate == "human_approval")
    {
        return "owner";
    }
    if !open_reqs.is_empty() || m.status_category == "review" {
        return "reviewer";
    }
    if open_dirs > 0 {
        return "implementer";
    }
    let reply_role = replies.first().and_then(|r| r.responsible_role.as_deref());
    role_from_hint(reply_role.or(cp_role), m.readiness == "draft")
}

fn role_from_hint(hint: Option<&str>, is_draft: bool) -> &'static str {
    match hint {
        Some("owner") => "owner",
        Some("reviewer") => "reviewer",
        Some("triage_orchestrator" | "coordinator") => "coordinator",
        _ if is_draft => "coordinator",
        _ => "implementer",
    }
}

fn membership_kind(
    is_plan: bool,
    m: &OverviewMemberRow,
    is_active: bool,
    returned: bool,
    accepted: bool,
    is_waiting: bool,
) -> &'static str {
    if matches!(m.status_category.as_str(), "done" | "canceled") {
        return "closed";
    }
    if is_active {
        return "active_work";
    }
    if m.status_category == "review" {
        return "in_review";
    }
    if accepted {
        return "accepted";
    }
    if returned {
        return "returned";
    }
    if is_waiting {
        return "waiting";
    }
    if is_plan {
        "plan_member"
    } else {
        "queued_member"
    }
}
