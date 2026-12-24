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
    let ev = &loaded.evidence;
    let (mut out, mut seen) = (EvidenceRisk::default(), BTreeSet::new());
    for t in &loaded.tickets {
        let Some(p) = profiles.get(&t.id) else {
            continue;
        };
        if let Some(ms) = ev.manifests.get(&t.id) {
            collect_manifests(project, (t, p, paths, signals), ms, (&mut seen, &mut out));
        }
        if let Some(caps) = ev.captures.get(&t.id) {
            collect_captures(project, (t, p, paths), caps, &mut out.stale_evidence);
        }
        if let Some(atts) = ev.attachments.get(&t.id) {
            let cited = manifest_attachment_ids(ev.manifests.get(&t.id));
            collect_attachments(
                project,
                (t, p, signals),
                atts,
                &cited,
                &mut out.stale_evidence,
            );
        }
        if let Some(revs) = ev.reviews.get(&t.id) {
            let buf = (&mut seen, &mut out.carried_checks);
            collect_review_carried(project, (t, p, signals), revs, buf);
        }
    }
    out.independent_reviews = collect_independent_reviews(project, loaded, profiles);
    sort_by_confidence(&mut out.stale_evidence);
    sort_by_confidence(&mut out.carried_checks);
    out
}

fn collect_manifests(
    project: &str,
    (t, p, paths, sig): (
        &CandidateTicketRow,
        &TicketProfile,
        &[ProposedPath],
        &PathSignals,
    ),
    manifests: &[ManifestRow],
    (seen, out): (&mut BTreeSet<String>, &mut EvidenceRisk),
) {
    for m in manifests {
        let hit = find_instruction_hit(&m.evidence["source_capture"]["instruction_refs"], paths);
        if p.is_impacted() || hit.is_some() {
            out.stale_evidence
                .push(format_manifest(project, t, m, p, hit.as_deref()));
        }
        if p.is_impacted() && !p.has_recorded_scope && hit.is_none() {
            let miss =
                json!({"task_id": t.id, "key": t.key, "manifest_id": m.id, "revision": m.revision});
            out.manifests_missing_paths.push(miss);
        }
        collect_manifest_carried(project, (t, p, sig), m, (seen, &mut out.carried_checks));
    }
}

fn evidence_conf(stale: bool, confirmed: bool, impacted: bool) -> &'static str {
    match (stale, confirmed) {
        (true, _) => MISSING_OR_STALE,
        (false, true) => CONFIRMED_OVERLAP,
        (false, false) if impacted => INFERRED_RISK,
        (false, false) => MISSING_OR_STALE,
    }
}

fn format_manifest(
    project: &str,
    t: &CandidateTicketRow,
    m: &ManifestRow,
    p: &TicketProfile,
    hit: Option<&str>,
) -> Value {
    let (stale, k, mid) = (
        m.acceptance_revision != t.acceptance_revision,
        &t.key,
        &m.id,
    );
    let conf = evidence_conf(
        stale,
        !p.confirmed_hits.is_empty() || hit.is_some(),
        p.is_impacted(),
    );
    let why = if stale {
        format!(
            "Manifest {mid} on {k} targets acceptance_revision {} (live {}).",
            m.acceptance_revision, t.acceptance_revision
        )
    } else if let Some(path) = hit {
        format!("Manifest {mid} on {k} captures affected path {path}.")
    } else {
        format!("Submitted manifest {mid} on {k} would become stale if files change.")
    };
    let basis = if !p.confirmed_hits.is_empty() || hit.is_none() {
        basis_for_profile(p)
    } else {
        json!({"kind": "source_capture_instruction_ref", "matched_path": hit})
    };
    let mut src = task_source_ref(project, "manifest", mid, (&t.id, k, m.revision));
    src["acceptance_revision"] = json!(m.acceptance_revision);
    json!({
        "target_kind": "manifest", "manifest_id": mid, "manifest_digest": m.digest,
        "is_current_manifest": t.current_manifest_id.as_deref() == Some(mid.as_str()),
        "source_capture_id": m.evidence["source_capture"]["capture_id"].as_str(),
        "task_id": t.id, "key": k, "manifest_revision": m.revision,
        "acceptance_revision": m.acceptance_revision, "invalidation_performed": false,
        "confidence": conf, "reason": why, "basis": basis, "source_ref": src
    })
}

fn collect_captures(
    project: &str,
    (t, p, paths): (&CandidateTicketRow, &TicketProfile, &[ProposedPath]),
    caps: &[SourceCaptureRow],
    out: &mut Vec<Value>,
) {
    for c in caps.iter().filter(|c| c.state == "verified") {
        let hit = find_instruction_hit(&c.instruction_refs, paths);
        if p.is_impacted() || hit.is_some() {
            out.push(format_capture(project, t, c, p, hit));
        }
    }
}

