//! Preview overlapping file, lane, and shared resource reservations (`work_reservations_preview`, CL-654).

mod compare;
mod db;
mod lanes;
mod matching;
pub mod paths;
mod triage_db;

use checklist_domain::identity::identifier_valid;
use checklist_store_projects::{CommandResult, Fault};
use compare::compare_pair;
use db::{check_active_files, load_project_meta};
use lanes::{check_active_lanes, check_active_shared, check_aggregate_lanes};
use matching::compute_digest;
pub use paths::{ProposalInput, parse_proposal};
use paths::ActiveLaneUsage;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;
use triage_db::{ensure_triage_exists, load_task_keys, load_triage_proposals};

/// Reusable evaluation summary for `work_reservations_preview` and `triage_parallel_suggest` (CL-655).
pub struct PreviewEvaluation {
    pub conflicts: Vec<Value>,
    pub read_sharing: Vec<Value>,
    pub unknown_scopes: Vec<Value>,
    pub(crate) safe_pairs: Vec<Value>,
    pub reservation_digest: String,
    pub(crate) combinations_status: &'static str,
}

/// Read-only preview of overlapping file scopes, lane reservations, and shared resources.
pub async fn preview_reservations(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
) -> CommandResult {
    let mut proposals = collect_proposals(db, project, args).await?;
    let eval = evaluate_proposals(db, project, &mut proposals).await?;
    let task_statuses: Vec<Value> = proposals
        .iter()
        .map(|p| format_task_status(p, &eval.conflicts))
        .collect();
    Ok(json!({
        "preview_only": true,
        "grants_authority": false,
        "project_id": project,
        "combinations_status": eval.combinations_status,
        "reservation_digest": eval.reservation_digest,
        "conflicts": eval.conflicts,
        "read_sharing": eval.read_sharing,
        "unknown_scopes": eval.unknown_scopes,
        "safe_pairs": eval.safe_pairs,
        "task_statuses": task_statuses
    }))
}

fn format_task_status(p: &ProposalInput, conflicts: &[Value]) -> Value {
    let task_conflicts = conflicts
        .iter()
        .filter(|c| {
            c["pair"][0] == p.task_id
                || c["pair"][1] == p.task_id
                || c["participants"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|x| x == &p.task_id))
        })
        .count();
    let status = if task_conflicts > 0 {
        "conflicting"
    } else if !p.scope_known {
        "unknown_scope"
    } else {
        "confirmed_safe"
    };
    json!({
        "task_id": p.task_id, "key": p.key, "scope_known": p.scope_known,
        "status": status, "conflict_count": task_conflicts,
        "normalized_file_scopes": p.file_scopes.iter().map(|f| json!({
            "declared_path": f.declared_path, "canonical_path": f.canonical_path, "access": f.access.as_str()
        })).collect::<Vec<_>>(),
        "lane_scopes": p.lane_scopes.iter().map(|l| json!({"lane_id": l.lane_id, "units": l.units})).collect::<Vec<_>>(),
        "shared_resources": p.shared_resources
    })
}

/// Core conflict evaluator shared between `work_reservations_preview` (CL-654) and `triage_parallel_suggest` (CL-655).
pub async fn evaluate_proposals(
    db: &mut PgConnection,
    project: &str,
    proposals: &mut [ProposalInput],
) -> Result<PreviewEvaluation, Fault> {
    hydrate_proposal_keys(db, project, proposals).await?;
    let (lane_caps, project_storages) = load_project_meta(db, project).await?;
    let default_storage = project_storages.first().map_or(project, String::as_str);
    let (mut conflicts, mut read_sharing, mut digest_entries) = (Vec::new(), Vec::new(), Vec::new());
    check_active_files(
        db,
        project,
        proposals,
        &project_storages,
        (&mut conflicts, &mut read_sharing, &mut digest_entries),
    )
    .await?;
    let active_lanes = check_active_lanes(
        db,
        project,
        proposals,
        &lane_caps,
        (&mut conflicts, &mut digest_entries),
    )
    .await?;
    check_active_shared(db, project, proposals, (&mut conflicts, &mut digest_entries)).await?;
    let safe_pairs = evaluate_pairs(
        proposals,
        default_storage,
        &lane_caps,
        &active_lanes,
        (&mut conflicts, &mut read_sharing),
    );
    check_aggregate_lanes(proposals, &lane_caps, &active_lanes, &mut conflicts);
    let unknown_scopes = collect_unknown_scopes(proposals);
    let combinations_status = if !conflicts.is_empty() {
        "conflicts_found"
    } else if !unknown_scopes.is_empty() {
        "unknown_scope"
    } else {
        "confirmed_safe"
    };
    let reservation_digest = compute_digest(&mut digest_entries)?;
    Ok(PreviewEvaluation {
        conflicts,
        read_sharing,
        unknown_scopes,
        safe_pairs,
        reservation_digest,
        combinations_status,
    })
}

