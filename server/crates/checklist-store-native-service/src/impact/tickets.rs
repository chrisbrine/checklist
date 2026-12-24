//! Related tickets and acceptance-criteria-at-risk classification (`work_impact_preview`).

mod regressions;
pub(crate) use regressions::collect_past_regressions;

use super::db::{CandidateTicketRow, LoadedImpact};
use super::input::ImpactQuery;
use super::model::{
    CONFIRMED_OVERLAP, EXCERPT_CHARS, INFERRED_RISK, TicketProfile, basis_for_profile,
    task_source_ref,
};
use super::paths::{PathSignals, TextMatch};
use checklist_store_core::related_text::{acceptance_texts, bound_excerpt};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) fn collect_related_tickets(
    project: &str,
    query: &ImpactQuery,
    loaded: &LoadedImpact,
    profiles: &BTreeMap<String, TicketProfile>,
) -> Vec<Value> {
    let mut out = Vec::new();
    for t in &loaded.tickets {
        if query.task_id.as_deref() == Some(t.id.as_str()) {
            continue;
        }
        let Some(p) = profiles.get(&t.id).filter(|p| p.is_impacted()) else {
            continue;
        };
        let (excerpt, truncated) = bound_excerpt(&t.brief, EXCERPT_CHARS);
        let source_ref = task_source_ref(project, "task", &t.id, (&t.id, &t.key, t.revision));
        out.push(json!({
            "task_id": t.id, "key": t.key, "title": t.title, "kind": t.kind,
            "status_name": t.status_name, "status_category": t.status_category,
            "readiness": t.readiness, "revision": t.revision,
            "acceptance_revision": t.acceptance_revision, "epic_id": t.epic_id,
            "epic_key": t.epic_key, "brief_excerpt": excerpt, "truncated": truncated,
            "confidence": p.confidence(), "reason": describe_ticket_reason(t, p),
            "basis": basis_for_profile(p), "source_ref": source_ref
        }));
    }
    sort_by_confidence(&mut out);
    out
}

fn describe_ticket_reason(t: &CandidateTicketRow, p: &TicketProfile) -> String {
    let k = &t.key;
    if let Some(h) = p.confirmed_hits.first() {
        let (rel, mp, sk) = (h.relation.as_str(), &h.matched_path, h.source_kind);
        return format!("{k} has confirmed {rel} path overlap on {mp} ({sk}).");
    }
    if let Some(path) = p.text_match.exact_path_hits.first() {
        return format!("{k} references proposed path {path}.");
    }
    if !p.text_match.token_hits.is_empty() {
        let hits = &p.text_match.token_hits;
        let terms: Vec<&str> = hits.iter().take(4).map(String::as_str).collect();
        return format!("{k} shares component terms [{}].", terms.join(", "));
    }
    if let Some(r) = &p.direct_relation {
        return format!("{k} is linked via {} to {}.", r.relation, r.other_key);
    }
    format!("{k} is associated with the preview scope.")
}

pub(crate) fn collect_acceptance_at_risk(
    project: &str,
    signals: &PathSignals,
    loaded: &LoadedImpact,
    profiles: &BTreeMap<String, TicketProfile>,
) -> Vec<Value> {
    let mut out = Vec::new();
    for t in &loaded.tickets {
        if let Some(p) = profiles.get(&t.id).filter(|p| p.is_impacted()) {
            collect_ticket_acceptance(project, t, p, signals, loaded, &mut out);
        }
    }
    sort_by_confidence(&mut out);
    out
}

fn collect_ticket_acceptance(
    project: &str,
    t: &CandidateTicketRow,
    p: &TicketProfile,
    signals: &PathSignals,
    loaded: &LoadedImpact,
    out: &mut Vec<Value>,
) {
    let carried = manifest_carried_item_indices(loaded, &t.id);
    let open = !matches!(t.status_category.as_str(), "done" | "completed");
    let confirmed_open = !p.confirmed_hits.is_empty() && open;
    for (idx, text) in acceptance_texts(&t.acceptance).into_iter().enumerate() {
        let im = signals.match_text(&text);
        let has_c = carried.contains(&idx);
        if im.has_match() || confirmed_open || has_c {
            let item = (idx, text.as_str(), has_c);
            out.push(format_acceptance_item(project, t, p, item, &im));
        }
    }
}

fn format_acceptance_item(
    project: &str,
    t: &CandidateTicketRow,
    p: &TicketProfile,
    (idx, text, has_carried): (usize, &str, bool),
    im: &TextMatch,
) -> Value {
    let confirmed = !p.confirmed_hits.is_empty() || !im.exact_path_hits.is_empty();
    let conf = if confirmed {
        CONFIRMED_OVERLAP
    } else {
        INFERRED_RISK
    };
    let (excerpt, truncated) = bound_excerpt(text, EXCERPT_CHARS);
    let reason = acceptance_reason(t, p, (idx, has_carried), im);
    let mut src = task_source_ref(
        project,
        "acceptance_item",
        &t.id,
        (&t.id, &t.key, t.revision),
    );
    src["acceptance_revision"] = json!(t.acceptance_revision);
    src["item"] = json!(idx);
    let basis = if im.has_match() {
        json!({"kind": "acceptance_text_match", "exact_path_hits": im.exact_path_hits, "matched_terms": im.token_hits})
    } else {
        basis_for_profile(p)
    };
    json!({
        "task_id": t.id, "key": t.key, "item_index": idx, "ticket_revision": t.revision,
        "acceptance_revision": t.acceptance_revision, "relies_on_carried_evidence": has_carried,
        "excerpt": excerpt, "truncated": truncated, "confidence": conf, "reason": reason,
        "basis": basis, "source_ref": src
    })
}

fn acceptance_reason(
    t: &CandidateTicketRow,
    p: &TicketProfile,
    (idx, has_carried): (usize, bool),
    im: &TextMatch,
) -> String {
    let k = &t.key;
    if let Some(path) = im.exact_path_hits.first() {
        format!("{k} acceptance item [{idx}] directly cites {path}.")
    } else if has_carried {
        format!("{k} acceptance item [{idx}] relies on carried evidence over overlapping files.")
    } else if !p.confirmed_hits.is_empty() {
        format!("{k} holds confirmed scope overlap; acceptance item [{idx}] may be affected.")
    } else {
        format!(
            "{k} acceptance item [{idx}] matches component terms {:?}.",
            im.token_hits
        )
    }
}

fn manifest_carried_item_indices(loaded: &LoadedImpact, task_id: &str) -> BTreeSet<usize> {
    let rows = loaded
        .evidence
        .manifests
        .get(task_id)
        .into_iter()
        .flatten()
        .flat_map(|m| {
            m.evidence["acceptance_evidence"]
                .as_array()
                .into_iter()
                .flatten()
        });
    rows.filter(|r| {
        r["evidence_refs"]
            .as_array()
            .is_some_and(|a| a.iter().any(|e| e["kind"] == "carried"))
    })
    .filter_map(|r| r["item"].as_u64().map(|i| i as usize))
    .collect()
}

pub(crate) fn sort_by_confidence(items: &mut [Value]) {
    items.sort_by_key(|v| {
        let rank = match v["confidence"].as_str() {
            Some(CONFIRMED_OVERLAP) => 0u8,
            Some(INFERRED_RISK) => 1u8,
            _ => 2u8,
        };
        (rank, v["key"].as_str().unwrap_or("").to_owned())
    });
}
