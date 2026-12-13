//! CL-615: findings[] evidence_refs accept exactly the published forms. A bare
//! artifact ID and {artifact_id} without sha256 cite the reviewed submission; a
//! source capture reference that also names an artifact is refused.
use super::*;
use crate::scenarios::verdict_and_return::install_gate_artifact;

fn finding(label: &str, reference: Value) -> Value {
    json!({"client_ref":label,"description":format!("Cites {label}"),"evidence_refs":[reference]})
}

pub(crate) async fn finding_refs_match_the_published_forms() {
    let case = Case::new().await;
    let task = case.task("Finding reference forms").await;
    let attempt = case.claim(&task, 0).await;
    let sha = Digest::hash(b"Synthetic finding target");
    let artifact = "synthetic-finding-target";
    install_gate_artifact(&case, &task, artifact, &sha, "text/plain").await;
    let evidence = json!({"kind":"artifact","artifact_refs":[{"artifact_id":artifact,"sha256":sha}]});
    let submitted = case.submit_evidence(&attempt, 0, evidence).await.unwrap();
    let claim = case.review(&submitted, 1).await;

    let mut mixed = verdict(&claim, "reject");
    let reference = json!({"source_capture_id":"capture","sha256":sha,"artifact_id":artifact});
    mixed["findings"] = json!([finding("mixed", reference)]);
    let err = case.command(1, "review_record", mixed).await.unwrap_err();
    let ReadError::Rule("INVALID_INPUT", details) = err else {
        panic!("{err:?}");
    };
    assert_eq!(details["field"], "evidence_refs[].artifact_id");

    let mut reject = verdict(&claim, "reject");
    reject["findings"] = json!([
        finding("bare", json!(artifact)),
        finding("id-only", json!({"artifact_id":artifact})),
    ]);
    let recorded = case.command(1, "review_record", reject).await.unwrap();
    let findings = recorded["findings"].as_array().unwrap();
    assert_eq!(findings.len(), 2, "{recorded}");
    assert_eq!(findings[0]["evidence_refs"], json!([artifact]));
    assert_eq!(findings[1]["evidence_refs"], json!([{"artifact_id":artifact}]));
}
