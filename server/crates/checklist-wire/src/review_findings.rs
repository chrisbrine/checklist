//! Pure wire JSON helpers for review findings, inspected images, cause tasks, and batch claims.

use crate::review_wire::batch_review_target_matches;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};

pub fn finding_view_json(
    details: &Value,
    (id, task, gate, severity, state, revision): (&str, &str, &str, &str, &str, i64),
) -> Value {
    let mut r = details.clone();
    r["id"] = json!(id);
    r["task_id"] = json!(task);
    r["gate"] = json!(gate);
    r["severity"] = json!(severity);
    r["state"] = json!(state);
    r["revision"] = json!(revision);
    r
}

pub fn check_inspected_images<E>(
    manifest_id: &str,
    (rows, proposed, distinct): (&[Value], &[Value], &BTreeSet<&str>),
    pass_verdict: bool,
    mut is_image: impl FnMut(&str, &Value) -> Result<bool, E>,
    on_err: fn(&'static str) -> E,
) -> Result<Vec<Value>, E> {
    let mut images = BTreeSet::new();
    for row in rows {
        let id = row["artifact_id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 512)
            .ok_or_else(|| on_err("INVALID_INPUT"))?;
        if !is_image(id, &row["sha256"])? {
            continue;
        }
        images.insert(id);
        let bad = proposed
            .iter()
            .find(|r| r["artifact_id"] == id)
            .is_some_and(|i| {
                i["sha256"] != row["sha256"] || i["target_manifest_id"] != manifest_id
            });
        if bad {
            return Err(on_err("REVIEW_TARGET_MISMATCH"));
        }
    }
    if !distinct.is_subset(&images) {
        return Err(on_err("REVIEW_TARGET_MISMATCH"));
    }
    if pass_verdict && *distinct != images {
        return Err(on_err("IMAGE_INSPECTION_REQUIRED"));
    }
    Ok(proposed.to_vec())
}

pub fn validate_cause_task_fields<'a>(
    check: &'a Value,
    task: &str,
    parse_id: fn(&'a Value) -> Option<&'a str>,
) -> Result<Option<&'a str>, (&'static str, Value)> {
    let bad = |f, e| ("INVALID_INPUT", json!({"field": f, "expected": e}));
    let Some(cause) = check.get("failure_cause") else {
        if check.get("cause_task_id").is_some() {
            return Err(bad(
                "checks[].cause_task_id",
                "only allowed when failure_cause is other_ticket",
            ));
        }
        return Ok(None);
    };
    if !matches!(check["result"].as_str(), Some("fail" | "failed")) {
        return Err(bad(
            "checks[].result",
            "fail or failed when failure_cause is set",
        ));
    }
    match cause.as_str() {
        Some("defect" | "environment") if check.get("cause_task_id").is_none() => Ok(None),
        Some("other_ticket") => {
            let other = parse_id(&check["cause_task_id"])
                .ok_or_else(|| bad("checks[].cause_task_id", "valid task ID"))?;
            if other == task {
                return Err(bad(
                    "checks[].cause_task_id",
                    "task ID other than this task",
                ));
            }
            Ok(Some(other))
        }
        _ => Err(bad(
            "checks[].failure_cause",
            "defect, environment, or other_ticket (with cause_task_id)",
        )),
    }
}

pub fn resolution_details_json(
    (rid, fid, disp, reason): (&str, &str, &str, &str),
    (review, manifest_id, refs): (&str, &str, &[Value]),
    (principal, session): (&str, &str),
) -> Value {
    json!({"id":rid,"finding_id":fid,"disposition":disp,"review_id":review,
        "manifest_id":manifest_id,"reason":reason,"evidence_refs":refs,
        "actor":principal,"session_id":session,"origin":"agent"})
}

pub fn proposed_finding_details_json(
    row: &Value,
    (client_ref, description, cause): (&str, &str, String),
    (refs, manifest_id, review): (&[Value], &str, &str),
    (principal, session): (&str, &str),
) -> Value {
    json!({"client_ref":client_ref,"description":description,"evidence_refs":refs,"cause_id":cause,
        "same_cause_as":row["same_cause_as"],"manifest_id":manifest_id,"review_id":review,
        "author":principal,"author_session_id":session})
}

pub fn waiver_details_json(
    (rid, fid, reason): (&str, &str, &str),
    (origin, principal, issuer, proof): (&str, &str, &str, Option<String>),
) -> Value {
    let kind = if proof.is_some() {
        "owner_waiver"
    } else {
        "agent_waiver"
    };
    let sid = proof.is_none().then_some(issuer);
    json!({"id":rid,"finding_id":fid,"disposition":"waived","reason":reason,"waiver_kind":kind,
        "origin":origin,"actor":principal,"session_id":sid,"owner_proof_id":proof})
}

pub type BatchTargetMap = HashMap<(String, String, String, String), (i64, String, i64)>;

pub enum ClaimMemberFault {
    StaleAcceptance(Value, Value),
    TargetMismatch,
    InvalidInput,
}

pub fn check_claim_member_target(
    m: &Value,
    task: &Value,
    tid: &str,
    rev: bool,
    rtargets: &BatchTargetMap,
) -> Result<(), ClaimMemberFault> {
    let acc = task.get("acceptance_revision").cloned().unwrap_or(json!(1));
    if acc != m["acceptance_revision"] {
        let exp = json!({"task_id":m["task_id"],"acceptance_revision":acc});
        let act = json!({"acceptance_revision":m["acceptance_revision"]});
        return Err(ClaimMemberFault::StaleAcceptance(exp, act));
    }
    if rev {
        let rq = m["review_request_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(ClaimMemberFault::InvalidInput)?;
        let tm = m["target_manifest_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(ClaimMemberFault::InvalidInput)?;
        let gate = m["gate"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= 200)
            .ok_or(ClaimMemberFault::InvalidInput)?;
        let key = (rq.into(), tid.into(), tm.into(), gate.into());
        if !batch_review_target_matches(m, rtargets.get(&key)) {
            return Err(ClaimMemberFault::TargetMismatch);
        }
    }
    Ok(())
}

pub fn report_binding_matches(
    cur: &Value,
    attempt: &str,
    manifest: &str,
    object_id: &str,
    title: &str,
    measures: Option<&Value>,
) -> bool {
    cur["review_attempt_id"].as_str().is_none_or(|p| {
        p == attempt
            && cur["target_manifest_id"] == manifest
            && cur["review_object_id"] == object_id
            && cur["description"] == title
            && cur.get("measures") == measures
    })
}

pub fn managed_row_matches((s, d, oid): (&str, &Value, &str), hash: &str) -> bool {
    s == hash && d["review_object_id"].as_str().is_none_or(|e| e == oid)
}
