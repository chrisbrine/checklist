//! Corpus-IDF lexical/key/relation scoring for related-work discovery (CL-725).

use super::classify::{
    MatchedAcceptance, RankedMatch, apply_boosts, build_reasons, classify_reason, is_duplicate,
    match_acceptance, passes_gate, round3,
};
pub use super::tokens::is_domain_generic;
use super::tokens::{QueryTokens, acceptance_texts, normalize_title, tokenize_text};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub struct SeedRel<'a> {
    pub source_task_id: &'a str,
    pub target_task_id: &'a str,
    pub relation: &'a str,
    pub required: bool,
}

pub struct CandidateInput<'a> {
    pub id: &'a str,
    pub key: &'a str,
    pub title: &'a str,
    pub brief: &'a str,
    pub epic_id: Option<&'a str>,
    pub status_category: &'a str,
    pub acceptance: &'a Value,
    pub duplicate_of_task_id: Option<&'a str>,
    pub fts_rank: f64,
    pub simple_rank: f64,
}

struct TokenizedRow {
    title: BTreeSet<String>,
    all: BTreeSet<String>,
    acc_items: Vec<(usize, String, BTreeSet<String>)>,
}

pub(super) struct ScoreMetrics {
    pub(super) exact_key: bool,
    pub(super) is_dup_link: bool,
    pub(super) has_rel: bool,
    pub(super) title_eq: bool,
    pub(super) same_epic: bool,
    pub(super) title_sim: f64,
    pub(super) title_ng: usize,
    pub(super) title_hits: Vec<String>,
    pub(super) all_sim: f64,
    pub(super) all_ng: usize,
    pub(super) all_hits: Vec<String>,
    pub(super) path_ratio: f64,
    pub(super) path_hits: Vec<String>,
    pub(super) score: f64,
}

pub fn rank_candidates(
    (seed_task, eff_epic): (Option<&str>, Option<&str>),
    signals: &QueryTokens,
    candidates: &[CandidateInput<'_>],
    exact_keys: &BTreeSet<String>,
    seed_rels: &[SeedRel<'_>],
) -> Vec<RankedMatch> {
    let tokenized: Vec<TokenizedRow> = candidates.iter().map(tokenize_candidate).collect();
    let df = doc_frequencies(&tokenized);
    let n = candidates.len().max(1) as f64;
    let rel_map = index_seed_relations(seed_rels, seed_task);
    let mut ranked = Vec::new();
    for (index, (row, tok)) in candidates.iter().zip(tokenized.iter()).enumerate() {
        let scored = score_one(
            index,
            (seed_task, eff_epic),
            signals,
            row,
            (tok, &df, n),
            (exact_keys, &rel_map),
        );
        if let Some(m) = scored {
            ranked.push(m);
        }
    }
    ranked.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| {
                (b.classification == "likely_duplicate")
                    .cmp(&(a.classification == "likely_duplicate"))
            })
            .then_with(|| candidates[a.index].key.cmp(candidates[b.index].key))
    });
    ranked
}

fn tokenize_candidate(row: &CandidateInput<'_>) -> TokenizedRow {
    let title = tokenize_text(row.title);
    let mut all = title.clone();
    all.extend(tokenize_text(row.brief));
    let mut acc_items = Vec::new();
    for (idx, text) in acceptance_texts(row.acceptance).into_iter().enumerate() {
        let toks = tokenize_text(&text);
        all.extend(toks.iter().cloned());
        acc_items.push((idx, text, toks));
    }
    TokenizedRow {
        title,
        all,
        acc_items,
    }
}

fn doc_frequencies(rows: &[TokenizedRow]) -> BTreeMap<String, usize> {
    let mut df = BTreeMap::new();
    for r in rows {
        for tok in &r.all {
            *df.entry(tok.clone()).or_insert(0) += 1;
        }
    }
    df
}

fn index_seed_relations<'a>(
    rels: &'a [SeedRel<'a>],
    seed: Option<&str>,
) -> BTreeMap<&'a str, Vec<&'a SeedRel<'a>>> {
    let mut map: BTreeMap<&'a str, Vec<&'a SeedRel<'a>>> = BTreeMap::new();
    for r in rels {
        if Some(r.source_task_id) != seed {
            map.entry(r.source_task_id).or_default().push(r);
        }
        if Some(r.target_task_id) != seed {
            map.entry(r.target_task_id).or_default().push(r);
        }
    }
    map
}

