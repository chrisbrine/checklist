//! Structured `REVIEW_TARGET_MISMATCH`, unbound-attachment guidance, and review input checks.

use checklist_domain::identity::Digest;
use serde_json::{Value, json};

const ACCEPTED_REVIEW_EVIDENCE_SOURCES: [&str; 2] =
    ["frozen_target_manifest", "review_evidence_add"];

const LATER_EVIDENCE_NEXT_STEP: &str = "Cite an eligible frozen target-manifest selector from \
    review_context.review_evidence_requirements.eligible_evidence, or call review_evidence_add \
    to attach a managed reviewer report referencing post-submit evidence by attachment_id and \
    sha256, then cite that report.";

pub fn source_capture_mismatch_details(manifest: &str, capture: &str) -> Value {
    json!({
        "field": "evidence_refs", "source_capture_id": capture, "manifest_id": manifest,
        "reason": "source_capture_not_in_target_manifest",
        "message": format!(
            "Source capture {capture} (or its sha256) does not match frozen target manifest \
             {manifest}. Cite target_manifest.evidence.source_capture or a managed reviewer \
             report created via review_evidence_add."
        ),
        "accepted_sources": ACCEPTED_REVIEW_EVIDENCE_SOURCES, "next_step": LATER_EVIDENCE_NEXT_STEP,
    })
}

pub fn missing_attachment_details(id: Option<&str>, manifest: &str) -> Value {
    let label = id.unwrap_or("<missing>");
    let msg = format!(
        "Attachment {label} is not in frozen target manifest {manifest} and is not an available \
         target-bound managed reviewer report with a matching sha256."
    );
    attachment_mismatch_details(id, manifest, "attachment_not_in_target_or_unavailable", msg)
}

pub fn non_target_attachment_details(id: &str, details: &Value, manifest: &str) -> Value {
    let (reason, message) = classify_non_target_attachment(id, details, manifest);
    attachment_mismatch_details(Some(id), manifest, reason, message)
}

pub fn classify_non_target_attachment(
    id: &str,
    details: &Value,
    manifest: &str,
) -> (&'static str, String) {
    if details.get("workspace_reference").is_some() {
        return (
            "external_reference_not_in_target_manifest",
            format!(
                "Attachment {id} is an external reference outside frozen target manifest \
                 {manifest}. Direct review citations accept only frozen target-manifest artifacts \
                 or your own managed reviewer_report from review_evidence_add; cite this \
                 attachment's ID and sha256 inside a review_evidence_add report, then cite that report."
            ),
        );
    }
    if details["evidence_class"] == "reviewer_report" {
        if details["target_manifest_id"] != manifest {
            return (
                "reviewer_report_different_target",
                format!(
                    "Attachment {id} is a reviewer report bound to another target manifest, not \
                     {manifest}. Attach a managed reviewer report for this target with \
                     review_evidence_add and cite that report."
                ),
            );
        }
        return (
            "reviewer_report_other_author",
            format!(
                "Attachment {id} is another reviewer's report, not authored by this review session \
                 for target manifest {manifest}. Attach your own managed report with \
                 review_evidence_add or cite an artifact from the frozen target manifest."
            ),
        );
    }
    (
        "attachment_not_in_target_manifest",
        format!(
            "Attachment {id} is a ticket attachment outside frozen target manifest {manifest}, \
             not a target-bound reviewer report. Findings and resolutions directly accept only \
             frozen target-manifest evidence or a managed reviewer_report created for this target \
             via review_evidence_add; reference post-submit attachments (such as a later XML or \
             patch) by attachment_id and sha256 inside a review_evidence_add report, then cite that report."
        ),
    )
}

pub fn target_mismatch_next_step(code: &str, details: &Value) -> Option<Value> {
    let guided = code == "REVIEW_TARGET_MISMATCH"
        && matches!(
            details["reason"].as_str(),
            Some(
                "attachment_not_in_target_manifest"
                    | "external_reference_not_in_target_manifest"
                    | "reviewer_report_different_target"
                    | "reviewer_report_other_author"
            )
        );
    guided.then(|| {
        json!({"tool": "review_evidence_add", "arguments": {},
            "description": details["next_step"].as_str().unwrap_or(LATER_EVIDENCE_NEXT_STEP)})
    })
}

pub fn unbound_attachment_message(id: &str, name: &str, manifest: &str) -> String {
    format!(
        "Reference {id} ({name}) is not bound to or cited by target manifest {manifest}. \
         Post-submit or standalone ticket attachments (attachment_add) are outside the frozen \
         target manifest: cite an eligible selector from \
         review_context.review_evidence_requirements.eligible_evidence, or reference this \
         attachment's ID and sha256 inside a managed reviewer report created via \
         review_evidence_add and cite that report."
    )
}

fn attachment_mismatch_details(
    id: Option<&str>,
    manifest: &str,
    reason: &'static str,
    msg: String,
) -> Value {
    json!({"field": "evidence_refs", "artifact_id": id, "manifest_id": manifest, "reason": reason,
        "message": msg, "accepted_sources": ACCEPTED_REVIEW_EVIDENCE_SOURCES, "next_step": LATER_EVIDENCE_NEXT_STEP})
}

pub type StaleDetail = (&'static str, Value, Value, &'static str);

