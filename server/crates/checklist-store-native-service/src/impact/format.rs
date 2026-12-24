//! Bounded JSON response assembly for `work_impact_preview` (CL-726).

use super::checks::CheckPlan;
use super::db::LoadedImpact;
use super::evidence::EvidenceRisk;
use super::input::ImpactQuery;
use super::model::{CONFIRMED_OVERLAP, INFERRED_RISK, MISSING_OR_STALE};
use serde_json::{Value, json};

pub(crate) struct ImpactSections {
    pub(crate) stale_input_details: Vec<Value>,
    pub(crate) active_scope_conflicts: Vec<Value>,
    pub(crate) missing_or_stale_scopes: Vec<Value>,
    pub(crate) related_tickets: Vec<Value>,
    pub(crate) past_regressions: Vec<Value>,
    pub(crate) acceptance_criteria_at_risk: Vec<Value>,
    pub(crate) evidence: EvidenceRisk,
    pub(crate) checks: CheckPlan,
}

pub(crate) fn build_response(
    project: &str,
    query: &ImpactQuery,
    loaded: &LoadedImpact,
    sec: ImpactSections,
) -> Value {
    let stale = !sec.stale_input_details.is_empty();
    let (mut trunc, mut counts, lim) = (Vec::new(), [0usize; 3], query.limit);
    let mut take = |name, items| bound(name, items, lim, &mut trunc, &mut counts);
    let conflicts = take("active_scope_conflicts", sec.active_scope_conflicts);
    let missing = take("missing_or_stale_scopes", sec.missing_or_stale_scopes);
    let related = take("related_tickets", sec.related_tickets);
    let regressions = take("past_regressions", sec.past_regressions);
    let acceptance = take(
        "acceptance_criteria_at_risk",
        sec.acceptance_criteria_at_risk,
    );
    let stale_ev = take("stale_evidence", sec.evidence.stale_evidence);
    let carried = take("carried_checks_at_risk", sec.evidence.carried_checks);
    let reviews = take(
        "independent_reviews_at_risk",
        sec.evidence.independent_reviews,
    );
    let checks = take("recommended_checks", sec.checks.recommended_checks);
    let uncertain = take("uncertain_coverage", sec.checks.uncertain_coverage);
    let proposed: Vec<&str> = query.paths.iter().map(|p| p.relative.as_str()).collect();
    let seed = loaded.seed_task.as_ref().map(|s| {
        json!({"task_id": s.id, "key": s.key, "title": s.title, "revision": s.revision, "acceptance_revision": s.acceptance_revision})
    });
    json!({
        "read_only": true, "grants_authority": false,
        "side_effects": {
            "claims_created": 0, "reservations_created": 0, "evidence_invalidated": 0,
            "builds_started": 0, "reviews_started": 0, "dispatches_created": 0
        },
        "project_id": project, "project_key_prefix": loaded.header.key_prefix,
        "project_revision": loaded.header.revision, "policy_revision": loaded.header.policy_revision,
        "seed_task": seed, "triage_id": query.triage_id, "include_completed": query.include_completed,
        "proposed_paths": proposed, "stale_inputs": stale, "recheck_before_action": stale,
        "stale_input_details": sec.stale_input_details,
        "next_step": next_step(stale, !conflicts.is_empty(), !reviews.is_empty()),
        "summary": {
            "active_scope_conflicts": conflicts.len(), "missing_or_stale_scopes": missing.len(),
            "related_tickets": related.len(), "past_regressions": regressions.len(),
            "acceptance_criteria_at_risk": acceptance.len(), "stale_evidence": stale_ev.len(),
            "carried_checks_at_risk": carried.len(), "independent_reviews_at_risk": reviews.len(),
            "recommended_checks": checks.len(), "uncertain_coverage": uncertain.len(),
            "confidence_counts": {"confirmed_overlap": counts[0], "inferred_risk": counts[1], "missing_or_stale_scope_data": counts[2]},
            "limit": lim, "truncated_sections": trunc
        },
        "active_scope_conflicts": conflicts, "missing_or_stale_scopes": missing,
        "related_tickets": related, "past_regressions": regressions,
        "acceptance_criteria_at_risk": acceptance, "stale_evidence": stale_ev,
        "carried_checks_at_risk": carried, "independent_reviews_at_risk": reviews,
        "recommended_checks": checks, "uncertain_coverage": uncertain
    })
}

fn bound(
    name: &'static str,
    mut items: Vec<Value>,
    limit: usize,
    trunc: &mut Vec<&'static str>,
    counts: &mut [usize; 3],
) -> Vec<Value> {
    if items.len() > limit {
        trunc.push(name);
        items.truncate(limit);
    }
    for item in &items {
        match item["confidence"].as_str() {
            Some(CONFIRMED_OVERLAP) => counts[0] += 1,
            Some(INFERRED_RISK) => counts[1] += 1,
            Some(MISSING_OR_STALE) => counts[2] += 1,
            _ => {}
        }
    }
    items
}

fn next_step(stale: bool, has_conflicts: bool, has_reviews: bool) -> &'static str {
    if stale {
        "Recheck stale ticket revisions via task_context and rerun work_impact_preview before claiming, editing, or submitting."
    } else if has_conflicts {
        "Coordinate with active scope holders or narrow proposed paths before claiming or editing overlapping files."
    } else if has_reviews {
        "Wait for or coordinate with open independent reviews on affected targets before changing shared files."
    } else {
        "Proceed with normal work_claim and run only the recommended modular checks for the edited paths."
    }
}
