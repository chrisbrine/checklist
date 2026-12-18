//! Review rubric evidence assessment, candidate disambiguation and owner-channel checks (CL-439, CL-707).
mod candidates;

use crate::{evidence_attachment::{self, AttachmentScope}, evidence_target::check_decision_ref, helpers, validation};
use candidates::{
    CandidateRow, CitedAttachment, DISAMBIGUATION_GUIDE, build_assessment_reply, build_eligible_items,
    classify_candidate, conflicting_artifact_ids, conflicting_digest_entry, is_ambiguous_match,
    manifest_cited_attachments, multiple_targets_entry,
};
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;

pub struct RubricScope<'a> {
    pub project: &'a str, pub task: &'a str, pub write: bool, pub attempt_id: &'a str,
    pub actor_issuer: &'a str, pub manifest_id: &'a str, pub manifest_details: &'a Value, pub contract: &'a Value,
}

pub struct EligibleScope<'a> {
    pub project: &'a str, pub task: &'a str, pub manifest_id: &'a str,
    pub manifest_details: &'a Value, pub attempt_id: Option<&'a str>, pub actor_issuer: &'a str,
}

pub fn has_gaps(state: &Value) -> bool {
    !state["missing_evidence_types"].as_array().is_some_and(Vec::is_empty) || state["ambiguous_reference_count"] != 0
}

pub fn annotate_item_fault(fault: Fault, item_index: usize) -> Fault {
    match fault {
        Fault::Rule(code, mut details) => {
            if let Some(obj) = details.as_object_mut() {
                obj.entry("item_index").or_insert_with(|| json!(item_index));
                obj.entry("item").or_insert_with(|| json!(item_index + 1));
            }
            Fault::Rule(code, details)
        }
        other => other,
    }
}

pub async fn verify_owner_proofs(
    db: &mut PgConnection, project: &str, task: &str, owner_actor: bool, map: &[Value],
) -> Result<(), Fault> {
    if owner_actor { return Ok(()); }
    let missing_owner = validation::owner_proof_uncovered(map);
    if !missing_owner.is_empty() && !has_owner_channel_decision(db, project, task).await? {
        return Err(Fault::Rule("ACCEPTANCE_EVIDENCE_MISSING", json!({"uncovered_items": missing_owner})));
    }
    Ok(())
}

async fn has_owner_channel_decision(db: &mut PgConnection, project: &str, task: &str) -> Result<bool, Fault> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM checklist.human_requests h
             JOIN checklist.request_responses r ON r.project_id = h.project_id AND r.request_id = h.id
             WHERE h.project_id = $1 AND h.task_id = $2 AND h.task_id IS NOT NULL
               AND h.state = 'answered' AND r.origin = 'owner_verified' AND r.proof_id IS NOT NULL
         ) OR EXISTS(
             SELECT 1 FROM checklist.messages m
             WHERE m.project_id = $1 AND m.task_id = $2 AND m.task_id IS NOT NULL
               AND m.origin = 'owner_verified' AND m.owner_proof_id IS NOT NULL
               AND m.details->'retracted' IS DISTINCT FROM 'true'::jsonb
         )",
    ).bind(project).bind(task).fetch_one(db).await?)
}

pub async fn assess(db: &mut PgConnection, scope: &RubricScope<'_>, refs: &[Value]) -> Result<Value, Fault> {
    let cited = manifest_cited_attachments(scope.manifest_details);
    let conflicting = conflicting_artifact_ids(refs);
    let (mut reported_conflicts, mut coverage, mut ambiguous) = (BTreeSet::new(), BTreeSet::new(), Vec::new());
    for reference in refs {
        if assess_target_reference(scope, reference, &mut coverage)? { continue; }
        assess_attachment_ref(
            db, scope, reference, &cited, &conflicting,
            (&mut reported_conflicts, &mut coverage, &mut ambiguous),
        ).await?;
    }
    Ok(build_assessment_reply(scope.contract, coverage, ambiguous))
}

pub async fn attach_eligible(db: &mut PgConnection, scope: &EligibleScope<'_>, state: &mut Value) -> Result<(), Fault> {
    let rows = load_ticket_attachments(db, scope.project, scope.task).await?;
    let cited = manifest_cited_attachments(scope.manifest_details);
    if let Some(obj) = state.as_object_mut() {
        obj.insert("eligible_evidence".into(), json!(build_eligible_items(&rows, &cited, scope)));
        obj.entry("ambiguous_references").or_insert_with(|| json!([]));
        obj.entry("disambiguation_guide").or_insert_with(|| json!(DISAMBIGUATION_GUIDE));
    }
    Ok(())
}