pub fn validate_external_scope<'a>(
    details: &'a Value,
    id: &str,
    hash: &str,
) -> Result<(&'a str, Digest), StaleDetail> {
    let status = details["inspection_status"].as_str();
    if matches!(
        status,
        Some("changed" | "missing" | "unavailable" | "failed")
    ) {
        let code = if status == Some("changed") {
            "external_reference_changed"
        } else {
            "external_reference_unavailable"
        };
        return Err((
            code,
            json!({"attachment_id":id,"sha256":hash,"inspection_status":"verified"}),
            json!({"inspection_status":details["inspection_status"]}),
            "Failed or changed external inspection cannot prove a review.",
        ));
    }
    let wref = &details["workspace_reference"];
    let ws = wref["workspace_id"].as_str().filter(|s| !s.is_empty());
    let rel = wref["relative_path"]
        .as_str()
        .filter(|p| checklist_domain::clean_external_relative_path(p));
    let fp: Option<Digest> = serde_json::from_value(wref["root_fingerprint"].clone()).ok();
    match (wref["verified_host_scope"] == true, ws, rel, fp) {
        (true, Some(ws), Some(_), Some(fp)) => Ok((ws, fp)),
        _ => Err((
            "external_reference_unverified",
            json!({"attachment_id":id,"sha256":hash,"verified_host_scope":true}),
            json!({"state":"unverified_workspace_scope"}),
            "External reference requires verified host workspace scope and a clean relative path.",
        )),
    }
}

pub fn check_external_row<'a>(
    entry: Option<&'a (String, Option<String>, bool, Value)>,
    id: &str,
    hash: &str,
) -> Result<(&'a str, Digest, &'a Value), StaleDetail> {
    let Some((avail, rec_sha, unlinked, details)) = entry else {
        return Err((
            "attachment_unavailable",
            json!({"attachment_id":id,"sha256":hash,"state":"available"}),
            json!({"state":"managed_original_not_matched"}),
            "Use the current managed attachment or verified external reference from this ticket and its exact digest.",
        ));
    };
    if *unlinked || avail != "available" {
        let code = if avail == "changed" {
            "external_reference_changed"
        } else {
            "external_reference_unavailable"
        };
        return Err((
            code,
            json!({"attachment_id":id,"sha256":hash,"state":"available"}),
            json!({"state":avail,"unlinked":unlinked}),
            "Changed or unavailable external references cannot prove a review; verify the file or attach a current managed copy.",
        ));
    }
    if rec_sha.as_deref() != Some(hash) {
        return Err((
            "external_reference_changed",
            json!({"attachment_id":id,"sha256":hash,"state":"available"}),
            json!({"state":"digest_mismatch","recorded_sha256":rec_sha}),
            "Cited digest does not match the recorded external reference digest.",
        ));
    }
    let (ws, fp) = validate_external_scope(details, id, hash)?;
    Ok((ws, fp, details))
}

pub fn inactive_workspace_grant_stale(id: &str, hash: &str, ws: &str) -> StaleDetail {
    (
        "external_reference_unavailable",
        json!({"attachment_id":id,"sha256":hash,"workspace_id":ws,"state":"active_workspace_grant"}),
        json!({"state":"workspace_scope_inactive"}),
        "External reference workspace scope is inactive or revoked and cannot prove a review.",
    )
}

pub enum FindingRefOutcome {
    Matched,
    NeedsReviewerReport,
}

pub fn check_finding_non_report_ref(
    manifest: &str,
    target: &Value,
    artifacts: &[Value],
    reference: &Value,
) -> Result<FindingRefOutcome, (&'static str, Value)> {
    if let Some(capture) = reference["source_capture_id"].as_str() {
        if reference.get("artifact_id").is_some() {
            return Err((
                "INVALID_INPUT",
                json!({"field":"evidence_refs[].artifact_id",
                "expected":"a source capture reference holds source_capture_id and sha256; cite an attachment in its own reference"}),
            ));
        }
        if target["source_capture"]["capture_id"] != capture
            || target["source_capture"]["sha256"] != reference["sha256"]
        {
            return Err((
                "REVIEW_TARGET_MISMATCH",
                source_capture_mismatch_details(manifest, capture),
            ));
        }
        return Ok(FindingRefOutcome::Matched);
    }
    let ref_id = reference
        .as_str()
        .or_else(|| reference["artifact_id"].as_str());
    let Some(art) = artifacts
        .iter()
        .find(|r| r["artifact_id"].as_str() == ref_id)
    else {
        return Ok(FindingRefOutcome::NeedsReviewerReport);
    };
    if reference.get("sha256").is_some_and(|h| art["sha256"] != *h) {
        let got = serde_json::from_value::<Digest>(reference["sha256"].clone())
            .ok()
            .map(|d| d.to_string());
        return Err((
            "EVIDENCE_STALE",
            json!({"reason": "digest_mismatch",
            "expected": {"artifact_id": art["artifact_id"], "sha256": art["sha256"]},
            "actual": {"sha256": got}, "next_step": "Use the artifact ID and digest from the current review target."}),
        ));
    }
    Ok(FindingRefOutcome::Matched)
}

pub fn is_owned_reviewer_report(
    details: &Value,
    manifest: &str,
    principal: &str,
    session: &str,
) -> bool {
    details.get("workspace_reference").is_none()
        && details["evidence_class"] == "reviewer_report"
        && details["target_manifest_id"] == manifest
        && details["author"] == principal
        && details["author_session_id"] == session
}

pub use checklist_domain::review::{
    apply_review_snapshot, batch_member_keys_valid, batch_review_target_matches,
    check_assessment_row_fields, check_instruction_coverage, collect_assessment_artifact_ids,
    collect_finding_artifact_ids,
};
