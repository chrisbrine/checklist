//! Honest disclosure of dirty/untracked edits outside a scoped source capture (CL-994).

use super::super::{Paths, is_broker_attachment};
use crate::source_capture::{git::Git, paths::refused};
use checklist_domain::source_capture::{
    ExcludedEdits, MAX_EXCLUDED_SAMPLE_PATHS, MAX_RELEVANCE_BYTES, SourceLimitDetails,
    SourceRelevance, limit_error, valid_source_path,
};
use std::{collections::BTreeSet, fs::File, io};

struct ExcludedCounter {
    tracked_changed_count: u64,
    untracked_count: u64,
    sample: BTreeSet<String>,
}

impl ExcludedCounter {
    fn new() -> Self {
        Self {
            tracked_changed_count: 0,
            untracked_count: 0,
            sample: BTreeSet::new(),
        }
    }

    fn record_sample(&mut self, path: Option<&str>) {
        let Some(p) = path.filter(|p| valid_source_path(p)) else {
            return;
        };
        self.sample.insert(p.to_owned());
        if self.sample.len() > MAX_EXCLUDED_SAMPLE_PATHS {
            self.sample.pop_last();
        }
    }

    fn finish(self) -> ExcludedEdits {
        let total_count = self.tracked_changed_count + self.untracked_count;
        let sample_paths: Vec<String> = self.sample.into_iter().collect();
        let sample_truncated = (sample_paths.len() as u64) < total_count;
        ExcludedEdits {
            tracked_changed_count: self.tracked_changed_count,
            untracked_count: self.untracked_count,
            total_count,
            sample_paths,
            sample_truncated,
        }
    }
}

pub(super) fn collect_excluded_edits(
    root: &File,
    git: &Git,
    captured: &Paths,
) -> io::Result<ExcludedEdits> {
    let raw = git.run(
        root,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
            "--ignore-submodules=none",
        ],
    )?;
    if !raw.is_empty() && raw.last() != Some(&0) {
        return Err(refused("SOURCE_GIT_FAILED"));
    }
    let mut counter = ExcludedCounter::new();
    let mut iter = raw.split(|byte| *byte == 0);
    while let Some(entry) = iter.next() {
        if entry.is_empty() {
            continue;
        }
        process_status_entry(root, captured, entry, &mut iter, &mut counter)?;
    }
    Ok(counter.finish())
}

fn process_status_entry<'a>(
    root: &File,
    captured: &Paths,
    entry: &[u8],
    iter: &mut impl Iterator<Item = &'a [u8]>,
    counter: &mut ExcludedCounter,
) -> io::Result<()> {
    if entry.len() < 4 || entry[2] != b' ' {
        return Err(refused("SOURCE_GIT_FAILED"));
    }
    let status = &entry[..2];
    if matches!(status[0], b'R' | b'C') || matches!(status[1], b'R' | b'C') {
        let _ = iter.next();
    }
    let path = std::str::from_utf8(&entry[3..]).ok();
    if status == b"!!" || path.is_some_and(|p| captured.contains_key(p)) {
        return Ok(());
    }
    if status == b"??" {
        if is_skipped_broker_file(root, path)? {
            return Ok(());
        }
        counter.untracked_count += 1;
    } else {
        counter.tracked_changed_count += 1;
    }
    counter.record_sample(path);
    Ok(())
}

fn is_skipped_broker_file(root: &File, path: Option<&str>) -> io::Result<bool> {
    match path.filter(|p| valid_source_path(p)) {
        Some(p) => is_broker_attachment(root, p),
        None => Ok(false),
    }
}

pub(super) fn build_relevance(
    include_paths: &[String],
    captured_file_count: u64,
    excluded_unrelated_edits: ExcludedEdits,
) -> io::Result<SourceRelevance> {
    let relevance = SourceRelevance {
        mode: "scoped".into(),
        include_paths: include_paths.to_vec(),
        captured_file_count,
        excluded_unrelated_edits,
    };
    let encoded_len = serde_json::to_vec(&relevance)
        .map_err(io::Error::other)?
        .len();
    if encoded_len > MAX_RELEVANCE_BYTES {
        return Err(limit_error(SourceLimitDetails::scope_metadata_bytes(
            encoded_len as u64,
        )));
    }
    if !relevance.validate() {
        return Err(refused("SOURCE_CAPTURE_FAILED"));
    }
    Ok(relevance)
}
