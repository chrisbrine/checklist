//! Read-only parallel dispatch suggestions for one Triage (`triage_parallel_suggest`, CL-655).

mod classify;
mod db;
mod group;

use checklist_domain::identity::identifier_valid;
use checklist_store_projects::{Fault, ReadError, checkpoint::invalid};
use checklist_store_tickets::coordination::reservations_preview::{
    ProposalInput, evaluate_proposals, parse_proposal,
};
use classify::{ClassifiedMembers, classify_members};
use db::{SuggestDb, load_suggest_db};
use group::{ConcurrencyBudget, build_parallel_groups, compute_budget};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;

struct SuggestArgs<'a> {
    triage_id: &'a str,
    expected_triage_revision: Option<i64>,
    expected_policy_revision: Option<i64>,
    expected_task_revisions: BTreeMap<String, i64>,
    proposed_scopes: BTreeMap<String, ProposalInput>,
    candidate_reviewers: Option<Vec<String>>,
    max_parallel: Option<usize>,
}

/// Rank currently eligible tickets for a Triage into conflict-free parallel groups.
/// Grants no authority, creates no claims, launches no sessions, and never overrides policy.
pub(crate) async fn read_parallel_suggest(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    caller: super::overview::OverviewCaller<'_>,
) -> Result<Value, ReadError> {
    let parsed = parse_args(args)?;
    let loaded = load_suggest_db(db, project, parsed.triage_id, parsed.candidate_reviewers.as_deref()).await?;
    let wants_impact = args.get("impact_task_ids").is_some();
    if loaded.truncated && wants_impact {
        return Ok(member_limit_response(project, &loaded));
    }
    let stale_fields = collect_stale_fields(&parsed, &loaded);
    if !stale_fields.is_empty() {
        return Ok(stale_response(project, &loaded, stale_fields));
    }
    let task_ids: Vec<&str> = loaded.members.iter().map(|m| m.task_id.as_str()).collect();
    let prereqs = checklist_store_tickets::prerequisites_many(db, project, &task_ids).await?;
    let in_flight = in_flight_count(&loaded);
    let budget = compute_budget(&loaded.policy, parsed.max_parallel, in_flight);
    let mut classified = classify_members(&loaded, &prereqs, parsed.candidate_reviewers.as_deref());
    let mut impl_proposals = build_impl_proposals(&classified, &parsed.proposed_scopes);
    let eval = if impl_proposals.is_empty() {
        None
    } else {
        Some(evaluate_proposals(db, project, &mut impl_proposals).await?)
    };
    let (groups, conflicts, missing_scopes, digest) =
        build_parallel_groups(&mut classified, &impl_proposals, eval.as_ref(), &budget);
    let mut response = final_response(project, &loaded, &budget, &classified, (groups, conflicts, missing_scopes, digest));
    if wants_impact {
        let input = checklist_store_impact::Snapshot {
            caller, project, policy: &loaded.policy, members: task_ids,
            capacity: budget.effective_limit > 0 && !loaded.triage.archived,
        };
        response["impact"] = checklist_store_impact::preview(db, input, args).await?;
    }
    Ok(response)
}

fn in_flight_count(loaded: &SuggestDb) -> usize {
    loaded.members.iter().filter(|m| m.active_attempt_id.is_some() || m.status_category == "active").count()
}

fn member_limit_response(project: &str, loaded: &SuggestDb) -> Value {
    json!({
        "read_only": true, "grants_authority": false, "claims_created": 0,
        "assignments_changed": 0, "sessions_launched": 0, "overrides_project_policy": false,
        "project_id": project, "triage_id": loaded.triage.id, "triage_key": loaded.triage.key,
        "suggested_groups": [], "excluded": [], "blocked_pickup": [],
        "ordering_preferences": [], "missing_scope_information": [],
        "blocked_reviewers": [], "accepted_closed": [], "conflicts": [],
        "impact": {"complete": false, "reason": "member_limit", "direct": [], "grants_authority": false}
    })
}

