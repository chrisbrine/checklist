//! Pure wire review-assessment shape, approval answer, and bulk ticket refusal helpers.

use serde_json::{Value, json};
use std::collections::BTreeSet;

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

pub fn validate_assessment_shape(
    assessment: &Value,
    manifest_id: &str,
    contract_sha256: &Value,
) -> Result<(), (&'static str, Value)> {
    for (k, exp) in [
        ("target_manifest_id", json!(manifest_id)),
        ("contract_sha256", contract_sha256.clone()),
    ] {
        if assessment[k] != exp {
            return Err((
                "REVIEW_ASSESSMENT_REQUIRED",
                json!({"field":format!("review_assessment.{k}"),"expected":exp}),
            ));
        }
    }
    let input = assessment.as_object().ok_or_else(|| {
        (
            "INVALID_INPUT",
            json!({"field":"review_assessment","expected":ASSESSMENT_FIELDS}),
        )
    })?;
    let missing: Vec<_> = ASSESSMENT_FIELDS
        .into_iter()
        .filter(|k| !input.contains_key(*k))
        .collect();
    let unexpected: Vec<_> = input
        .keys()
        .filter(|k| !ASSESSMENT_FIELDS.contains(&k.as_str()))
        .cloned()
        .collect();
    if !missing.is_empty() || !unexpected.is_empty() {
        return Err((
            "INVALID_INPUT",
            json!({"field": "review_assessment", "missing": missing, "unexpected": unexpected, "expected": ASSESSMENT_FIELDS}),
        ));
    }
    Ok(())
}

/// Returns `Ok(true)` for approved (pass) and `Ok(false)` for declined/changes_requested (reject).
pub fn owner_approval_approved(
    question: &str,
    payload: &Value,
    sha: &Value,
) -> Result<bool, &'static str> {
    let answers = payload["answers"]
        .as_array()
        .filter(|a| a.len() <= 100)
        .ok_or("INVALID_INPUT")?;
    let mut matching = answers.iter().filter(|a| a["question_id"] == question);
    let selected = matching.next().ok_or("ANSWER_INCOMPLETE")?;
    if matching.next().is_some() {
        return Err("ANSWER_INCOMPLETE");
    }
    let approved = match selected["result"]
        .as_str()
        .or_else(|| selected["value"].as_str())
    {
        Some("approved") => true,
        Some("changes_requested" | "declined") => false,
        _ => return Err("ANSWER_INCOMPLETE"),
    };
    if payload["target_sha256"] != *sha {
        return Err("REVIEW_TARGET_MISMATCH");
    }
    Ok(approved)
}

pub fn bulk_readiness_failure(code: &str, undo: bool) -> Option<(&'static str, &'static str)> {
    match (code, undo) {
        ("UNDO_CONFLICT", true) => Some((
            "This ticket changed after the bulk readiness edit. Undo keeps the newer revision.",
            "Review the ticket's newer state and exclude it from tasks to undo the remaining rows.",
        )),
        ("NOT_READY", _) => Some((
            "Add a brief before marking this ticket Ready.",
            "Write a brief for this ticket or exclude it from tasks.",
        )),
        ("TASK_SUPERSEDED", _) => Some((
            "This ticket is superseded by a duplicate target and cannot be marked Ready.",
            "Reopen the superseded ticket explicitly or exclude it from tasks.",
        )),
        ("INVALID_TRANSITION", _) => Some((
            "Closed, archived, or trashed tickets cannot change readiness.",
            "Reopen or restore the ticket first, or exclude it from tasks.",
        )),
        ("ALREADY_IN_STATE", _) => Some((
            "This ticket already has the requested readiness.",
            "Remove this ticket from tasks; no readiness change is needed.",
        )),
        _ => None,
    }
}

pub fn bulk_undo_field(kind: &str, action: Option<&str>) -> Option<&'static str> {
    Some(match kind {
        "status" => "status_id",
        "readiness" => "readiness",
        "archive" if matches!(action, Some("restore" | "trash")) => "trashed",
        "archive" => "archived",
        "assignee" => "planned_assignee",
        "epic" => "epic_id",
        "tags" => "tag_ids",
        _ => return None,
    })
}

pub fn bulk_triage_failure_reason(code: &str, undo: bool) -> Option<&'static str> {
    Some(match (code, undo) {
        ("MEMBERSHIP_CONFLICT", false) => {
            "This ticket's Triage membership changed after the preview. Preview again."
        }
        ("UNDO_TRIAGE_ARCHIVED", true) => {
            "Undo cannot restore membership because the receipt does not authorize adding to the archived prior Triage."
        }
        ("TRIAGE_ORCHESTRATED", _) => {
            "Only the Triage orchestrator or the owner can add or remove members here."
        }
        ("TRIAGE_ORCHESTRATION_RECOVERY_REQUIRED", _) => {
            "You orchestrate this Triage from a changed authorization generation; resume it first."
        }
        ("TRIAGE_MEMBERSHIP_CONFLICT", _) => {
            "Only an orchestrator of one of the two Triages or the owner can move this ticket."
        }
        ("INVALID_TRANSITION", _) => {
            "An archived Triage or a closed or trashed ticket cannot accept this membership."
        }
        _ => return None,
    })
}