fn format_capture(
    project: &str,
    t: &CandidateTicketRow,
    c: &SourceCaptureRow,
    p: &TicketProfile,
    hit: Option<String>,
) -> Value {
    let stale = c
        .acceptance_revision
        .is_some_and(|r| r != t.acceptance_revision);
    let conf = evidence_conf(stale, !p.confirmed_hits.is_empty() || hit.is_some(), true);
    let (k, cid) = (&t.key, &c.id);
    let why = if stale {
        format!(
            "Source capture {cid} on {k} targets older acceptance_revision {:?} (live {}).",
            c.acceptance_revision, t.acceptance_revision
        )
    } else if let Some(path) = &hit {
        format!("Source capture {cid} on {k} pins path {path} proposed for change.")
    } else {
        format!(
            "Verified source capture {cid} on {k} requires fresh work_source_capture after overlapping edits."
        )
    };
    let basis = hit.map_or_else(
        || basis_for_profile(p),
        |path| json!({"kind": "source_capture_instruction_ref", "matched_path": path}),
    );
    let src = task_source_ref(project, "source_capture", cid, (&t.id, k, c.revision));
    json!({
        "target_kind": "source_capture", "capture_id": cid, "sha256": c.sha256,
        "base_revision": c.base_revision, "attempt_id": c.attempt_id, "task_id": t.id,
        "key": k, "acceptance_revision": c.acceptance_revision,
        "invalidation_performed": false, "confidence": conf, "reason": why,
        "basis": basis, "source_ref": src
    })
}

fn find_instruction_hit(refs: &Value, paths: &[ProposedPath]) -> Option<String> {
    refs.as_array()?
        .iter()
        .filter_map(|i| i["path"].as_str())
        .find_map(|raw| {
            paths
                .iter()
                .find_map(|p| match_stored_path(p, raw, raw).map(|(_, m)| m))
        })
}

fn collect_attachments(
    project: &str,
    (t, p, signals): (&CandidateTicketRow, &TicketProfile, &PathSignals),
    atts: &[AttachmentRow],
    cited_ids: &BTreeSet<String>,
    out: &mut Vec<Value>,
) {
    for att in atts {
        let cited = cited_ids.contains(&att.id)
            || att
                .artifact_id
                .as_deref()
                .is_some_and(|a| cited_ids.contains(a));
        let nm = signals.match_text(&att.name);
        let cited_impact = p.is_impacted() && cited;
        if cited_impact || nm.has_match() {
            out.push(format_attachment(project, t, att, p, (cited_impact, &nm)));
        }
    }
}

fn format_attachment(
    project: &str,
    t: &CandidateTicketRow,
    att: &AttachmentRow,
    p: &TicketProfile,
    (cited_impact, nm): (bool, &TextMatch),
) -> Value {
    let conf = if cited_impact && !p.confirmed_hits.is_empty() {
        CONFIRMED_OVERLAP
    } else {
        INFERRED_RISK
    };
    let (n, id, k) = (&att.name, &att.id, &t.key);
    let why = if cited_impact {
        format!("Attachment '{n}' ({id}) on {k} is cited by an overlapping manifest.")
    } else {
        format!("Available attachment '{n}' on {k} matches proposed component terms.")
    };
    let basis = if cited_impact {
        basis_for_profile(p)
    } else {
        json!({"kind": "attachment_name_match", "exact_path_hits": nm.exact_path_hits, "matched_terms": nm.token_hits})
    };
    let src = task_source_ref(project, "attachment", id, (&t.id, k, att.revision));
    json!({
        "target_kind": "attachment", "attachment_id": id, "name": n, "mode": att.mode,
        "sha256": att.sha256, "task_id": t.id, "key": k, "invalidation_performed": false,
        "confidence": conf, "reason": why, "basis": basis, "source_ref": src
    })
}

fn manifest_attachment_ids(manifests: Option<&Vec<ManifestRow>>) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    for m in manifests.into_iter().flatten() {
        let arts = m.evidence["artifact_refs"].as_array().into_iter().flatten();
        ids.extend(arts.filter_map(|r| r["artifact_id"].as_str().map(str::to_owned)));
        let rows = m.evidence["acceptance_evidence"]
            .as_array()
            .into_iter()
            .flatten();
        ids.extend(
            rows.flat_map(|row| row["evidence_refs"].as_array().into_iter().flatten())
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
