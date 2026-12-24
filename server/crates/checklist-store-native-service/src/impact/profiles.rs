//! Per-ticket scope, lexical, and relation profile assembly (`work_impact_preview`).

use super::db::{CandidateTicketRow, LoadedImpact};
use super::input::ImpactQuery;
use super::model::{PathHit, RelationSignal, TicketProfile};
use super::paths::{PathSignals, ProposedPath, batch_scope_paths, match_stored_path};
use checklist_store_core::related_text::acceptance_texts;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) fn build_ticket_profiles(
    query: &ImpactQuery,
    signals: &PathSignals,
    loaded: &LoadedImpact,
) -> BTreeMap<String, TicketProfile> {
    let mut profiles: BTreeMap<String, TicketProfile> = loaded
        .tickets
        .iter()
        .map(|t| (t.id.clone(), init_profile(t, signals, loaded)))
        .collect();
    record_reservation_hits(query, loaded, &mut profiles);
    record_workflow_hits(query, loaded, &mut profiles);
    record_relation_signals(query, loaded, &mut profiles);
    profiles
}

fn init_profile(
    ticket: &CandidateTicketRow,
    signals: &PathSignals,
    loaded: &LoadedImpact,
) -> TicketProfile {
    let mut text = format!("{} {} ", ticket.title, ticket.brief);
    for acc in acceptance_texts(&ticket.acceptance) {
        text.push_str(&acc);
        text.push(' ');
    }
    TicketProfile {
        text_match: signals.match_text(&text),
        in_triage: loaded.triage_members.contains(&ticket.id),
        ..TicketProfile::default()
    }
}

fn record_reservation_hits(
    query: &ImpactQuery,
    loaded: &LoadedImpact,
    profiles: &mut BTreeMap<String, TicketProfile>,
) {
    for row in &loaded.project_file_scopes {
        let Some(p) = profiles.get_mut(&row.task_id) else {
            continue;
        };
        p.has_recorded_scope = true;
        let src = if row.active {
            "active_file_reservation"
        } else {
            "prior_file_reservation"
        };
        push_hits(
            &query.paths,
            &row.canonical_path,
            &row.declared_path,
            src,
            p,
        );
    }
    for row in &loaded.historical_scopes {
        if let Some(p) = profiles.get_mut(&row.task_id) {
            p.has_recorded_scope = true;
            push_hits(
                &query.paths,
                &row.canonical_path,
                &row.declared_path,
                "historical_file_scope",
                p,
            );
        }
    }
    for row in &loaded.active_batches {
        let Some(p) = profiles.get_mut(&row.task_id) else {
            continue;
        };
        for entry in row.file_scopes.as_array().into_iter().flatten() {
            p.has_recorded_scope = true;
            let (canon, decl) = batch_scope_paths(entry);
            push_hits(&query.paths, canon, decl, "frozen_batch_file_scope", p);
        }
    }
}

fn record_workflow_hits(
    query: &ImpactQuery,
    loaded: &LoadedImpact,
    profiles: &mut BTreeMap<String, TicketProfile>,
) {
    for (tid, ckpts) in &loaded.evidence.checkpoints {
        if let Some(p) = profiles.get_mut(tid) {
            record_checkpoint_hits(&query.paths, ckpts, p);
        }
    }
    for (tid, caps) in &loaded.evidence.captures {
        if let Some(p) = profiles.get_mut(tid) {
            record_capture_hits(&query.paths, caps, p);
        }
    }
}

fn record_checkpoint_hits(
    paths: &[ProposedPath],
    ckpts: &[super::db::CheckpointRow],
    p: &mut TicketProfile,
) {
    for raw in ckpts
        .iter()
        .flat_map(|ck| ck.touched_paths.as_array().into_iter().flatten())
        .filter_map(Value::as_str)
    {
        p.has_recorded_scope = true;
        push_hits(paths, raw, raw, "checkpoint_touched_path", p);
    }
}

fn record_capture_hits(
    paths: &[ProposedPath],
    caps: &[super::db::SourceCaptureRow],
    p: &mut TicketProfile,
) {
    for raw in caps
        .iter()
        .flat_map(|cap| cap.instruction_refs.as_array().into_iter().flatten())
        .filter_map(|item| item["path"].as_str())
    {
        p.has_recorded_scope = true;
        push_hits(paths, raw, raw, "source_capture_instruction_ref", p);
    }
}

fn record_relation_signals(
    query: &ImpactQuery,
    loaded: &LoadedImpact,
    profiles: &mut BTreeMap<String, TicketProfile>,
) {
    let confirmed: BTreeSet<String> = profiles
        .iter()
        .filter(|(_, p)| !p.confirmed_hits.is_empty())
        .map(|(id, _)| id.clone())
        .collect();
    for (tid, rels) in &loaded.evidence.relations {
        let Some(p) = profiles
            .get_mut(tid)
            .filter(|p| p.direct_relation.is_none())
        else {
            continue;
        };
        p.direct_relation = find_direct_relation(query.task_id.as_deref(), &confirmed, rels);
    }
}

fn find_direct_relation(
    seed_task: Option<&str>,
    confirmed: &BTreeSet<String>,
    rels: &[super::db::RelationRow],
) -> Option<RelationSignal> {
    rels.iter()
        .find(|r| {
            seed_task == Some(r.other_task_id.as_str()) || confirmed.contains(&r.other_task_id)
        })
        .map(|r| RelationSignal {
            relation_id: r.id.clone(),
            relation: r.relation.clone(),
            other_key: r.other_key.clone(),
            revision: r.revision,
        })
}

fn push_hits(
    paths: &[ProposedPath],
    canon: &str,
    decl: &str,
    source_kind: &'static str,
    profile: &mut TicketProfile,
) {
    for proposed in paths {
        let Some((relation, matched_path)) = match_stored_path(proposed, canon, decl) else {
            continue;
        };
        let dup = profile
            .confirmed_hits
            .iter()
            .any(|h| h.proposed_path == proposed.relative && h.matched_path == matched_path);
        if !dup {
            profile.confirmed_hits.push(PathHit {
                proposed_path: proposed.relative.clone(),
                matched_path,
                relation,
                source_kind,
            });
        }
    }
}
