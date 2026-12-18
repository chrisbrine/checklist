use super::*;

#[test]
fn checked_manifest_reports_the_exact_stale_target() {
    let evidence = json!({"kind":"artifact"});
    let valid = Digest::canonical(&evidence).unwrap();
    assert_fault(&evidence, Digest::hash(b"old"), "digest_mismatch");
    assert_fault(&evidence, valid, "manifest_target_invalid");
}

#[test]
fn decision_ref_refuses_attachment_fields() {
    let hash = Digest::hash(b"decision").to_string();
    let evidence = json!({"decision":{"sha256":hash}});
    assert!(check_decision_ref(&evidence, "m", &json!({"decision_sha256":hash})).is_ok());
    let mixed = json!({"decision_sha256":hash,"artifact_id":"missing","sha256":"0".repeat(64)});
    let Err(Fault::Rule("INVALID_INPUT", details)) = check_decision_ref(&evidence, "m", &mixed)
    else {
        panic!("a mixed decision reference must be refused");
    };
    assert_eq!(details["field"], "evidence_refs[].decision_sha256");
    assert_eq!(details["unexpected_fields"], json!(["artifact_id", "sha256"]));
}

fn assert_fault(evidence: &Value, digest: Digest, reason: &str) {
    let Err(Fault::Rule("EVIDENCE_STALE", details)) =
        validate("manifest", digest.as_bytes(), evidence)
    else {
        panic!("invalid evidence must be refused");
    };
    assert_eq!(details["reason"], reason);
    assert_eq!(details["expected"]["manifest_id"], "manifest");
    assert!(details["actual"].is_object());
    assert!(details["next_step"].is_string());
}
