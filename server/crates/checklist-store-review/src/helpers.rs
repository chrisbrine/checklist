//! Shared review conflict and structured input-validation helpers.

use crate::validation;
pub use checklist_store_claim_stale::active_review_conflict;
use checklist_store_projects::{Fault, id};
use serde_json::{Value, json};

const ASSESSMENT_FIELDS: [&str; 8] = [
    "target_manifest_id",
    "contract_sha256",
    "acceptance",
    "project_requirements",
    "evidence_refs",
    "instruction_coverage",
    "all_applicable_project_requirements_assessed",
    "additional_requirements",
];

pub fn text_field<'a>(args: &'a Value, key: &str, limit: usize) -> Result<&'a str, Fault> {
    validation::text(&args[key], limit).map_err(|_| {
        Fault::Rule(
            "INVALID_INPUT",
            json!({"field": key, "expected": format!("non-empty string up to {limit} bytes")}),
        )
    })
}

pub fn array_field<'a>(args: &'a Value, key: &str, limit: usize) -> Result<&'a [Value], Fault> {
    validation::array(args, key, limit).map_err(|_| {
        Fault::Rule(
            "INVALID_INPUT",
            json!({"field": key, "expected": format!("array with at most {limit} items")}),
        )
    })
}

pub fn check_ref_object(row: &Value) -> Result<(), Fault> {
    if row.is_object() {
        return Ok(());
    }
    Err(Fault::Rule(
        "INVALID_INPUT",
        json!({
            "field": "evidence_refs",
            "expected": "array of {artifact_id, sha256}, {source_capture_id, sha256} or {decision_sha256} objects"
        }),
    ))
}

pub fn validate_assessment_shape(
    assessment: &Value,
    manifest_id: &str,
    contract_sha256: &Value,
) -> Result<(), Fault> {
    if assessment["target_manifest_id"] != manifest_id {
        return Err(Fault::Rule(
            "REVIEW_ASSESSMENT_REQUIRED",
            json!({"field":"review_assessment.target_manifest_id","expected":manifest_id}),
        ));
    }
    if assessment["contract_sha256"] != *contract_sha256 {
        return Err(Fault::Rule(
            "REVIEW_ASSESSMENT_REQUIRED",
            json!({"field":"review_assessment.contract_sha256","expected":contract_sha256}),
        ));
    }
    let input = assessment.as_object().ok_or_else(|| {
        Fault::Rule(
            "INVALID_INPUT",
            json!({"field":"review_assessment","expected":ASSESSMENT_FIELDS}),
        )
    })?;
    let missing: Vec<_> = ASSESSMENT_FIELDS
        .iter()
        .copied()
        .filter(|key| !input.contains_key(*key))
        .collect();
    let unexpected: Vec<_> = input
        .keys()
        .filter(|key| !ASSESSMENT_FIELDS.contains(&key.as_str()))
        .cloned()
        .collect();
    if !missing.is_empty() || !unexpected.is_empty() {
        return Err(Fault::Rule(
            "INVALID_INPUT",
            json!({
                "field": "review_assessment",
                "missing": missing,
                "unexpected": unexpected,
                "expected": ASSESSMENT_FIELDS,
            }),
        ));
    }
    Ok(())
}

pub fn validate_cause_task<'a>(check: &'a Value, task: &str) -> Result<Option<&'a str>, Fault> {
    let Some(cause) = check.get("failure_cause") else {
        if check.get("cause_task_id").is_some() {
            return Err(Fault::Rule(
                "INVALID_INPUT",
                json!({"field":"checks[].cause_task_id","expected":"only allowed when failure_cause is other_ticket"}),
            ));
        }
        return Ok(None);
    };
    if !matches!(check["result"].as_str(), Some("fail" | "failed")) {
        return Err(Fault::Rule(
            "INVALID_INPUT",
            json!({"field":"checks[].result","expected":"fail or failed when failure_cause is set"}),
        ));
    }
    match cause.as_str() {
        Some("defect" | "environment") if check.get("cause_task_id").is_none() => Ok(None),
        Some("other_ticket") => {
            let other = id(&check["cause_task_id"])?;
            if other == task {
                return Err(Fault::Rule(
                    "INVALID_INPUT",
                    json!({"field":"checks[].cause_task_id","expected":"task ID other than this task"}),
                ));
            }
            Ok(Some(other))
        }
        _ => Err(Fault::Rule(
            "INVALID_INPUT",
            json!({"field":"checks[].failure_cause","expected":"defect, environment, or other_ticket (with cause_task_id)"}),
        )),
    }
}

pub fn owner_approval_verdict(
    question: &str,
    payload: &Value,
    sha: &Value,
) -> Result<checklist_domain::review::Verdict, Fault> {
    let answers = validation::array(payload, "answers", 100).map_err(Fault::code)?;
    let mut matching = answers
        .iter()
        .filter(|answer| answer["question_id"] == question);
    let selected = matching
        .next()
        .ok_or_else(|| Fault::code("ANSWER_INCOMPLETE"))?;
    if matching.next().is_some() {
        return Err(Fault::code("ANSWER_INCOMPLETE"));
    }
    let verdict = match selected["result"]
        .as_str()
        .or_else(|| selected["value"].as_str())
    {
        Some("approved") => checklist_domain::review::Verdict::Pass,
        Some("changes_requested" | "declined") => checklist_domain::review::Verdict::Reject,
        _ => return Err(Fault::code("ANSWER_INCOMPLETE")),
    };
    if payload["target_sha256"] != *sha {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }

    Ok(verdict)
}

#[cfg(test)]
#[path = "helpers_tests.rs"]
mod tests;
