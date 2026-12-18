//! Pairwise file, lane, and shared-resource overlap comparison (CL-654).

use super::paths::{ActiveLaneUsage, NormalizedFileScope, ProposalInput, ScopeAccess};
use checklist_domain::authority::overlaps;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Evaluate pairwise conflicts and read sharing between two normalized proposals.
pub(crate) fn compare_pair(
    a: &ProposalInput,
    b: &ProposalInput,
    default_storage: &str,
    lane_caps: &BTreeMap<String, i64>,
    active_lanes: &[ActiveLaneUsage],
    (conflicts, read_sharing): (&mut Vec<Value>, &mut Vec<Value>),
) -> bool {
    let mut has_conflict = compare_pair_files(a, b, default_storage, conflicts, read_sharing);
    has_conflict |= compare_pair_lanes(a, b, lane_caps, active_lanes, conflicts);
    has_conflict |= compare_pair_resources(a, b, conflicts);
    has_conflict
}

fn compare_pair_files(
    a: &ProposalInput,
    b: &ProposalInput,
    default_storage: &str,
    conflicts: &mut Vec<Value>,
    read_sharing: &mut Vec<Value>,
) -> bool {
    let mut has_conflict = false;
    for fa in &a.file_scopes {
        let sa = fa.storage_id.as_deref().or(a.storage_id.as_deref()).unwrap_or(default_storage);
        for fb in b.file_scopes.iter().filter(|fb| {
            fb.storage_id.as_deref().or(b.storage_id.as_deref()).unwrap_or(default_storage) == sa
                && overlaps(&fa.canonical_path, &fb.canonical_path)
        }) {
            has_conflict |= record_file_pair(a, b, (fa, fb, sa), conflicts, read_sharing);
        }
    }
    has_conflict
}

fn record_file_pair(
    a: &ProposalInput,
    b: &ProposalInput,
    (fa, fb, storage): (&NormalizedFileScope, &NormalizedFileScope, &str),
    conflicts: &mut Vec<Value>,
    read_sharing: &mut Vec<Value>,
) -> bool {
    if fa.access == ScopeAccess::Read && fb.access == ScopeAccess::Read {
        read_sharing.push(json!({
            "pair": [a.task_id, b.task_id],
            "pair_keys": [a.key, b.key],
            "resource": {"kind": "file", "path_a": fa.canonical_path, "path_b": fb.canonical_path, "storage_id": storage},
            "reason": "Concurrent read sharing on overlapping paths is safe."
        }));
        return false;
    }
    let kind = if fa.access == ScopeAccess::Write && fb.access == ScopeAccess::Write {
        "file_write_overlap"
    } else {
        "file_read_write_overlap"
    };
    conflicts.push(json!({
        "kind": kind, "severity": "blocking", "source": "proposed_pair",
        "pair": [a.task_id, b.task_id], "pair_keys": [a.key, b.key],
        "resource": {
            "kind": "file",
            "path_a": fa.canonical_path, "access_a": fa.access.as_str(),
            "path_b": fb.canonical_path, "access_b": fb.access.as_str(),
            "storage_id": storage
        },
        "holder": null,
        "reason": format!(
            "Proposed {} on {} overlaps proposed {} on {}.",
            fa.access.as_str(), fa.canonical_path, fb.access.as_str(), fb.canonical_path
        )
    }));
    true
}

fn compare_pair_lanes(
    a: &ProposalInput,
    b: &ProposalInput,
    lane_caps: &BTreeMap<String, i64>,
    active_lanes: &[ActiveLaneUsage],
    conflicts: &mut Vec<Value>,
) -> bool {
    let mut hit = false;
    for la in &a.lane_scopes {
        let cap = lane_caps.get(&la.lane_id).copied().unwrap_or(1);
        let active_used: i64 = active_lanes
            .iter()
            .filter(|r| {
                r.lane_id == la.lane_id
                    && a.attempt_id.as_deref() != Some(r.attempt_id.as_str())
                    && b.attempt_id.as_deref() != Some(r.attempt_id.as_str())
            })
            .map(|r| r.units)
            .sum();
        for lb in b
            .lane_scopes
            .iter()
            .filter(|lb| lb.lane_id == la.lane_id && active_used + la.units + lb.units > cap)
        {
            hit = true;
            let requested = la.units + lb.units;
            conflicts.push(json!({
                "kind": "lane_capacity_exceeded", "severity": "blocking", "source": "proposed_pair",
                "pair": [a.task_id, b.task_id], "pair_keys": [a.key, b.key],
                "resource": {"kind": "lane", "lane_id": la.lane_id, "capacity": cap, "active_used": active_used, "requested_units": requested, "total_demand": active_used + requested},
                "holder": null,
                "reason": format!("Active lane '{}' usage ({active_used}) plus proposed units ({requested}) exceed capacity ({cap}).", la.lane_id)
            }));
        }
    }
    hit
}

fn compare_pair_resources(
    a: &ProposalInput,
    b: &ProposalInput,
    conflicts: &mut Vec<Value>,
) -> bool {
    let mut hit = false;
    for ra in &a.shared_resources {
        if b.shared_resources.iter().any(|rb| rb == ra) {
            hit = true;
            conflicts.push(json!({
                "kind": "shared_resource_conflict", "severity": "blocking", "source": "proposed_pair",
                "pair": [a.task_id, b.task_id], "pair_keys": [a.key, b.key],
                "resource": {"kind": "shared_resource", "name": ra},
                "holder": null,
                "reason": format!("Both proposed tasks declare exclusive shared resource '{ra}'.")
            }));
        }
    }
    hit
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::paths::parse_proposal;

    #[test]
    fn distinguishes_read_sharing_from_write_and_directory_overlap() {
        let a = parse_proposal(&json!({"task_id":"t1","file_scopes":[{"path":"src","access":"write"}]})).unwrap();
        let b = parse_proposal(&json!({"task_id":"t2","file_scopes":[{"path":"/src/lib.rs","access":"read"}]})).unwrap();
        let c = parse_proposal(&json!({"task_id":"t3","file_scopes":[{"path":"src/lib.rs","access":"read"}]})).unwrap();
        let (mut conflicts, mut sharing) = (Vec::new(), Vec::new());
        assert!(compare_pair(&a, &b, "st", &BTreeMap::new(), &[], (&mut conflicts, &mut sharing)));
        assert_eq!(conflicts[0]["kind"], "file_read_write_overlap");
        conflicts.clear();
        assert!(!compare_pair(&b, &c, "st", &BTreeMap::new(), &[], (&mut conflicts, &mut sharing)));
        assert!(conflicts.is_empty());
        assert_eq!(sharing.len(), 1);
    }
}
