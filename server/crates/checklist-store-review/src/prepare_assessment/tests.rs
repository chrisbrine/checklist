use super::build::{TemplateTarget, build_template};
use super::db::ImageAttachmentRow;
use crate::helpers::validate_assessment_shape;
use crate::submit_prepare::db::{PriorManifestRow, PriorReviewRow};
use serde_json::{Value, json};

const SHA_CONTRACT: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const SHA_MANIFEST: &str = "2222222222222222222222222222222222222222222222222222222222222222";
const SHA_PRIOR: &str = "3333333333333333333333333333333333333333333333333333333333333333";
const SHA_IMG: &str = "4444444444444444444444444444444444444444444444444444444444444444";
const SHA_CAP: &str = "5555555555555555555555555555555555555555555555555555555555555555";
const SHA_REP: &str = "6666666666666666666666666666666666666666666666666666666666666666";

fn sample_target() -> TemplateTarget<'static> {
    TemplateTarget {
        project_id: "proj-1",
        task_id: "task-1",
        task_key: "CL-659",
        ticket_revision: 7,
        attempt_id: "att-rev-2",
        request_id: "req-2",
        manifest_id: "man-2",
        gate: "review",
        acceptance_revision: 3,
    }
}

fn sample_review_ctx() -> Value {
    json!({
        "target_manifest": {
            "id": "man-2",
            "digest": SHA_MANIFEST,
            "evidence": {
                "kind": "source",
                "source_capture": {"capture_id": "cap-2", "sha256": SHA_CAP},
                "artifact_refs": [{"artifact_id": "att-img", "sha256": SHA_IMG}],
                "acceptance_evidence": [{
                    "item": 0,
                    "evidence_refs": [{"kind": "carried", "producer": "ci-bot", "target": "man-1", "sha256": SHA_PRIOR}]
                }]
            }
        },
        "review_contract": {
            "sha256": SHA_CONTRACT,
            "acceptance": [
                {"id": "acceptance:0", "text": "Template leaves judgments unset", "required_proof": ["test"]},
                {"id": "acceptance:1", "text": "Changed target invalidates prior approval"}
            ],
            "project_requirements": [
                {"id": "project:brief", "kind": "project_brief", "text": "Keep quality strict."},
                {"id": "project:review-reject-bar", "kind": "review_reject_bar", "text": "Reject defects."}
            ],
            "project_instruction_refs": [{"path": "AGENTS.md", "sha256": SHA_CAP}],
            "review_requirements": {
                "requirement": {
                    "required_evidence_types": ["reviewer_report", "source_capture"]
                }
            }
        },
        "review_evidence_requirements": {
            "eligible_evidence": [{
                "artifact_id": "att-rep",
                "sha256": SHA_REP,
                "name": "review-report.md",
                "source": "reviewer_report",
                "evidence_class": "reviewer_report",
                "selector": {"artifact_id": "att-rep", "sha256": SHA_REP}
            }]
        },
        "findings": [{"id": "f-open", "state": "open", "severity": "blocking"}]
    })
}

fn sample_prior_history() -> (Vec<PriorManifestRow>, Vec<PriorReviewRow>) {
    let manifests = vec![PriorManifestRow {
        id: "man-1".into(),
        digest: SHA_PRIOR.into(),
        details: json!({
            "author_principal": "agent:impl",
            "evidence": {"checks": [{"name": "cargo_clippy", "result": "passed"}]}
        }),
    }];
    let reviews = vec![PriorReviewRow {
        id: "rev-1".into(),
        manifest_id: "man-1".into(),
        gate: "review".into(),
        verdict: "pass".into(),
        actor: "agent:rev-prev".into(),
        details: json!({"checks": [{"name": "integration_suite", "result": "passed"}]}),
    }];
    (manifests, reviews)
}

#[test]
fn template_populates_exact_contract_and_keeps_all_judgments_unset() {
    let target = sample_target();
    let ctx = sample_review_ctx();
    let images = vec![ImageAttachmentRow {
        id: "att-img".into(),
        artifact_id: None,
        name: "screen.png".into(),
        sha256: Some(SHA_IMG.into()),
        details: json!({"content_type": "image/png"}),
    }];
    let (prior_manifests, prior_reviews) = sample_prior_history();
    let reply = build_template(&target, &ctx, "cur-9".into(), &images, &prior_manifests, &prior_reviews);
    assert_eq!(reply["read_only"], true);
    assert_eq!(reply["records_verdict"], false);
    assert_eq!(reply["claim_token_omitted"], true);
    let draft = &reply["draft_review"];
    assert_eq!(draft["verdict"], Value::Null);
    assert_eq!(draft["findings"], Value::Null);
    assert_eq!(draft["inspected_images"], Value::Null);
    assert!(draft.get("claim_token").is_none());
    let assessment = &draft["review_assessment"];
    assert_unset_assessment_rows(assessment);
    assert_required_images_and_evidence(&reply);
}

fn assert_unset_assessment_rows(assessment: &Value) {
    validate_assessment_shape(assessment, "man-2", &json!(SHA_CONTRACT)).unwrap();
    assert_eq!(assessment["all_applicable_project_requirements_assessed"], Value::Null);
    assert_eq!(assessment["acceptance"][0]["requirement_id"], "acceptance:0");
    assert_eq!(assessment["acceptance"][0]["required_proof"], json!(["test"]));
    assert_eq!(assessment["acceptance"][0]["result"], Value::Null);
    assert_eq!(assessment["acceptance"][0]["rationale"], Value::Null);
    assert_eq!(assessment["project_requirements"][0]["requirement_id"], "project:brief");
    assert_eq!(assessment["project_requirements"][0]["result"], Value::Null);
    assert_eq!(assessment["instruction_coverage"], json!([{"path": "AGENTS.md", "sha256": SHA_CAP}]));
}

fn assert_required_images_and_evidence(reply: &Value) {
    assert_eq!(reply["additional_requirements_required"], true);
    assert_eq!(reply["required_inspected_images"][0]["artifact_id"], "att-img");
    assert_eq!(reply["required_evidence_types"], json!(["reviewer_report", "source_capture"]));
    let sources: Vec<_> = reply["eligible_evidence"].as_array().unwrap()
        .iter().filter_map(|e| e["source"].as_str()).collect();
    assert!(sources.contains(&"reviewer_report"));
    assert!(sources.contains(&"source_capture"));
}

#[test]
fn changed_target_invalidates_prior_pass_while_preserving_carried_check_candidates() {
    let target = sample_target();
    let ctx = sample_review_ctx();
    let (prior_manifests, prior_reviews) = sample_prior_history();
    let reply = build_template(&target, &ctx, "cur-10".into(), &[], &prior_manifests, &prior_reviews);
    let status = &reply["prior_target_status"];
    assert_eq!(status["prior_approval_invalidated"], true);
    assert_eq!(status["invalidation_reason"], "target_manifest_changed");
    assert_eq!(status["prior_verdict_manifest_id"], "man-1");
    assert_eq!(status["prior_verdict_id"], "rev-1");
    let carried = status["carried_check_candidates"].as_array().unwrap();
    assert_eq!(carried.len(), 3);
    assert!(carried.iter().all(|c| c["requires_individual_justification"] == true));
    assert!(carried.iter().any(|c| c["check_name"] == "integration_suite"));
    assert!(carried.iter().any(|c| c["check_name"] == "cargo_clippy"));
    assert!(carried.iter().any(|c| c["producer"] == "ci-bot"));
}
