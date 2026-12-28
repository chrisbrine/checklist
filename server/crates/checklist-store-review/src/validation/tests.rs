use super::*;

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn refused(input: Value, checks: Value) -> Invalid {
    let items = [json!("First result"), json!("Second result")];
    let input = input.as_array().cloned().unwrap_or_default();
    let checks = checks.as_array().cloned().unwrap_or_default();
    coverage(&items, &input, &checks).unwrap_err()
}

#[test]
fn item_refusals_name_the_input_position() {
    let invalid = refused(json!([{"item":0,"limitation":"x"},{"item":2}]), json!([]));
    assert_eq!(invalid.field, "acceptance_evidence[1].item");
    assert_eq!(invalid.expected, "0-based acceptance item index below 2");
    let invalid = refused(json!([{"item":1,"limitation":"x"},{"item":1}]), json!([]));
    assert_eq!(
        invalid.details(),
        json!({"field":"acceptance_evidence[1].item","expected":"an item index that no other entry uses"})
    );
}

#[test]
fn reference_refusals_name_the_reference_key() {
    let wrong_kind = json!([{"item":0,"evidence_refs":[{"kind":"file"}]}]);
    assert_eq!(
        refused(wrong_kind, json!([])).field,
        "acceptance_evidence[0].evidence_refs[0].kind"
    );
    let bad_sha = json!([{"item":1,"evidence_refs":[
        {"kind":"carried","producer":"p","target":"t","sha256":SHA},
        {"kind":"attachment","attachment_id":"a","sha256":"x"}]}]);
    assert_eq!(
        refused(bad_sha, json!([])).field,
        "acceptance_evidence[0].evidence_refs[1].sha256"
    );
    let unknown_check = json!([{"item":0,"evidence_refs":[{"kind":"check","name":"unit"}]}]);
    let invalid = refused(unknown_check, json!([{"name":"other","result":"passed"}]));
    assert_eq!(
        invalid.field,
        "acceptance_evidence[0].evidence_refs[0].name"
    );
    let observation = json!([{"item":0,"observation":"remote"}]);
    assert_eq!(
        refused(observation, json!([])).expected,
        "one of owner, installed, native"
    );
}

#[test]
fn matching_check_with_bad_result_names_the_manifest_entry() {
    let input = json!([{"item":0,"evidence_refs":[{"kind":"check","name":"api"}]}]);
    for check in [
        json!({"name":"api","result":"30 API tests passed"}),
        json!({"label":"api"}),
        json!({"name":"api","result":null}),
        json!({"name":"api","result":true}),
    ] {
        let invalid = refused(
            input.clone(),
            json!([{"name":"other","result":"passed"},check]),
        );
        assert_eq!(invalid.field, "evidence_manifest.checks[1].result");
        assert_eq!(
            invalid.expected,
            "one of passed, failed or not_run. Put descriptive text in label"
        );
    }
}

#[test]
fn valid_check_result_wins_and_only_passed_proves_a_test() {
    let input = [json!({"item":0,"evidence_refs":[{"kind":"check","name":"api"}]})];
    let required = [json!({"text":"API tests pass","required_proof":["test"]})];
    for result in ["passed", "failed", "not_run"] {
        let checks = [
            json!({"label":"api"}),
            json!({"name":"api","label":"30 tests","result":result}),
        ];
        let (_, uncovered) = coverage(&[json!("API tests")], &input, &checks).unwrap();
        assert!(uncovered.is_empty());
        let (_, uncovered) = coverage(&required, &input, &checks).unwrap();
        assert_eq!(uncovered.is_empty(), result == "passed");
    }
}

#[test]
fn uncovered_items_keep_recorded_numbering() {
    let items = [json!("First result"), json!("Second result")];
    let input = [
        json!({"item":0,"evidence_refs":[{"kind":"check","name":"unit"}]}),
        json!({"item":1,"observation":"installed","limitation":"none"}),
    ];
    let checks = [json!({"label":"unit","result":"passed"})];
    let (normalized, uncovered) = coverage(&items, &input, &checks).unwrap();
    assert_eq!(normalized.len(), 1);
    assert_eq!(normalized[0]["item"], 0);
    assert_eq!(
        uncovered,
        [json!({"item":2,"text":"Second result","reason":"a check-runner report is required"})]
    );
}

