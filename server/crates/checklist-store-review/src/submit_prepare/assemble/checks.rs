//! Conservative acceptance-item evidence mapping, missing-proof calculation and manifest selection for `work_submit_prepare` (CL-658).
use super::{AssembleInput, AvailableManaged, ClassifiedAttachments, FreshCapture, RunnerReport};
use crate::submit_prepare::format::{CheckpointFacts, record_uncertain_candidates};
use crate::validation;
use checklist_domain::acceptance::{AcceptanceItem, parse_item};
use checklist_store_projects::{Fault, effective_policy};
use serde_json::{Value, json};
use std::collections::BTreeSet;

struct ItemMapCtx<'a> {
    total: usize, classified: &'a ClassifiedAttachments, ckpt: &'a CheckpointFacts,
    runner_choice: Option<(usize, String)>, owner_verified: bool,
}

pub(super) fn parse_acceptance_items(raw: &[Value]) -> Result<Vec<AcceptanceItem<'_>>, Fault> {
    raw.iter().enumerate().map(|(i, item)| {
        parse_item(item, i).map_err(|(field, expected)| Fault::Rule("INVALID_INPUT", json!({ "field": field, "expected": expected })))
    }).collect()
}

pub(super) fn map_acceptance_items(
    items: &[AcceptanceItem<'_>], classified: &ClassifiedAttachments, ckpt: &CheckpointFacts,
    carried_passes: &[Value], owner_verified: bool, uncertain: &mut Vec<Value>,
) -> (Vec<Value>, Vec<Value>, Option<String>) {
    let ctx = ItemMapCtx {
        total: items.len(), classified, ckpt, owner_verified,
        runner_choice: unique_runner_choice(items, &classified.runner_reports),
    };
    let installed_build_id = ctx.runner_choice.as_ref().map(|(_, b)| b.clone());
    let (mut selected_ids, mut draft_rows, mut summary_rows) = (BTreeSet::new(), Vec::with_capacity(items.len()), Vec::with_capacity(items.len()));
    for (index, item) in items.iter().enumerate() {
        let (refs, observation) = select_item_evidence(index, item, &ctx, &mut selected_ids);
        let mut draft = json!({ "item": index, "evidence_refs": refs });
        if let Some(obs) = observation { draft["observation"] = json!(obs); }
        summary_rows.push(json!({
            "item": index, "text": item.text, "required_proof": item.required_proof,
            "selected_evidence_refs": draft["evidence_refs"], "observation": observation,
        }));
        draft_rows.push(draft);
    }
    record_uncertain_candidates(classified, ckpt, carried_passes, &selected_ids, uncertain);
    (draft_rows, summary_rows, installed_build_id)
}

fn unique_runner_choice(items: &[AcceptanceItem<'_>], reports: &[RunnerReport]) -> Option<(usize, String)> {
    if reports.len() != 1 { return None; }
    let build = reports[0].build_id.clone()?;
    let matching: Vec<usize> = items.iter().enumerate()
        .filter(|(_, item)| item.required_proof.contains(&"installed") || item.required_proof.contains(&"native"))
        .map(|(i, _)| i).collect();
    if matching.len() == 1 { Some((matching[0], build)) }
    else if matching.is_empty() && items.len() == 1 { Some((0, build)) }
    else { None }
}

fn select_item_evidence(
    index: usize, item: &AcceptanceItem<'_>, ctx: &ItemMapCtx<'_>, selected_ids: &mut BTreeSet<String>,
) -> (Vec<Value>, Option<&'static str>) {
    let (mut refs, mut observation) = (Vec::new(), None);
    if let Some((target_idx, ref build)) = ctx.runner_choice && target_idx == index {
        let report = &ctx.classified.runner_reports[0];
        refs.push(json!({"kind": "check_runner_report", "attachment_id": report.id, "sha256": report.sha256, "build_id": build}));
        selected_ids.insert(report.id.clone());
        observation = Some(if item.required_proof.contains(&"native") { "native" } else { "installed" });
    }
    select_checkpoint_attachments(index, item.text, ctx, &mut refs, selected_ids);
    if refs.is_empty() && ctx.total == 1 && item.required_proof.is_empty() && ctx.classified.managed.len() == 1 {
        let att = &ctx.classified.managed[0];
        refs.push(json!({ "kind": "attachment", "attachment_id": att.id, "sha256": att.sha256 }));
        selected_ids.insert(att.id.clone());
    }
    if item.required_proof.contains(&"owner") && ctx.owner_verified { observation = Some("owner"); }
    (refs, observation)
}

fn select_checkpoint_attachments(
    index: usize, text: &str, ctx: &ItemMapCtx<'_>, refs: &mut Vec<Value>, selected_ids: &mut BTreeSet<String>,
) {
    let (item_tag, acc_tag) = (format!("item:{index}"), format!("acceptance:{index}"));
    for entry in &ctx.ckpt.attachment_refs {
        if entry["kind"] != "attachment" { continue; }
        let Some(ref_id) = entry["id"].as_str() else { continue };
        let explicit_map = entry["name"].as_str().is_some_and(|n| n == item_tag || n == acc_tag || n == text);
        if ctx.total != 1 && !explicit_map { continue; }
        let Some(att) = find_managed_match(&ctx.classified.managed, ref_id, entry["sha256"].as_str()) else { continue };
        if selected_ids.insert(att.id.clone()) {
            refs.push(json!({ "kind": "attachment", "attachment_id": att.id, "sha256": att.sha256 }));
        }
    }
}

fn find_managed_match<'a>(managed: &'a [AvailableManaged], ref_id: &str, expected_sha: Option<&str>) -> Option<&'a AvailableManaged> {
    let mut matches = managed.iter().filter(|a| {
        (a.id == ref_id || a.artifact_id.as_deref() == Some(ref_id)) && expected_sha.is_none_or(|sha| sha == a.sha256)
    });
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

pub(super) fn compute_missing_proof(
    input: &AssembleInput<'_>, raw_items: &[Value], parsed_items: &[AcceptanceItem<'_>], draft_rows: &[Value],
) -> Result<Vec<Value>, Fault> {
    let (covered, mut uncovered) = validation::coverage(raw_items, draft_rows, &[])
        .map_err(|err| Fault::Rule("INVALID_INPUT", err.details()))?;
    if !input.owner_approval_verified {
        uncovered.extend(validation::owner_proof_uncovered(&covered));
    }
    Ok(uncovered.into_iter().map(|row| normalize_missing_row(row, parsed_items)).collect())
}

