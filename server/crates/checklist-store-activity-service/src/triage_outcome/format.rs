//! Outcome bucket classification, evidence/carried-check citation, and delta logic (CL-657).

use super::db::{ManifestRow, OpenRequestRow, OutcomeDb, OutcomeMemberRow, ReviewRow};
use checklist_domain::identity::Digest;
use checklist_store_projects::{
    ReadError,
    triage_deltas::{SnapshotCursorState, diff_member_fingerprints, format_exited_members},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const MAX_CURSOR_MEMBERS: usize = 64;

#[derive(Default)]
struct OutcomeBuckets {
    done: Vec<Value>,
    passed_but_held: Vec<Value>,
    returned_for_implementation: Vec<Value>,
    not_run: Vec<Value>,
    blocked: Vec<Value>,
    waiting_for_review: Vec<Value>,
    canceled: usize,
    accepted_closed: usize,
    needs_recheck: usize,
}

pub(super) fn assemble_outcome(
    project: &str,
    loaded: &OutcomeDb,
    prior: Option<&SnapshotCursorState>,
    changed_only: bool,
    (newly_eligible, notices, handoffs): (Vec<Value>, Vec<Value>, Vec<Value>),
) -> Result<(Value, Value), ReadError> {
    let mut buckets = OutcomeBuckets::default();
    let mut tickets = Vec::with_capacity(loaded.members.len());
    let mut fingerprints = Vec::with_capacity(loaded.members.len());
    for m in &loaded.members {
        let (entry, bucket, fp) = build_ticket_outcome(m, loaded)?;
        fingerprints.push((m.task_id.clone(), fp));
        push_bucket(&mut buckets, bucket, &entry);
        tickets.push(entry);
    }
    let delta = prior.map(|p| build_delta(p, loaded, &fingerprints));
    let changed_set = delta.as_ref().map(|(s, _)| s);
    let visible_tickets = filter_tickets(tickets, changed_set, changed_only);
    let visible_buckets = if changed_only { rebuild_buckets(&visible_tickets) } else { buckets_json(&buckets) };
    let snap_payload = json!({
        "triage_revision": loaded.triage.revision,
        "at_epoch_us": loaded.triage.now_epoch_us,
        "truncated": fingerprints.len() > MAX_CURSOR_MEMBERS,
        "members": fingerprints.into_iter().take(MAX_CURSOR_MEMBERS).collect::<Vec<_>>()
    });
    let result = json!({
        "read_only": true, "grants_authority": false,
        "verdicts_manufactured": 0, "completions_performed": 0, "project_id": project,
        "triage": { "id": loaded.triage.id, "key": loaded.triage.key, "name": loaded.triage.name, "revision": loaded.triage.revision, "archived": loaded.triage.archived },
        "summary": {
            "total": loaded.members.len(), "done": buckets.done.len(),
            "passed_but_held": buckets.passed_but_held.len(),
            "returned_for_implementation": buckets.returned_for_implementation.len(),
            "not_run": buckets.not_run.len(), "blocked": buckets.blocked.len(),
            "waiting_for_review": buckets.waiting_for_review.len(),
            "canceled": buckets.canceled, "accepted_closed": buckets.accepted_closed, "needs_recheck": buckets.needs_recheck
        },
        "buckets": visible_buckets, "tickets": visible_tickets,
        "newly_eligible_work": newly_eligible, "outstanding_notices": notices,
        "unresolved_handoffs": handoffs, "changed_since_cursor": delta.map(|(_, v)| v)
    });
    Ok((result, snap_payload))
}

fn build_ticket_outcome(
    m: &OutcomeMemberRow,
    loaded: &OutcomeDb,
) -> Result<(Value, &'static str, String), ReadError> {
    let reviews = loaded.reviews.get(&m.task_id).map_or(&[][..], Vec::as_slice);
    let open_reqs = loaded.open_requests.get(&m.task_id).map_or(&[][..], Vec::as_slice);
    let latest_v = reviews.first();
    let eff_mf_id = m.current_manifest_id.as_deref().or_else(|| latest_v.map(|v| v.manifest_id.as_str()));
    let manifest = eff_mf_id.and_then(|id| loaded.manifests.get(id));
    let target_reviews: Vec<&ReviewRow> = eff_mf_id.map_or_else(Vec::new, |id| {
        reviews.iter().filter(|rv| rv.manifest_id == id).collect()
    });
    let bucket = classify_bucket(m, open_reqs, latest_v, &target_reviews);
    let accepted_closed = matches!(bucket, "done" | "passed_but_held");
    let recheck_scope = match bucket {
        "done" | "passed_but_held" => "closed_accepted",
        "returned_for_implementation" | "blocked" => "needs_recheck",
        "waiting_for_review" => "pending_review",
        _ => "not_started",
    };
    let (evidence_refs, carried_checks, limitations) = extract_evidence(manifest, &target_reviews);
    let verdicts: Vec<Value> = target_reviews.iter().take(5).map(|rv| json!({
        "review_id": rv.id, "manifest_id": rv.manifest_id, "gate": rv.gate,
        "verdict": rv.verdict, "blocked_on": rv.details["blocked_on"], "created_at": rv.created_at
    })).collect();
    let fp_payload = json!([
        m.revision, m.status_category, m.in_current_triage, bucket, eff_mf_id,
        target_reviews.first().map(|r| &r.id), open_reqs.len(), m.open_blocking_findings,
        m.pending_blocking_requests, m.unsatisfied_required_prereqs
    ]);
    let fp = Digest::canonical(&fp_payload).map_err(checklist_store_core::Error::from)?.to_string()[..12].to_owned();
    let entry = json!({
        "task_id": m.task_id, "key": m.key, "title": m.title, "revision": m.revision,
        "status_name": m.status_name, "status_category": m.status_category,
        "in_current_triage": m.in_current_triage, "exit_reason": m.exit_reason, "exited_at": m.exited_at,
        "outcome_bucket": bucket, "accepted_closed": accepted_closed, "recheck_scope": recheck_scope,
        "target": build_target(m, eff_mf_id, manifest), "authoritative_verdicts": verdicts,
        "open_review_requests": open_reqs.iter().map(|r| json!({
            "review_request_id": r.review_request_id, "gate": r.gate, "state": r.state, "manifest_id": r.manifest_id
        })).collect::<Vec<_>>(),
        "evidence_refs": evidence_refs, "carried_checks": carried_checks, "limitations": limitations,
        "open_blocking_findings": m.open_blocking_findings, "changed_since_cursor": false
    });
    Ok((entry, bucket, fp))
}

fn classify_bucket(
    m: &OutcomeMemberRow,
    open_reqs: &[OpenRequestRow],
    latest_v: Option<&ReviewRow>,
    target_reviews: &[&ReviewRow],
) -> &'static str {
    if m.status_category == "done" { return "done"; }
    if m.status_category == "canceled" { return "canceled"; }
    if is_passed_held(m, open_reqs, target_reviews.first().copied()) { return "passed_but_held"; }
    if is_reviewer_blocked(m, target_reviews) { return "blocked"; }
    if m.status_category == "review" || !open_reqs.is_empty() { return "waiting_for_review"; }
    if let Some(bucket) = verdict_bucket(latest_v) { return bucket; }
    let blocked = m.status_category == "blocked"
        || m.unsatisfied_required_prereqs > 0
        || m.pending_blocking_requests > 0;
    if blocked { "blocked" } else { "not_run" }
}

