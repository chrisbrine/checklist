//! Active file overlap matching and privacy-safe cross-workspace redaction (CL-654).

use super::db::{FileCandidate, SameProjectHolder};
use super::paths::{NormalizedFileScope, ProposalInput, ScopeAccess};
use checklist_domain::authority::overlaps;
use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

struct OverlapSink<'a> {
    conflicts: &'a mut Vec<Value>,
    read_sharing: &'a mut Vec<Value>,
    digest_entries: &'a mut Vec<Value>,
}

pub(super) fn record_file_overlaps(
    (project, storage, project_storages): (&str, &str, &[String]),
    proposals: &[&ProposalInput],
    candidates: &[FileCandidate],
    holders: &BTreeMap<String, SameProjectHolder>,
    (conflicts, read_sharing, digest_entries): (&mut Vec<Value>, &mut Vec<Value>, &mut Vec<Value>),
) {
    let mut sink = OverlapSink { conflicts, read_sharing, digest_entries };
    let default_matches = project_storages.iter().any(|s| s == storage);
    let mut seen_proposals = BTreeSet::new();
    for prop in proposals {
        if seen_proposals.insert(prop.task_id.as_str()) {
            scan_proposal_scopes((project, storage, default_matches), prop, candidates, holders, &mut sink);
        }
    }
}

fn scan_proposal_scopes(
    (project, storage, default_matches): (&str, &str, bool),
    prop: &ProposalInput,
    candidates: &[FileCandidate],
    holders: &BTreeMap<String, SameProjectHolder>,
    sink: &mut OverlapSink<'_>,
) {
    for scope in &prop.file_scopes {
        let hits_storage = scope
            .storage_id
            .as_deref()
            .or(prop.storage_id.as_deref())
            .map_or(default_matches, |sid| sid == storage);
        if hits_storage {
            match_scope_candidates(project, prop, scope, candidates, holders, sink);
        }
    }
}

fn match_scope_candidates(
    project: &str,
    prop: &ProposalInput,
    scope: &NormalizedFileScope,
    candidates: &[FileCandidate],
    holders: &BTreeMap<String, SameProjectHolder>,
    sink: &mut OverlapSink<'_>,
) {
    for cand in candidates {
        let same_attempt =
            cand.project_id == project && prop.attempt_id.as_deref() == Some(cand.attempt_id.as_str());
        if !same_attempt && overlaps(&scope.canonical_path, &cand.canonical_path) {
            push_active_file_match(
                project,
                prop,
                scope,
                cand,
                holders,
                (sink.conflicts, sink.read_sharing, sink.digest_entries),
            );
        }
    }
}

fn push_active_file_match(
    project: &str,
    prop: &ProposalInput,
    scope: &NormalizedFileScope,
    cand: &FileCandidate,
    holders: &BTreeMap<String, SameProjectHolder>,
    (conflicts, read_sharing, digest_entries): (&mut Vec<Value>, &mut Vec<Value>, &mut Vec<Value>),
) {
    if cand.project_id != project {
        digest_entries.push(json!(["foreign_file", cand.storage_id, scope.canonical_path]));
        conflicts.push(json!({
            "kind": "protected_resource_conflict",
            "severity": "blocking",
            "source": "active_reservation",
            "pair": [prop.task_id, Value::Null],
            "pair_keys": [prop.key, Value::Null],
            "resource": {"kind": "file", "path": scope.canonical_path, "scope": "different_workspace"},
            "holder": {"redacted": true, "scope": "different_workspace"},
            "reason": "A protected write reservation in a different workspace overlaps this path; inaccessible workspace details are omitted."
        }));
        return;
    }
    let Some(holder) = holders.get(&cand.attempt_id) else {
        return;
    };
    digest_entries.push(json!(["file", holder.attempt_id, cand.canonical_path, cand.permission]));
    let holder_json = json!({
        "attempt_id": holder.attempt_id, "task_id": holder.task_id, "key": holder.key,
        "session_id": holder.session_id, "actor_display": holder.actor_display
    });
    if scope.access == ScopeAccess::Read && cand.permission == "read" {
        read_sharing.push(json!({
            "pair": [prop.task_id, holder.task_id], "pair_keys": [prop.key, holder.key],
            "resource": {"kind": "file", "proposed_path": scope.canonical_path, "reserved_path": cand.canonical_path, "storage_id": cand.storage_id},
            "holder": holder_json,
            "reason": "Concurrent read sharing with existing read reservation is safe."
        }));
        return;
    }
    let kind = if scope.access == ScopeAccess::Write && cand.permission == "write" {
        "file_write_overlap"
    } else {
        "file_read_write_overlap"
    };
    conflicts.push(json!({
        "kind": kind, "severity": "blocking", "source": "active_reservation",
        "pair": [prop.task_id, holder.task_id], "pair_keys": [prop.key, holder.key],
        "resource": {
            "kind": "file", "proposed_path": scope.canonical_path, "proposed_access": scope.access.as_str(),
            "reserved_path": cand.canonical_path, "reserved_access": cand.permission, "storage_id": cand.storage_id
        },
        "holder": holder_json,
        "reason": format!(
            "Proposed {} on {} overlaps active {} reservation on {} held by {}.",
            scope.access.as_str(), scope.canonical_path, cand.permission, cand.canonical_path, holder.key
        )
    }));
}

pub(super) fn compute_digest(entries: &mut Vec<Value>) -> Result<String, Fault> {
    entries.sort_by_key(|v| v.to_string());
    entries.dedup();
    Ok(Digest::canonical(entries).map_err(Error::from)?.to_string())
}
