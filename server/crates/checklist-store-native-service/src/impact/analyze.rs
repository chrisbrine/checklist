//! Stale-input evaluation and active/frozen scope-conflict detection (`work_impact_preview`).

use super::db::{ActiveAttemptRow, BatchMemberRow, CrossProjectOverlapRow, LoadedImpact};
use super::input::ImpactQuery;
use super::model::{CONFIRMED_OVERLAP, MISSING_OR_STALE, batch_source_ref, task_source_ref};
use super::paths::{ProposedPath, batch_scope_paths, match_stored_path, overlap_relation};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

type ConflictKey = (String, String, String);

#[derive(Default)]
struct ConflictAcc {
    conflicts: Vec<Value>,
    missing: Vec<Value>,
    seen: BTreeSet<ConflictKey>,
}

pub(crate) fn evaluate_stale_inputs(query: &ImpactQuery, loaded: &LoadedImpact) -> Vec<Value> {
    let live: BTreeMap<&str, _> = loaded
        .expected_revisions
        .iter()
        .map(|r| (r.id.as_str(), r))
        .collect();
    let mut stale = Vec::new();
    for (tid, &exp) in &query.expected_task_revisions {
        let Some(r) = live.get(tid.as_str()) else {
            continue;
        };
        let (reason, action) = if r.archived {
            (
                "ticket_archived",
                "Re-read task_context before acting on an archived ticket.",
            )
        } else if r.revision != exp {
            (
                "revision_mismatch",
                "Re-read task_context and rerun work_impact_preview with the live revision.",
            )
        } else {
            continue;
        };
        stale.push(json!({
            "task_id": tid, "key": r.key, "expected_revision": exp,
            "actual_revision": r.revision, "reason": reason, "action": action
        }));
    }
    stale
}

pub(crate) fn collect_scope_conflicts(
    project: &str,
    query: &ImpactQuery,
    loaded: &LoadedImpact,
) -> (Vec<Value>, Vec<Value>) {
    let mut acc = ConflictAcc::default();
    collect_attempt_conflicts(project, query, &loaded.active_attempts, &mut acc);
    collect_cross_project(
        project,
        &query.paths,
        &loaded.cross_project_overlaps,
        &mut acc.conflicts,
    );
    collect_batch_conflicts(project, query, &loaded.active_batches, &mut acc);
    (acc.conflicts, acc.missing)
}

fn collect_attempt_conflicts(
    project: &str,
    query: &ImpactQuery,
    attempts: &[ActiveAttemptRow],
    acc: &mut ConflictAcc,
) {
    let mut seen_missing = BTreeSet::new();
    for r in attempts {
        if r.phase == "review" || query.task_id.as_deref() == Some(r.task_id.as_str()) {
            continue;
        }
        if !r.has_reservation {
            let fresh = seen_missing.insert(r.attempt_id.clone());
            acc.missing
                .extend(fresh.then(|| missing_attempt_entry(project, r)));
            continue;
        }
        push_attempt_paths(project, &query.paths, r, acc);
    }
}

fn push_attempt_paths(
    project: &str,
    paths: &[ProposedPath],
    r: &ActiveAttemptRow,
    acc: &mut ConflictAcc,
) {
    for p in paths {
        if let Some((rel, matched)) = match_stored_path(p, &r.canonical_path, &r.declared_path) {
            acc.seen
                .insert((r.task_id.clone(), p.relative.clone(), matched.clone()));
            acc.conflicts.push(attempt_conflict(
                project,
                r,
                &p.relative,
                (rel.as_str(), &matched),
            ));
        }
    }
}

fn attempt_conflict(
    project: &str,
    r: &ActiveAttemptRow,
    prop: &str,
    (rel, matched): (&str, &str),
) -> Value {
    let write = r.permission == "write";
    let kind = if write {
        "active_write_reservation_overlap"
    } else {
        "active_read_reservation_overlap"
    };
    let why = format!(
        "Proposed edit to {prop} ({rel}) overlaps active {} reservation on {matched} held by {}.",
        r.permission, r.task_key
    );
    let src = task_source_ref(
        project,
        "attempt",
        &r.attempt_id,
        (&r.task_id, &r.task_key, r.attempt_revision),
    );
    json!({
        "kind": kind, "severity": if write { "blocking" } else { "warning" },
        "confidence": CONFIRMED_OVERLAP, "task_id": r.task_id, "key": r.task_key,
        "attempt_id": r.attempt_id, "session_id": r.session_id, "proposed_path": prop,
        "reserved_path": matched, "reserved_access": r.permission, "overlap_relation": rel,
        "reason": why, "source_ref": src,
        "basis": {"kind": "active_file_reservation", "relation": rel, "proposed_path": prop, "matched_path": matched, "access": r.permission}
    })
}

