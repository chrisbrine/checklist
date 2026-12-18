//! Pure evidence classification and conservative acceptance-map assembly for `work_submit_prepare` (CL-658).
mod checks;

use super::db::{
    AttachmentRow, CaptureRow, CheckpointRow, ManagedOriginalRow, PriorManifestRow, PriorReviewRow, ReportProvenance,
};
use super::format::{extract_checkpoint_facts, extract_prior_history};
use crate::validation;
use checklist_store_projects::Fault;
use checks::{choose_manifest_kind, compute_missing_proof, map_acceptance_items, parse_acceptance_items};
use serde_json::{Value, json};
use sqlx::types::Uuid;
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct AttemptSnapshot {
    pub(super) id: String, pub(super) session: Option<String>,
    pub(super) generation: Option<i64>, pub(super) details: Value,
}

pub(super) struct AssembleInput<'a> {
    pub(super) ticket: &'a Value, pub(super) settings: &'a Value, pub(super) attempt: &'a AttemptSnapshot,
    pub(super) captures: &'a [CaptureRow], pub(super) upload_revisions: &'a BTreeMap<Uuid, Option<i64>>,
    pub(super) verified_captures: &'a BTreeSet<String>, pub(super) attachments: &'a [AttachmentRow],
    pub(super) managed_originals: &'a BTreeMap<String, Vec<ManagedOriginalRow>>,
    pub(super) provenance: &'a BTreeMap<String, ReportProvenance>, pub(super) checkpoint: Option<&'a CheckpointRow>,
    pub(super) prior_manifests: &'a [PriorManifestRow], pub(super) prior_reviews: &'a [PriorReviewRow],
    pub(super) owner_approval_verified: bool,
}

#[derive(Debug, Clone)]
pub(super) struct FreshCapture {
    pub(super) id: String, pub(super) sha256: String,
    pub(super) is_native: bool, pub(super) created_at: Option<String>,
}

#[derive(Debug, Clone)]
pub(super) struct AvailableManaged {
    pub(super) id: String, pub(super) artifact_id: Option<String>, pub(super) name: String,
    pub(super) sha256: String, pub(super) size: Option<i64>, pub(super) evidence_class: Option<String>,
}

#[derive(Debug, Clone)]
pub(super) struct RunnerReport {
    pub(super) id: String, pub(super) name: String, pub(super) sha256: String,
    pub(super) session: String, pub(super) principal: String, pub(super) build_id: Option<String>,
}

pub(super) struct ClassifiedAttachments {
    pub(super) managed: Vec<AvailableManaged>, pub(super) runner_reports: Vec<RunnerReport>, pub(super) external: Vec<Value>,
}

pub(super) struct Assembled {
    pub(super) manifest_kind: &'static str, pub(super) selected_capture: Option<FreshCapture>,
    pub(super) fresh_captures: Vec<FreshCapture>, pub(super) managed_attachments: Vec<AvailableManaged>,
    pub(super) check_runner_reports: Vec<RunnerReport>, pub(super) external_references: Vec<Value>,
    pub(super) installed_build_id: Option<String>, pub(super) draft_acceptance_evidence: Vec<Value>,
    pub(super) acceptance_items_summary: Vec<Value>, pub(super) newly_run_checks: Vec<Value>,
    pub(super) carried_passes: Vec<Value>, pub(super) limitations: Vec<Value>,
    pub(super) uncertain_matches: Vec<Value>, pub(super) stale_evidence: Vec<Value>,
    pub(super) missing_proof: Vec<Value>, pub(super) owner_approval_verified: bool, pub(super) manifest_ready: bool,
}

pub(super) fn assemble(input: &AssembleInput<'_>) -> Result<Assembled, Fault> {
    let mut stale = Vec::new();
    let (fresh_captures, archive_ids) = super::classify_captures(input, &mut stale);
    let selected_capture = fresh_captures.first().cloned();
    let classified = classify_attachments(input, &archive_ids, &mut stale);
    let ckpt = extract_checkpoint_facts(input.checkpoint, &input.attempt.details);
    let (carried_passes, mut limitations) = extract_prior_history(input.prior_manifests, input.prior_reviews);
    limitations.extend(ckpt.open_issue_limitations.clone());
    let raw_items = validation::array(input.ticket, "acceptance", 1_000).map_err(Fault::code)?;
    let parsed_items = parse_acceptance_items(raw_items)?;
    let mut uncertain = Vec::new();
    let (draft_rows, summary_rows, installed_build_id) = map_acceptance_items(
        &parsed_items, &classified, &ckpt, &carried_passes, input.owner_approval_verified, &mut uncertain,
    );
    let missing_proof = compute_missing_proof(input, raw_items, &parsed_items, &draft_rows)?;
    let (manifest_kind, manifest_ready) = choose_manifest_kind(input.ticket, input.settings, &selected_capture, &classified.managed);
    Ok(Assembled {
        manifest_kind, selected_capture, fresh_captures,
        managed_attachments: classified.managed, check_runner_reports: classified.runner_reports,
        external_references: classified.external, installed_build_id,
        draft_acceptance_evidence: draft_rows, acceptance_items_summary: summary_rows,
        newly_run_checks: ckpt.newly_run_checks, carried_passes, limitations,
        uncertain_matches: uncertain, stale_evidence: stale, missing_proof,
        owner_approval_verified: input.owner_approval_verified, manifest_ready,
    })
}

