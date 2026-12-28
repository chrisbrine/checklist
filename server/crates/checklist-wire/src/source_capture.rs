//! Shared wire types, limits, and structured refusal details for Git source capture (CL-994).

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{error::Error as StdError, fmt, io};

/// Owner and service bounds for native Git source capture.
pub const MAX_SOURCE_FILES: usize = 50_000;
pub const MAX_SOURCE_BYTES: u64 = 1024 * 1024 * 1024;
pub const MAX_GIT_INDEX_BYTES: u64 = 24 * 1024 * 1024;
pub const MAX_GIT_STDOUT_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_GIT_STDERR_BYTES: usize = 64 * 1024;
pub const MAX_INSTRUCTION_REFS_BYTES: usize = 32 * 1024;
pub const MAX_INCLUDE_PATHS: usize = 1_000;
pub const MAX_RELEVANCE_BYTES: usize = 24 * 1024;
pub const MAX_EXCLUDED_SAMPLE_PATHS: usize = 50;

const ALLOWED_GIT_COMMANDS: &[&str] = &[
    "--version",
    "config",
    "diff-index",
    "for-each-ref",
    "ls-files",
    "ls-tree",
    "rev-parse",
    "status",
    "symbolic-ref",
];

fn is_false(value: &bool) -> bool {
    !*value
}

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

/// Structured refusal details for every `SOURCE_LIMIT_EXCEEDED` dimension.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SourceLimitDetails {
    pub dimension: String,
    pub unit: String,
    pub measured: u64,
    pub limit: u64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub measured_at_least: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_command: Option<String>,
    pub next_action: String,
}

impl SourceLimitDetails {
    pub fn archive_bytes(measured: u64, limit: u64) -> Self {
        Self::new("archive_bytes", "bytes", measured, limit, false, None)
    }

    pub fn file_count(dimension: &'static str, measured: u64, limit: u64) -> Self {
        Self::new(dimension, "files", measured, limit, false, None)
    }

    pub fn git_index_bytes(measured: u64) -> Self {
        Self::new(
            "git_index_bytes",
            "bytes",
            measured,
            MAX_GIT_INDEX_BYTES,
            false,
            None,
        )
    }

    pub fn git_output(dimension: &'static str, measured: u64, limit: u64, command: &str) -> Self {
        let cmd = ALLOWED_GIT_COMMANDS
            .iter()
            .copied()
            .find(|known| *known == command)
            .map(str::to_owned);
        Self::new(dimension, "bytes", measured, limit, true, cmd)
    }

    pub fn instruction_refs_bytes(measured: u64) -> Self {
        Self::new(
            "instruction_refs_bytes",
            "bytes",
            measured,
            MAX_INSTRUCTION_REFS_BYTES as u64,
            false,
            None,
        )
    }

    pub fn scope_metadata_bytes(measured: u64) -> Self {
        Self::new(
            "scope_metadata_bytes",
            "bytes",
            measured,
            MAX_RELEVANCE_BYTES as u64,
            false,
            None,
        )
    }

    fn new(
        dimension: &'static str,
        unit: &'static str,
        measured: u64,
        limit: u64,
        measured_at_least: bool,
        git_command: Option<String>,
    ) -> Self {
        Self {
            dimension: dimension.into(),
            unit: unit.into(),
            measured,
            limit,
            measured_at_least,
            git_command,
            next_action: dimension_next_action(dimension).into(),
        }
    }

    /// Validate an untrusted limit report and recompute static guidance on the trusted side.
    pub fn canonicalize(&self) -> Option<Self> {
        let (expected_unit, expected_at_least, allow_zero) = dimension_spec(&self.dimension)?;
        let valid_measure = self.limit > 0
            && (self.measured > self.limit || (allow_zero && self.measured == 0));
        if self.unit != expected_unit
            || self.measured_at_least != expected_at_least
            || !valid_measure
        {
            return None;
        }
        let git_command = canonical_git_command(self.git_command.as_deref(), expected_at_least)?;
        Some(Self {
            dimension: self.dimension.clone(),
            unit: expected_unit.into(),
            measured: self.measured,
            limit: self.limit,
            measured_at_least: expected_at_least,
            git_command,
            next_action: dimension_next_action(&self.dimension).into(),
        })
    }

    pub fn message(&self) -> String {
        let qualifier = if self.measured_at_least {
            "at least "
        } else {
            ""
        };
        let command = self
            .git_command
            .as_deref()
            .map(|cmd| format!(" during git {cmd}"))
            .unwrap_or_default();
        format!(
            "Source capture exceeded {} limit{command} ({qualifier}{} {}, limit {} {}). {}",
            self.dimension, self.measured, self.unit, self.limit, self.unit, self.next_action
        )
    }

    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({}))
    }
}

fn canonical_git_command(cmd: Option<&str>, required: bool) -> Option<Option<String>> {
    match (cmd, required) {
        (Some(cmd), true) => ALLOWED_GIT_COMMANDS
            .iter()
            .copied()
            .find(|known| *known == cmd)
            .map(|known| Some(known.to_owned())),
        (None, false) => Some(None),
        _ => None,
    }
}

