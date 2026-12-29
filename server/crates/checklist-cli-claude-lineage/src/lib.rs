//! Host-verified Claude transcript compaction lineage and call-matching primitives (CL-839).

mod lineage;
mod parent;
mod scan;
mod wire;

pub use lineage::resolve_root;

use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, SystemTime};
use uuid::Uuid;

/// Maximum directory entries inspected when scanning a Claude project directory. Claude keeps a file
/// and often a folder for each conversation and removes none, so a busy project passed 1,024
/// entries after two weeks (CL-878). At that pace this limit lasts more than a year.
pub const MAX_DIR_ENTRIES: usize = 32_768;
const TOOL_PREFIX: &str = "mcp__checklist__";

/// Check the bounded Claude identifier syntax.
pub fn valid_tool_use_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// True when any JSONL line in `tail` is an unforked Claude assistant `tool_use` for
/// `tool_use_id` matching `expected_sid` and root/sidechain expectations.
pub fn tail_holds_call(tail: &[u8], tool_use_id: &str, expected_sid: &str, is_root: bool) -> bool {
    let needle = tool_use_id.as_bytes();
    if !contains_bytes(tail, needle) {
        return false;
    }
    tail.split(|byte| *byte == b'\n')
        .filter(|line| contains_bytes(line, needle))
        .filter_map(|line| serde_json::from_slice::<serde_json::Value>(line).ok())
        .any(|line| line_holds_call(&line, tool_use_id, expected_sid, is_root))
}

/// True when `changed` is within `window` of `now` (or newer than `now`).
pub fn is_recent(changed: SystemTime, now: SystemTime, window: Duration) -> bool {
    now.duration_since(changed)
        .map_or(true, |age| age <= window)
}

/// What a look at a directory covered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scan {
    /// Every entry.
    Complete,
    /// Not an entry that could not be read.
    Unreadable,
    /// Not the entries after the first `MAX_DIR_ENTRIES`.
    OverLimit,
}

/// Visit up to `MAX_DIR_ENTRIES` entries in `entries`.
pub fn scan_directory(
    mut entries: fs::ReadDir,
    mut visit: impl FnMut(fs::DirEntry) -> io::Result<()>,
) -> Scan {
    let mut covered = Scan::Complete;
    for _ in 0..MAX_DIR_ENTRIES {
        let Some(entry) = entries.next() else {
            return covered;
        };
        if entry.and_then(&mut visit).is_err() {
            covered = Scan::Unreadable;
        }
    }
    match entries.next() {
        None => covered,
        Some(_) => Scan::OverLimit,
    }
}

/// Open `path` via `open`, verify regular file, optional `(dev, ino)` identity, and recency.
pub fn open_recent_file(
    open: &impl Fn(&Path) -> Option<File>,
    path: &Path,
    now: SystemTime,
    window: Duration,
    expected: Option<(u64, u64)>,
) -> io::Result<Option<(File, SystemTime)>> {
    let Some(file) = open(path) else {
        return Ok(None);
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || expected.is_some_and(|id| (metadata.dev(), metadata.ino()) != id) {
        return Ok(None);
    }
    let changed = metadata.modified()?;
    Ok(is_recent(changed, now, window).then_some((file, changed)))
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    let Some((&first, rest)) = needle.split_first() else {
        return false;
    };
    let Some(last_start) = haystack.len().checked_sub(needle.len()) else {
        return false;
    };
    let mut cursor = 0;
    while cursor <= last_start {
        let Some(offset) = haystack[cursor..=last_start]
            .iter()
            .position(|&b| b == first)
        else {
            return false;
        };
        let pos = cursor + offset;
        if haystack[pos + 1..pos + needle.len()] == *rest {
            return true;
        }
        cursor = pos + 1;
    }
    false
}

fn line_holds_call(
    line: &serde_json::Value,
    tool_use_id: &str,
    expected_sid: &str,
    is_root: bool,
) -> bool {
    let Some(content) = line["message"]["content"].as_array() else {
        return false;
    };
    let unforked = line
        .get("forkedFrom")
        .is_none_or(serde_json::Value::is_null);
    let sid_ok = match line.get("sessionId") {
        None | Some(serde_json::Value::Null) => true,
        Some(serde_json::Value::String(sid)) => sid == expected_sid,
        _ => false,
    };
    let sidechain_ok = !is_root || line.get("isSidechain") != Some(&serde_json::Value::Bool(true));
    line["type"] == "assistant"
        && unforked
        && sid_ok
        && sidechain_ok
        && content.iter().any(|block| {
            block["type"] == "tool_use"
                && block["id"] == tool_use_id
                && block["name"]
                    .as_str()
                    .is_some_and(|name| name.starts_with(TOOL_PREFIX))
        })
}

/// Extract a non-nil conversation UUID from a regular `<uuid>.jsonl` directory entry.
pub fn file_id(metadata: &fs::Metadata, name: &OsString) -> Option<Uuid> {
    metadata
        .is_file()
        .then(|| transcript_stem(name).and_then(parse_uuid))?
}

/// Extract a non-nil conversation UUID from a `<uuid>/` subagent parent directory entry.
pub fn directory_id(metadata: &fs::Metadata, name: &OsString) -> Option<Uuid> {
    metadata
        .is_dir()
        .then(|| name.to_str().and_then(parse_uuid))?
}

/// Strip the `.jsonl` suffix from a UTF-8 transcript filename.
pub fn transcript_stem(name: &OsString) -> Option<&str> {
    name.to_str()?.strip_suffix(".jsonl")
}

/// Parse a canonical 36-byte non-nil UUID string.
pub fn parse_uuid(stem: &str) -> Option<Uuid> {
    (stem.len() == 36)
        .then(|| Uuid::parse_str(stem).ok())?
        .filter(|id| !id.is_nil())
}

#[cfg(test)]
mod search_tests {
    use super::contains_bytes;

    #[test]
    fn fast_byte_search_matches_edges_and_repeated_prefixes() {
        assert!(!contains_bytes(b"abc", b""));
        assert!(!contains_bytes(b"ab", b"abc"));
        assert!(contains_bytes(b"abc", b"a"));
        assert!(contains_bytes(b"abc", b"c"));
        assert!(contains_bytes(b"aaab", b"aab"));
        assert!(contains_bytes(b"{\"id\":\"toolu_01XYZ\"}", b"toolu_01XYZ"));
        assert!(!contains_bytes(b"{\"id\":\"toolu_01XY\"}", b"toolu_01XYZ"));
    }
}
