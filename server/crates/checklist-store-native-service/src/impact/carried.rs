//! Carried passing checks and open independent reviews at risk (`work_impact_preview`).

use super::db::{
    ActiveAttemptRow, CandidateTicketRow, LoadedImpact, ManifestRow, OpenReviewRequestRow,
    ReviewRow,
};
use super::model::{
    CONFIRMED_OVERLAP, INFERRED_RISK, MISSING_OR_STALE, TicketProfile, basis_for_profile,
    review_source_ref, task_source_ref,
};
use super::paths::{PathSignals, TextMatch};
use super::tickets::sort_by_confidence;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

type TicketCtx<'a> = (&'a CandidateTicketRow, &'a TicketProfile, &'a PathSignals);
type OutBuf<'a> = (&'a mut BTreeSet<String>, &'a mut Vec<Value>);

pub(crate) fn collect_manifest_carried(
    project: &str,
    ctx: TicketCtx<'_>,
    m: &ManifestRow,
    out: OutBuf<'_>,
) {
    let (t, p, signals) = ctx;
    let prod = m.author_principal.as_deref().unwrap_or("implementer");
    let src = task_source_ref(project, "manifest", &m.id, (&t.id, &t.key, m.revision));
    let meta = (
        "manifest_passing_check",
        prod,
        m.id.as_str(),
        m.digest.as_str(),
        "mcheck",
    );
    push_passing_checks(&m.evidence["checks"], ctx, meta, &src, (out.0, out.1));
    let evs = m.evidence["acceptance_evidence"]
        .as_array()
        .into_iter()
        .flatten();
    for r in evs.flat_map(|row| row["evidence_refs"].as_array().into_iter().flatten()) {
        if r["kind"] != "carried" {
            continue;
        }
        let (Some(pr), Some(tgt), Some(sha)) = (
            r["producer"].as_str(),
            r["target"].as_str(),
            r["sha256"].as_str(),
        ) else {
            continue;
        };
        let name = r["check_name"].as_str().unwrap_or(tgt);
        let nm = signals.match_text(&format!("{name} {tgt}"));
        let watch = p.is_impacted() || nm.has_match() || (p.in_triage && !p.has_recorded_scope);
        if watch && out.0.insert(format!("cref:{}:{tgt}:{sha}", m.id)) {
            out.1.push(carried_entry(
                t,
                p,
                ("carried_evidence_ref", name, pr, tgt, sha),
                &nm,
                src.clone(),
            ));
        }
    }
}

pub(crate) fn collect_review_carried(
    project: &str,
    ctx: TicketCtx<'_>,
    reviews: &[ReviewRow],
    out: OutBuf<'_>,
) {
    for rev in reviews {
        let src = task_source_ref(
            project,
            "review",
            &rev.id,
            (&ctx.0.id, &ctx.0.key, rev.revision),
        );
        let meta = (
            "review_passing_check",
            rev.actor.as_str(),
            rev.manifest_id.as_str(),
            "",
            "rcheck",
        );
        push_passing_checks(&rev.checks, ctx, meta, &src, (out.0, out.1));
    }
}

fn push_passing_checks(
    checks: &Value,
    (t, p, signals): TicketCtx<'_>,
    (kind, producer, target, sha, prefix): (&str, &str, &str, &str, &str),
    src: &Value,
    (seen, out): OutBuf<'_>,
) {
    for check in checks.as_array().into_iter().flatten() {
        if !matches!(check["result"].as_str(), Some("pass" | "passed")) {
            continue;
        }
        let Some(name) = check["name"].as_str().or_else(|| check["label"].as_str()) else {
            continue;
        };
        let nm = signals.match_text(name);
        let watch = p.is_impacted() || nm.has_match() || (p.in_triage && !p.has_recorded_scope);
        if watch && seen.insert(format!("{prefix}:{target}:{name}")) {
            out.push(carried_entry(
                t,
                p,
                (kind, name, producer, target, sha),
                &nm,
                src.clone(),
            ));
        }
    }
}