fn classify_attachments(input: &AssembleInput<'_>, archive_ids: &BTreeSet<String>, stale: &mut Vec<Value>) -> ClassifiedAttachments {
    let mut out = ClassifiedAttachments { managed: Vec::new(), runner_reports: Vec::new(), external: Vec::new() };
    for row in input.attachments {
        if archive_ids.contains(&row.id) || row.details["evidence_class"] == "source_capture" { continue; }
        if row.unlinked || row.availability != "available" {
            stale.push(stale_attachment_row(row, "attachment", "attachment_unavailable", "Attach a fresh verified file with attachment_add."));
            continue;
        }
        classify_available_attachment(row, input, &mut out, stale);
    }
    out
}

fn classify_available_attachment(
    row: &AttachmentRow, input: &AssembleInput<'_>, out: &mut ClassifiedAttachments, stale: &mut Vec<Value>,
) {
    if row.mode == "external_reference" {
        out.external.push(json!({
            "attachment_id": row.id, "name": row.name, "mode": row.mode,
            "availability": row.availability, "sha256": row.sha256, "size": row.size, "details": row.details,
        }));
        return;
    }
    if row.mode != "managed" || !managed_original_matches(row, input.managed_originals) {
        stale.push(stale_attachment_row(row, "attachment", "managed_original_not_matched", "Re-upload the managed attachment with attachment_add."));
        return;
    }
    let Some(sha) = row.sha256.as_deref() else { return };
    out.managed.push(AvailableManaged {
        id: row.id.clone(), artifact_id: row.artifact_id.clone(), name: row.name.clone(),
        sha256: sha.to_owned(), size: row.size,
        evidence_class: row.details["evidence_class"].as_str().map(str::to_owned),
    });
    if let Some(prov) = input.provenance.get(&row.id) {
        classify_report_provenance(row, sha, prov, &mut out.runner_reports, stale);
    }
}

fn classify_report_provenance(
    row: &AttachmentRow, sha: &str, prov: &ReportProvenance, reports: &mut Vec<RunnerReport>, stale: &mut Vec<Value>,
) {
    if prov.independent {
        reports.push(RunnerReport {
            id: row.id.clone(), name: row.name.clone(), sha256: sha.to_owned(),
            session: prov.session.clone(), principal: prov.principal.clone(), build_id: prov.build_id.clone(),
        });
    } else if prov.contributor_uploaded && claims_check_runner(row) {
        stale.push(stale_attachment_row(
            row, "check_runner_report", "contributor_report_not_independent",
            "Have an independent non-contributor check runner publish the report.",
        ));
    }
}

fn managed_original_matches(row: &AttachmentRow, originals: &BTreeMap<String, Vec<ManagedOriginalRow>>) -> bool {
    let (Some(sha), Some(size)) = (row.sha256.as_deref(), row.size) else { return false };
    if validation::exact_sha(&json!(sha)).is_err() { return false; }
    let review_obj = row.details["review_object_id"].as_str();
    originals.get(&row.id).is_some_and(|list| {
        list.iter().any(|orig| orig.sha256 == sha && orig.size == size && review_obj.is_none_or(|expected| expected == orig.object_id.to_string()))
    })
}

fn claims_check_runner(row: &AttachmentRow) -> bool {
    if row.details["evidence_class"] == "check_runner_report" || row.details.get("build_id").is_some() || row.details.get("installed_build_id").is_some() {
        return true;
    }
    let desc = row.details["description"].as_str().unwrap_or_default().to_ascii_lowercase();
    desc.contains("check_runner") || desc.contains("check runner")
}

fn stale_attachment_row(row: &AttachmentRow, kind: &str, reason: &str, recapture: &str) -> Value {
    json!({
        "kind": kind, "attachment_id": row.id, "name": row.name, "mode": row.mode,
        "availability": row.availability, "unlinked": row.unlinked, "sha256": row.sha256,
        "reason": reason, "what_to_recapture": recapture,
    })
}
