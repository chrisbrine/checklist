//! Member eligibility and reviewer-independence classification for `triage_parallel_suggest` (CL-655).

use super::db::{CandidateSessionRow, ContributorRow, OpenReviewInfo, SuggestDb, SuggestMemberRow};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};

pub(super) struct EligibleCandidate {
    pub task_id: String,
    pub key: String,
    pub title: String,
    pub phase: &'static str,
    pub priority: String,
    pub eligible_reviewers: Vec<String>,
    pub ordering_preds: Vec<String>,
    pub ordering_notes: Vec<String>,
}

#[derive(Default)]
pub(super) struct ClassifiedMembers {
    pub eligible: Vec<EligibleCandidate>,
    pub excluded: Vec<Value>,
    pub blocked_pickup: Vec<Value>,
    pub ordering_preferences: Vec<Value>,
    pub blocked_reviewers: Vec<Value>,
    pub accepted_closed: Vec<Value>,
}

pub(super) fn classify_members(
    loaded: &SuggestDb,
    prereqs: &HashMap<String, Vec<Value>>,
    requested_reviewers: Option<&[String]>,
) -> ClassifiedMembers {
    let mut out = ClassifiedMembers::default();
    if loaded.triage.archived {
        for m in &loaded.members {
            push_excluded(&mut out.excluded, m, "triage_archived", "Triage is archived; no new dispatch suggested.");
        }
        return out;
    }
    for m in &loaded.members {
        let pr = prereqs.get(&m.task_id).map_or(&[][..], Vec::as_slice);
        classify_one(loaded, m, pr, requested_reviewers, &mut out);
    }
    out
}

fn classify_one(
    loaded: &SuggestDb,
    m: &SuggestMemberRow,
    prereqs: &[Value],
    requested_reviewers: Option<&[String]>,
    out: &mut ClassifiedMembers,
) {
    let open_reqs = loaded.open_reviews.get(&m.task_id).map_or(&[][..], Vec::as_slice);
    let latest_v = loaded.latest_verdicts.get(&m.task_id);
    if is_accepted_closed(m, open_reqs, latest_v) {
        let reason = "Accepted work stays closed; sibling failures never reopen it.";
        out.accepted_closed.push(json!({
            "task_id": m.task_id, "key": m.key, "title": m.title,
            "status_category": m.status_category, "rework_required": false, "reason": reason
        }));
        push_excluded(&mut out.excluded, m, "accepted_closed", reason);
        return;
    }
    if m.status_category == "review" || !open_reqs.is_empty() {
        classify_review_member(loaded, m, open_reqs, requested_reviewers, out);
        return;
    }
    classify_impl_member(m, prereqs, out);
}

fn is_accepted_closed(
    m: &SuggestMemberRow,
    open_reqs: &[OpenReviewInfo],
    latest_v: Option<&super::db::VerdictInfo>,
) -> bool {
    if m.status_category == "done" {
        return true;
    }
    open_reqs.is_empty()
        && m.current_manifest_id.is_some()
        && latest_v.is_some_and(|v| v.verdict == "pass" && m.current_manifest_id.as_deref() == Some(v.manifest_id.as_str()))
}

fn classify_review_member(
    loaded: &SuggestDb,
    m: &SuggestMemberRow,
    open_reqs: &[OpenReviewInfo],
    requested_reviewers: Option<&[String]>,
    out: &mut ClassifiedMembers,
) {
    let Some(req) = open_reqs.iter().find(|r| r.gate != "human_approval" && r.reviewer_session_id.is_none()) else {
        let reason = if open_reqs.is_empty() {
            "Ticket is in review status with no open review request."
        } else if open_reqs.iter().any(|r| r.gate == "human_approval") {
            "Waiting for owner human_approval gate."
        } else {
            "Review request is already claimed by an active reviewer."
        };
        push_excluded(&mut out.excluded, m, "review_not_claimable", reason);
        return;
    };
    let policy = checklist_store_projects::effective_policy(&loaded.policy, &m.kind);
    let allowed_providers: Option<Vec<&str>> = policy["roles"]["reviewer"]["providers"]
        .as_array()
        .or_else(|| policy["allowed_providers"].as_array())
        .map(|arr| arr.iter().filter_map(Value::as_str).collect());
    let contribs = loaded.contributors.get(&req.manifest_id).map_or(&[][..], Vec::as_slice);
    let (eligible, blocked) =
        evaluate_reviewers(&loaded.sessions, requested_reviewers, contribs, allowed_providers.as_deref());
    if eligible.is_empty() {
        let reason = "No independent eligible reviewer available for this manifest.";
        out.blocked_reviewers.push(json!({
            "task_id": m.task_id, "key": m.key, "review_request_id": req.review_request_id,
            "manifest_id": req.manifest_id, "gate": req.gate, "reason": reason,
            "blocked_candidates": blocked
        }));
        push_excluded(&mut out.excluded, m, "blocked_reviewer", reason);
        return;
    }
    out.eligible.push(EligibleCandidate {
        task_id: m.task_id.clone(), key: m.key.clone(), title: m.title.clone(),
        phase: "review", priority: m.priority.clone(), eligible_reviewers: eligible,
        ordering_preds: Vec::new(), ordering_notes: Vec::new(),
    });
}

