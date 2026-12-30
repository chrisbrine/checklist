//! Pure lexical tokenization, corpus-IDF scoring, duplicate classification, decision
//! matching, and bounded UTF-8 excerpting shared by related-work discovery (CL-725).

mod classify;
mod decisions;
mod score;
mod tokens;

pub use classify::{MatchReason, MatchedAcceptance, RankedMatch};
pub use decisions::{RankedDecision, bound_excerpt, rank_decisions};
pub use score::{CandidateInput, SeedRel, is_domain_generic, rank_candidates};
pub use tokens::{
    QueryTokens, acceptance_texts, build_fts_or, extract_keys_from, normalize_title,
    tokenize_paths, tokenize_text,
};

#[cfg(test)]
#[path = "related_text/tests.rs"]
mod tests;
