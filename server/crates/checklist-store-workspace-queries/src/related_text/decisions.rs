//! Pinned-decision relevance ranking and bounded UTF-8 excerpt helpers.

use super::classify::preview_terms;
use super::tokens::{QueryTokens, is_domain_generic, tokenize_text};
use serde_json::Value;
use std::collections::BTreeSet;

pub struct RankedDecision {
    pub id: String,
    pub title: String,
    pub body: String,
    pub origin: String,
    pub owner_verified: bool,
    pub revision: i64,
    pub matched_terms: Vec<String>,
    pub reason: String,
    pub score: f64,
}

pub fn rank_decisions(
    pins_val: &Value,
    sig: &QueryTokens,
    kinds: &BTreeSet<&str>,
    tags: &BTreeSet<&str>,
) -> Vec<RankedDecision> {
    let mut out: Vec<RankedDecision> = pins_val
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(idx, pin)| score_pin(idx, pin, sig, kinds, tags))
        .collect();
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
    out.truncate(8);
    out
}

fn score_pin(
    idx: usize,
    pin: &Value,
    sig: &QueryTokens,
    kinds: &BTreeSet<&str>,
    tags: &BTreeSet<&str>,
) -> Option<RankedDecision> {
    let (id, title, body, origin, revision) = unpack_pin(idx, pin);
    let pin_toks = tokenize_text(&format!("{title} {body}"));
    let matched: Vec<String> = sig
        .all_tokens
        .iter()
        .filter(|t| pin_toks.contains(*t))
        .cloned()
        .collect();
    let ng = matched.iter().filter(|t| !is_domain_generic(t)).count();
    let scoped_hit = pin_matches_scope(pin, kinds, tags);
    if ng == 0 && !scoped_hit {
        return None;
    }
    let score =
        (ng as f64) * 0.25 + (matched.len() as f64) * 0.05 + if scoped_hit { 0.15 } else { 0.0 };
    let owner_verified = matches!(origin.as_str(), "owner_verified" | "human_ui");
    let reason = if matched.is_empty() {
        "Applies to matched ticket kind/tags.".into()
    } else {
        format!("Matches query terms: {}.", preview_terms(&matched))
    };
    Some(RankedDecision {
        id,
        title,
        body,
        origin,
        owner_verified,
        revision,
        matched_terms: matched.into_iter().take(8).collect(),
        reason,
        score,
    })
}

fn unpack_pin(idx: usize, pin: &Value) -> (String, String, String, String, i64) {
    if let Some(s) = pin.as_str() {
        return (
            format!("legacy-{idx}"),
            String::new(),
            s.to_owned(),
            "legacy".into(),
            1,
        );
    }
    (
        pin["id"]
            .as_str()
            .map_or_else(|| format!("pin-{idx}"), str::to_owned),
        pin["title"].as_str().unwrap_or("").to_owned(),
        pin["body"].as_str().unwrap_or("").to_owned(),
        pin["origin"].as_str().unwrap_or("unknown").to_owned(),
        pin["revision"].as_i64().unwrap_or(1),
    )
}

fn pin_matches_scope(pin: &Value, kinds: &BTreeSet<&str>, tags: &BTreeSet<&str>) -> bool {
    let pk = pin["task_kinds"].as_array().map_or(&[][..], Vec::as_slice);
    let pt = pin["tag_ids"].as_array().map_or(&[][..], Vec::as_slice);
    (!pk.is_empty()
        && pk
            .iter()
            .filter_map(Value::as_str)
            .any(|k| kinds.contains(k)))
        || (!pt.is_empty()
            && pt
                .iter()
                .filter_map(Value::as_str)
                .any(|t| tags.contains(t)))
}

pub fn bound_excerpt(text: &str, max_chars: usize) -> (String, bool) {
    let clean = text.trim();
    let mut chars = clean.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    let truncated = chars.next().is_some();
    if truncated {
        (format!("{}...", prefix.trim_end()), true)
    } else {
        (prefix, false)
    }
}
