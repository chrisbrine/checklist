//! Lane capacity and shared-resource conflict checks for `work_reservations_preview` (CL-654).

use super::db::{ActiveLaneRow, ActiveSharedRow, load_active_lanes, load_active_shared_resources};
use super::paths::{ActiveLaneUsage, LaneProposal, ProposalInput};
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

pub(super) async fn check_active_lanes(
    db: &mut PgConnection,
    project: &str,
    proposals: &[ProposalInput],
    lane_caps: &BTreeMap<String, i64>,
    (conflicts, digest_entries): (&mut Vec<Value>, &mut Vec<Value>),
) -> Result<Vec<ActiveLaneUsage>, Fault> {
    let lanes: Vec<String> = proposals
        .iter()
        .flat_map(|p| p.lane_scopes.iter().map(|l| l.lane_id.clone()))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let active = load_active_lanes(db, project, &lanes).await?;
    for row in &active {
        digest_entries.push(json!(["lane", row.attempt_id, row.lane_id, row.units]));
    }
    for prop in proposals {
        for req in &prop.lane_scopes {
            check_lane_request(prop, req, &active, lane_caps, conflicts);
        }
    }
    Ok(active
        .into_iter()
        .map(|r| ActiveLaneUsage {
            attempt_id: r.attempt_id,
            lane_id: r.lane_id,
            units: r.units,
        })
        .collect())
}

pub(super) fn check_aggregate_lanes(
    proposals: &[ProposalInput],
    lane_caps: &BTreeMap<String, i64>,
    active_lanes: &[ActiveLaneUsage],
    conflicts: &mut Vec<Value>,
) {
    let mut by_lane: BTreeMap<&str, Vec<(&ProposalInput, i64)>> = BTreeMap::new();
    for prop in proposals {
        for req in &prop.lane_scopes {
            by_lane.entry(&req.lane_id).or_default().push((prop, req.units));
        }
    }
    for (lane_id, reqs) in by_lane {
        if reqs.len() < 3 {
            continue;
        }
        let cap = lane_caps.get(lane_id).copied().unwrap_or(1);
        let prop_attempts: BTreeSet<&str> =
            reqs.iter().filter_map(|(p, _)| p.attempt_id.as_deref()).collect();
        let active_used: i64 = active_lanes
            .iter()
            .filter(|a| a.lane_id == lane_id && !prop_attempts.contains(a.attempt_id.as_str()))
            .map(|a| a.units)
            .sum();
        let proposed_units: i64 = reqs.iter().map(|(_, u)| *u).sum();
        if active_used + proposed_units <= cap {
            continue;
        }
        let participants: Vec<&str> = reqs.iter().map(|(p, _)| p.task_id.as_str()).collect();
        let keys: Vec<Option<&str>> = reqs.iter().map(|(p, _)| p.key.as_deref()).collect();
        conflicts.push(json!({
            "kind": "lane_capacity_exceeded", "severity": "blocking", "source": "aggregate_proposals",
            "pair": [participants[0], participants[1]], "pair_keys": [keys[0], keys[1]],
            "participants": participants, "participant_keys": keys,
            "resource": {"kind": "lane", "lane_id": lane_id, "capacity": cap, "active_used": active_used, "requested_units": proposed_units, "total_demand": active_used + proposed_units},
            "holder": null,
            "reason": format!("Active lane '{}' usage ({active_used}) plus aggregate proposed units ({proposed_units}) exceed capacity ({cap}).", lane_id)
        }));
    }
}

fn check_lane_request(
    prop: &ProposalInput,
    req: &LaneProposal,
    active: &[ActiveLaneRow],
    lane_caps: &BTreeMap<String, i64>,
    conflicts: &mut Vec<Value>,
) {
    let cap = lane_caps.get(&req.lane_id).copied().unwrap_or(1);
    let active_for_lane: Vec<&ActiveLaneRow> = active
        .iter()
        .filter(|r| r.lane_id == req.lane_id && prop.attempt_id.as_deref() != Some(r.attempt_id.as_str()))
        .collect();
    let used: i64 = active_for_lane.iter().map(|r| r.units).sum();
    if used + req.units <= cap {
        return;
    }
    let holders: Vec<Value> = active_for_lane
        .iter()
        .map(|r| json!({"attempt_id": r.attempt_id, "task_id": r.task_id, "key": r.key, "session_id": r.session_id, "actor_display": r.actor_display, "units": r.units}))
        .collect();
    conflicts.push(json!({
        "kind": "lane_capacity_exceeded", "severity": "blocking", "source": "active_reservation",
        "pair": [prop.task_id, active_for_lane.first().map(|r| r.task_id.as_str())],
        "pair_keys": [prop.key, active_for_lane.first().map(|r| r.key.as_str())],
        "resource": {"kind": "lane", "lane_id": req.lane_id, "capacity": cap, "active_used": used, "requested_units": req.units},
        "holder": holders.first().cloned(),
        "holders": holders,
        "reason": format!("Active lane '{}' usage ({used}) plus requested ({}) exceeds capacity ({cap}).", req.lane_id, req.units)
    }));
}

pub(super) async fn check_active_shared(
    db: &mut PgConnection,
    project: &str,
    proposals: &[ProposalInput],
    (conflicts, digest_entries): (&mut Vec<Value>, &mut Vec<Value>),
) -> Result<(), Fault> {
    if proposals.iter().all(|p| p.shared_resources.is_empty()) {
        return Ok(());
    }
    let active = load_active_shared_resources(db, project).await?;
    for row in &active {
        digest_entries.push(json!(["shared", row.attempt_id, row.resource]));
    }
    for prop in proposals {
        for res in &prop.shared_resources {
            push_shared_conflicts(prop, res, &active, conflicts);
        }
    }
    Ok(())
}

fn push_shared_conflicts(
    prop: &ProposalInput,
    res: &str,
    active: &[ActiveSharedRow],
    conflicts: &mut Vec<Value>,
) {
    for row in active
        .iter()
        .filter(|r| r.resource == res && prop.attempt_id.as_deref() != Some(r.attempt_id.as_str()))
    {
        conflicts.push(json!({
            "kind": "shared_resource_conflict", "severity": "blocking", "source": "active_reservation",
            "pair": [prop.task_id, row.task_id], "pair_keys": [prop.key, row.key],
            "resource": {"kind": "shared_resource", "name": res},
            "holder": {"attempt_id": row.attempt_id, "task_id": row.task_id, "key": row.key, "session_id": row.session_id, "actor_display": row.actor_display},
            "reason": format!("Active claim on {} currently references shared resource '{res}'.", row.key)
        }));
    }
}