fn missing_attempt_entry(project: &str, r: &ActiveAttemptRow) -> Value {
    let why = format!(
        "Active {} attempt on {} has no declared file_scopes; overlap cannot be ruled out.",
        r.phase, r.task_key
    );
    let src = task_source_ref(
        project,
        "attempt",
        &r.attempt_id,
        (&r.task_id, &r.task_key, r.attempt_revision),
    );
    json!({
        "kind": "active_attempt_missing_file_scopes", "confidence": MISSING_OR_STALE,
        "task_id": r.task_id, "key": r.task_key, "attempt_id": r.attempt_id, "phase": r.phase,
        "reason": why, "basis": {"kind": "missing_file_scopes", "attempt_state": "active", "phase": r.phase},
        "source_ref": src
    })
}

fn collect_cross_project(
    project: &str,
    paths: &[ProposedPath],
    overlaps: &[CrossProjectOverlapRow],
    conflicts: &mut Vec<Value>,
) {
    let mut seen = BTreeSet::new();
    for p in paths {
        let hit = overlaps.iter().any(|row| {
            let c = row.canonical_path.as_str();
            overlap_relation(&p.canonical, c).is_some()
                || p.raw_canonical
                    .as_deref()
                    .is_some_and(|rc| overlap_relation(rc, c).is_some())
                || match_stored_path(p, c, c).is_some()
        });
        if !hit || !seen.insert(p.relative.clone()) {
            continue;
        }
        let why = format!(
            "Proposed edit to {} overlaps an active protected write reservation in a different workspace; foreign details omitted.",
            p.relative
        );
        conflicts.push(json!({
            "kind": "protected_resource_conflict", "severity": "blocking",
            "confidence": CONFIRMED_OVERLAP, "proposed_path": p.relative,
            "holder": {"redacted": true, "scope": "different_workspace"}, "reason": why,
            "basis": {"kind": "cross_project_write_reservation", "proposed_path": p.relative, "scope": "different_workspace"},
            "source_ref": {"project_id": project, "kind": "protected_reservation", "id": "redacted", "revision": Value::Null}
        }));
    }
}

fn collect_batch_conflicts(
    project: &str,
    query: &ImpactQuery,
    batches: &[BatchMemberRow],
    acc: &mut ConflictAcc,
) {
    for row in batches {
        if query.task_id.as_deref() == Some(row.task_id.as_str()) {
            continue;
        }
        let scopes = row.file_scopes.as_array().map_or(&[][..], Vec::as_slice);
        if scopes.is_empty() {
            let why = format!(
                "Frozen batch {} member {} has no declared file_scopes; overlap cannot be ruled out.",
                row.batch_id, row.task_key
            );
            let src = batch_source_ref(
                project,
                &row.batch_id,
                row.batch_revision,
                (&row.task_id, &row.task_key),
            );
            acc.missing.push(json!({
                "kind": "frozen_batch_missing_file_scopes", "confidence": MISSING_OR_STALE,
                "batch_id": row.batch_id, "triage_id": row.triage_id, "task_id": row.task_id,
                "key": row.task_key, "reason": why,
                "basis": {"kind": "missing_batch_file_scopes", "batch_id": row.batch_id}, "source_ref": src
            }));
            continue;
        }
        for scope in scopes {
            push_batch_overlap(project, query, row, scope, acc);
        }
    }
}

fn push_batch_overlap(
    project: &str,
    query: &ImpactQuery,
    row: &BatchMemberRow,
    scope: &Value,
    acc: &mut ConflictAcc,
) {
    let (canon, decl) = batch_scope_paths(scope);
    let access = scope["access"].as_str().unwrap_or("write");
    for p in &query.paths {
        let Some((rel, matched)) = match_stored_path(p, canon, decl) else {
            continue;
        };
        if acc
            .seen
            .contains(&(row.task_id.clone(), p.relative.clone(), matched.clone()))
        {
            continue;
        }
        let why = format!(
            "Proposed edit to {} ({}) overlaps frozen batch {} scope {matched} for {}.",
            p.relative,
            rel.as_str(),
            row.batch_id,
            row.task_key
        );
        let src = batch_source_ref(
            project,
            &row.batch_id,
            row.batch_revision,
            (&row.task_id, &row.task_key),
        );
        acc.conflicts.push(json!({
            "kind": "frozen_batch_scope_overlap", "severity": if access == "write" { "blocking" } else { "warning" },
            "confidence": CONFIRMED_OVERLAP, "batch_id": row.batch_id, "task_id": row.task_id,
            "key": row.task_key, "proposed_path": p.relative, "reserved_path": matched,
            "reserved_access": access, "overlap_relation": rel.as_str(), "reason": why,
            "basis": {"kind": "frozen_batch_file_scope", "relation": rel.as_str(), "proposed_path": p.relative, "matched_path": matched, "access": access},
            "source_ref": src
        }));
    }
}
