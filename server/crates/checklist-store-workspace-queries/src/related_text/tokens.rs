//! Pure lexical tokenization, key extraction, and FTS query assembly.

use serde_json::Value;
use std::collections::BTreeSet;

const MAX_FTS_TERMS: usize = 24;

pub struct QueryTokens {
    pub title_norm: String,
    pub title_tokens: BTreeSet<String>,
    pub path_tokens: BTreeSet<String>,
    pub all_tokens: BTreeSet<String>,
    pub explicit_keys: Vec<String>,
    pub fts_english: String,
    pub fts_simple: String,
}

pub fn acceptance_texts(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            item.as_str()
                .or_else(|| item.get("text").and_then(Value::as_str))
                .or_else(|| item.get("description").and_then(Value::as_str))
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        })
        .collect()
}

pub fn normalize_title(s: &str) -> String {
    s.split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn tokenize_text(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for raw in text.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-') {
        add_raw_token(raw, &mut out);
    }
    out
}

fn add_raw_token(raw: &str, out: &mut BTreeSet<String>) {
    if raw.len() < 2 {
        return;
    }
    let lower = raw.to_ascii_lowercase();
    if (raw.contains('_') || raw.contains('-')) && lower.len() <= 64 {
        out.insert(lower);
    }
    for part in split_compound(raw) {
        let p = part.to_ascii_lowercase();
        if p.len() >= 2 && p.len() <= 64 && !is_stopword(&p) {
            out.insert(p);
        }
    }
}

fn split_compound(raw: &str) -> Vec<String> {
    let (mut parts, mut cur, mut prev_lower) = (Vec::new(), String::new(), false);
    for ch in raw.chars() {
        if ch == '_' || ch == '-' {
            push_non_empty(&mut parts, &mut cur);
            prev_lower = false;
            continue;
        }
        if prev_lower && ch.is_uppercase() {
            push_non_empty(&mut parts, &mut cur);
        }
        prev_lower = ch.is_lowercase();
        cur.push(ch);
    }
    push_non_empty(&mut parts, &mut cur);
    parts
}

fn push_non_empty(parts: &mut Vec<String>, cur: &mut String) {
    if !cur.is_empty() {
        parts.push(std::mem::take(cur));
    }
}

pub fn tokenize_paths(paths: &[String]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for path in paths {
        let norm = path.trim().replace('\\', "/");
        for seg in norm.split('/') {
            add_path_segment(seg, &mut out);
        }
    }
    out
}

fn add_path_segment(seg: &str, out: &mut BTreeSet<String>) {
    let stem = seg.split('.').next().unwrap_or(seg);
    out.extend(tokenize_text(stem).into_iter().filter(|tok| {
        !matches!(
            tok.as_str(),
            "src" | "crates" | "server" | "tests" | "mod" | "lib" | "rs" | "ts" | "js"
        )
    }));
}

pub fn extract_keys_from(text: &str, tag: &str, out: &mut BTreeSet<String>) {
    if tag.len() <= 1 {
        return;
    }
    for raw in text.split(|c: char| !c.is_ascii_alphanumeric() && c != '-') {
        let up = raw.to_ascii_uppercase();
        if let Some(rest) = up.strip_prefix(tag)
            && !rest.is_empty()
            && rest.chars().all(|c| c.is_ascii_digit())
        {
            out.insert(up);
        }
    }
}

pub fn build_fts_or(
    title: &BTreeSet<String>,
    body: &BTreeSet<String>,
    paths: &BTreeSet<String>,
    simple: bool,
) -> String {
    let mut chosen = Vec::with_capacity(MAX_FTS_TERMS);
    let mut seen = BTreeSet::new();
    for tok in title.iter().chain(paths.iter()).chain(body.iter()) {
        if !fts_eligible(tok, simple) || !seen.insert(tok.as_str()) {
            continue;
        }
        chosen.push(tok.as_str());
        if chosen.len() >= MAX_FTS_TERMS {
            break;
        }
    }
    chosen.join(" OR ")
}

fn fts_eligible(tok: &str, simple: bool) -> bool {
    tok.len() >= 2
        && (simple || !tok.contains('_'))
        && tok
            .chars()
            .all(|c| c.is_alphanumeric() || (simple && c == '_'))
}

const STOPWORDS: &[&str] = &[
    "an", "as", "at", "be", "by", "do", "if", "in", "is", "it", "my", "of", "on", "or", "so", "to",
    "up", "us", "we", "the", "and", "for", "with", "from", "that", "this", "into", "onto", "over",
    "under", "when", "where", "what", "which", "while", "then", "than", "have", "has", "had",
    "are", "was", "were", "been", "will", "would", "should", "could", "can", "not", "but", "all",
    "any", "each", "more", "most", "some", "such", "only", "also", "very", "just", "about",
    "after", "between", "through", "during", "without", "against", "within", "along", "using",
    "used", "does", "other", "their", "there", "these", "those", "your", "our", "its", "you",
    "they", "them", "across", "before", "behind", "below", "above", "around", "beyond", "inside",
    "outside", "since", "until", "upon", "toward", "towards", "still", "same", "every", "both",
    "either", "neither", "again", "further", "once", "here", "how", "why", "who", "whom", "being",
    "doing",
];

fn is_stopword(w: &str) -> bool {
    STOPWORDS.contains(&w)
}

const DOMAIN_GENERIC: &[&str] = &[
    "ticket",
    "tickets",
    "task",
    "tasks",
    "work",
    "project",
    "projects",
    "add",
    "fix",
    "update",
    "change",
    "changes",
    "support",
    "check",
    "checks",
    "test",
    "tests",
    "ensure",
    "handle",
    "handling",
    "issue",
    "issues",
    "item",
    "items",
    "read",
    "write",
    "call",
    "tool",
    "agent",
    "agents",
    "checklist",
    "server",
    "client",
    "data",
    "state",
    "error",
    "errors",
    "field",
    "fields",
    "list",
    "return",
    "returns",
    "allow",
    "new",
    "use",
];

pub fn is_domain_generic(w: &str) -> bool {
    DOMAIN_GENERIC.contains(&w)
}

pub(super) fn non_generic_count(tokens: &BTreeSet<String>) -> usize {
    tokens.iter().filter(|t| !is_domain_generic(t)).count()
}

pub(super) fn has_compound_hit(hits: &[String]) -> bool {
    hits.iter()
        .any(|t| (t.contains('_') || t.contains('-')) && !is_domain_generic(t))
}
