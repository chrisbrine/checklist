//! Relevance gating, `likely_duplicate` vs `related` classification, reasons, and acceptance hits.

use super::score::{CandidateInput, ScoreMetrics, SeedRel};
use super::tokens::{QueryTokens, has_compound_hit, is_domain_generic, non_generic_count};
use std::collections::BTreeSet;

pub struct MatchReason {
    pub kind: &'static str,
    pub summary: String,
    pub weight: f64,
}

pub struct MatchedAcceptance {
    pub item: usize,
    pub text: String,
    pub matched_terms: Vec<String>,
}

pub struct RankedMatch {
    pub index: usize,
    pub score: f64,
    pub classification: &'static str,
    pub classification_reason: &'static str,
    pub reasons: Vec<MatchReason>,
    pub matched_acceptance: Vec<MatchedAcceptance>,
}

pub(super) fn apply_boosts(
    mut raw: f64,
    title_eq: bool,
    exact_key: bool,
    dup_link: bool,
    has_rel: bool,
    same_epic: bool,
) -> f64 {
    if title_eq {
        raw = raw.max(0.90);
    }
    if exact_key {
        raw = raw.max(0.62) + 0.20;
    }
    if dup_link {
        raw = raw.max(0.75) + 0.18;
    } else if has_rel {
        raw = raw.max(0.42) + 0.14;
    }
    if same_epic && raw > 0.0 {
        raw += 0.04;
    }
    raw
}

pub(super) fn preview_terms(terms: &[String]) -> String {
    terms.iter().take(6).cloned().collect::<Vec<_>>().join(", ")
}

pub(super) fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

pub(super) fn passes_gate(m: &ScoreMetrics, sig: &QueryTokens) -> bool {
    if m.exact_key || m.has_rel || m.is_dup_link || m.title_eq {
        return true;
    }
    let q_ng = non_generic_count(&sig.all_tokens);
    if q_ng == 0 {
        return m.all_hits.len() >= 2 && m.score >= 0.26;
    }
    if m.all_ng >= 2 {
        return m.score >= 0.16;
    }
    let strong_single = q_ng <= 2 || !m.path_hits.is_empty() || has_compound_hit(&m.all_hits);
    m.all_ng == 1 && strong_single && m.score >= 0.24
}

pub(super) fn is_duplicate(m: &ScoreMetrics) -> bool {
    m.is_dup_link
        || m.title_eq
        || (m.exact_key && (m.title_sim >= 0.45 || m.all_sim >= 0.45))
        || (m.title_sim >= 0.62 && m.title_ng >= 2)
        || (m.score >= 0.68 && m.title_sim >= 0.48 && m.all_sim >= 0.40 && m.all_ng >= 3)
}

pub(super) fn classify_reason(
    dup: bool,
    m: &ScoreMetrics,
    cat: &str,
) -> (&'static str, &'static str) {
    let completed = matches!(cat, "done" | "completed");
    if dup {
        let msg = if m.is_dup_link {
            "Explicit duplicate link or canonical duplicate chain with the referenced ticket."
        } else if completed {
            "High overlap with previously completed work (Done); verify whether this is a regression or follow-up before creating a duplicate."
        } else if m.title_eq {
            "Matches the proposed title and scope closely; likely duplicate of existing work."
        } else {
            "High weighted title and scope overlap across problem statement and acceptance terms."
        };
        return ("likely_duplicate", msg);
    }
    let msg = if m.exact_key {
        "Explicitly referenced by key with distinct proposed scope; treat as related context or dependency."
    } else if m.has_rel {
        "Linked through an active project relation to the seed or referenced ticket."
    } else if completed {
        "Partially overlaps previously completed work (Done); review prior fix and limitations before creating new work."
    } else {
        "Partial lexical, acceptance, or path overlap with existing project work."
    };
    ("related", msg)
}

pub(super) fn build_reasons(
    row: &CandidateInput<'_>,
    rels: &[&SeedRel<'_>],
    m: &ScoreMetrics,
    acc: &[MatchedAcceptance],
) -> Vec<MatchReason> {
    let mut out = Vec::new();
    if m.exact_key {
        push_reason(
            &mut out,
            "exact_key",
            format!("Exact key reference match ({}).", row.key),
            0.82,
        );
    }
    if let Some(r) = rels.first() {
        let msg = format!(
            "Active '{}' relation (required={}).",
            r.relation, r.required
        );
        push_reason(&mut out, "relation", msg, 0.56);
    }
    push_lexical_reasons(&mut out, m);
    if !acc.is_empty() {
        let msg = format!("Matches {} acceptance requirement(s).", acc.len());
        push_reason(&mut out, "acceptance_overlap", msg, 0.08);
    }
    if m.same_epic {
        push_reason(
            &mut out,
            "same_epic",
            "Shares the proposed primary Epic.".into(),
            0.04,
        );
    }
    out
}

fn push_lexical_reasons(out: &mut Vec<MatchReason>, m: &ScoreMetrics) {
    if !m.title_hits.is_empty() {
        let msg = format!("Title matches terms: {}.", preview_terms(&m.title_hits));
        push_reason(
            out,
            "lexical_title_overlap",
            msg,
            round3(m.title_sim * 0.42),
        );
    }
    if !m.all_hits.is_empty() {
        let msg = format!("Scope matches terms: {}.", preview_terms(&m.all_hits));
        push_reason(out, "lexical_scope_overlap", msg, round3(m.all_sim * 0.30));
    }
    if !m.path_hits.is_empty() {
        let msg = format!(
            "Matches affected path terms: {}.",
            preview_terms(&m.path_hits)
        );
        push_reason(out, "path_overlap", msg, round3(m.path_ratio * 0.10));
    }
}

fn push_reason(out: &mut Vec<MatchReason>, kind: &'static str, summary: String, weight: f64) {
    out.push(MatchReason {
        kind,
        summary,
        weight,
    });
}

pub(super) fn match_acceptance(
    q_tokens: &BTreeSet<String>,
    items: &[(usize, String, BTreeSet<String>)],
) -> Vec<MatchedAcceptance> {
    let q_ng = non_generic_count(q_tokens);
    let mut out = Vec::new();
    for (idx, text, toks) in items {
        let matched: Vec<String> = q_tokens
            .iter()
            .filter(|t| toks.contains(*t))
            .cloned()
            .collect();
        let ng = matched.iter().filter(|t| !is_domain_generic(t)).count();
        let ok = ng >= 2
            || (ng == 1 && (q_ng <= 2 || has_compound_hit(&matched)))
            || (q_ng == 0 && matched.len() >= 2);
        if ok {
            out.push(MatchedAcceptance {
                item: *idx,
                text: text.clone(),
                matched_terms: matched.into_iter().take(8).collect(),
            });
        }
        if out.len() >= 5 {
            break;
        }
    }
    out
}