fn is_passed_held(m: &OutcomeMemberRow, open_reqs: &[OpenRequestRow], latest_target_v: Option<&ReviewRow>) -> bool {
    open_reqs.is_empty()
        && m.current_manifest_id.is_some()
        && latest_target_v.is_some_and(|v| v.verdict == "pass")
}

fn is_reviewer_blocked(m: &OutcomeMemberRow, target_reviews: &[&ReviewRow]) -> bool {
    if m.current_manifest_id.is_none() { return false; }
    let mut seen_gates = BTreeSet::new();
    target_reviews.iter().any(|rv| {
        seen_gates.insert(rv.gate.as_str())
            && rv.verdict == "blocked"
            && rv.details["blocked_on"].as_str() != Some("implementation")
    })
}

fn verdict_bucket(latest_v: Option<&ReviewRow>) -> Option<&'static str> {
    let rv = latest_v?;
    match rv.verdict.as_str() {
        "not_run" => Some("not_run"),
        "reject" | "evidence_missing" => Some("returned_for_implementation"),
        "blocked" if rv.details["blocked_on"].as_str() == Some("implementation") => {
            Some("returned_for_implementation")
        }
        "blocked" => Some("blocked"),
        _ => None,
    }
}

fn build_target(m: &OutcomeMemberRow, manifest_id: Option<&str>, manifest: Option<&ManifestRow>) -> Value {
    let sc = manifest.and_then(|mf| mf.details.pointer("/evidence/source_capture"));
    json!({
        "task_id": m.task_id, "task_revision": m.revision,
        "manifest_id": manifest_id,
        "manifest_digest": manifest.map(|mf| mf.digest_hex.as_str()),
        "source_capture_id": sc.and_then(|v| v["capture_id"].as_str()),
        "source_sha256": sc.and_then(|v| v["sha256"].as_str())
    })
}

fn extract_evidence(manifest: Option<&ManifestRow>, target_reviews: &[&ReviewRow]) -> (Vec<Value>, Vec<Value>, Vec<Value>) {
    let (mut evidence_refs, mut carried_checks, mut limitations) = (Vec::new(), Vec::new(), Vec::new());
    if let Some(mf) = manifest {
        let ev = &mf.details["evidence"];
        evidence_refs.extend(ev["artifact_refs"].as_array().into_iter().flatten().cloned());
        let items = ev["acceptance_evidence"].as_array().map_or(&[][..], Vec::as_slice);
        collect_acceptance_details(items, &mut carried_checks, &mut limitations);
    }
    for rv in target_reviews.iter().take(5) {
        let assess = &rv.details["review_assessment"];
        evidence_refs.extend(assess["evidence_refs"].as_array().into_iter().flatten().cloned());
        append_review_limitations(rv, assess, &mut limitations);
    }
    if target_reviews.is_empty() {
        limitations.push(json!({"source": "system", "limitation": "No authoritative review verdict recorded yet."}));
    }
    (evidence_refs, carried_checks, limitations)
}

