//! Potentially stale manifests, source captures, and attachment targets (`work_impact_preview`).

use super::carried::{
    collect_independent_reviews, collect_manifest_carried, collect_review_carried,
};
use super::db::{AttachmentRow, CandidateTicketRow, LoadedImpact, ManifestRow, SourceCaptureRow};
use super::model::{
    CONFIRMED_OVERLAP, INFERRED_RISK, MISSING_OR_STALE, TicketProfile, basis_for_profile,
    task_source_ref,
};
use super::paths::{PathSignals, ProposedPath, TextMatch, match_stored_path};
use super::tickets::sort_by_confidence;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(crate) struct EvidenceRisk {
    pub(crate) stale_evidence: Vec<Value>,
    pub(crate) carried_checks: Vec<Value>,
    pub(crate) independent_reviews: Vec<Value>,
    pub(crate) manifests_missing_paths: Vec<Value>,
}

pub(crate) fn collect_evidence_risk(
    project: &str,
    paths: &[ProposedPath],
    signals: &PathSignals,
    loaded: &LoadedImpact,
    profiles: &BTreeMap<String, TicketProfile>,
) -> EvidenceRisk {
    let (mut out, mut seen) = (EvidenceRisk::default(), BTreeSet::new());
    for t in &loaded.tickets {
        let Some(p) = profiles.get(&t.id) else {
            continue;
        };
        collect_ticket_manifests(
            project,
            t,
            p,
            (paths, signals),
            loaded,
            (&mut seen, &mut out),
        );
        collect_captures(project, t, p, paths, loaded, &mut out.stale_evidence);
        collect_attachments(project, t, p, signals, loaded, &mut out.stale_evidence);
        let reviews = loaded
            .evidence
            .reviews
            .get(&t.id)
            .map_or(&[][..], Vec::as_slice);
        collect_review_carried(
            project,
            (t, p, signals),
            reviews,
            (&mut seen, &mut out.carried_checks),
        );
    }
    out.independent_reviews = collect_independent_reviews(project, loaded, profiles);
    sort_by_confidence(&mut out.stale_evidence);
    sort_by_confidence(&mut out.carried_checks);
    out
}

fn collect_ticket_manifests(
    project: &str,
    t: &CandidateTicketRow,
    p: &TicketProfile,
    (paths, signals): (&[ProposedPath], &PathSignals),
    loaded: &LoadedImpact,
    (seen, out): (&mut BTreeSet<String>, &mut EvidenceRisk),
) {
    for m in loaded.evidence.manifests.get(&t.id).into_iter().flatten() {
        let hit = find_instruction_hit(&m.evidence["source_capture"]["instruction_refs"], paths);
        if p.is_impacted() || hit.is_some() {
            out.stale_evidence
                .push(format_manifest(project, t, m, p, hit.as_deref()));
        }
        if p.is_impacted() && !p.has_recorded_scope && hit.is_none() {
            out.manifests_missing_paths.push(
                json!({"task_id": t.id, "key": t.key, "manifest_id": m.id, "revision": m.revision}),
            );
        }
        collect_manifest_carried(project, t, m, p, signals, (seen, &mut out.carried_checks));
    }
}

fn format_manifest(
    project: &str,
    t: &CandidateTicketRow,
    m: &ManifestRow,
    p: &TicketProfile,
    hit: Option<&str>,
) -> Value {
    let stale_acc = m.acceptance_revision != t.acceptance_revision;
    let conf = match (stale_acc, !p.confirmed_hits.is_empty() || hit.is_some()) {
        (true, _) => MISSING_OR_STALE,
        (false, true) => CONFIRMED_OVERLAP,
        (false, false) => {
            if p.is_impacted() {
                INFERRED_RISK
            } else {
                MISSING_OR_STALE
            }
        }
    };
    let why = if stale_acc {
        format!(
            "Manifest {} on {} targets acceptance_revision {} (live {}).",
            m.id, t.key, m.acceptance_revision, t.acceptance_revision
        )
    } else if let Some(path) = hit {
        format!(
            "Manifest {} on {} captures affected source path {path}.",
            m.id, t.key
        )
    } else {
        format!(
            "Submitted manifest {} on {} would become stale if proposed files change.",
            m.id, t.key
        )
    };
    let mut src = task_source_ref(project, "manifest", &m.id, (&t.id, &t.key, m.revision));
    src["acceptance_revision"] = json!(m.acceptance_revision);
    json!({
        "target_kind": "manifest", "manifest_id": m.id, "manifest_digest": m.digest,
        "is_current_manifest": t.current_manifest_id.as_deref() == Some(m.id.as_str()),
        "source_capture_id": m.evidence["source_capture"]["capture_id"].as_str(),
        "task_id": t.id, "key": t.key, "manifest_revision": m.revision,
        "acceptance_revision": m.acceptance_revision, "invalidation_performed": false,
        "confidence": conf, "reason": why, "basis": basis_for_profile(p), "source_ref": src
    })
}

