//! Shared review conflict and structured input-validation helpers.

use crate::validation;
use checklist_store_core::Error;
use checklist_store_projects::{Fault, ReadError, id};
use serde_json::{Value, json};
use sqlx::PgConnection;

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

type ReviewConflictRow = (String, Option<String>, Option<String>, bool, bool);

pub async fn active_review_conflict(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    request_id: &str,
    caller_issuer: &str,
) -> Result<ReadError, ReadError> {
    let holder: Option<ReviewConflictRow> = sqlx::query_as(
        "SELECT a.id::text, a.session_id::text, s.state, s.ended_at IS NOT NULL,
                (a.authority_incarnation IS NOT DISTINCT FROM i.incarnation
                 AND a.authority_epoch IS NOT DISTINCT FROM i.authority_epoch) AS same_store
         FROM checklist.attempts a
         CROSS JOIN checklist.installation i
         LEFT JOIN checklist.sessions s ON s.id = a.session_id
         WHERE i.singleton AND a.project_id=$1 AND a.task_id=$2 AND a.state='active'
           AND a.parent_attempt_id IS NULL
         ORDER BY COALESCE(a.review_request_id = $3, false) DESC, a.started_at DESC LIMIT 1",
    )
    .bind(project)
    .bind(task)
    .bind(request_id)
    .fetch_optional(db)
    .await
    .map_err(Error::from)?;
    let Some((attempt_id, session_id, session_state, ended, same_store)) = holder else {
        return Ok(Fault::Rule(
            "REVIEW_TARGET_MISMATCH",
            json!({"review_request_id":request_id,"request_state":"active","expected_state":"queued"}),
        )
        .into());
    };
    let self_held = session_id.as_deref() == Some(caller_issuer);
    let (recovery, next_step) = if self_held && !same_store {
        (
            "work_recover",
            "Call work_recover with project_id, task_id, expected_revision, action=\"confirm_stopped_revoke\", observation_refs, file_state_refs, and reason.",
        )
    } else {
        (
            "work_takeover",
            "Call work_takeover with project_id, task_id, current expected_revision, and a reason to take over the active review claim.",
        )
    };
    Ok(Fault::Rule(
        "CLAIM_CONFLICT",
        json!({
            "current_attempt_id": attempt_id,
            "review_request_id": request_id,
            "holder_is_caller": self_held,
            "holder_session_id": session_id,
            "holder_session_state": session_state,
            "holder_session_ended": ended,
            "recovery_tool": recovery,
            "next_step": next_step,
        }),
    )
    .into())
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
mod tests {
    use super::*;

    #[test]
    fn assessment_shape_names_missing_and_unexpected_fields() {
        let Err(Fault::Rule("INVALID_INPUT", details)) = validate_assessment_shape(
            &json!({"target_manifest_id":"m1","contract_sha256":"abc","extra":1}),
            "m1",
            &json!("abc"),
        ) else {
            panic!("expected structured INVALID_INPUT");
        };
        assert_eq!(details["field"], "review_assessment");
        assert_eq!(details["unexpected"], json!(["extra"]));
        assert!(details["missing"].as_array().unwrap().len() == 6);
    }

    #[test]
    fn check_ref_object_rejects_bare_strings_with_field() {
        let Err(Fault::Rule("INVALID_INPUT", details)) = check_ref_object(&json!("bare-id")) else {
            panic!("expected structured INVALID_INPUT");
        };
        assert_eq!(details["field"], "evidence_refs");
    }
}
