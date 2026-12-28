use super::{Collector, MAX_ISSUES};
use checklist_store_projects::Fault;
use serde_json::{Value, json};

#[test]
fn valid_response_is_read_only_and_untruncated() {
    let mut col = Collector::new("work_submit");
    col.set_revision(7);
    col.check("claim_authority", true, None);
    col.check("revisions", true, None);
    let out = col.finish();
    assert_eq!(out["read_only"], true);
    assert_eq!(out["mutates_state"], false);
    assert_eq!(out["rechecks_on_write"], true);
    assert_eq!(out["operation"], "work_submit");
    assert_eq!(out["valid"], true);
    assert_eq!(out["status"], "valid");
    assert_eq!(out["current_revision"], 7);
    assert_eq!(out["issue_count"], 0);
    assert_eq!(out["truncated"], false);
    assert_eq!(out["issues"], json!([]));
    assert_eq!(out["unavailable_checks"], json!([]));
    assert_eq!(out["missing_evidence"], json!([]));
}

#[test]
fn unavailable_check_is_distinct_from_failed_check() {
    let mut col = Collector::new("work_submit");
    col.check("revisions", true, None);
    col.unavailable("source_capture_archive", "archive verifier unavailable");
    let incomplete = col.finish();
    assert_eq!(incomplete["valid"], false);
    assert_eq!(incomplete["status"], "incomplete_checks");
    assert_eq!(incomplete["issue_count"], 0);
    assert_eq!(incomplete["unavailable_checks"].as_array().unwrap().len(), 1);
    assert_eq!(incomplete["checks"][1]["status"], "unavailable");

    let mut both = Collector::new("review_record");
    both.unavailable("review_assessment", "target manifest missing");
    both.code("target_manifest_id", "REVIEW_TARGET_MISMATCH").unwrap();
    both.check("target_and_revisions", false, None);
    let invalid = both.finish();
    assert_eq!(invalid["valid"], false);
    assert_eq!(invalid["status"], "invalid");
    assert_eq!(invalid["issue_count"], 1);
    assert_eq!(invalid["checks"][0]["status"], "unavailable");
    assert_eq!(invalid["checks"][1]["status"], "failed");
    assert_eq!(invalid["unavailable_checks"][0]["check"], "review_assessment");
}

fn seed_simultaneous_review_errors() -> Collector {
    let mut col = Collector::new("review_record");
    col.push_fault(
        "expected_revision",
        Fault::Rule("REVISION_CONFLICT", json!({"current_revision": 9, "expected": 9, "actual": 4})),
        None,
    )
    .unwrap();
    col.code("session", "REVIEW_INDEPENDENCE").unwrap();
    col.push_fault(
        "acceptance_evidence",
        Fault::Rule(
            "ACCEPTANCE_EVIDENCE_MISSING",
            json!({"item_index": 2, "uncovered_items": [{"item": 3, "reason": "proof missing"}]}),
        ),
        None,
    )
    .unwrap();
    col.push_fault(
        "review_assessment.acceptance[0].rationale",
        Fault::Rule("INVALID_INPUT", json!({"field": "rationale", "expected": "non-empty string"})),
        None,
    )
    .unwrap();
    col.push_fault(
        "attempt_id",
        Fault::Rule("POLICY_ACK_REQUIRED", json!({"next_tool": "policy_acknowledge"})),
        None,
    )
    .unwrap();
    col.push("human_requests", "warning", "BLOCKING_REQUEST_EXISTS", "Open blocking request.", json!({}));
    col
}

fn assert_revision_and_independence_issues(issues: &[Value]) {
    assert_eq!(issues[0]["path"], "expected_revision");
    assert_eq!(issues[0]["code"], "REVISION_CONFLICT");
    assert_eq!(issues[0]["current_revision"], 9);
    assert_eq!(issues[0]["next_step"]["tool"], "task_context");
    assert_eq!(issues[1]["code"], "REVIEW_INDEPENDENCE");
    assert_eq!(issues[1]["next_step"]["tool"], "review_prepare");
}

fn assert_evidence_and_policy_issues(issues: &[Value]) {
    assert_eq!(issues[2]["path"], "acceptance_evidence[2]");
    assert_eq!(issues[2]["next_step"]["tool"], "work_submit_prepare");
    assert_eq!(issues[3]["path"], "review_assessment.acceptance[0].rationale");
    assert_eq!(issues[4]["next_step"]["tool"], "policy_acknowledge");
    assert_eq!(issues[5]["severity"], "warning");
}

