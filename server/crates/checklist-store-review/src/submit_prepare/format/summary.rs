//! Checkpoint facts, uncertain-candidate recording and prior-history extraction for `work_submit_prepare` (CL-658).
use crate::submit_prepare::assemble::ClassifiedAttachments;
use crate::submit_prepare::db::{CheckpointRow, PriorManifestRow, PriorReviewRow};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(in crate::submit_prepare) struct CheckpointFacts {
    pub(in crate::submit_prepare) newly_run_checks: Vec<Value>,
    pub(in crate::submit_prepare) attachment_refs: Vec<Value>,
    pub(in crate::submit_prepare) open_issue_limitations: Vec<Value>,
}

pub(in crate::submit_prepare) fn extract_checkpoint_facts(checkpoint: Option<&CheckpointRow>, attempt_details: &Value) -> CheckpointFacts {
    let refs = checkpoint.and_then(|c| c.details["evidence_refs"].as_array())
        .or_else(|| attempt_details["evidence_refs"].as_array()).cloned().unwrap_or_default();
    let (ckpt_id, ckpt_at) = (checkpoint.map(|c| c.id.as_str()), checkpoint.and_then(|c| c.created_at.as_deref()));
    let (mut newly_run_checks, mut attachment_refs) = (Vec::new(), Vec::new());
    for entry in refs {
        if entry["kind"] != "check" { attachment_refs.push(entry); continue; }
        let Some(name) = entry["name"].as_str().or_else(|| entry["id"].as_str()).filter(|s| !s.is_empty()) else { continue };
        newly_run_checks.push(json!({
            "name": name, "source": "checkpoint", "checkpoint_id": ckpt_id,
            "recorded_at": ckpt_at, "result": null, "inferred_pass": false, "needs_explicit_result": true,
        }));
    }
    let open_issue_limitations = checkpoint.and_then(|c| c.details["open_issues"].as_array())
        .or_else(|| attempt_details["open_issues"].as_array()).into_iter().flatten()
        .map(|issue| json!({
            "source": "checkpoint_open_issue", "summary": issue["summary"],
            "severity": issue["severity"], "kind": issue.get("kind").cloned().unwrap_or(Value::Null),
        })).collect();
    CheckpointFacts { newly_run_checks, attachment_refs, open_issue_limitations }
}

pub(in crate::submit_prepare) fn record_uncertain_candidates(
    classified: &ClassifiedAttachments, ckpt: &CheckpointFacts, carried_passes: &[Value],
    selected_ids: &BTreeSet<String>, uncertain: &mut Vec<Value>,
) {
    for report in &classified.runner_reports {
        if selected_ids.contains(&report.id) { continue; }
        let reason = if report.build_id.is_none() { "missing_unambiguous_build_id" } else { "ambiguous_item_mapping" };
        uncertain.push(json!({
            "kind": "check_runner_report", "attachment_id": report.id, "name": report.name,
            "sha256": report.sha256, "build_id": report.build_id, "selected": false, "reason": reason,
        }));
    }
    for att in &classified.managed {
        if !selected_ids.contains(&att.id) && !classified.runner_reports.iter().any(|r| r.id == att.id) {
            uncertain.push(json!({
                "kind": "attachment", "attachment_id": att.id, "name": att.name,
                "sha256": att.sha256, "selected": false, "reason": "ambiguous_item_mapping",
            }));
        }
    }
    for check in &ckpt.newly_run_checks {
        uncertain.push(json!({ "kind": "check", "name": check["name"], "selected": false, "reason": "check_result_unverified_never_inferred" }));
    }
    for carried in carried_passes {
        uncertain.push(json!({
            "kind": "carried", "producer": carried["producer"], "target": carried["target"],
            "sha256": carried["sha256"], "check_name": carried["check_name"],
            "selected": false, "reason": "carried_pass_requires_explicit_selection",
        }));
    }
}