fn append_review_limitations(rv: &ReviewRow, assess: &Value, limitations: &mut Vec<Value>) {
    for item in assess["acceptance"].as_array().into_iter().flatten() {
        let lim = item["limitation"].as_str().or_else(|| {
            (item["result"] != "pass").then(|| item["rationale"].as_str()).flatten()
        });
        if let Some(text) = lim {
            limitations.push(json!({
                "source": "review", "review_id": rv.id,
                "requirement_id": item["requirement_id"], "limitation": text
            }));
        }
    }
    if rv.verdict != "pass" && let Some(reason) = rv.details["reason"].as_str() {
        limitations.push(json!({"source": "review_verdict", "review_id": rv.id, "verdict": rv.verdict, "limitation": reason}));
    }
}

fn collect_acceptance_details(items: &[Value], carried: &mut Vec<Value>, limitations: &mut Vec<Value>) {
    for entry in items {
        let item_idx = &entry["item"];
        if let Some(lim) = entry["limitation"].as_str() {
            limitations.push(json!({"source": "submission", "item": item_idx, "limitation": lim}));
        }
        let refs = entry["evidence_refs"].as_array().into_iter().flatten();
        carried.extend(refs.filter(|er| er["kind"] == "carried").map(|er| {
            json!({"item": item_idx, "producer": er["producer"], "target": er["target"], "sha256": er["sha256"]})
        }));
    }
}

fn push_bucket(b: &mut OutcomeBuckets, bucket: &str, entry: &Value) {
    match bucket {
        "done" => { b.accepted_closed += 1; b.done.push(entry.clone()); }
        "passed_but_held" => { b.accepted_closed += 1; b.passed_but_held.push(entry.clone()); }
        "returned_for_implementation" => { b.needs_recheck += 1; b.returned_for_implementation.push(entry.clone()); }
        "not_run" => b.not_run.push(entry.clone()),
        "blocked" => { b.needs_recheck += 1; b.blocked.push(entry.clone()); }
        "waiting_for_review" => b.waiting_for_review.push(entry.clone()),
        "canceled" => b.canceled += 1,
        _ => {}
    }
}

fn buckets_json(b: &OutcomeBuckets) -> Value {
    json!({
        "done": b.done, "passed_but_held": b.passed_but_held,
        "returned_for_implementation": b.returned_for_implementation,
        "not_run": b.not_run, "blocked": b.blocked, "waiting_for_review": b.waiting_for_review
    })
}

fn rebuild_buckets(tickets: &[Value]) -> Value {
    let mut b = OutcomeBuckets::default();
    for entry in tickets {
        push_bucket(&mut b, entry["outcome_bucket"].as_str().unwrap_or("not_run"), entry);
    }
    buckets_json(&b)
}

fn filter_tickets(
    tickets: Vec<Value>,
    changed_set: Option<&BTreeSet<String>>,
    changed_only: bool,
) -> Vec<Value> {
    tickets
        .into_iter()
        .filter_map(|mut entry| {
            let changed = changed_set
                .is_some_and(|set| entry["task_id"].as_str().is_some_and(|id| set.contains(id)));
            entry["changed_since_cursor"] = json!(changed);
            (!changed_only || changed).then_some(entry)
        })
        .collect()
}

fn build_delta(
    prior: &SnapshotCursorState,
    loaded: &OutcomeDb,
    fingerprints: &[(String, String)],
) -> (BTreeSet<String>, Value) {
    let prior_map: BTreeMap<&str, &str> =
        prior.members.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let iter = loaded
        .members
        .iter()
        .zip(fingerprints)
        .map(|(m, (_, fp))| (m.task_id.as_str(), m.joined_epoch_us, m.updated_epoch_us, fp.as_str()));
    let (changed, added) = diff_member_fingerprints(prior.at_epoch_us, prior.truncated, &prior_map, iter);
    let current_in_triage: BTreeSet<&str> = loaded
        .members
        .iter()
        .filter(|m| m.in_current_triage)
        .map(|m| m.task_id.as_str())
        .collect();
    let left_group = format_exited_members(prior.at_epoch_us, &prior_map, &current_in_triage, &loaded.left_members);
    let left_ids: Vec<&str> = left_group.iter().filter_map(|v| v["task_id"].as_str()).collect();
    let json = json!({
        "cursor_valid": true,
        "changed_task_ids": changed.iter().collect::<Vec<_>>(),
        "added_task_ids": added,
        "left_group_task_ids": left_ids,
        "left_group": left_group
    });
    (changed, json)
}
