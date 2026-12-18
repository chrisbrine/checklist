//! Concurrency budgeting and conflict-free wave packing for `triage_parallel_suggest` (CL-655).

use super::classify::{ClassifiedMembers, EligibleCandidate};
use checklist_store_tickets::coordination::reservations_preview::{PreviewEvaluation, ProposalInput};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct ConcurrencyBudget {
    pub effective_limit: usize,
    pub wave_limit: usize,
    pub policy_limit: Option<usize>,
    pub in_flight_active: usize,
    pub remaining_policy_capacity: Option<usize>,
    pub requested: Option<usize>,
    pub clamped_by_policy: bool,
    pub lane_capacities: BTreeMap<String, i64>,
}

pub(super) fn compute_budget(policy: &Value, requested: Option<usize>, in_flight_active: usize) -> ConcurrencyBudget {
    let lane_capacities: BTreeMap<String, i64> = policy["lane_capacities"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| v.as_i64().map(|n| (k.clone(), n)))
        .collect();
    let policy_limit = policy.get("max_parallel").and_then(Value::as_i64).filter(|&n| n >= 1).map(|n| n as usize);
    let remaining_policy_capacity = policy_limit.map(|cap| cap.saturating_sub(in_flight_active));
    let wave_limit = match (requested, policy_limit) {
        (Some(req), Some(cap)) => req.min(cap),
        (Some(req), None) => req,
        (None, Some(cap)) => cap,
        (None, None) => 4,
    };
    let effective_limit = remaining_policy_capacity.map_or(wave_limit, |rem| wave_limit.min(rem));
    let clamped_by_policy = policy_limit.is_some_and(|cap| {
        let rem = cap.saturating_sub(in_flight_active);
        requested.is_some_and(|r| r > rem) || (requested.is_none() && in_flight_active > 0)
    });
    ConcurrencyBudget {
        effective_limit,
        wave_limit,
        policy_limit,
        in_flight_active,
        remaining_policy_capacity,
        requested,
        clamped_by_policy,
        lane_capacities,
    }
}

pub(super) fn build_parallel_groups(
    classified: &mut ClassifiedMembers,
    proposals: &[ProposalInput],
    eval: Option<&PreviewEvaluation>,
    budget: &ConcurrencyBudget,
) -> (Vec<Value>, Vec<Value>, Vec<Value>, Option<String>) {
    let scope_known: BTreeMap<&str, bool> = proposals.iter().map(|p| (p.task_id.as_str(), p.scope_known)).collect();
    let conflicts = eval.map_or_else(Vec::new, |e| e.conflicts.clone());
    let missing_scopes = eval.map_or_else(Vec::new, |e| e.unknown_scopes.clone());
    let digest = eval.map(|e| e.reservation_digest.clone());
    let (active_blocked, pair_conflicts) = index_conflicts(&conflicts);
    let mut runnable = Vec::new();
    for c in std::mem::take(&mut classified.eligible) {
        if let Some(reason) = active_blocked.get(&c.task_id) {
            classified.excluded.push(json!({
                "task_id": c.task_id, "key": c.key, "title": c.title,
                "category": "active_resource_conflict", "reason": reason
            }));
        } else {
            runnable.push(c);
        }
    }
    runnable.sort_by_key(|c| (priority_rank(&c.priority), usize::from(!c.ordering_preds.is_empty()), c.key.clone()));
    if budget.effective_limit == 0 {
        for c in runnable {
            classified.excluded.push(json!({
                "task_id": c.task_id, "key": c.key, "title": c.title,
                "category": "concurrency_limit_reached",
                "reason": "Active in-flight tickets already meet project max_parallel limit."
            }));
        }
        return (Vec::new(), conflicts, missing_scopes, digest);
    }
    let groups = pack_waves(runnable, &pair_conflicts, &scope_known, (budget.effective_limit, budget.wave_limit));
    (groups, conflicts, missing_scopes, digest)
}

fn index_conflicts(conflicts: &[Value]) -> (BTreeMap<String, String>, BTreeSet<(String, String)>) {
    let mut active_blocked = BTreeMap::new();
    let mut pairs = BTreeSet::new();
    for c in conflicts {
        record_conflict(c, &mut active_blocked, &mut pairs);
    }
    (active_blocked, pairs)
}