fn push_ref_artifacts<'a>(v: &'a Value, ids: &mut Vec<&'a str>) {
    for r in v["evidence_refs"].as_array().into_iter().flatten() {
        let skip = r.get("decision_sha256").is_some() || r.get("source_capture_id").is_some();
        if !skip && let Some(id) = r["artifact_id"].as_str() {
            ids.push(id);
        }
    }
}

pub fn collect_assessment_artifact_ids<'a>(
    assessment: &'a Value,
    checks: &'a [Value],
) -> Vec<&'a str> {
    let mut ids = Vec::new();
    push_ref_artifacts(assessment, &mut ids);
    checks.iter().for_each(|c| push_ref_artifacts(c, &mut ids));
    for s in [
        "acceptance",
        "project_requirements",
        "additional_requirements",
    ] {
        for item in assessment[s].as_array().into_iter().flatten() {
            push_ref_artifacts(item, &mut ids);
        }
    }
    ids
}

pub fn collect_finding_artifact_ids<'a>(
    evidence: &'a Value,
    res: &'a [Value],
    prop: &'a [Value],
) -> Vec<&'a str> {
    let arts: BTreeSet<&str> = evidence["artifact_refs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a["artifact_id"].as_str())
        .collect();
    let mut ids = Vec::new();
    for r in res
        .iter()
        .chain(prop)
        .flat_map(|row| row["evidence_refs"].as_array().into_iter().flatten())
    {
        let skip = r.get("decision_sha256").is_some() || r.get("source_capture_id").is_some();
        let aid = r.as_str().or_else(|| r["artifact_id"].as_str());
        if !skip
            && let Some(a) = aid
            && !arts.contains(a)
        {
            ids.push(a);
        }
    }
    ids
}

pub fn check_assessment_row_fields(row: &Value, pass_verdict: bool) -> Result<(), &'static str> {
    let res = row["result"]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 30)
        .ok_or("INVALID_INPUT")?;
    if !matches!(res, "pass" | "fail" | "blocked" | "not_applicable")
        || (pass_verdict && matches!(res, "fail" | "blocked"))
    {
        return Err("REVIEW_ASSESSMENT_INCOMPLETE");
    }
    row["rationale"]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 8_000)
        .ok_or("INVALID_INPUT")?;
    Ok(())
}

pub fn check_instruction_coverage<'a>(
    assessment: &'a Value,
    contract: &'a Value,
) -> Result<&'a [Value], &'static str> {
    let inst = contract["project_instruction_refs"]
        .as_array()
        .filter(|a| a.len() <= 1_000)
        .ok_or("INVALID_INPUT")?;
    let cov = assessment["instruction_coverage"]
        .as_array()
        .filter(|a| a.len() <= 1_000)
        .ok_or("INVALID_INPUT")?;
    let covered: BTreeSet<_> = cov.iter().map(Value::to_string).collect();
    let expected: BTreeSet<_> = inst.iter().map(Value::to_string).collect();
    let add = assessment["additional_requirements"]
        .as_array()
        .filter(|a| a.len() <= 100)
        .ok_or("INVALID_INPUT")?;
    if assessment["all_applicable_project_requirements_assessed"] != true
        || expected != covered
        || cov.len() != inst.len()
        || (!inst.is_empty() && add.is_empty())
    {
        return Err("REVIEW_ASSESSMENT_INCOMPLETE");
    }
    Ok(add)
}

pub fn batch_member_keys_valid(member: &Value, phase: &str) -> bool {
    const ALLOWED: [&str; 4] = ["task_id", "expected_revision", "file_scopes", "lane_scopes"];
    const REVIEW: [&str; 5] = [
        "review_request_id",
        "target_manifest_id",
        "gate",
        "key",
        "contributor_session_ids",
    ];
    member.as_object().is_some_and(|o| {
        o.keys().all(|k| {
            ALLOWED.contains(&k.as_str()) || (phase == "review" && REVIEW.contains(&k.as_str()))
        })
    })
}

pub fn batch_review_target_matches(member: &Value, target: Option<&(i64, String, i64)>) -> bool {
    target.is_some_and(|(rq, dig, mf)| {
        member["review_request_revision"].as_i64() == Some(*rq)
            && member["manifest_revision"].as_i64() == Some(*mf)
            && member["manifest_digest"].as_str() == Some(dig)
    })
}

pub fn apply_review_snapshot(
    req: &Value,
    man: &Value,
    task: &Value,
    gate: &str,
    snap: &mut Value,
) -> bool {
    if req["task_id"] != task["id"]
        || man["task_id"] != task["id"]
        || req["manifest_id"] != man["id"]
        || req["gate"] != gate
    {
        return false;
    }
    for (k, v) in [
        ("review_request_id", &req["id"]),
        ("review_request_revision", &req["revision"]),
        ("target_manifest_id", &man["id"]),
        ("manifest_revision", &man["revision"]),
        ("manifest_digest", &man["digest"]),
    ] {
        snap[k] = v.clone();
    }
    snap["gate"] = json!(gate);
    true
}