fn collect_captures(
    project: &str,
    t: &CandidateTicketRow,
    p: &TicketProfile,
    paths: &[ProposedPath],
    loaded: &LoadedImpact,
    out: &mut Vec<Value>,
) {
    for cap in loaded.evidence.captures.get(&t.id).into_iter().flatten() {
        if cap.state != "verified" {
            continue;
        }
        let direct = find_instruction_hit(&cap.instruction_refs, paths);
        if p.is_impacted() || direct.is_some() {
            out.push(format_capture(project, t, cap, p, direct));
        }
    }
}

fn format_capture(
    project: &str,
    t: &CandidateTicketRow,
    cap: &SourceCaptureRow,
    p: &TicketProfile,
    direct: Option<String>,
) -> Value {
    let stale_acc = cap
        .acceptance_revision
        .is_some_and(|r| r != t.acceptance_revision);
    let conf = match (stale_acc, !p.confirmed_hits.is_empty() || direct.is_some()) {
        (true, _) => MISSING_OR_STALE,
        (false, true) => CONFIRMED_OVERLAP,
        (false, false) => INFERRED_RISK,
    };
    let why = if stale_acc {
        format!(
            "Source capture {} on {} targets older acceptance_revision {:?} (live {}).",
            cap.id, t.key, cap.acceptance_revision, t.acceptance_revision
        )
    } else if let Some(path) = &direct {
        format!(
            "Source capture {} on {} pins path {path} proposed for change.",
            cap.id, t.key
        )
    } else {
        format!(
            "Verified source capture {} on {} requires fresh work_source_capture after overlapping edits.",
            cap.id, t.key
        )
    };
    let basis = direct.map_or_else(
        || basis_for_profile(p),
        |path| json!({"kind": "source_capture_instruction_ref", "matched_path": path}),
    );
    let src = task_source_ref(
        project,
        "source_capture",
        &cap.id,
        (&t.id, &t.key, cap.revision),
    );
    json!({
        "target_kind": "source_capture", "capture_id": cap.id, "sha256": cap.sha256,
        "base_revision": cap.base_revision, "attempt_id": cap.attempt_id, "task_id": t.id,
        "key": t.key, "acceptance_revision": cap.acceptance_revision,
        "invalidation_performed": false, "confidence": conf, "reason": why,
        "basis": basis, "source_ref": src
    })
}

fn find_instruction_hit(refs: &Value, paths: &[ProposedPath]) -> Option<String> {
    refs.as_array()?
        .iter()
        .filter_map(|item| item["path"].as_str())
        .find_map(|raw| {
            paths
                .iter()
                .find_map(|p| match_stored_path(p, raw, raw).map(|(_, m)| m))
        })
}

fn collect_attachments(
    project: &str,
    t: &CandidateTicketRow,
    p: &TicketProfile,
    signals: &PathSignals,
    loaded: &LoadedImpact,
    out: &mut Vec<Value>,
) {
    let cited_ids = manifest_attachment_ids(loaded, &t.id);
    for att in loaded.evidence.attachments.get(&t.id).into_iter().flatten() {
        let cited = cited_ids.contains(&att.id)
            || att
                .artifact_id
                .as_deref()
                .is_some_and(|a| cited_ids.contains(a));
        let nm = signals.match_text(&att.name);
        if (p.is_impacted() && cited) || nm.has_match() {
            out.push(format_attachment(project, t, att, p, cited, &nm));
        }
    }
}

fn format_attachment(
    project: &str,
    t: &CandidateTicketRow,
    att: &AttachmentRow,
    p: &TicketProfile,
    cited: bool,
    nm: &TextMatch,
) -> Value {
    let conf = if cited && !p.confirmed_hits.is_empty() {
        CONFIRMED_OVERLAP
    } else {
        INFERRED_RISK
    };
    let why = if cited {
        format!(
            "Evidence attachment '{}' ({}) on {} is cited by a manifest over overlapping files.",
            att.name, att.id, t.key
        )
    } else {
        format!(
            "Available attachment '{}' on {} matches proposed component terms.",
            att.name, t.key
        )
    };
    let basis = if cited {
        basis_for_profile(p)
    } else {
        json!({"kind": "attachment_name_match", "matched_terms": nm.token_hits})
    };
    let src = task_source_ref(
        project,
        "attachment",
        &att.id,
        (&t.id, &t.key, att.revision),
    );
    json!({
        "target_kind": "attachment", "attachment_id": att.id, "name": att.name, "mode": att.mode,
        "sha256": att.sha256, "task_id": t.id, "key": t.key, "invalidation_performed": false,
        "confidence": conf, "reason": why, "basis": basis, "source_ref": src
    })
}

fn manifest_attachment_ids(loaded: &LoadedImpact, task_id: &str) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    for m in loaded.evidence.manifests.get(task_id).into_iter().flatten() {
        let art = m.evidence["artifact_refs"].as_array().into_iter().flatten();
        ids.extend(art.filter_map(|r| r["artifact_id"].as_str().map(str::to_owned)));
        let evs = m.evidence["acceptance_evidence"]
            .as_array()
            .into_iter()
            .flatten();
        ids.extend(
            evs.flat_map(|row| row["evidence_refs"].as_array().into_iter().flatten())
                .filter_map(|r| {
                    r["attachment_id"]
                        .as_str()
                        .or_else(|| r["artifact_id"].as_str())
                })
                .map(str::to_owned),
        );
    }
    ids
}
