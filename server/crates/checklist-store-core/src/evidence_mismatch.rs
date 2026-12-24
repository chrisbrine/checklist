//! Structured `REVIEW_TARGET_MISMATCH` and unbound-attachment guidance for reviews.

use serde_json::{Value, json};

const ACCEPTED_REVIEW_EVIDENCE_SOURCES: [&str; 2] =
    ["frozen_target_manifest", "review_evidence_add"];

const LATER_EVIDENCE_NEXT_STEP: &str = "Cite an eligible frozen target-manifest selector from \
    review_context.review_evidence_requirements.eligible_evidence, or call review_evidence_add \
    to attach a managed reviewer report referencing post-submit evidence by attachment_id and \
    sha256, then cite that report.";

pub fn source_capture_mismatch_details(manifest: &str, capture: &str) -> Value {
    json!({
        "field": "evidence_refs",
        "source_capture_id": capture,
        "manifest_id": manifest,
        "reason": "source_capture_not_in_target_manifest",
        "message": format!(
            "Source capture {capture} (or its sha256) does not match frozen target manifest \
             {manifest}. Cite target_manifest.evidence.source_capture or a managed reviewer \
             report created via review_evidence_add."
        ),
        "accepted_sources": ACCEPTED_REVIEW_EVIDENCE_SOURCES,
        "next_step": LATER_EVIDENCE_NEXT_STEP,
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
                 attachment's ID and sha256 inside a review_evidence_add report, then cite that \
                 report."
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
             patch) by attachment_id and sha256 inside a review_evidence_add report, then cite \
             that report."
        ),
    )
}

pub fn target_mismatch_next_step(code: &str, details: &Value) -> Option<Value> {
    if code != "REVIEW_TARGET_MISMATCH" {
        return None;
    }
    let guided = matches!(
        details["reason"].as_str(),
        Some(
            "attachment_not_in_target_manifest"
                | "external_reference_not_in_target_manifest"
                | "reviewer_report_different_target"
                | "reviewer_report_other_author"
        )
    );
    guided.then(|| {
        json!({
            "tool": "review_evidence_add",
            "arguments": {},
            "description": details["next_step"]
                .as_str()
                .unwrap_or(LATER_EVIDENCE_NEXT_STEP),
        })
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
    message: String,
) -> Value {
    json!({
        "field": "evidence_refs",
        "artifact_id": id,
        "manifest_id": manifest,
        "reason": reason,
        "message": message,
        "accepted_sources": ACCEPTED_REVIEW_EVIDENCE_SOURCES,
        "next_step": LATER_EVIDENCE_NEXT_STEP,
    })
}
