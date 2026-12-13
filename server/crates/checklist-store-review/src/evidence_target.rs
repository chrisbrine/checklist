//! Validate the manifest metadata before validating attached originals.
use crate::validation::{array, exact_sha, text};
use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use checklist_store_projects::Fault;
use serde_json::{Value, json};

pub fn validate<'a>(
    manifest_id: &str,
    digest: &[u8],
    evidence: &'a Value,
) -> Result<&'a [Value], Fault> {
    let calculated = Digest::canonical(evidence).map_err(|_| Error::InvalidInput)?;
    if digest != calculated.as_bytes() {
        return Err(digest_mismatch(
            manifest_id,
            "manifest",
            json!(Digest::from_slice(digest).ok()),
            calculated,
        ));
    }
    let artifacts = array(evidence, "artifact_refs", 1_000).map_err(Fault::code)?;
    match evidence["kind"].as_str() {
        Some("decision") if artifacts.is_empty() => validate_decision(manifest_id, evidence)?,
        Some("source") => (),
        Some("artifact") if !artifacts.is_empty() => (),
        _ => {
            return Err(invalid_target(
                manifest_id,
                "target_kind_or_artifacts_not_matched",
            ));
        }
    }
    Ok(artifacts)
}

fn validate_decision(manifest_id: &str, evidence: &Value) -> Result<(), Fault> {
    let text = text(&evidence["decision"]["text"], 64_000).map_err(Fault::code)?;
    let calculated = Digest::hash(text.as_bytes());
    if evidence["decision"]["sha256"] != json!(calculated) {
        return Err(digest_mismatch(
            manifest_id,
            "decision",
            json!(exact_sha(&evidence["decision"]["sha256"]).ok()),
            calculated,
        ));
    }
    Ok(())
}

pub fn invalid_target(manifest_id: &str, state: &str) -> Fault {
    Fault::stale_evidence(
        "manifest_target_invalid",
        json!({"manifest_id":manifest_id,"state":"bound_evidence"}),
        json!({"state":state}),
        "Request a review of a fresh immutable submission.",
    )
}

fn digest_mismatch(manifest_id: &str, target: &str, expected: Value, actual: Digest) -> Fault {
    Fault::stale_evidence(
        "digest_mismatch",
        json!({"manifest_id":manifest_id,"target":target,"sha256":expected}),
        json!({"sha256":actual}),
        "Request a review of a fresh immutable submission.",
    )
}

pub fn require_acceptance_revision(args: &Value, current: i64) -> Result<(), Fault> {
    let supplied = args.get("acceptance_revision");
    if supplied.and_then(Value::as_i64) == Some(current)
        || (supplied.is_none() && args["evidence_manifest"]["source_capture"]["sha256"].is_string())
    {
        return Ok(());
    }
    Err(acceptance_revision_changed(
        current,
        supplied.and_then(Value::as_i64),
    ))
}

pub fn acceptance_revision_changed(current: i64, supplied: Option<i64>) -> Fault {
    Fault::stale_evidence(
        "acceptance_revision_changed",
        json!({"acceptance_revision":current}),
        json!({"acceptance_revision":supplied}),
        "Read task_context and submit evidence for its current acceptance revision.",
    )
}

/// Check one `{decision_sha256}` reference against the reviewed decision.
///
/// The published schemas make a decision reference exclusive: it carries no
/// attachment or source-capture field, so a mixed reference is refused before
/// any digest comparison.
pub fn check_decision_ref(evidence: &Value, manifest: &str, row: &Value) -> Result<(), Fault> {
    let extra: Vec<&str> = row
        .as_object()
        .into_iter()
        .flat_map(|fields| fields.keys())
        .map(String::as_str)
        .filter(|key| *key != "decision_sha256")
        .collect();
    if !extra.is_empty() {
        return Err(Fault::Rule("INVALID_INPUT", json!({
            "field":"evidence_refs[].decision_sha256",
            "expected":"a decision reference holds only decision_sha256; cite an attachment or source capture in its own reference",
            "unexpected_fields":extra
        })));
    }
    let hash = crate::validation::exact_sha(&row["decision_sha256"]).map_err(Fault::code)?;
    if evidence["decision"]["sha256"] != hash {
        return Err(Fault::Rule("REVIEW_TARGET_MISMATCH", json!({
            "field":"evidence_refs","decision_sha256":hash,"manifest_id":manifest
        })));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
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
}
