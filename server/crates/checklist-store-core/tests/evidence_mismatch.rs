use checklist_store_core::evidence_mismatch::{
    classify_non_target_attachment, missing_attachment_details, non_target_attachment_details,
    source_capture_mismatch_details, target_mismatch_next_step, unbound_attachment_message,
};
use serde_json::json;

#[test]
fn non_target_attachment_classifications_explain_frozen_manifest_vs_reviewer_report() {
    let manifest = "man-1";
    let (reason, msg) = classify_non_target_attachment(
        "att-later-xml",
        &json!({"description": "Later EditMode XML"}),
        manifest,
    );
    assert_eq!(reason, "attachment_not_in_target_manifest");
    assert!(msg.contains("frozen target manifest man-1"), "{msg}");
    assert!(msg.contains("review_evidence_add"), "{msg}");

    let (reason, msg) = classify_non_target_attachment(
        "att-ext",
        &json!({"workspace_reference": {"verified_host_scope": true}}),
        manifest,
    );
    assert_eq!(reason, "external_reference_not_in_target_manifest");
    assert!(msg.contains("external reference"), "{msg}");
    assert!(msg.contains("review_evidence_add"), "{msg}");

    let (reason, msg) = classify_non_target_attachment(
        "att-old-rep",
        &json!({"evidence_class": "reviewer_report", "target_manifest_id": "man-0"}),
        manifest,
    );
    assert_eq!(reason, "reviewer_report_different_target");
    assert!(msg.contains("another target manifest"), "{msg}");

    let (reason, msg) = classify_non_target_attachment(
        "att-other-rev",
        &json!({
            "evidence_class": "reviewer_report",
            "target_manifest_id": "man-1",
            "author": "other-rev",
            "author_session_id": "other-sess",
        }),
        manifest,
    );
    assert_eq!(reason, "reviewer_report_other_author");
    assert!(msg.contains("another reviewer's report"), "{msg}");
}

#[test]
fn mismatch_details_and_preflight_next_step_guide_review_evidence_add() {
    let details = non_target_attachment_details("att-xml", &json!({}), "man-1");
    assert_eq!(details["reason"], "attachment_not_in_target_manifest");
    assert_eq!(
        details["accepted_sources"],
        json!(["frozen_target_manifest", "review_evidence_add"])
    );
    let step = target_mismatch_next_step("REVIEW_TARGET_MISMATCH", &details).expect("next step");
    assert_eq!(step["tool"], "review_evidence_add");

    let missing = missing_attachment_details(Some("att-missing"), "man-1");
    assert_eq!(missing["reason"], "attachment_not_in_target_or_unavailable");
    assert!(target_mismatch_next_step("REVIEW_TARGET_MISMATCH", &missing).is_none());

    let src = source_capture_mismatch_details("man-1", "cap-old");
    assert_eq!(src["reason"], "source_capture_not_in_target_manifest");
    assert!(
        src["message"]
            .as_str()
            .unwrap()
            .contains("review_evidence_add")
    );

    let unbound = unbound_attachment_message("att-xml", "later.xml", "man-1");
    assert!(unbound.contains("attachment_add"), "{unbound}");
    assert!(unbound.contains("review_evidence_add"), "{unbound}");
}
