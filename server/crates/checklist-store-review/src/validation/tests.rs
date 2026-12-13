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
