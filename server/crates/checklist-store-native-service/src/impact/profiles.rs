//! Per-ticket scope, lexical, and relation profile assembly (`work_impact_preview`).

use super::db::{CandidateTicketRow, LoadedImpact};
use super::input::ImpactQuery;
use super::model::{PathHit, RelationSignal, TicketProfile};
use super::paths::{PathSignals, ProposedPath, batch_scope_paths, match_stored_path};
use checklist_store_workspace_queries::related_text::acceptance_texts;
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
    record_reservation_hits(&query.paths, loaded, &mut profiles);
    record_workflow_hits(&query.paths, loaded, &mut profiles);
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
    paths: &[ProposedPath],
    loaded: &LoadedImpact,
    profiles: &mut BTreeMap<String, TicketProfile>,
) {
    for r in loaded.active_attempts.iter().filter(|r| r.has_reservation) {
        record_scope(
            profiles,
            &r.task_id,
            paths,
            (
                &r.canonical_path,
                &r.declared_path,
                "active_file_reservation",
            ),
        );
    }
    for r in &loaded.project_file_scopes {
        let src = if r.active {
            "active_file_reservation"
        } else {
            "prior_file_reservation"
        };
        record_scope(
            profiles,
            &r.task_id,
            paths,
            (&r.canonical_path, &r.declared_path, src),
        );
    }
    for r in &loaded.historical_scopes {
        record_scope(
            profiles,
            &r.task_id,
            paths,
            (&r.canonical_path, &r.declared_path, "historical_file_scope"),
        );
    }
    for r in &loaded.active_batches {
        for entry in r.file_scopes.as_array().into_iter().flatten() {
            let (canon, decl) = batch_scope_paths(entry);
            record_scope(
                profiles,
                &r.task_id,
                paths,
                (canon, decl, "frozen_batch_file_scope"),
            );
        }
    }
}

fn record_scope(
    profiles: &mut BTreeMap<String, TicketProfile>,
    task_id: &str,
    paths: &[ProposedPath],
    (canon, decl, source_kind): (&str, &str, &'static str),
) {
    if let Some(p) = profiles.get_mut(task_id) {
        p.has_recorded_scope = true;
        push_hits(paths, canon, decl, source_kind, p);
    }
}

fn record_workflow_hits(
    paths: &[ProposedPath],
    loaded: &LoadedImpact,
    profiles: &mut BTreeMap<String, TicketProfile>,
) {
    for (tid, ckpts) in &loaded.evidence.checkpoints {
        let Some(p) = profiles.get_mut(tid) else {
            continue;
        };
        for raw in ckpts
            .iter()
            .flat_map(|c| c.touched_paths.as_array().into_iter().flatten())
            .filter_map(Value::as_str)
        {
            p.has_recorded_scope = true;
            push_hits(paths, raw, raw, "checkpoint_touched_path", p);
        }
    }
    for (tid, caps) in &loaded.evidence.captures {
        let Some(p) = profiles.get_mut(tid) else {
            continue;
        };
        for raw in caps
            .iter()
            .flat_map(|c| c.instruction_refs.as_array().into_iter().flatten())
            .filter_map(|i| i["path"].as_str())
        {
            push_hits(paths, raw, raw, "source_capture_instruction_ref", p);
        }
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