fn evaluate_reviewers(
    sessions: &[CandidateSessionRow],
    requested: Option<&[String]>,
    contribs: &[ContributorRow],
    allowed_providers: Option<&[&str]>,
) -> (Vec<String>, Vec<Value>) {
    let mut eligible = Vec::new();
    let mut blocked = Vec::new();
    for s in sessions {
        match reviewer_block_reason(s, contribs, allowed_providers) {
            Some(reason) => blocked.push(json!({"session_id": s.session_id, "reason": reason})),
            None => eligible.push(s.session_id.clone()),
        }
    }
    if let Some(req_ids) = requested {
        let known: BTreeSet<&str> = sessions.iter().map(|s| s.session_id.as_str()).collect();
        for sid in req_ids.iter().filter(|id| !known.contains(id.as_str())) {
            blocked.push(json!({"session_id": sid, "reason": "session_unavailable_or_unauthorized"}));
        }
    }
    (eligible, blocked)
}

fn reviewer_block_reason(
    s: &CandidateSessionRow,
    contribs: &[ContributorRow],
    allowed_providers: Option<&[&str]>,
) -> Option<&'static str> {
    if !s.can_review {
        return Some("session_unavailable_or_unauthorized");
    }
    if let Some(allowed) = allowed_providers
        && !allowed.contains(&s.provider.as_str())
    {
        return Some("provider_disallowed_by_policy");
    }
    let matches_contrib = contribs.iter().any(|c| {
        c.principal.as_deref() == Some(s.principal.as_str())
            || c.session_id.as_deref() == Some(s.session_id.as_str())
            || same_native_conversation(c, s)
    });
    matches_contrib.then_some("contributor_independence_required")
}

fn same_native_conversation(c: &ContributorRow, s: &CandidateSessionRow) -> bool {
    let (Some(cc), Some(sc)) = (c.native_conversation_id.as_deref(), s.native_conversation_id.as_deref()) else {
        return false;
    };
    cc == sc
        && (c.native_subagent_id.is_none()
            || s.native_subagent_id.is_none()
            || c.native_subagent_id == s.native_subagent_id)
}

fn classify_impl_member(m: &SuggestMemberRow, prereqs: &[Value], out: &mut ClassifiedMembers) {
    if m.active_attempt_id.is_some() || m.status_category == "active" {
        push_excluded(&mut out.excluded, m, "already_active", "Already claimed and in progress.");
        return;
    }
    if m.status_category != "queued" || m.assigned_owner {
        let reason = if m.assigned_owner { "Assigned to project owner." } else { "Ticket status is not queued for pickup." };
        push_excluded(&mut out.excluded, m, "status_ineligible", reason);
        return;
    }
    if m.readiness == "draft" || m.pending_blocking_requests > 0 {
        let reason = if m.readiness == "draft" { "Draft ticket requires refinement before pickup." } else { "Blocked by pending owner request." };
        out.blocked_pickup.push(json!({"task_id": m.task_id, "key": m.key, "reason": reason}));
        push_excluded(&mut out.excluded, m, "blocked_pickup", reason);
        return;
    }
    let req_blockers: Vec<&Value> = prereqs.iter().filter(|p| p["required"] == true && p["satisfied"] != true).collect();
    if !req_blockers.is_empty() {
        let keys: Vec<&str> = req_blockers.iter().filter_map(|p| p["key"].as_str()).collect();
        let reason = format!("Blocked by required prerequisite(s): {}.", keys.join(", "));
        out.blocked_pickup.push(json!({"task_id": m.task_id, "key": m.key, "blockers": req_blockers, "reason": reason}));
        push_excluded(&mut out.excluded, m, "blocked_pickup", &reason);
        return;
    }
    let (ordering_preds, ordering_notes) = collect_ordering_preferences(m, prereqs, &mut out.ordering_preferences);
    out.eligible.push(EligibleCandidate {
        task_id: m.task_id.clone(), key: m.key.clone(), title: m.title.clone(),
        phase: "implementation", priority: m.priority.clone(), eligible_reviewers: Vec::new(),
        ordering_preds, ordering_notes,
    });
}

fn collect_ordering_preferences(
    m: &SuggestMemberRow,
    prereqs: &[Value],
    out_prefs: &mut Vec<Value>,
) -> (Vec<String>, Vec<String>) {
    let mut preds = Vec::new();
    let mut notes = Vec::new();
    for p in prereqs.iter().filter(|p| p["required"] == false && p["satisfied"] != true) {
        let pk = p["key"].as_str().unwrap_or("prerequisite");
        let pid = p["task_id"].as_str().unwrap_or_default().to_owned();
        let note = format!("Ordering preference after {pk} (non-blocking).");
        preds.push(pid);
        notes.push(note.clone());
        out_prefs.push(json!({
            "task_id": m.task_id, "key": m.key, "preferred_after_task_id": p["task_id"],
            "preferred_after_key": pk, "blocks_pickup": false, "reason": note
        }));
    }
    (preds, notes)
}

fn push_excluded(excluded: &mut Vec<Value>, m: &SuggestMemberRow, category: &str, reason: &str) {
    excluded.push(json!({
        "task_id": m.task_id, "key": m.key, "title": m.title,
        "status_category": m.status_category, "category": category, "reason": reason
    }));
}