pub fn check_source_ref(evidence: &Value, reference: &Value) -> Result<(), Fault> {
    let id = helpers::text_field(reference, "source_capture_id", 512)?;
    let hash = sha_field(reference)?;
    let target = &evidence["source_capture"];
    if target["capture_id"] != id || target["sha256"] != hash || reference.get("artifact_id").is_some() {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    Ok(())
}

async fn assess_attachment_ref<'a>(
    db: &mut PgConnection, scope: &RubricScope<'_>, reference: &'a Value, cited: &[CitedAttachment],
    conflicting: &BTreeSet<&'a str>, state: (&mut BTreeSet<&'a str>, &mut BTreeSet<String>, &mut Vec<Value>),
) -> Result<(), Fault> {
    let (reported_conflicts, coverage, ambiguous) = state;
    let (ref_id, ref_sha) = (helpers::text_field(reference, "artifact_id", 512)?, sha_field(reference)?);
    let candidates = load_candidates(db, scope.project, scope.task, ref_id).await?;
    if conflicting.contains(ref_id) {
        if reported_conflicts.insert(ref_id) { ambiguous.push(conflicting_digest_entry(reference, ref_id, &candidates)); }
        return Ok(());
    }
    let exact: Vec<&CandidateRow> = candidates.iter().filter(|row| row.sha256.as_deref() == Some(ref_sha)).collect();
    if is_ambiguous_match(ref_id, &candidates, &exact) {
        let shown = if exact.len() > 1 { exact } else { candidates.iter().collect() };
        ambiguous.push(multiple_targets_entry(reference, ref_id, &shown));
        return Ok(());
    }
    let attach_scope = AttachmentScope { project: scope.project, task: scope.task, write: scope.write };
    let verified = evidence_attachment::attachment(db, attach_scope, ref_id, &reference["sha256"]).await?;
    let matched = exact.first().copied().cloned().unwrap_or_else(|| CandidateRow {
        id: ref_id.to_owned(), artifact_id: Some(ref_id.to_owned()),
        name: verified.details["name"].as_str().unwrap_or(ref_id).to_owned(),
        mode: "managed".into(), sha256: Some(ref_sha.to_owned()), details: verified.details,
    });
    if let Some(problem) = classify_candidate(&matched, reference, cited, scope, coverage) { ambiguous.push(problem); }
    Ok(())
}

fn sha_field(reference: &Value) -> Result<&str, Fault> {
    validation::exact_sha(&reference["sha256"]).map_err(|_| {
        Fault::Rule("INVALID_INPUT", json!({"field": "evidence_refs[].sha256", "expected": "64-character lowercase hex sha256"}))
    })
}

fn assess_target_reference(scope: &RubricScope<'_>, reference: &Value, coverage: &mut BTreeSet<String>) -> Result<bool, Fault> {
    if reference.get("decision_sha256").is_some() {
        check_decision_ref(&scope.manifest_details["evidence"], scope.manifest_id, reference)?;
        return Ok(true);
    }
    if reference.get("source_capture_id").is_some() {
        check_source_ref(&scope.manifest_details["evidence"], reference)?;
        coverage.insert(String::from("source_capture"));
        return Ok(true);
    }
    Ok(false)
}

async fn load_candidates(db: &mut PgConnection, project: &str, task: &str, ref_id: &str) -> Result<Vec<CandidateRow>, Fault> {
    Ok(sqlx::query_as(
        "SELECT id::text, artifact_id::text, name, mode, encode(sha256, 'hex') AS sha256, details
         FROM checklist.attachments
         WHERE project_id = $1 AND task_id = $2 AND NOT unlinked AND (id = $3 OR artifact_id = $3)
         ORDER BY created_at, id LIMIT 10",
    ).bind(project).bind(task).bind(ref_id).fetch_all(db).await?)
}

async fn load_ticket_attachments(db: &mut PgConnection, project: &str, task: &str) -> Result<Vec<CandidateRow>, Fault> {
    Ok(sqlx::query_as(
        "SELECT id::text, artifact_id::text, name, mode, encode(sha256, 'hex') AS sha256, details
         FROM checklist.attachments
         WHERE project_id = $1 AND task_id = $2 AND NOT unlinked
           AND mode = 'managed' AND availability = 'available' AND sha256 IS NOT NULL
         ORDER BY created_at, id LIMIT 200",
    ).bind(project).bind(task).fetch_all(db).await?)
}

#[cfg(test)]
mod tests;