fn parse_args(args: &Value) -> Result<SuggestArgs<'_>, Fault> {
    let triage_id = args
        .get("triage_id")
        .and_then(Value::as_str)
        .filter(|s| identifier_valid(s))
        .ok_or_else(|| invalid("triage_id", "valid triage ID or key"))?;
    let expected_triage_revision = opt_pos_i64(args, "expected_triage_revision")?;
    let expected_policy_revision = opt_pos_i64(args, "expected_policy_revision")?;
    let expected_task_revisions = parse_task_revisions(args.get("expected_task_revisions"))?;
    let proposed_scopes = parse_proposed_scopes(args.get("proposed_scopes"))?;
    let candidate_reviewers = parse_candidate_reviewers(args.get("candidate_reviewers"))?;
    let max_parallel = parse_max_parallel(args.get("max_parallel"))?;
    Ok(SuggestArgs {
        triage_id,
        expected_triage_revision,
        expected_policy_revision,
        expected_task_revisions,
        proposed_scopes,
        candidate_reviewers,
        max_parallel,
    })
}

fn collect_stale_fields(args: &SuggestArgs<'_>, loaded: &SuggestDb) -> Vec<Value> {
    let mut stale = Vec::new();
    if let Some(exp) = args.expected_triage_revision
        && exp != loaded.triage.revision
    {
        stale.push(json!({"field": "expected_triage_revision", "expected": exp, "actual": loaded.triage.revision}));
    }
    if let Some(exp) = args.expected_policy_revision
        && exp != loaded.triage.policy_revision
    {
        stale.push(json!({"field": "expected_policy_revision", "expected": exp, "actual": loaded.triage.policy_revision}));
    }
    let rev_map: BTreeMap<&str, i64> = loaded.members.iter().map(|m| (m.task_id.as_str(), m.revision)).collect();
    for (tid, exp) in &args.expected_task_revisions {
        match rev_map.get(tid.as_str()) {
            Some(&actual) if actual != *exp => {
                stale.push(json!({"field": "expected_task_revisions", "task_id": tid, "expected": exp, "actual": actual}));
            }
            None => {
                stale.push(json!({"field": "expected_task_revisions", "task_id": tid, "expected": exp, "actual": Value::Null, "reason": "task_not_in_triage"}));
            }
            _ => {}
        }
    }
    stale
}

fn stale_response(project: &str, loaded: &SuggestDb, stale_fields: Vec<Value>) -> Value {
    let task_revisions: BTreeMap<&str, i64> =
        loaded.members.iter().map(|m| (m.task_id.as_str(), m.revision)).collect();
    json!({
        "read_only": true, "grants_authority": false,
        "claims_created": 0, "assignments_changed": 0, "sessions_launched": 0, "overrides_project_policy": false,
        "stale_inputs": true, "refresh_required": true, "stale_fields": stale_fields,
        "project_id": project, "triage_id": loaded.triage.id, "triage_key": loaded.triage.key,
        "current_revisions": {
            "triage_revision": loaded.triage.revision,
            "policy_revision": loaded.triage.policy_revision,
            "task_revisions": task_revisions
        },
        "suggested_groups": [], "excluded": [], "blocked_pickup": [],
        "ordering_preferences": [], "missing_scope_information": [],
        "blocked_reviewers": [], "accepted_closed": [], "conflicts": []
    })
}

fn build_impl_proposals(
    classified: &ClassifiedMembers,
    scopes: &BTreeMap<String, ProposalInput>,
) -> Vec<ProposalInput> {
    classified
        .eligible
        .iter()
        .filter(|c| c.phase == "implementation")
        .map(|c| {
            scopes
                .get(&c.task_id)
                .cloned()
                .unwrap_or_else(|| ProposalInput::unknown_scope(c.task_id.clone(), Some(c.key.clone())))
        })
        .collect()
}

