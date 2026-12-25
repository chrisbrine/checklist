use crate::{
    clip_chars,
    items_hydrate::{LayoutInfo, candidate_place, string_array},
};
use checklist_domain::protocol::{
    dto::{MediaAdvice, MediaDecision, MediaReview, MediaSuggestion},
    id_valid,
};
use serde_json::Value;
use std::collections::BTreeSet;

pub(crate) struct AdviceSummary {
    pub advice: Vec<MediaAdvice>,
    pub review: MediaReview,
    pub advice_count: u32,
    pub advised_candidates: Vec<u32>,
}

struct AdviceContext<'a> {
    target_id: &'a str,
    basis: &'a str,
    lineage: Option<&'a str>,
    target_cands: Vec<&'a str>,
    cand_count: u32,
    is_dismissed: bool,
}

pub(crate) fn project_advice(
    round_title: &str,
    target_id: &str,
    layout: &LayoutInfo,
    target_body: &Value,
    suggestions: &[Value],
    dismissed: &BTreeSet<String>,
) -> AdviceSummary {
    let target_cands = string_array(&target_body["candidate_ids"]);
    let lineage = target_body["published_from_target_id"].as_str();
    let ctx = AdviceContext {
        target_id,
        basis: target_body["review_basis_signature"]
            .as_str()
            .unwrap_or_default(),
        lineage,
        cand_count: target_cands.len().min(8) as u32,
        target_cands,
        is_dismissed: dismissed.contains(target_id)
            || lineage.is_some_and(|l| dismissed.contains(l)),
    };
    let mut advice: Vec<MediaAdvice> = suggestions
        .iter()
        .take(100)
        .filter_map(|entry| project_one_advice(&ctx, entry))
        .collect();
    advice.sort_by(|a, b| b.created_at.get(..19).cmp(&a.created_at.get(..19)));
    summarize_advice(
        advice,
        round_title,
        ctx.cand_count,
        layout.frame_rate_for(&target_body["metadata"]),
    )
}

fn project_one_advice(ctx: &AdviceContext<'_>, entry: &Value) -> Option<MediaAdvice> {
    let id = entry["id"].as_str().filter(|id| id_valid(id))?;
    let body = &entry["body"];
    let disp = body["disposition"].as_str().unwrap_or("needs_look");
    if !matches!(
        disp,
        "accepted" | "changes_requested" | "needs_look" | "excluded"
    ) {
        return None;
    }
    let created_at = normalize_created_at(entry["created_at"].as_str().unwrap_or_default());
    let matches_basis = advice_matches_basis(ctx, body);
    let candidate = advice_candidate(ctx, body, disp, matches_basis);
    let state = advice_state(ctx, disp, matches_basis, candidate);
    let source = if body["source"] == "check" {
        "check"
    } else {
        "agent"
    };
    let suggestion = MediaSuggestion {
        id: Some(id.to_owned()),
        disposition: disp.to_owned(),
        note: clip_chars(body["note"].as_str().unwrap_or_default(), 4000),
        source: source.to_owned(),
        candidate,
        author: Some("Recorded worker".to_owned()),
    };
    Some(MediaAdvice {
        id: id.to_owned(),
        suggestion,
        created_at,
        state: state.to_owned(),
    })
}

fn normalize_created_at(raw: &str) -> String {
    if raw.len() >= 19 {
        raw.to_owned()
    } else {
        "1970-01-01T00:00:00Z".to_owned()
    }
}

fn advice_matches_basis(ctx: &AdviceContext<'_>, body: &Value) -> bool {
    let s_target = body["target_id"].as_str().unwrap_or_default();
    let same_target = s_target == ctx.target_id
        || (body["target_phase"] == "draft" && ctx.lineage == Some(s_target));
    same_target && body["review_basis_signature"].as_str() == Some(ctx.basis)
}

fn advice_candidate(
    ctx: &AdviceContext<'_>,
    body: &Value,
    disp: &str,
    matches_basis: bool,
) -> Option<u32> {
    if disp != "accepted" {
        return None;
    }
    let own_cands = string_array(&body["candidate_ids"]);
    let cands = if own_cands.is_empty() && matches_basis {
        &ctx.target_cands
    } else {
        &own_cands
    };
    candidate_place(body["winner_id"].as_str(), cands).filter(|place| *place <= 8)
}

fn advice_state(
    ctx: &AdviceContext<'_>,
    disp: &str,
    matches_basis: bool,
    candidate: Option<u32>,
) -> &'static str {
    let missing_winner = disp == "accepted" && ctx.cand_count >= 2 && candidate.is_none();
    let flag_dismissed = matches!(disp, "changes_requested" | "needs_look") && ctx.is_dismissed;
    if !matches_basis || missing_winner {
        "outdated"
    } else if flag_dismissed {
        "dismissed"
    } else {
        "current"
    }
}

fn summarize_advice(
    advice: Vec<MediaAdvice>,
    round_title: &str,
    cand_count: u32,
    frame_rate: Option<f64>,
) -> AdviceSummary {
    let mut first_current = None;
    let mut current_count = 0u32;
    let mut advised_set = BTreeSet::new();
    for row in &advice {
        if row.state != "current" {
            continue;
        }
        current_count += 1;
        if first_current.is_none() {
            first_current = Some(clone_suggestion(&row.suggestion));
        }
        if row.suggestion.disposition == "accepted"
            && let Some(place) = row.suggestion.candidate
            && place <= cand_count
        {
            advised_set.insert(place);
        }
    }
    AdviceSummary {
        advice,
        review: MediaReview {
            round_title: Some(clip_chars(round_title, 512)),
            candidates: Some(cand_count),
            frame_rate,
            suggestion: first_current,
        },
        advice_count: current_count,
        advised_candidates: advised_set.into_iter().collect(),
    }
}

pub(crate) fn project_decision(
    decision_body: Option<&Value>,
    decision_created_at: Option<&str>,
    target_body: &Value,
    published: bool,
) -> Option<MediaDecision> {
    let body = decision_body?;
    let disp = body["disposition"].as_str()?;
    if disp == "withdrawn"
        || !matches!(
            disp,
            "accepted" | "changes_requested" | "needs_look" | "excluded"
        )
    {
        return None;
    }
    let current = published
        && body["review_basis_signature"].as_str()
            == target_body["review_basis_signature"].as_str();
    let cands = string_array(&target_body["candidate_ids"]);
    let candidate = (disp == "accepted")
        .then(|| candidate_place(body["winner_id"].as_str(), &cands))
        .flatten();
    let decided_at = body["created_at"]
        .as_str()
        .or(decision_created_at)
        .unwrap_or_default()
        .to_owned();
    Some(MediaDecision {
        disposition: disp.to_owned(),
        note: clip_chars(body["note"].as_str().unwrap_or_default(), 4000),
        candidate,
        decided_at,
        current,
    })
}

fn clone_suggestion(s: &MediaSuggestion) -> MediaSuggestion {
    MediaSuggestion {
        id: s.id.clone(),
        disposition: s.disposition.clone(),
        note: s.note.clone(),
        source: s.source.clone(),
        candidate: s.candidate,
        author: s.author.clone(),
    }
}
