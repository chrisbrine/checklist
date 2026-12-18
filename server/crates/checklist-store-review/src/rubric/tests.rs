use super::*;

const SHA1: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const SHA2: &str = "2222222222222222222222222222222222222222222222222222222222222222";

fn manifest_with_runner_report() -> Value {
    json!({
        "evidence": {
            "artifact_refs": [],
            "acceptance_evidence": [{
                "item": 0,
                "evidence_refs": [{
                    "kind": "check_runner_report",
                    "attachment_id": "runner-1",
                    "sha256": SHA1,
                    "build_id": "build-42"
                }]
            }]
        }
    })
}

fn contract_requiring(types: &[&str]) -> Value {
    json!({"review_requirements":{"requirement":{"required_evidence_types": types}}})
}

fn test_scope<'a>(manifest: &'a Value, contract: &'a Value) -> RubricScope<'a> {
    RubricScope {
        project: "p",
        task: "t",
        write: false,
        attempt_id: "att-rev",
        actor_issuer: "rev-sess",
        manifest_id: "m1",
        manifest_details: manifest,
        contract,
    }
}

fn candidate(id: &str, artifact_id: Option<&str>, sha: &str, details: Value) -> CandidateRow {
    CandidateRow {
        id: id.into(),
        artifact_id: artifact_id.map(str::to_owned),
        name: format!("{id}.md"),
        mode: "managed".into(),
        sha256: Some(sha.into()),
        details,
    }
}

#[test]
fn accepts_check_runner_report_from_acceptance_evidence_for_all_classes() {
    let manifest = manifest_with_runner_report();
    let contract = contract_requiring(&["text_record"]);
    let scope = test_scope(&manifest, &contract);
    let cited = manifest_cited_attachments(&manifest);
    let reference = json!({"artifact_id": "runner-1", "sha256": SHA1});

    for (details, expects_text) in [
        (json!({"evidence_class": "text_record"}), true),
        (
            json!({"evidence_class": "reviewer_report", "author_session_id": "runner-sess", "review_attempt_id": "other"}),
            true,
        ),
        (json!({}), false),
    ] {
        let mut coverage = BTreeSet::new();
        let row = candidate("runner-1", Some("runner-1"), SHA1, details);
        assert!(classify_candidate(&row, &reference, &cited, &scope, &mut coverage).is_none());
        assert!(!coverage.contains("reviewer_report"));
        assert_eq!(coverage.contains("text_record"), expects_text);
    }
}

#[test]
fn check_runner_reviewer_report_never_satisfies_reviewer_report_rubric() {
    let manifest = manifest_with_runner_report();
    let contract = contract_requiring(&["reviewer_report"]);
    let scope = test_scope(&manifest, &contract);
    let cited = manifest_cited_attachments(&manifest);
    let row = candidate(
        "runner-1",
        Some("runner-1"),
        SHA1,
        json!({"evidence_class": "reviewer_report", "author_session_id": "runner-sess", "review_attempt_id": "runner-att"}),
    );
    let mut coverage = BTreeSet::new();
    assert!(classify_candidate(&row, &json!({"artifact_id":"runner-1","sha256":SHA1}), &cited, &scope, &mut coverage).is_none());
    let reply = build_assessment_reply(&contract, coverage, Vec::new());
    assert_eq!(reply["ambiguous_reference_count"], 0);
    assert_eq!(reply["missing_evidence_types"], json!(["reviewer_report"]));
    assert!(has_gaps(&reply));
}

#[test]
fn refuses_two_matching_targets_and_names_both_candidates() {
    let c1 = candidate("att-1", Some("shared"), SHA1, json!({"evidence_class": "text_record"}));
    let c2 = candidate("att-2", Some("shared"), SHA1, json!({"evidence_class": "text_record"}));
    let all = [c1, c2];
    let exact = [&all[0], &all[1]];
    assert!(is_ambiguous_match("shared", &all, &exact));
    let entry = multiple_targets_entry(&json!({"artifact_id": "shared", "sha256": SHA1}), "shared", &exact);
    assert_eq!(entry["reason"], "multiple_targets");
    assert_eq!(entry["candidates"].as_array().unwrap().len(), 2);
    let msg = entry["message"].as_str().unwrap();
    assert!(msg.contains("att-1 (att-1.md)"));
    assert!(msg.contains("att-2 (att-2.md)"));

    let contract = contract_requiring(&[]);
    let reply = build_assessment_reply(&contract, BTreeSet::new(), vec![entry]);
    assert!(has_gaps(&reply));
    assert_eq!(reply["ambiguous_reference_count"], 1);
    assert!(reply["message"].as_str().unwrap().contains("att-1 (att-1.md)"));
}

#[test]
fn canonical_id_with_distinct_digest_disambiguates_alias_collision() {
    let c1 = candidate("att-1", Some("att-1"), SHA1, json!({"evidence_class": "text_record"}));
    let c2 = candidate("att-2", Some("att-1"), SHA2, json!({"evidence_class": "text_record"}));
    let all = [c1, c2];
    let exact = [&all[0]];
    assert!(!is_ambiguous_match("att-1", &all, &exact));
    let exact_alias = [&all[1]];
    assert!(is_ambiguous_match("att-1", &all, &exact_alias));
}

#[test]
fn detects_conflicting_digests_and_unrelated_attachments() {
    let refs = [
        json!({"artifact_id": "a1", "sha256": SHA1}),
        json!({"artifact_id": "a1", "sha256": SHA2}),
    ];
    assert!(conflicting_artifact_ids(&refs).contains("a1"));
    let manifest = manifest_with_runner_report();
    let cited = manifest_cited_attachments(&manifest);
    let contract = contract_requiring(&[]);
    let scope = test_scope(&manifest, &contract);
    let unrelated = candidate("other", Some("other"), SHA2, json!({"target_manifest_id": "m0"}));
    let mut coverage = BTreeSet::new();
    let problem = classify_candidate(
        &unrelated,
        &json!({"artifact_id": "other", "sha256": SHA2}),
        &cited,
        &scope,
        &mut coverage,
    )
    .unwrap();
    assert_eq!(problem["reason"], "unbound_to_manifest");
    assert_eq!(problem["candidates"][0]["id"], "other");
}

#[test]
fn eligible_evidence_lists_check_runner_report_selector() {
    let manifest = manifest_with_runner_report();
    let cited = manifest_cited_attachments(&manifest);
    let rows = [candidate("runner-1", Some("runner-1"), SHA1, json!({"evidence_class": "text_record"}))];
    let scope = EligibleScope {
        project: "p",
        task: "t",
        manifest_id: "m1",
        manifest_details: &manifest,
        attempt_id: Some("att-rev"),
        actor_issuer: "rev-sess",
    };
    let items = build_eligible_items(&rows, &cited, &scope);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["source"], "check_runner_report");
    assert_eq!(items[0]["build_id"], "build-42");
    assert_eq!(items[0]["selector"], json!({"artifact_id": "runner-1", "sha256": SHA1}));
}

#[test]
fn annotate_item_fault_adds_zero_and_one_based_indices() {
    let fault = Fault::stale_evidence("stale", json!({}), json!({}), "retry");
    let Fault::Rule("EVIDENCE_STALE", details) = annotate_item_fault(fault, 2) else {
        panic!("expected EVIDENCE_STALE");
    };
    assert_eq!(details["item_index"], 2);
    assert_eq!(details["item"], 3);
}