fn final_response(
    project: &str,
    loaded: &SuggestDb,
    budget: &ConcurrencyBudget,
    classified: &ClassifiedMembers,
    (groups, conflicts, missing_scopes, digest): (Vec<Value>, Vec<Value>, Vec<Value>, Option<String>),
) -> Value {
    json!({
        "read_only": true, "grants_authority": false,
        "claims_created": 0, "assignments_changed": 0, "sessions_launched": 0,
        "overrides_project_policy": false,
        "stale_inputs": false, "refresh_required": false, "stale_fields": [],
        "project_id": project, "triage_id": loaded.triage.id, "triage_key": loaded.triage.key,
        "triage_revision": loaded.triage.revision, "policy_revision": loaded.triage.policy_revision,
        "reservation_digest": digest,
        "concurrency": {
            "effective_limit": budget.effective_limit,
            "wave_limit": budget.wave_limit,
            "policy_limit": budget.policy_limit,
            "in_flight_active": budget.in_flight_active,
            "remaining_policy_capacity": budget.remaining_policy_capacity,
            "requested_max_parallel": budget.requested,
            "clamped_by_policy": budget.clamped_by_policy,
            "lane_capacities": budget.lane_capacities
        },
        "suggested_groups": groups,
        "excluded": classified.excluded,
        "blocked_pickup": classified.blocked_pickup,
        "ordering_preferences": classified.ordering_preferences,
        "missing_scope_information": missing_scopes,
        "blocked_reviewers": classified.blocked_reviewers,
        "accepted_closed": classified.accepted_closed,
        "conflicts": conflicts
    })
}

fn opt_pos_i64(args: &Value, field: &str) -> Result<Option<i64>, Fault> {
    let Some(v) = args.get(field).filter(|v| !v.is_null()) else { return Ok(None); };
    v.as_i64().filter(|&n| n >= 1).map(Some).ok_or_else(|| invalid(field, "positive integer"))
}

fn parse_task_revisions(raw: Option<&Value>) -> Result<BTreeMap<String, i64>, Fault> {
    let Some(v) = raw.filter(|v| !v.is_null()) else { return Ok(BTreeMap::new()); };
    let obj = v.as_object().ok_or_else(|| invalid("expected_task_revisions", "object of task_id -> revision"))?;
    let mut map = BTreeMap::new();
    for (k, val) in obj {
        let rev = val.as_i64().filter(|&n| n >= 1).ok_or_else(|| invalid("expected_task_revisions", "positive integer revisions"))?;
        map.insert(k.clone(), rev);
    }
    Ok(map)
}

fn parse_proposed_scopes(raw: Option<&Value>) -> Result<BTreeMap<String, ProposalInput>, Fault> {
    let Some(v) = raw.filter(|v| !v.is_null()) else { return Ok(BTreeMap::new()); };
    let arr = v.as_array().filter(|a| a.len() <= 50).ok_or_else(|| invalid("proposed_scopes", "array of up to 50 entries"))?;
    let mut map = BTreeMap::new();
    for item in arr {
        let prop = parse_proposal(item)?;
        map.insert(prop.task_id.clone(), prop);
    }
    Ok(map)
}

fn parse_candidate_reviewers(raw: Option<&Value>) -> Result<Option<Vec<String>>, Fault> {
    let Some(v) = raw.filter(|v| !v.is_null()) else { return Ok(None); };
    let arr = v.as_array().filter(|a| a.len() <= 50).ok_or_else(|| invalid("candidate_reviewers", "array of up to 50 session IDs"))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str().filter(|s| identifier_valid(s)).ok_or_else(|| invalid("candidate_reviewers", "valid session IDs"))?;
        out.push(s.to_owned());
    }
    Ok(Some(out))
}

fn parse_max_parallel(raw: Option<&Value>) -> Result<Option<usize>, Fault> {
    let Some(v) = raw.filter(|v| !v.is_null()) else { return Ok(None); };
    let n = v.as_i64().filter(|&n| (1..=20).contains(&n)).ok_or_else(|| invalid("max_parallel", "integer between 1 and 20"))?;
    Ok(Some(n as usize))
}
