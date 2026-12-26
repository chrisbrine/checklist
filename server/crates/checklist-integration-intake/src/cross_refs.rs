//! Cross-source URL and external-key scanning within a Checklist project (§4.5).

use std::collections::BTreeSet;

use checklist_integration_core::ExternalItem;
use sqlx::{FromRow, PgConnection};

use crate::error::IntakeError;

/// Already-retrieved external item in the same Checklist project eligible for cross-reference matching.
#[derive(Clone, Debug, Eq, PartialEq, FromRow)]
pub struct CrossRefCandidate {
    pub provider_id: String,
    pub host: String,
    pub external_scope: String,
    pub external_id: String,
    pub external_key: String,
    pub short_ref: String,
    pub url: String,
    pub task_id: String,
    pub task_key: String,
    pub task_title: String,
}

/// Cross-source match resolved to a Checklist ticket ID and `KEY "Title"` citation (§4.5).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MatchedCrossRef {
    pub task_id: String,
    pub task_key: String,
    pub task_title: String,
    pub citation: String,
}

/// Load already-retrieved live external items in `project_id` using `external_items_project_task_idx`.
pub async fn load_project_cross_ref_candidates(
    db: &mut PgConnection,
    project_id: &str,
) -> Result<Vec<CrossRefCandidate>, IntakeError> {
    let rows = sqlx::query_as::<_, CrossRefCandidate>(
        "SELECT ei.provider_id, ei.host, ei.external_scope, ei.external_id,
                ei.external_key, ei.short_ref, ei.url,
                ei.task_id::text AS task_id, t.key AS task_key, t.title AS task_title
         FROM checklist.external_items ei
         JOIN checklist.tickets t
           ON t.project_id = ei.project_id AND t.id = ei.task_id
         WHERE ei.project_id = $1
           AND ei.task_id IS NOT NULL
           AND ei.disposition IN ('imported', 'linked')
           AND NOT t.purged
           AND NOT t.trashed
         ORDER BY ei.task_id, ei.id
         LIMIT 500",
    )
    .bind(project_id)
    .fetch_all(db)
    .await?;
    Ok(rows)
}

/// Scan `item`'s body, comments and timeline references for canonical URLs or external keys
/// matching already-retrieved `candidates` in the same Checklist project (§4.5).
pub fn find_cross_source_matches(
    item: &ExternalItem,
    candidates: &[CrossRefCandidate],
) -> Vec<MatchedCrossRef> {
    if candidates.is_empty() {
        return Vec::new();
    }
    let corpus = build_lowercase_corpus(item);
    if corpus.is_empty() {
        return Vec::new();
    }
    let mut seen_tasks = BTreeSet::new();
    let mut matches = Vec::new();
    for candidate in candidates {
        if is_same_external_item(item, candidate) {
            continue;
        }
        if candidate_matches_corpus(&corpus, candidate)
            && seen_tasks.insert(candidate.task_id.clone())
        {
            matches.push(MatchedCrossRef {
                task_id: candidate.task_id.clone(),
                task_key: candidate.task_key.clone(),
                task_title: candidate.task_title.clone(),
                citation: format!("{} \"{}\"", candidate.task_key, candidate.task_title),
            });
        }
    }
    matches.sort_by(|a, b| {
        a.task_key
            .cmp(&b.task_key)
            .then_with(|| a.task_id.cmp(&b.task_id))
    });
    matches
}

fn build_lowercase_corpus(item: &ExternalItem) -> String {
    let mut parts = Vec::new();
    if !item.body_markdown.is_empty() {
        parts.push(item.body_markdown.as_str());
    }
    for comment in &item.comments {
        if !comment.body_markdown.is_empty() {
            parts.push(comment.body_markdown.as_str());
        }
    }
    for tref in &item.timeline_refs {
        if let Some(url) = tref.url.as_deref() {
            parts.push(url);
        }
        if let Some(key) = tref.external_key.as_deref() {
            parts.push(key);
        }
    }
    parts.join("\n").to_ascii_lowercase()
}

fn is_same_external_item(item: &ExternalItem, candidate: &CrossRefCandidate) -> bool {
    item.provider_id == candidate.provider_id
        && item.host.eq_ignore_ascii_case(&candidate.host)
        && item
            .external_scope
            .eq_ignore_ascii_case(&candidate.external_scope)
        && item.external_id == candidate.external_id
}

fn candidate_matches_corpus(corpus_lower: &str, candidate: &CrossRefCandidate) -> bool {
    let url = candidate
        .url
        .trim()
        .trim_end_matches('/')
        .to_ascii_lowercase();
    if !url.is_empty() && contains_bounded(corpus_lower, &url) {
        return true;
    }
    let key = candidate.external_key.trim().to_ascii_lowercase();
    !key.is_empty() && contains_bounded(corpus_lower, &key)
}

fn contains_bounded(haystack: &str, needle: &str) -> bool {
    let raw = haystack.as_bytes();
    haystack.match_indices(needle).any(|(idx, hit)| {
        let left_clear = idx == 0 || !is_word_byte(raw[idx - 1]);
        let right = idx + hit.len();
        let right_clear = right == raw.len() || !is_word_byte(raw[right]);
        left_clear && right_clear
    })
}

const fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}