fn dimension_spec(dimension: &str) -> Option<(&'static str, bool, bool)> {
    match dimension {
        "archive_bytes" => Some(("bytes", false, true)),
        "git_index_bytes" | "instruction_refs_bytes" | "scope_metadata_bytes" => {
            Some(("bytes", false, false))
        }
        "git_stdout_bytes" | "git_stderr_bytes" => Some(("bytes", true, false)),
        "file_count"
        | "tracked_files_count"
        | "untracked_files_count"
        | "additional_paths_count"
        | "include_paths_count" => Some(("files", false, false)),
        _ => None,
    }
}

fn dimension_next_action(dimension: &str) -> &'static str {
    match dimension {
        "archive_bytes" => {
            "Pass include_paths with your claim's workspace-relative files or directories for a bounded scoped capture, or reduce captured bytes to at most 1,073,741,824 bytes."
        }
        "file_count" | "tracked_files_count" => {
            "Pass include_paths with your claim's workspace-relative files or directories for a bounded scoped capture, or reduce captured files to at most 50,000."
        }
        "untracked_files_count" => {
            "Pass include_paths with your claim's workspace-relative files or directories for a bounded scoped capture, or ignore/remove unrelated untracked files."
        }
        "additional_paths_count" => "Pass at most 50,000 paths in additional_paths.",
        "include_paths_count" => {
            "Group paths under shared directory prefixes so include_paths has at most 1,000 entries."
        }
        "git_index_bytes" => {
            "Reduce .git/index below 25,165,824 bytes (for example by disabling large index extensions) or split the repository."
        }
        "git_stdout_bytes" => {
            "Pass include_paths with your claim's workspace-relative files or directories for a bounded scoped capture so Git output stays within 25,165,824 bytes."
        }
        "git_stderr_bytes" => {
            "Resolve repository Git warnings on stderr or pass include_paths to limit scanned paths."
        }
        "instruction_refs_bytes" => {
            "Reduce the count or symlink depth of AGENTS.md, CLAUDE.md, and docs/agents/*.md files so instruction_refs stays within 32,768 bytes."
        }
        "scope_metadata_bytes" => {
            "Group paths under shared directory prefixes in include_paths so scoped relevance metadata stays within 24,576 bytes."
        }
        _ => "Narrow the capture with include_paths or reduce captured size and retry.",
    }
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

/// Typed `io::Error` payload carrying structured refusal details while keeping
/// `Display` equal to the exact error code for existing callers.
#[derive(Clone, Debug)]
struct CaptureRefusal {
    code: &'static str,
    limit: SourceLimitDetails,
}

impl fmt::Display for CaptureRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code)
    }
}

impl StdError for CaptureRefusal {}

/// Construct an `io::Error` whose string representation is `SOURCE_LIMIT_EXCEEDED`
/// and whose inner payload preserves structured limit details.
pub fn limit_error(details: SourceLimitDetails) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        CaptureRefusal {
            code: "SOURCE_LIMIT_EXCEEDED",
            limit: details,
        },
    )
}

/// Extract structured `SOURCE_LIMIT_EXCEEDED` details from an `io::Error`, if present.
pub fn extract_limit_details(error: &io::Error) -> Option<&SourceLimitDetails> {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<CaptureRefusal>())
        .map(|refusal| &refusal.limit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limit_error_preserves_display_code_and_extracts_structured_details() {
        let details = SourceLimitDetails::archive_bytes(MAX_SOURCE_BYTES + 1, MAX_SOURCE_BYTES);
        let err = limit_error(details.clone());
        assert_eq!(err.to_string(), "SOURCE_LIMIT_EXCEEDED");
        assert_eq!(extract_limit_details(&err), Some(&details));
        assert!(details.message().contains("archive_bytes"));
        assert!(details.message().contains("include_paths"));
    }

    #[test]
    fn canonicalize_rejects_untrusted_dimensions_and_rebuilds_guidance() {
        let mut spoofed = SourceLimitDetails::git_index_bytes(MAX_GIT_INDEX_BYTES + 4);
        spoofed.next_action = "spoofed guidance".into();
        let clean = spoofed.canonicalize().expect("valid dimension");
        assert_ne!(clean.next_action, "spoofed guidance");
        assert!(clean.next_action.contains(".git/index"));

        let mut bad_dim = spoofed.clone();
        bad_dim.dimension = "unknown_dim".into();
        assert!(bad_dim.canonicalize().is_none());

        let mut bad_cmd =
            SourceLimitDetails::git_output("git_stdout_bytes", MAX_GIT_STDOUT_BYTES as u64 + 1, MAX_GIT_STDOUT_BYTES as u64, "ls-tree");
        bad_cmd.git_command = Some("rm -rf /".into());
        assert!(bad_cmd.canonicalize().is_none());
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
