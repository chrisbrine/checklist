//! Distinctive lexical signal extraction and text matching for `work_impact_preview`.

use super::{ProposedPath, extract_crate_name};
use checklist_store_workspace_queries::related_text::tokenize_text;
use std::collections::BTreeSet;

const MAX_FTS_TERMS: usize = 24;
const GENERIC_WORDS: &str = "server crates src tests test apps docs scripts script sql migrations \
checklist store api cli client domain core service services common internal pkg lib bin sources \
packages main mod index types error errors helpers util utils config db input format env \
rs ts js py swift json toml md";

fn is_generic(word: &str) -> bool {
    GENERIC_WORDS.split_ascii_whitespace().any(|g| g == word)
}

#[derive(Clone, Debug)]
pub(crate) struct PathSignals {
    pub(crate) exact_paths: BTreeSet<String>,
    pub(crate) distinctive_tokens: BTreeSet<String>,
    pub(crate) fts_simple: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct TextMatch {
    pub(crate) exact_path_hits: Vec<String>,
    pub(crate) token_hits: Vec<String>,
}

impl TextMatch {
    pub(crate) fn has_match(&self) -> bool {
        !self.exact_path_hits.is_empty() || !self.token_hits.is_empty()
    }
}

pub(crate) fn build_signals(paths: &[ProposedPath], keywords: &[String]) -> PathSignals {
    let (mut exact_paths, mut tokens) = (BTreeSet::new(), BTreeSet::new());
    for p in paths {
        exact_paths.insert(p.relative.to_ascii_lowercase());
        if let Some(krate) = extract_crate_name(&p.relative) {
            tokens.insert(krate.to_ascii_lowercase());
        }
        add_path_tokens(&p.relative, &mut tokens);
    }
    for kw in keywords {
        let fresh = tokenize_text(kw).into_iter().filter(|t| !is_generic(t));
        tokens.extend(fresh);
    }
    let fts_simple = tokens
        .iter()
        .filter(|t| t.len() >= 2 && t.chars().all(|c| c.is_alphanumeric() || c == '_'))
        .take(MAX_FTS_TERMS)
        .cloned()
        .collect::<Vec<_>>()
        .join(" OR ");
    PathSignals {
        exact_paths,
        distinctive_tokens: tokens,
        fts_simple,
    }
}

fn add_path_tokens(relative: &str, out: &mut BTreeSet<String>) {
    let segs: Vec<&str> = relative.split('/').collect();
    for (idx, seg) in segs.iter().enumerate() {
        let stem = if idx + 1 == segs.len() {
            seg.split('.').next().unwrap_or(seg)
        } else {
            seg
        };
        let lower = stem.to_ascii_lowercase();
        if lower.len() < 3 || is_generic(&lower) {
            continue;
        }
        out.insert(lower.clone());
        if lower.contains(['_', '-']) {
            out.extend(
                lower
                    .split(['_', '-'])
                    .filter(|p| p.len() >= 4 && !is_generic(p))
                    .map(str::to_owned),
            );
        }
    }
}

impl PathSignals {
    pub(crate) fn match_text(&self, text: &str) -> TextMatch {
        if text.trim().is_empty() {
            return TextMatch::default();
        }
        let lower = text.to_ascii_lowercase();
        let exact_path_hits = self
            .exact_paths
            .iter()
            .filter(|p| lower.contains(p.as_str()))
            .cloned()
            .collect();
        let words = tokenize_text(text);
        let token_hits = self
            .distinctive_tokens
            .iter()
            .filter(|t| words.contains(t.as_str()))
            .cloned()
            .collect();
        TextMatch {
            exact_path_hits,
            token_hits,
        }
    }
}