fn carried_entry(
    t: &CandidateTicketRow,
    p: &TicketProfile,
    (kind, name, producer, target, sha): (&str, &str, &str, &str, &str),
    nm: &TextMatch,
    source_ref: Value,
) -> Value {
    let (conf, basis) = if !p.confirmed_hits.is_empty() {
        (CONFIRMED_OVERLAP, basis_for_profile(p))
    } else if !p.is_impacted() && nm.has_match() {
        (
            INFERRED_RISK,
            json!({"kind": "check_name_match", "exact_path_hits": nm.exact_path_hits, "matched_terms": nm.token_hits}),
        )
    } else if !p.has_recorded_scope {
        (MISSING_OR_STALE, basis_for_profile(p))
    } else {
        (INFERRED_RISK, basis_for_profile(p))
    };
    let why = format!(
        "Carried passing check '{name}' on {} (target {target}) requires fresh recheck if edited.",
        t.key
    );
    json!({
        "carried_kind": kind, "check_name": name, "producer": producer, "target": target,
        "sha256": if sha.is_empty() { Value::Null } else { json!(sha) },
        "task_id": t.id, "key": t.key, "requires_fresh_recheck": true,
        "invalidation_performed": false, "confidence": conf, "reason": why,
        "basis": basis, "source_ref": source_ref
    })
}

pub(crate) fn collect_independent_reviews(
    project: &str,
    loaded: &LoadedImpact,
    profiles: &BTreeMap<String, TicketProfile>,
) -> Vec<Value> {
    let active: BTreeMap<&str, &ActiveAttemptRow> = loaded
        .active_attempts
        .iter()
        .filter(|a| a.phase == "review")
        .filter_map(|a| a.review_request_id.as_deref().map(|id| (id, a)))
        .collect();
    let mut out = Vec::new();
    for rr in &loaded.open_reviews {
        let Some(p) = profiles.get(&rr.task_id) else {
            continue;
        };
        if !(p.is_impacted() || (p.in_triage && !p.has_recorded_scope)) {
            continue;
        }
        let att = active.get(rr.review_request_id.as_str()).copied();
        let meta = (
            rr.task_id.as_str(),
            rr.task_key.as_str(),
            rr.review_request_revision,
        );
        let src = review_source_ref(
            project,
            &rr.review_request_id,
            meta,
            (&rr.manifest_id, &rr.gate),
        );
        out.push(json!({
            "review_request_id": rr.review_request_id, "task_id": rr.task_id, "key": rr.task_key,
            "gate": rr.gate, "state": rr.state, "target_manifest_id": rr.manifest_id,
            "manifest_revision": rr.manifest_revision, "review_request_revision": rr.review_request_revision,
            "ticket_revision": rr.task_revision, "acceptance_revision": rr.acceptance_revision,
            "active_review_attempt_id": att.map(|a| a.attempt_id.as_str()),
            "reviewer_session_id": att.and_then(|a| a.session_id.as_deref()),
            "review_invalidated": false, "review_dispatched": false,
            "confidence": p.confidence(), "reason": review_reason(rr, p),
            "basis": basis_for_profile(p), "source_ref": src
        }));
    }
    sort_by_confidence(&mut out);
    out
}

fn review_reason(rr: &OpenReviewRequestRow, p: &TicketProfile) -> String {
    let (g, k, m) = (&rr.gate, &rr.task_key, &rr.manifest_id);
    if !p.confirmed_hits.is_empty() {
        format!(
            "Open independent {g} review on {k} targets manifest {m} over confirmed overlapping files."
        )
    } else if p.is_impacted() {
        format!("Open independent {g} review on {k} targets manifest {m} for a related component.")
    } else {
        format!(
            "Open independent {g} review on {k} lacks recorded file scopes; staleness cannot be ruled out."
        )
    }
}