fn score_one(
    index: usize,
    ctx: (Option<&str>, Option<&str>),
    sig: &QueryTokens,
    row: &CandidateInput<'_>,
    (tok, df, n): (&TokenizedRow, &BTreeMap<String, usize>, f64),
    (exact_keys, rel_map): (&BTreeSet<String>, &BTreeMap<&str, Vec<&SeedRel<'_>>>),
) -> Option<RankedMatch> {
    let rels = rel_map.get(row.id).map_or(&[][..], Vec::as_slice);
    let matched_acc = match_acceptance(&sig.all_tokens, &tok.acc_items);
    let m = compute_metrics(
        ctx,
        sig,
        row,
        (tok, &matched_acc, df, n),
        (exact_keys.contains(row.id), rels),
    );
    if !passes_gate(&m, sig) {
        return None;
    }
    let (classification, classification_reason) =
        classify_reason(is_duplicate(&m), &m, row.status_category);
    let reasons = build_reasons(row, rels, &m, &matched_acc);
    Some(RankedMatch {
        index,
        score: m.score,
        classification,
        classification_reason,
        reasons,
        matched_acceptance: matched_acc,
    })
}

fn compute_metrics(
    (seed_task, eff_epic): (Option<&str>, Option<&str>),
    sig: &QueryTokens,
    row: &CandidateInput<'_>,
    (tok, matched_acc, df, n): (
        &TokenizedRow,
        &[MatchedAcceptance],
        &BTreeMap<String, usize>,
        f64,
    ),
    (exact_key, rels): (bool, &[&SeedRel<'_>]),
) -> ScoreMetrics {
    let is_dup_link = seed_task.is_some_and(|sid| {
        row.duplicate_of_task_id == Some(sid) || rels.iter().any(|r| r.relation == "duplicates")
    });
    let w = |t: &str| token_weight(t, &sig.path_tokens, df, n);
    let (title_sim, title_hits, title_ng) = set_similarity(&sig.title_tokens, &tok.title, w);
    let (cross_title_sim, _, _) = set_similarity(&sig.all_tokens, &tok.title, w);
    let (all_sim, all_hits, all_ng) = set_similarity(&sig.all_tokens, &tok.all, w);
    let path_hits = matched_path_tokens(&sig.path_tokens, &tok.all);
    let path_ratio = ratio(path_hits.len(), sig.path_tokens.len());
    let acc_ratio = ratio(matched_acc.len(), tok.acc_items.len().min(5));
    let fts_norm = normalize_fts(row.fts_rank, row.simple_rank);
    let title_eq = !sig.title_norm.is_empty() && sig.title_norm == normalize_title(row.title);
    let same_epic = eff_epic.is_some() && eff_epic == row.epic_id;
    let title_score = title_sim.max(0.65 * cross_title_sim);
    let base = 0.42 * title_score
        + 0.30 * all_sim
        + 0.14 * fts_norm
        + 0.08 * acc_ratio
        + 0.10 * path_ratio;
    let raw = apply_boosts(
        base,
        title_eq,
        exact_key,
        is_dup_link,
        !rels.is_empty(),
        same_epic,
    );
    ScoreMetrics {
        exact_key,
        is_dup_link,
        has_rel: !rels.is_empty(),
        title_eq,
        same_epic,
        title_sim,
        title_ng,
        title_hits,
        all_sim,
        all_ng,
        all_hits,
        path_ratio,
        path_hits,
        score: round3(raw.min(1.0)),
    }
}

fn matched_path_tokens(paths: &BTreeSet<String>, all: &BTreeSet<String>) -> Vec<String> {
    paths.iter().filter(|t| all.contains(*t)).cloned().collect()
}

fn normalize_fts(fts_rank: f64, simple_rank: f64) -> f64 {
    let fts_raw = fts_rank.max(0.0) + 0.5 * simple_rank.max(0.0);
    if fts_raw > 0.0 {
        fts_raw / (fts_raw + 0.25)
    } else {
        0.0
    }
}

fn set_similarity(
    a: &BTreeSet<String>,
    b: &BTreeSet<String>,
    w: impl Fn(&str) -> f64,
) -> (f64, Vec<String>, usize) {
    if a.is_empty() || b.is_empty() {
        return (0.0, Vec::new(), 0);
    }
    let sum_a: f64 = a.iter().map(|t| w(t)).sum();
    let sum_b: f64 = b.iter().map(|t| w(t)).sum();
    let (mut inter, mut hits, mut non_generic) = (0.0, Vec::new(), 0usize);
    for t in a.iter().filter(|t| b.contains(*t)) {
        inter += w(t);
        if !is_domain_generic(t) {
            non_generic += 1;
        }
        hits.push(t.clone());
    }
    let contain = if sum_a > 0.0 { inter / sum_a } else { 0.0 };
    let dice = if sum_a + sum_b > 0.0 {
        (2.0 * inter) / (sum_a + sum_b)
    } else {
        0.0
    };
    (0.55 * contain + 0.45 * dice, hits, non_generic)
}

fn token_weight(
    tok: &str,
    path_toks: &BTreeSet<String>,
    df: &BTreeMap<String, usize>,
    n: f64,
) -> f64 {
    let base = if path_toks.contains(tok) || tok.contains('_') || tok.contains('-') {
        1.5
    } else if is_domain_generic(tok) {
        0.28
    } else {
        1.0
    };
    base * (((n + 1.0) / (*df.get(tok).unwrap_or(&0) as f64 + 1.0)).ln() + 1.0)
}

fn ratio(num: usize, den: usize) -> f64 {
    if den == 0 {
        0.0
    } else {
        (num as f64 / den as f64).min(1.0)
    }
}
