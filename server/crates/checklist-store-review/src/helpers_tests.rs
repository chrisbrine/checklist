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