fn normalize_missing_row(mut row: Value, parsed_items: &[AcceptanceItem<'_>]) -> Value {
    let index = row["item_index"].as_u64()
        .or_else(|| row["item"].as_u64().and_then(|n| n.checked_sub(1)))
        .and_then(|n| usize::try_from(n).ok()).unwrap_or(0);
    row["item_index"] = json!(index);
    if let Some(parsed) = parsed_items.get(index) {
        if row.get("required_proof").is_none() { row["required_proof"] = json!(parsed.required_proof); }
        if row.get("missing_proof").is_none() { row["missing_proof"] = json!(parsed.required_proof); }
    }
    row
}

pub(super) fn choose_manifest_kind(
    ticket: &Value, settings: &Value, selected_capture: &Option<FreshCapture>, managed: &[AvailableManaged],
) -> (&'static str, bool) {
    if selected_capture.is_some() { return ("source", true); }
    let kind = ticket["kind"].as_str().unwrap_or("work");
    let policy = effective_policy(&settings["policy"], kind);
    let allows_decision = kind == "question" || (ticket["assigned_owner"] == true && policy["allow_human_decision_evidence"] == true);
    if allows_decision && managed.is_empty() { return ("decision", false); }
    if !managed.is_empty() { return ("artifact", true); }
    ("source", false)
}
