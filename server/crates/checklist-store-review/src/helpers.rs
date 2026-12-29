//! Shared review conflict and structured input-validation helpers.

use crate::evidence_attachment::ReviewerReportScope;
use crate::evidence_attachment_batch::PrefetchedAttachments;
use crate::validation;
use checklist_domain::review::Verdict;
use checklist_domain::review_findings::{
    self as rf, ClaimMemberFault, proposed_finding_details_json, resolution_details_json,
};
pub use checklist_domain::review_findings::{BatchTargetMap, finding_view_json};
pub use checklist_store_claim_stale::active_review_conflict;
use checklist_store_projects::{Fault, id, new_id, revision};
use serde_json::{Value, json};

fn invalid_field(field: &str, expected: impl Into<Value>) -> Fault {
    Fault::Rule(
        "INVALID_INPUT",
        json!({"field": field, "expected": expected.into()}),
    )
}

pub fn text_field<'a>(args: &'a Value, key: &str, limit: usize) -> Result<&'a str, Fault> {
    validation::text(&args[key], limit)
        .map_err(|_| invalid_field(key, format!("non-empty string up to {limit} bytes")))
}

pub fn array_field<'a>(args: &'a Value, key: &str, limit: usize) -> Result<&'a [Value], Fault> {
    validation::array(args, key, limit)
        .map_err(|_| invalid_field(key, format!("array with at most {limit} items")))
}

pub fn check_ref_object(row: &Value) -> Result<(), Fault> {
    let exp =
        "array of {artifact_id, sha256}, {source_capture_id, sha256} or {decision_sha256} objects";
    row.is_object()
        .then_some(())
        .ok_or_else(|| invalid_field("evidence_refs", exp))
}

pub fn validate_assessment_shape(a: &Value, manifest_id: &str, sha: &Value) -> Result<(), Fault> {
    checklist_domain::review::validate_assessment_shape(a, manifest_id, sha)
        .map_err(|(code, details)| Fault::Rule(code, details))
}

pub fn validate_cause_task<'a>(check: &'a Value, task: &str) -> Result<Option<&'a str>, Fault> {
    rf::validate_cause_task_fields(check, task, |v| id(v).ok())
        .map_err(|(code, details)| Fault::Rule(code, details))
}

pub fn owner_approval_verdict(q: &str, payload: &Value, sha: &Value) -> Result<Verdict, Fault> {
    checklist_domain::review::owner_approval_verdict(q, payload, sha).map_err(Fault::code)
}

pub fn parse_finding_severity(value: Option<&Value>, field: &str) -> Result<&'static str, Fault> {
    let exp = "blocking, advice or a legacy blocking severity";
    checklist_domain::review::finding_severity(value).ok_or_else(|| invalid_field(field, exp))
}

pub fn prepare_finding_resolution<'a>(
    row: &'a Value,
    (fid, review, manifest, ev): (&'a str, &str, &str, &Value),
    actor: (&str, &str),
    (scope, loaded): (ReviewerReportScope<'_>, &PrefetchedAttachments),
) -> Result<(String, &'a str, Value), Fault> {
    let disp = text_field(row, "disposition", 30)?;
    if !matches!(disp, "resolved" | "rejected") {
        return Err(Fault::code("HUMAN_CHANNEL_REQUIRED"));
    }
    let refs = array_field(row, "evidence_refs", 100)?;
    loaded.check_finding_evidence(scope, ev, refs)?;
    let (rid, rsn) = (new_id(), text_field(row, "reason", 8_000)?);
    let d = resolution_details_json((&rid, fid, disp, rsn), (review, manifest, refs), actor);
    Ok((rid, disp, d))
}

pub fn prepare_proposed_finding(
    row: &Value,
    (verdict, cause): (Verdict, String),
    (review, manifest, ev): (&str, &str, &Value),
    actor: (&str, &str),
    (scope, loaded): (ReviewerReportScope<'_>, &PrefetchedAttachments),
) -> Result<(&'static str, Value), Fault> {
    let sev = parse_finding_severity(row.get("severity"), "findings[].severity")?;
    if verdict == Verdict::Pass && sev != "advice" {
        return Err(Fault::code("FINDINGS_UNRESOLVED"));
    }
    let refs = array_field(row, "evidence_refs", 100)?;
    if !refs.is_empty() {
        loaded.check_finding_evidence(scope, ev, refs)?;
    }
    let cref = text_field(row, "client_ref", 512)?;
    let desc = text_field(row, "description", 16_000)?;
    let d =
        proposed_finding_details_json(row, (cref, desc, cause), (refs, manifest, review), actor);
    Ok((sev, d))
}

pub fn verify_batch_claim_member(
    m: &Value,
    task: &Value,
    rev: bool,
    rtargets: &BatchTargetMap,
) -> Result<(), Fault> {
    let tid = id(&m["task_id"])?;
    let cur = task["revision"]
        .as_i64()
        .ok_or(checklist_store_core::Error::Conflict)?;
    revision(&json!({"expected_revision":m["task_revision"]}), cur)?;
    rf::check_claim_member_target(m, task, tid, rev, rtargets).map_err(|e| match e {
        ClaimMemberFault::StaleAcceptance(exp, act) => Fault::stale_evidence(
            "acceptance_revision_changed",
            exp,
            act,
            "Prepare a new batch with the current acceptance revision.",
        ),
        ClaimMemberFault::TargetMismatch => Fault::code("REVIEW_TARGET_MISMATCH"),
        ClaimMemberFault::InvalidInput => Fault::code("INVALID_INPUT"),
    })
}

#[cfg(test)]
#[path = "helpers_tests.rs"]
mod tests;
