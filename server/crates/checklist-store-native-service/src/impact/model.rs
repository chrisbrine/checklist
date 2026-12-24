//! Shared pure data types, confidence levels, and source citation helpers for `work_impact_preview`.

use super::paths::{OverlapRelation, TextMatch};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(crate) const CONFIRMED_OVERLAP: &str = "confirmed_overlap";
pub(crate) const INFERRED_RISK: &str = "inferred_risk";
pub(crate) const MISSING_OR_STALE: &str = "missing_or_stale_scope_data";
pub(crate) const EXCERPT_CHARS: usize = 220;

#[derive(Clone, Debug)]
pub(crate) struct PathHit {
    pub(crate) proposed_path: String,
    pub(crate) matched_path: String,
    pub(crate) relation: OverlapRelation,
    pub(crate) source_kind: &'static str,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct TicketProfile {
    pub(crate) confirmed_hits: Vec<PathHit>,
    pub(crate) has_recorded_scope: bool,
    pub(crate) text_match: TextMatch,
    pub(crate) direct_relation: Option<RelationSignal>,
    pub(crate) in_triage: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct RelationSignal {
    pub(crate) relation_id: String,
    pub(crate) relation: String,
    pub(crate) other_key: String,
    pub(crate) revision: i64,
}

impl TicketProfile {
    pub(crate) fn is_impacted(&self) -> bool {
        !self.confirmed_hits.is_empty()
            || self.text_match.has_match()
            || self.direct_relation.is_some()
    }

    pub(crate) fn confidence(&self) -> &'static str {
        if !self.confirmed_hits.is_empty() {
            CONFIRMED_OVERLAP
        } else if self.text_match.has_match() || self.direct_relation.is_some() {
            INFERRED_RISK
        } else {
            MISSING_OR_STALE
        }
    }

    pub(crate) fn matched_paths(&self) -> Vec<String> {
        let set: BTreeSet<&str> = self
            .confirmed_hits
            .iter()
            .map(|h| h.matched_path.as_str())
            .collect();
        set.into_iter().map(str::to_owned).collect()
    }
}

pub(crate) fn task_source_ref(
    project: &str,
    kind: &str,
    id: &str,
    (task_id, key, revision): (&str, &str, i64),
) -> Value {
    json!({
        "project_id": project, "kind": kind, "id": id, "key": key,
        "task_id": task_id, "revision": revision, "read_tool": "task_context",
        "read_args": {"project_id": project, "task_id": task_id}
    })
}

pub(crate) fn review_source_ref(
    project: &str,
    request_id: &str,
    (task_id, key, revision): (&str, &str, i64),
    (manifest_id, gate): (&str, &str),
) -> Value {
    json!({
        "project_id": project, "kind": "review_request", "id": request_id, "key": key,
        "task_id": task_id, "revision": revision, "read_tool": "review_context",
        "read_args": {"project_id": project, "review_request_id": request_id, "task_id": task_id, "target_manifest_id": manifest_id, "gate": gate}
    })
}

pub(crate) fn batch_source_ref(
    project: &str,
    batch_id: &str,
    revision: i64,
    (task_id, key): (&str, &str),
) -> Value {
    json!({
        "project_id": project, "kind": "batch", "id": batch_id, "key": key,
        "task_id": task_id, "revision": revision, "read_tool": "batch_get",
        "read_args": {"project_id": project, "batch_id": batch_id}
    })
}

pub(crate) fn project_source_ref(project: &str, revision: i64) -> Value {
    json!({
        "project_id": project, "kind": "project", "id": project, "revision": revision,
        "read_tool": "project_settings_get", "read_args": {"project_id": project}
    })
}

pub(crate) fn basis_for_profile(profile: &TicketProfile) -> Value {
    if let Some(hit) = profile.confirmed_hits.first() {
        return json!({
            "kind": hit.source_kind, "relation": hit.relation.as_str(),
            "proposed_path": hit.proposed_path, "matched_path": hit.matched_path,
            "matched_paths": profile.matched_paths()
        });
    }
    if profile.text_match.has_match() {
        return json!({
            "kind": "lexical_component_match",
            "exact_path_hits": profile.text_match.exact_path_hits,
            "matched_terms": profile.text_match.token_hits
        });
    }
    if let Some(rel) = &profile.direct_relation {
        return json!({
            "kind": "ticket_relation", "relation_id": rel.relation_id, "relation": rel.relation,
            "related_key": rel.other_key, "relation_revision": rel.revision
        });
    }
    json!({"kind": "missing_scope_data", "in_triage": profile.in_triage})
}