#[test]
fn verdict_reasons_follow_the_outcome() {
    for (label, expected) in [("pass", Verdict::Pass), ("reject", Verdict::Reject)] {
        assert_eq!(verdict(&json!({"verdict":label})), Ok(expected));
        assert_eq!(verdict(&json!({"verdict":label,"reason":"Reviewed evidence"})), Ok(expected));
        assert_eq!(verdict(&json!({"verdict":label,"reason":false})), Err("INVALID_INPUT"));
    }
    assert_eq!(verdict(&json!({"verdict":"evidence_missing"})), Err("INVALID_INPUT"));
}

#[test]
fn required_proof_refuses_limitation_only_and_names_missing_kinds() {
    let items = [
        json!({"text": "Unit suite passes", "required_proof": ["test"]}),
        json!({"text": "Installed check", "required_proof": ["installed"]}),
        json!({"text": "Owner sign-off", "required_proof": ["owner"]}),
    ];
    let checks = [json!({"name": "unit", "result": "not_run"})];
    let input = [
        json!({"item": 0, "evidence_refs": [{"kind": "check", "name": "unit"}], "limitation": "not run"}),
        json!({"item": 1, "evidence_refs": [{"kind": "attachment", "attachment_id": "a", "sha256": SHA}], "limitation": "no build"}),
        json!({"item": 2, "limitation": "asked owner"}),
    ];
    let (covered, uncovered) = coverage(&items, &input, &checks).unwrap();
    assert!(covered.is_empty());
    assert_eq!(uncovered.len(), 3);
    assert_eq!(uncovered[0]["item"], 1);
    assert_eq!(uncovered[0]["item_index"], 0);
    assert_eq!(uncovered[0]["missing_proof"], json!(["test"]));
    assert_eq!(uncovered[1]["item"], 2);
    assert_eq!(uncovered[1]["item_index"], 1);
    assert_eq!(uncovered[1]["missing_proof"], json!(["installed"]));
    assert_eq!(uncovered[2]["item"], 3);
    assert_eq!(uncovered[2]["item_index"], 2);
    assert_eq!(uncovered[2]["missing_proof"], json!(["owner"]));
}

#[test]
fn required_proof_accepts_matching_proofs_and_carried_evidence() {
    let items = [
        json!({"text": "Unit suite passes", "required_proof": ["test"]}),
        json!({"text": "Installed check", "required_proof": ["installed"]}),
        json!({"text": "Native check", "required_proof": ["native"]}),
        json!({"text": "Owner sign-off", "required_proof": ["owner"]}),
    ];
    let checks = [json!({"name": "unit", "result": "passed"})];
    let input = [
        json!({"item": 0, "evidence_refs": [{"kind": "check", "name": "unit"}]}),
        json!({"item": 1, "observation": "installed", "evidence_refs": [
            {"kind": "check_runner_report", "attachment_id": "r1", "sha256": SHA, "build_id": "b1"}
        ]}),
        json!({"item": 2, "observation": "native", "evidence_refs": [
            {"kind": "carried", "producer": "observer", "target": "app", "sha256": SHA}
        ]}),
        json!({"item": 3, "observation": "owner"}),
    ];
    let (covered, uncovered) = coverage(&items, &input, &checks).unwrap();
    assert!(uncovered.is_empty(), "{uncovered:?}");
    assert_eq!(covered.len(), 4);
    assert_eq!(covered[0]["required_proof"], json!(["test"]));
    assert_eq!(covered[1]["required_proof"], json!(["installed"]));
    assert_eq!(covered[2]["required_proof"], json!(["native"]));
    assert_eq!(covered[3]["required_proof"], json!(["owner"]));
}

#[test]
fn owner_proof_uncovered_flags_items_requiring_ticket_scoped_owner_proof() {
    let covered = [
        json!({"item": 0, "text": "Plain check", "required_proof": ["test"]}),
        json!({"item": 1, "text": "Owner approved design", "required_proof": ["owner"], "observation": "owner"}),
    ];
    let uncovered = owner_proof_uncovered(&covered);
    assert_eq!(uncovered.len(), 1);
    assert_eq!(uncovered[0]["item"], 2);
    assert_eq!(uncovered[0]["item_index"], 1);
    assert_eq!(uncovered[0]["missing_proof"], json!(["owner"]));
}
