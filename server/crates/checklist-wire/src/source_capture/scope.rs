//! Scoped source-capture path rules, relevance metadata, and pre-framing budget checks (CL-994).

use super::{
    MAX_EXCLUDED_SAMPLE_PATHS, MAX_INCLUDE_PATHS, MAX_RELEVANCE_BYTES, MAX_SOURCE_FILES,
    SourceLimitDetails, limit_error,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, io};

/// Lexical rules shared by the broker, server registration, and capture helper.
pub fn valid_source_path(path: &str) -> bool {
    !(path.is_empty()
        || path.len() > 1024
        || path.contains(['\\', ':'])
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .any(|part| matches!(part, "" | "." | "..") || part.eq_ignore_ascii_case(".git")))
}

/// Honest disclosure of dirty/untracked edits outside a scoped capture.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExcludedEdits {
    pub tracked_changed_count: u64,
    pub untracked_count: u64,
    pub total_count: u64,
    pub sample_paths: Vec<String>,
    pub sample_truncated: bool,
}

/// Machine-signed relevance descriptor attached to scoped source captures.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRelevance {
    pub mode: String,
    pub include_paths: Vec<String>,
    pub captured_file_count: u64,
    pub excluded_unrelated_edits: ExcludedEdits,
}

impl SourceRelevance {
    pub fn validate(&self) -> bool {
        let excluded = &self.excluded_unrelated_edits;
        let counts_ok = excluded
            .tracked_changed_count
            .checked_add(excluded.untracked_count)
            == Some(excluded.total_count);
        let sample_len = excluded.sample_paths.len() as u64;
        self.mode == "scoped"
            && !self.include_paths.is_empty()
            && self.include_paths.len() <= MAX_INCLUDE_PATHS
            && strictly_sorted_valid_paths(&self.include_paths)
            && (1..=MAX_SOURCE_FILES as u64).contains(&self.captured_file_count)
            && counts_ok
            && excluded.sample_paths.len() <= MAX_EXCLUDED_SAMPLE_PATHS
            && sample_len <= excluded.total_count
            && excluded.sample_truncated == (sample_len < excluded.total_count)
            && strictly_sorted_valid_paths(&excluded.sample_paths)
            && serde_json::to_vec(self).is_ok_and(|bytes| bytes.len() <= MAX_RELEVANCE_BYTES)
    }
}

fn strictly_sorted_valid_paths(paths: &[String]) -> bool {
    let mut previous: Option<&str> = None;
    for path in paths {
        if !valid_source_path(path) || previous.is_some_and(|prev| path.as_str() <= prev) {
            return false;
        }
        previous = Some(path.as_str());
    }
    true
}

/// Verify selection counts, path syntax, and minimal `SourceRelevance` byte budget
/// before framing or running Git, returning deduplicated sorted `include_paths`.
pub fn check_source_selection_limits(
    include_paths: &[String],
    additional_paths: &[String],
) -> io::Result<Vec<String>> {
    check_selection_counts(include_paths, additional_paths)?;
    if include_paths
        .iter()
        .chain(additional_paths.iter())
        .any(|path| !valid_source_path(path))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "SOURCE_PATH_OUTSIDE_SCOPE",
        ));
    }
    if include_paths.is_empty() {
        return Ok(Vec::new());
    }
    let unique: Vec<String> = include_paths
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let minimal = SourceRelevance {
        mode: "scoped".into(),
        include_paths: unique.clone(),
        captured_file_count: 1,
        excluded_unrelated_edits: ExcludedEdits {
            tracked_changed_count: 0,
            untracked_count: 0,
            total_count: 0,
            sample_paths: Vec::new(),
            sample_truncated: false,
        },
    };
    let encoded_len = serde_json::to_vec(&minimal).map_err(io::Error::other)?.len();
    if encoded_len > MAX_RELEVANCE_BYTES {
        return Err(limit_error(SourceLimitDetails::scope_metadata_bytes(
            encoded_len as u64,
        )));
    }
    Ok(unique)
}

fn check_selection_counts(
    include_paths: &[String],
    additional_paths: &[String],
) -> io::Result<()> {
    if additional_paths.len() > MAX_SOURCE_FILES {
        return Err(limit_error(SourceLimitDetails::file_count(
            "additional_paths_count",
            additional_paths.len() as u64,
            MAX_SOURCE_FILES as u64,
        )));
    }
    if include_paths.len() > MAX_INCLUDE_PATHS {
        return Err(limit_error(SourceLimitDetails::file_count(
            "include_paths_count",
            include_paths.len() as u64,
            MAX_INCLUDE_PATHS as u64,
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source_capture::extract_limit_details;

    #[test]
    fn selection_limits_enforce_scope_metadata_budget_and_deduplicate() {
        let dup = vec!["src/claim/file.rs".to_owned(); 500];
        assert_eq!(
            check_source_selection_limits(&dup, &[]).unwrap(),
            vec!["src/claim/file.rs"]
        );

        let huge: Vec<String> = (0..650)
            .map(|i| format!("Assets/Scripts/{i:04}/{}", "x".repeat(90)))
            .collect();
        let err = check_source_selection_limits(&huge, &[]).unwrap_err();
        let details = extract_limit_details(&err).expect("structured details");
        assert_eq!(
            (details.dimension.as_str(), details.limit),
            ("scope_metadata_bytes", MAX_RELEVANCE_BYTES as u64)
        );
        assert!(details.measured > 65_536);
    }

    #[test]
    fn relevance_validation_enforces_order_counts_and_truncation() {
        let valid = SourceRelevance {
            mode: "scoped".into(),
            include_paths: vec!["a.rs".into(), "b".into()],
            captured_file_count: 3,
            excluded_unrelated_edits: ExcludedEdits {
                tracked_changed_count: 1,
                untracked_count: 2,
                total_count: 3,
                sample_paths: vec!["other/a.rs".into(), "other/b.rs".into()],
                sample_truncated: true,
            },
        };
        assert!(valid.validate());

        let mut bad_trunc = valid.clone();
        bad_trunc.excluded_unrelated_edits.sample_truncated = false;
        assert!(!bad_trunc.validate());

        let mut unsorted = valid.clone();
        unsorted.include_paths = vec!["b".into(), "a.rs".into()];
        assert!(!unsorted.validate());
    }
}