fn record_conflict(
    c: &Value,
    active_blocked: &mut BTreeMap<String, String>,
    pairs: &mut BTreeSet<(String, String)>,
) {
    let src = c["source"].as_str().unwrap_or("");
    let reason = c["reason"].as_str().unwrap_or("Conflicting resource reservation.").to_owned();
    if src == "active_reservation" {
        if let Some(tid) = c["pair"][0].as_str() {
            active_blocked.entry(tid.to_owned()).or_insert(reason);
        }
        return;
    }
    if src == "aggregate_proposals" {
        add_participant_pairs(c, pairs);
        return;
    }
    if let (Some(a), Some(b)) = (c["pair"][0].as_str(), c["pair"][1].as_str()) {
        insert_pair(pairs, a, b);
    }
}

fn insert_pair(pairs: &mut BTreeSet<(String, String)>, a: &str, b: &str) {
    pairs.insert((a.to_owned(), b.to_owned()));
    pairs.insert((b.to_owned(), a.to_owned()));
}

fn add_participant_pairs(c: &Value, pairs: &mut BTreeSet<(String, String)>) {
    let Some(list) = c["participants"].as_array() else { return; };
    let cap = c["resource"]["capacity"].as_i64().unwrap_or(1) - c["resource"]["active_used"].as_i64().unwrap_or(0);
    let allow = usize::try_from(cap.max(1)).unwrap_or(1);
    let ids: Vec<&str> = list.iter().filter_map(Value::as_str).collect();
    for (idx, tid) in ids.iter().enumerate().skip(allow) {
        add_earlier_pairs(&ids[..idx], tid, pairs);
    }
}

fn add_earlier_pairs(earlier: &[&str], tid: &str, pairs: &mut BTreeSet<(String, String)>) {
    for &prev in earlier {
        insert_pair(pairs, prev, tid);
    }
}

fn pack_waves(
    mut remaining: Vec<EligibleCandidate>,
    pair_conflicts: &BTreeSet<(String, String)>,
    scope_known: &BTreeMap<&str, bool>,
    (first_limit, next_limit): (usize, usize),
) -> Vec<Value> {
    let mut groups = Vec::new();
    while !remaining.is_empty() {
        let cap = if groups.is_empty() { first_limit } else { next_limit };
        let (wave, deferred) = take_one_wave(remaining, pair_conflicts, cap);
        groups.push(format_wave(groups.len() + 1, &wave, scope_known));
        remaining = deferred;
    }
    groups
}

fn take_one_wave(
    remaining: Vec<EligibleCandidate>,
    pair_conflicts: &BTreeSet<(String, String)>,
    limit: usize,
) -> (Vec<EligibleCandidate>, Vec<EligibleCandidate>) {
    let mut wave: Vec<EligibleCandidate> = Vec::new();
    let mut deferred = Vec::new();
    for cand in remaining {
        let conflicts_wave = wave.iter().any(|w| pair_conflicts.contains(&(w.task_id.clone(), cand.task_id.clone())));
        let prefers_wave = wave.iter().any(|w| {
            cand.ordering_preds.contains(&w.task_id) || w.ordering_preds.contains(&cand.task_id)
        });
        if wave.len() < limit && !conflicts_wave && !prefers_wave {
            wave.push(cand);
        } else {
            deferred.push(cand);
        }
    }
    (wave, deferred)
}

fn format_wave(index: usize, wave: &[EligibleCandidate], scope_known: &BTreeMap<&str, bool>) -> Value {
    let mut has_unknown = false;
    let members: Vec<Value> = wave
        .iter()
        .map(|c| format_wave_member(c, scope_known, &mut has_unknown))
        .collect();
    let reason = if has_unknown {
        "No confirmed dependency or resource conflict; one or more members lack declared file scopes."
    } else {
        "All members are pickup/review eligible with confirmed non-overlapping scopes."
    };
    json!({
        "group_index": index,
        "confirmed_conflict_free": !has_unknown,
        "has_unknown_scope": has_unknown,
        "reason": reason,
        "members": members
    })
}

fn format_wave_member(
    c: &EligibleCandidate,
    scope_known: &BTreeMap<&str, bool>,
    has_unknown: &mut bool,
) -> Value {
    let status = if c.phase == "review" {
        "review_read_only"
    } else if scope_known.get(c.task_id.as_str()).copied().unwrap_or(false) {
        "confirmed_safe"
    } else {
        *has_unknown = true;
        "unknown_scope"
    };
    json!({
        "task_id": c.task_id, "key": c.key, "title": c.title, "phase": c.phase,
        "priority": c.priority, "scope_status": status,
        "eligible_reviewers": c.eligible_reviewers, "ordering_notes": c.ordering_notes
    })
}

fn priority_rank(p: &str) -> u8 {
    match p {
        "urgent" => 0,
        "high" => 1,
        "normal" => 2,
        "low" => 3,
        _ => 4,
    }
}
