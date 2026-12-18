//! Pure typed assessment-template assembly for `review_prepare_assessment` (CL-659).

use super::db::ImageAttachmentRow;
use crate::submit_prepare::db::{PriorManifestRow, PriorReviewRow};
use crate::submit_prepare::format::extract_prior_history;
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(super) struct TemplateTarget<'a> {
    pub(super) project_id: &'a str,
    pub(super) task_id: &'a str,
    pub(super) task_key: &'a str,
    pub(super) ticket_revision: i64,
    pub(super) attempt_id: &'a str,
    pub(super) request_id: &'a str,
    pub(super) manifest_id: &'a str,
    pub(super) gate: &'a str,
    pub(super) acceptance_revision: i64,
}

pub(super) fn build_template(
    target: &TemplateTarget<'_>,
    review_ctx: &Value,
    direction_cursor: String,
    image_rows: &[ImageAttachmentRow],
    prior_manifests: &[PriorManifestRow],
    prior_reviews: &[PriorReviewRow],
) -> Value {
    let contract = &review_ctx["review_contract"];
    let manifest = &review_ctx["target_manifest"];
    let (review_assessment, additional_required) = build_assessment_body(target.manifest_id, contract);
    let required_evidence_types = contract["review_requirements"]["requirement"]["required_evidence_types"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let target_view = json!({
        "project_id": target.project_id, "task_id": target.task_id, "task_key": target.task_key,
        "expected_revision": target.ticket_revision, "review_request_id": target.request_id,
        "gate": target.gate, "attempt_id": target.attempt_id,
        "target_manifest_id": target.manifest_id, "manifest_digest": manifest["digest"],
        "acceptance_revision": target.acceptance_revision, "contract_sha256": contract["sha256"],
        "direction_cursor": direction_cursor,
    });
    let draft_review = json!({
        "project_id": target.project_id,
        "attempt_id": target.attempt_id, "review_request_id": target.request_id,
        "target_manifest_id": target.manifest_id, "gate": target.gate,
        "expected_revision": target.ticket_revision, "direction_cursor": direction_cursor,
        "verdict": null, "findings": null, "inspected_images": null,
        "review_assessment": review_assessment,
    });
    json!({
        "read_only": true, "records_verdict": false, "claim_token_omitted": true,
        "target": target_view, "draft_review": draft_review,
        "eligible_evidence": build_eligible_evidence(review_ctx, manifest),
        "required_evidence_types": required_evidence_types,
        "required_inspected_images": build_required_images(manifest, image_rows, target.manifest_id),
        "additional_requirements_required": additional_required,
        "prior_target_status": build_prior_target_status(
            target.manifest_id, manifest, prior_manifests, prior_reviews,
        ),
        "review_contract": contract,
        "open_findings": review_ctx["findings"],
    })
}

fn build_assessment_body(manifest_id: &str, contract: &Value) -> (Value, bool) {
    let instruction_coverage = contract["project_instruction_refs"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let additional_required = !instruction_coverage.is_empty();
    let body = json!({
        "target_manifest_id": manifest_id,
        "contract_sha256": contract["sha256"],
        "acceptance": build_acceptance_rows(contract),
        "project_requirements": build_project_requirement_rows(contract),
        "instruction_coverage": instruction_coverage,
        "additional_requirements": [],
        "all_applicable_project_requirements_assessed": null,
        "evidence_refs": [],
    });
    (body, additional_required)
}

fn build_acceptance_rows(contract: &Value) -> Vec<Value> {
    contract["acceptance"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| {
            let required_proof = row
                .get("required_proof")
                .cloned()
                .unwrap_or_else(|| json!([]));
            json!({
                "requirement_id": row["id"],
                "text": row["text"],
                "required_proof": required_proof,
                "result": null,
                "rationale": null,
                "evidence_refs": [],
            })
        })
        .collect()
}

fn build_project_requirement_rows(contract: &Value) -> Vec<Value> {
    contract["project_requirements"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| {
            let text = row["text"].as_str().unwrap_or_default();
            let title: String = text.chars().take(200).collect();
            json!({
                "requirement_id": row["id"],
                "kind": row["kind"],
                "title": title,
                "result": null,
                "rationale": null,
                "evidence_refs": [],
            })
        })
        .collect()
}

fn build_eligible_evidence(review_ctx: &Value, manifest: &Value) -> Vec<Value> {
    let mut items = review_ctx["review_evidence_requirements"]["eligible_evidence"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let evidence = &manifest["evidence"];
    if let (Some(capture_id), Some(sha)) = (
        evidence["source_capture"]["capture_id"].as_str(),
        evidence["source_capture"]["sha256"].as_str(),
    ) {
        items.push(json!({
            "source": "source_capture",
            "evidence_class": "source_capture",
            "source_capture_id": capture_id,
            "sha256": sha,
            "selector": { "source_capture_id": capture_id, "sha256": sha },
        }));
    }
    if let Some(decision_sha) = evidence["decision"]["sha256"].as_str() {
        items.push(json!({
            "source": "decision",
            "evidence_class": "decision",
            "decision_sha256": decision_sha,
            "selector": { "decision_sha256": decision_sha },
        }));
    }
    items
}

fn build_required_images(
    manifest: &Value,
    image_rows: &[ImageAttachmentRow],
    manifest_id: &str,
) -> Vec<Value> {
    let refs = manifest["evidence"]["artifact_refs"]
        .as_array()
        .into_iter()
        .flatten();
    let mut out = Vec::new();
    for entry in refs {
        let (Some(id), Some(sha)) = (entry["artifact_id"].as_str(), entry["sha256"].as_str()) else {
            continue;
        };
        let Some(row) = image_rows.iter().find(|r| {
            (r.id == id || r.artifact_id.as_deref() == Some(id))
                && r.sha256.as_deref() == Some(sha)
        }) else {
            continue;
        };
        if is_image_attachment(row) {
            out.push(json!({
                "artifact_id": id,
                "sha256": sha,
                "target_manifest_id": manifest_id,
                "name": row.name,
            }));
        }
    }
    out
}

fn is_image_attachment(row: &ImageAttachmentRow) -> bool {
    row.details["evidence_class"] == "image"
        || row.details["content_type"]
            .as_str()
            .is_some_and(|mime| mime.starts_with("image/"))
}

fn build_prior_target_status(
    current_manifest_id: &str,
    current_manifest: &Value,
    prior_manifests: &[PriorManifestRow],
    prior_reviews: &[PriorReviewRow],
) -> Value {
    let earlier_reviews: Vec<&PriorReviewRow> = prior_reviews
        .iter()
        .filter(|r| r.manifest_id != current_manifest_id)
        .collect();
    let prior_pass = earlier_reviews.iter().find(|r| r.verdict == "pass").copied();
    let latest_prior = prior_pass.or_else(|| earlier_reviews.first().copied());
    let invalidated = prior_pass.is_some();
    let candidates = collect_carried_candidates(
        current_manifest_id,
        current_manifest,
        prior_manifests,
        prior_reviews,
    );
    let mut status = json!({
        "prior_approval_invalidated": invalidated,
        "prior_verdict_manifest_id": latest_prior.map(|r| r.manifest_id.as_str()),
        "prior_verdict_id": latest_prior.map(|r| r.id.as_str()),
        "prior_verdict_gate": latest_prior.map(|r| r.gate.as_str()),
        "carried_check_candidates": candidates,
    });
    if invalidated {
        status["invalidation_reason"] = json!("target_manifest_changed");
    }
    status
}

fn collect_carried_candidates(
    current_manifest_id: &str,
    current_manifest: &Value,
    prior_manifests: &[PriorManifestRow],
    prior_reviews: &[PriorReviewRow],
) -> Vec<Value> {
    let earlier_manifests: Vec<PriorManifestRow> = prior_manifests
        .iter()
        .filter(|m| m.id != current_manifest_id)
        .cloned()
        .collect();
    let earlier_reviews: Vec<PriorReviewRow> = prior_reviews
        .iter()
        .filter(|r| r.manifest_id != current_manifest_id)
        .cloned()
        .collect();
    let (prior_carried, _) = extract_prior_history(&earlier_manifests, &earlier_reviews);
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in prior_carried {
        push_candidate(&item, &mut seen, &mut out);
    }
    collect_manifest_carried_refs(current_manifest, &mut seen, &mut out);
    out
}

fn push_candidate(
    item: &Value,
    seen: &mut BTreeSet<(String, String, String, String)>,
    out: &mut Vec<Value>,
) {
    let (Some(producer), Some(target), Some(sha)) = (
        item["producer"].as_str(),
        item["target"].as_str(),
        item["sha256"].as_str(),
    ) else {
        return;
    };
    let check_name = item["check_name"].as_str().unwrap_or_default();
    let key = (producer.to_owned(), target.to_owned(), sha.to_owned(), check_name.to_owned());
    if !seen.insert(key) {
        return;
    }
    out.push(json!({
        "producer": producer,
        "target": target,
        "sha256": sha,
        "check_name": item.get("check_name").cloned().unwrap_or(Value::Null),
        "prior_manifest_id": item.get("prior_manifest_id").cloned().unwrap_or(Value::Null),
        "requires_individual_justification": true,
    }));
}

fn collect_manifest_carried_refs(
    manifest: &Value,
    seen: &mut BTreeSet<(String, String, String, String)>,
    out: &mut Vec<Value>,
) {
    let refs = manifest["evidence"]["acceptance_evidence"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|row| row["evidence_refs"].as_array().into_iter().flatten())
        .filter(|r| r["kind"] == "carried");
    for r in refs {
        push_candidate(r, seen, out);
    }
}
