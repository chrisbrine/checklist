//! Candidate classification, disambiguation and eligible-evidence builders for review rubrics (CL-439, CL-707).
use super::{EligibleScope, RubricScope};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(super) const DISAMBIGUATION_GUIDE: &str = "Cite each attachment using its exact canonical {artifact_id, sha256} selector from review_context.review_evidence_requirements.eligible_evidence. If multiple targets share an alias or name, use the unique canonical attachment id as artifact_id with its exact sha256.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CitedAttachment {
    pub(super) id: String, pub(super) sha256: String,
    pub(super) source: &'static str, pub(super) build_id: Option<String>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub(super) struct CandidateRow {
    pub(super) id: String, pub(super) artifact_id: Option<String>, pub(super) name: String,
    pub(super) mode: String, pub(super) sha256: Option<String>, pub(super) details: Value,
}

pub(super) fn is_ambiguous_match(ref_id: &str, candidates: &[CandidateRow], exact: &[&CandidateRow]) -> bool {
    exact.len() > 1 || (candidates.len() > 1 && exact.first().is_none_or(|row| row.id != ref_id))
}

pub(super) fn classify_candidate(
    row: &CandidateRow, reference: &Value, cited: &[CitedAttachment],
    scope: &RubricScope<'_>, coverage: &mut BTreeSet<String>,
) -> Option<Value> {
    let class = row.details["evidence_class"].as_str();
    let is_own_report = class == Some("reviewer_report")
        && row.details["review_attempt_id"] == scope.attempt_id
        && row.details["target_manifest_id"] == scope.manifest_id
        && row.details["author_session_id"] == scope.actor_issuer;
    if is_own_report {
        coverage.insert(String::from("reviewer_report"));
        coverage.insert(String::from("text_record"));
        return None;
    }
    if row.details["target_manifest_id"] != scope.manifest_id && find_cited(cited, row).is_none() {
        return Some(unbound_entry(reference, row, scope.manifest_id));
    }
    match class {
        Some("image") => { coverage.insert(String::from("image")); }
        Some("text_record" | "reviewer_report") => { coverage.insert(String::from("text_record")); }
        _ => {}
    }
    None
}

pub(super) fn build_assessment_reply(contract: &Value, coverage: BTreeSet<String>, ambiguous: Vec<Value>) -> Value {
    let rubric = &contract["review_requirements"]["requirement"];
    let missing: Vec<_> = rubric["required_evidence_types"].as_array().into_iter().flatten()
        .filter_map(Value::as_str).filter(|class| !coverage.contains(*class)).collect();
    let mut output = json!({
        "state": "evaluated", "availability_evaluated": true, "missing_evidence_types": missing,
        "ambiguous_reference_count": ambiguous.len(), "ambiguous_references": ambiguous,
        "covered_evidence_types": coverage, "disambiguation_guide": DISAMBIGUATION_GUIDE,
    });
    let messages: Vec<_> = output["ambiguous_references"].as_array().into_iter().flatten()
        .filter_map(|item| item["message"].as_str()).collect();
    if !messages.is_empty() { output["message"] = json!(messages.join(" ")); }
    output
}

pub(super) fn manifest_cited_attachments(manifest_details: &Value) -> Vec<CitedAttachment> {
    let evidence = &manifest_details["evidence"];
    let mut cited = Vec::new();
    for entry in evidence["artifact_refs"].as_array().into_iter().flatten() {
        if let (Some(id), Some(sha)) = (entry["artifact_id"].as_str(), entry["sha256"].as_str()) {
            cited.push(CitedAttachment { id: id.to_owned(), sha256: sha.to_owned(), source: "artifact_refs", build_id: None });
        }
    }
    for row in evidence["acceptance_evidence"].as_array().into_iter().flatten() {
        collect_acceptance_cited(row, &mut cited);
    }
    cited
}

fn collect_acceptance_cited(row: &Value, cited: &mut Vec<CitedAttachment>) {
    for entry in row["evidence_refs"].as_array().into_iter().flatten() {
        let source = match entry["kind"].as_str() {
            Some("check_runner_report") => "check_runner_report",
            Some("attachment") => "acceptance_attachment",
            _ => continue,
        };
        if let (Some(id), Some(sha)) = (entry["attachment_id"].as_str(), entry["sha256"].as_str()) {
            cited.push(CitedAttachment {
                id: id.to_owned(), sha256: sha.to_owned(), source,
                build_id: entry["build_id"].as_str().map(str::to_owned),
            });
        }
    }
}