async fn hydrate_proposal_keys(
    db: &mut PgConnection,
    project: &str,
    proposals: &mut [ProposalInput],
) -> Result<(), Fault> {
    let task_ids: Vec<String> = proposals.iter().map(|p| p.task_id.clone()).collect();
    let keys = load_task_keys(db, project, &task_ids).await?;
    for prop in proposals {
        let Some(key) = keys.get(&prop.task_id) else {
            return Err(Fault::Rule(
                "NOT_FOUND",
                json!({"field": "proposals.task_id", "task_id": prop.task_id}),
            ));
        };
        prop.key = Some(key.clone());
    }
    Ok(())
}

fn collect_unknown_scopes(proposals: &[ProposalInput]) -> Vec<Value> {
    proposals
        .iter()
        .filter(|p| !p.scope_known)
        .map(|p| {
            json!({
                "task_id": p.task_id, "key": p.key,
                "reason": "No verified or declared file_scopes supplied; cannot confirm file isolation."
            })
        })
        .collect()
}

async fn collect_proposals(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
) -> Result<Vec<ProposalInput>, Fault> {
    let triage_id = match args.get("triage_id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_str()
                .filter(|s| identifier_valid(s))
                .ok_or_else(|| Fault::Rule("INVALID_INPUT", json!({"field": "triage_id"})))?,
        ),
    };
    if let Some(arr) = args.get("proposals").and_then(Value::as_array) {
        if arr.is_empty() || arr.len() > 50 {
            return Err(Fault::Rule(
                "INVALID_INPUT",
                json!({"field": "proposals", "expected": "1 to 50 proposal entries"}),
            ));
        }
        return arr.iter().map(parse_proposal).collect();
    }
    if args.get("proposals").is_some() {
        return Err(Fault::Rule("INVALID_INPUT", json!({"field": "proposals", "expected": "array"})));
    }
    let Some(tid) = triage_id else {
        return Err(Fault::Rule(
            "INVALID_INPUT",
            json!({"field": "proposals", "expected": "proposals array or triage_id"}),
        ));
    };
    ensure_triage_exists(db, project, tid).await?;
    load_triage_proposals(db, project, tid).await
}

fn evaluate_pairs(
    proposals: &[ProposalInput],
    default_storage: &str,
    lane_caps: &BTreeMap<String, i64>,
    active_lanes: &[ActiveLaneUsage],
    (conflicts, read_sharing): (&mut Vec<Value>, &mut Vec<Value>),
) -> Vec<Value> {
    let mut safe_pairs = Vec::new();
    for (i, a) in proposals.iter().enumerate() {
        for b in &proposals[(i + 1)..] {
            let had = compare_pair(a, b, default_storage, lane_caps, active_lanes, (conflicts, read_sharing));
            let safe = !had && a.scope_known && b.scope_known;
            safe_pairs.extend(safe.then(|| safe_pair_entry(a, b)));
        }
    }
    safe_pairs
}

fn safe_pair_entry(a: &ProposalInput, b: &ProposalInput) -> Value {
    json!({
        "pair": [a.task_id, b.task_id],
        "pair_keys": [a.key, b.key],
        "status": "confirmed_safe",
        "reason": "Declared scopes have no conflicting write, lane, or shared-resource overlap."
    })
}