#[test]
fn collects_simultaneous_errors_with_paths_revisions_and_next_steps() {
    let out = seed_simultaneous_review_errors().finish();
    assert_eq!(out["valid"], false);
    assert_eq!(out["status"], "invalid");
    assert_eq!(out["current_revision"], 9);
    assert_eq!(out["issue_count"], 6);
    assert_eq!(out["truncated"], false);
    let issues = out["issues"].as_array().unwrap();
    assert_revision_and_independence_issues(issues);
    assert_evidence_and_policy_issues(issues);
    assert_eq!(out["missing_evidence"].as_array().unwrap().len(), 1);
}

#[test]
fn warning_only_keeps_valid_true() {
    let mut col = Collector::new("work_submit");
    col.push("human_requests", "warning", "BLOCKING_REQUEST_EXISTS", "Open request.", json!({}));
    let out = col.finish();
    assert_eq!(out["valid"], true);
    assert_eq!(out["status"], "valid");
    assert_eq!(out["issue_count"], 1);
}

#[test]
fn bounds_issues_at_max_and_marks_truncated() {
    let mut col = Collector::new("batch_submit");
    for i in 0..(MAX_ISSUES + 20) {
        col.bad(&format!("members[{i}].attempt_id"), "valid attempt id")
            .unwrap();
    }
    let out = col.finish();
    assert_eq!(out["valid"], false);
    assert_eq!(out["status"], "invalid");
    assert_eq!(out["issue_count"], MAX_ISSUES + 20);
    assert_eq!(out["truncated"], true);
    assert_eq!(out["issues"].as_array().unwrap().len(), MAX_ISSUES);
}

#[test]
fn merge_member_prefixes_paths_checks_and_respects_truncation_bound() {
    let mut batch = Collector::new("batch_review_record");
    batch.set_revision(3);

    let mut m0 = Collector::new("review_record");
    m0.code("session", "REVIEW_INDEPENDENCE").unwrap();
    m0.check("claim_and_independence", false, None);
    m0.add_missing(json!({"artifact_id": "img-1"}));

    let mut m1 = Collector::new("review_record");
    m1.unavailable("review_assessment", "stale target");
    for i in 0..MAX_ISSUES {
        m1.bad(&format!("findings[{i}].description"), "non-empty").unwrap();
    }

    batch.merge_member("members[0].", m0);
    batch.merge_member("members[1].", m1);
    let out = batch.finish();
    assert_eq!(out["status"], "invalid");
    assert_eq!(out["issue_count"], MAX_ISSUES + 1);
    assert_eq!(out["truncated"], true);
    assert_eq!(out["issues"].as_array().unwrap().len(), MAX_ISSUES);
    assert_eq!(out["issues"][0]["path"], "members[0].session");
    assert_eq!(out["issues"][1]["path"], "members[1].findings[0].description");
    assert_eq!(out["checks"][0]["check"], "members[0].claim_and_independence");
    assert_eq!(out["checks"][1]["check"], "members[1].review_assessment");
    assert_eq!(out["unavailable_checks"][0]["check"], "members[1].review_assessment");
    assert_eq!(out["missing_evidence"], json!([{"artifact_id": "img-1"}]));
}

#[test]
fn preflight_keeps_the_manifest_result_path_in_a_batch() {
    let mut member = Collector::new("work_submit");
    let checks = [json!({"name":"api","result":"30 tests passed"})];
    let refs = [json!({"item":0,"evidence_refs":[{"kind":"check","name":"api"}]})];
    let result = crate::validation::coverage(&[json!("API tests")], &refs, &checks);
    assert!(member.inv(result).unwrap().is_none());
    let mut batch = Collector::new("batch_submit");
    batch.merge_member("members[2].", member);
    let out = batch.finish();
    assert_eq!(out["valid"], false);
    let issue = &out["issues"][0];
    assert_eq!(issue["code"], "INVALID_INPUT");
    assert_eq!(
        issue["path"],
        "members[2].evidence_manifest.checks[0].result"
    );
    assert!(
        issue["expected"]
            .as_str()
            .unwrap()
            .contains("passed, failed or not_run")
    );
}