fn find_cited<'a>(cited: &'a [CitedAttachment], row: &CandidateRow) -> Option<&'a CitedAttachment> {
    let sha = row.sha256.as_deref()?;
    cited.iter().find(|item| {
        item.sha256 == sha && (item.id == row.id || row.artifact_id.as_deref() == Some(item.id.as_str()))
    })
}

pub(super) fn build_eligible_items(rows: &[CandidateRow], cited: &[CitedAttachment], scope: &EligibleScope<'_>) -> Vec<Value> {
    let mut items = Vec::new();
    for row in rows {
        let Some(sha) = row.sha256.as_deref() else { continue };
        let matched = find_cited(cited, row);
        let Some(source) = eligible_source(row, matched, scope) else { continue };
        let mut item = json!({
            "artifact_id": row.id, "sha256": sha, "name": row.name, "source": source,
            "evidence_class": row.details.get("evidence_class").cloned().unwrap_or(Value::Null),
            "selector": {"artifact_id": row.id, "sha256": sha},
        });
        if let Some(build_id) = matched.and_then(|hit| hit.build_id.as_deref()) { item["build_id"] = json!(build_id); }
        items.push(item);
    }
    items
}

fn eligible_source(row: &CandidateRow, matched: Option<&CitedAttachment>, scope: &EligibleScope<'_>) -> Option<&'static str> {
    let own_report = row.details["evidence_class"] == "reviewer_report"
        && scope.attempt_id.is_some_and(|id| row.details["review_attempt_id"] == id)
        && row.details["target_manifest_id"] == scope.manifest_id
        && row.details["author_session_id"] == scope.actor_issuer;
    if own_report { Some("reviewer_report") }
    else if let Some(hit) = matched { Some(hit.source) }
    else if row.details["target_manifest_id"] == scope.manifest_id { Some("manifest_attachment") }
    else { None }
}

pub(super) fn conflicting_artifact_ids(refs: &[Value]) -> BTreeSet<&str> {
    let mut seen: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for reference in refs {
        if let (Some(id), Some(sha)) = (reference["artifact_id"].as_str(), reference["sha256"].as_str()) {
            seen.entry(id).or_default().insert(sha);
        }
    }
    seen.into_iter().filter_map(|(id, digests)| (digests.len() > 1).then_some(id)).collect()
}

fn candidate_summary(row: &CandidateRow) -> Value {
    json!({
        "id": row.id, "artifact_id": row.artifact_id, "name": row.name,
        "sha256": row.sha256, "mode": row.mode,
        "evidence_class": row.details.get("evidence_class").cloned().unwrap_or(Value::Null),
    })
}

fn ambiguous_entry(reference: &Value, reason: &str, candidates: Vec<Value>, message: String) -> Value {
    json!({"reference": reference, "reason": reason, "candidates": candidates, "message": message, "disambiguation": DISAMBIGUATION_GUIDE})
}

pub(super) fn multiple_targets_entry(reference: &Value, ref_id: &str, rows: &[&CandidateRow]) -> Value {
    let names: Vec<String> = rows.iter().map(|row| format!("{} ({})", row.id, row.name)).collect();
    let candidates = rows.iter().copied().map(candidate_summary).collect();
    let message = format!(
        "Reference {ref_id} matches multiple targets: {}. Cite the exact canonical attachment id and sha256 shown in review_context.review_evidence_requirements.",
        names.join(", ")
    );
    ambiguous_entry(reference, "multiple_targets", candidates, message)
}

pub(super) fn conflicting_digest_entry(reference: &Value, ref_id: &str, rows: &[CandidateRow]) -> Value {
    let candidates = rows.iter().map(candidate_summary).collect();
    let message = format!(
        "Reference {ref_id} was cited with conflicting sha256 digests. Cite one exact canonical attachment id and sha256 shown in review_context.review_evidence_requirements."
    );
    ambiguous_entry(reference, "conflicting_digest", candidates, message)
}

fn unbound_entry(reference: &Value, row: &CandidateRow, manifest_id: &str) -> Value {
    let message = format!(
        "Reference {} ({}) is not bound to or cited by target manifest {manifest_id}. Cite an eligible attachment shown in review_context.review_evidence_requirements.",
        row.id, row.name
    );
    ambiguous_entry(reference, "unbound_to_manifest", vec![candidate_summary(row)], message)
}