pub(crate) fn extract_prior_history(manifests: &[PriorManifestRow], reviews: &[PriorReviewRow]) -> (Vec<Value>, Vec<Value>) {
    let digests: BTreeMap<&str, &str> = manifests.iter().map(|m| (m.id.as_str(), m.digest.as_str())).collect();
    let (mut seen, mut carried, mut limitations) = (BTreeSet::new(), Vec::new(), Vec::new());
    for review in reviews {
        if let Some(&digest) = digests.get(review.manifest_id.as_str()) {
            collect_one_review_checks(review, digest, &mut seen, &mut carried);
        }
    }
    for manifest in manifests { collect_manifest_history(manifest, &mut seen, &mut carried, &mut limitations); }
    (carried, limitations)
}

fn collect_one_review_checks(
    review: &PriorReviewRow, digest: &str, seen: &mut BTreeSet<(String, String, String, String)>, out: &mut Vec<Value>,
) {
    for check in review.details["checks"].as_array().into_iter().flatten() {
        if !matches!(check["result"].as_str(), Some("pass" | "passed")) { continue; }
        let Some(name) = check["name"].as_str().or_else(|| check["label"].as_str()) else { continue };
        if !seen.insert((review.actor.clone(), review.manifest_id.clone(), digest.to_owned(), name.to_owned())) { continue; }
        out.push(json!({
            "kind": "carried", "producer": review.actor, "target": review.manifest_id,
            "sha256": digest, "check_name": name, "prior_manifest_id": review.manifest_id,
            "prior_review_id": review.id, "prior_verdict": review.verdict, "gate": review.gate,
            "source": "prior_review", "requires_fresh_recheck_if_affected": true,
        }));
    }
}

fn collect_manifest_history(
    manifest: &PriorManifestRow, seen: &mut BTreeSet<(String, String, String, String)>,
    carried: &mut Vec<Value>, limitations: &mut Vec<Value>,
) {
    let producer = manifest.details["author_principal"].as_str().unwrap_or("implementer");
    for check in manifest.details["evidence"]["checks"].as_array().into_iter().flatten() {
        if check["result"] != "passed" { continue; }
        let Some(name) = check["name"].as_str().or_else(|| check["label"].as_str()) else { continue };
        if !seen.insert((producer.to_owned(), manifest.id.clone(), manifest.digest.clone(), name.to_owned())) { continue; }
        carried.push(json!({
            "kind": "carried", "producer": producer, "target": manifest.id,
            "sha256": manifest.digest, "check_name": name, "prior_manifest_id": manifest.id,
            "source": "prior_manifest", "requires_fresh_recheck_if_affected": true,
        }));
    }
    collect_manifest_acceptance_history(manifest, seen, carried, limitations);
}

fn collect_manifest_acceptance_history(
    manifest: &PriorManifestRow, seen: &mut BTreeSet<(String, String, String, String)>,
    carried: &mut Vec<Value>, limitations: &mut Vec<Value>,
) {
    for row in manifest.details["evidence"]["acceptance_evidence"].as_array().into_iter().flatten() {
        if let Some(lim) = row["limitation"].as_str().filter(|s| !s.trim().is_empty()) {
            limitations.push(json!({ "item": row["item"], "limitation": lim, "prior_manifest_id": manifest.id, "source": "prior_manifest" }));
        }
        for r in row["evidence_refs"].as_array().into_iter().flatten() { push_carried_ref(r, &manifest.id, seen, carried); }
    }
}

fn push_carried_ref(r: &Value, manifest_id: &str, seen: &mut BTreeSet<(String, String, String, String)>, carried: &mut Vec<Value>) {
    if r["kind"] != "carried" { return; }
    let (Some(p), Some(t), Some(s)) = (r["producer"].as_str(), r["target"].as_str(), r["sha256"].as_str()) else { return };
    if seen.insert((p.to_owned(), t.to_owned(), s.to_owned(), String::new())) {
        carried.push(json!({
            "kind": "carried", "producer": p, "target": t, "sha256": s,
            "check_name": null, "prior_manifest_id": manifest_id,
            "source": "prior_carried_ref", "requires_fresh_recheck_if_affected": true,
        }));
    }
}
