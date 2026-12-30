//! Past regressions, open/historical findings, and failed review verdicts (`work_impact_preview`).

use super::sort_by_confidence;
use crate::impact::db::{CandidateTicketRow, FindingRow, LoadedImpact, ReviewRow};
use crate::impact::model::{
    CONFIRMED_OVERLAP, EXCERPT_CHARS, INFERRED_RISK, TicketProfile, basis_for_profile,
    task_source_ref,
};
use crate::impact::paths::{PathSignals, TextMatch};
use checklist_store_workspace_queries::related_text::bound_excerpt;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

struct RegCollector<'a> {
    project: &'a str,
    signals: &'a PathSignals,
    loaded: &'a LoadedImpact,
    seen: BTreeSet<String>,
    out: Vec<Value>,
}

pub(crate) fn collect_past_regressions(
    project: &str,
    signals: &PathSignals,
    loaded: &LoadedImpact,
    profiles: &BTreeMap<String, TicketProfile>,
) -> Vec<Value> {
    let mut col = RegCollector {
        project,
        signals,
        loaded,
        seen: BTreeSet::new(),
        out: Vec::new(),
    };
    for t in &loaded.tickets {
        let Some(p) = profiles.get(&t.id) else {
            continue;
        };
        push_findings(&mut col, t, p);
        push_failed_reviews(&mut col, t, p);
        if p.is_impacted() && is_regression_ticket(t) && col.seen.insert(format!("task:{}", t.id)) {
            let (excerpt, truncated) = bound_excerpt(&t.brief, EXCERPT_CHARS);
            let src = task_source_ref(project, "task", &t.id, (&t.id, &t.key, t.revision));
            let why = format!(
                "Bug/regression ticket {} ({}) overlaps the proposed change.",
                t.key, t.status_name
            );
            col.out.push(json!({
                "kind": "regression_ticket", "task_id": t.id, "key": t.key, "title": t.title,
                "status_category": t.status_category, "excerpt": excerpt, "truncated": truncated,
                "confidence": p.confidence(), "reason": why,
                "basis": basis_for_profile(p), "source_ref": src
            }));
        }
    }
    sort_by_confidence(&mut col.out);
    col.out
}

fn push_findings(col: &mut RegCollector<'_>, t: &CandidateTicketRow, p: &TicketProfile) {
    let items = col.loaded.evidence.findings.get(&t.id);
    for f in items.into_iter().flatten() {
        let bm = col.signals.match_text(&f.body);
        if (p.is_impacted() || bm.has_match()) && col.seen.insert(format!("finding:{}", f.id)) {
            col.out.push(format_finding(col.project, t, p, f, &bm));
        }
    }
}

fn push_failed_reviews(col: &mut RegCollector<'_>, t: &CandidateTicketRow, p: &TicketProfile) {
    let items = col.loaded.evidence.reviews.get(&t.id);
    for rev in items.into_iter().flatten() {
        if matches!(rev.verdict.as_str(), "pass" | "passed") {
            continue;
        }
        let note = rev
            .reason
            .as_deref()
            .or(rev.blocked_on.as_deref())
            .unwrap_or("");
        if (p.is_impacted() || col.signals.match_text(note).has_match())
            && col.seen.insert(format!("review:{}", rev.id))
        {
            col.out
                .push(format_failed_review(col.project, t, p, rev, note));
        }
    }
}

fn format_finding(
    project: &str,
    t: &CandidateTicketRow,
    p: &TicketProfile,
    f: &FindingRow,
    bm: &TextMatch,
) -> Value {
    let conf = if !p.confirmed_hits.is_empty() || !bm.exact_path_hits.is_empty() {
        CONFIRMED_OVERLAP
    } else {
        INFERRED_RISK
    };
    let (excerpt, truncated) = bound_excerpt(&f.body, EXCERPT_CHARS);
    let basis = if !bm.exact_path_hits.is_empty() {
        json!({"kind": "finding_path_reference", "exact_path_hits": bm.exact_path_hits})
    } else if !p.confirmed_hits.is_empty() || bm.token_hits.is_empty() {
        basis_for_profile(p)
    } else {
        json!({"kind": "finding_component_match", "matched_terms": bm.token_hits})
    };
    let kind = if f.state == "open" {
        "open_finding"
    } else {
        "historical_finding"
    };
    let why = format!(
        "{} {} finding on {} (gate {}) touches overlapping history.",
        f.state, f.severity, t.key, f.gate
    );
    let src = task_source_ref(project, "finding", &f.id, (&t.id, &t.key, f.revision));
    json!({
        "kind": kind, "finding_id": f.id, "task_id": t.id, "key": t.key, "gate": f.gate,
        "severity": f.severity, "state": f.state, "excerpt": excerpt, "truncated": truncated,
        "confidence": conf, "reason": why, "basis": basis, "source_ref": src
    })
}

fn format_failed_review(
    project: &str,
    t: &CandidateTicketRow,
    p: &TicketProfile,
    rev: &ReviewRow,
    note: &str,
) -> Value {
    let conf = if !p.confirmed_hits.is_empty() {
        CONFIRMED_OVERLAP
    } else {
        INFERRED_RISK
    };
    let (excerpt, truncated) = bound_excerpt(note, EXCERPT_CHARS);
    let why = format!(
        "Prior {} verdict on {} (gate {}) indicates previous regression/rejection.",
        rev.verdict, t.key, rev.gate
    );
    let src = task_source_ref(project, "review", &rev.id, (&t.id, &t.key, rev.revision));
    json!({
        "kind": "failed_review_verdict", "review_id": rev.id, "task_id": t.id, "key": t.key,
        "gate": rev.gate, "verdict": rev.verdict, "manifest_id": rev.manifest_id,
        "excerpt": excerpt, "truncated": truncated, "confidence": conf, "reason": why,
        "basis": basis_for_profile(p), "source_ref": src
    })
}

fn is_regression_ticket(t: &CandidateTicketRow) -> bool {
    if t.kind == "bug" {
        return true;
    }
    let lower = format!("{} {}", t.title, t.brief).to_ascii_lowercase();
    ["regression", "reopen", "rollback", "incident"]
        .iter()
        .any(|n| lower.contains(n))
}
