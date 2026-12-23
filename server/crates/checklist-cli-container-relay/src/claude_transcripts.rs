//! Prove a native Claude target from recent transcripts containing its MCP tool-use ID.

mod inventory;
use self::inventory::{newest_transcripts, recent_file_with_mtime};
use crate::{ConversationTarget, Refusal, file_tail::read_tail_after};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::File,
    io,
    path::Path,
    time::{Duration, SystemTime},
};
use uuid::Uuid;

/// Filesystem access supplied by the admitted host to enforce no-follow opens.
pub trait TranscriptAccess {
    /// A directory path kept valid for the lifetime of this handle.
    type Directory: AsRef<Path>;

    /// Open the conversation's subagent directory without following symlinks.
    /// A missing directory returns `Ok(None)`. An unreadable directory returns an error.
    fn subagents(&self, project: &Path, name: &OsStr) -> io::Result<Option<Self::Directory>>;

    /// Open a transcript without following symlinks or blocking on special files.
    fn open(&self, path: &Path) -> Option<File>;
}

const RECENT: Duration = Duration::from_secs(600);
/// Tighter recency window for pinned single-conversation fallback.
const PINNED_RECENT: Duration = Duration::from_secs(60);
const TOOL_PREFIX: &str = "mcp__checklist__";

/// How far the earlier looks for one call read each transcript, by device and inode (CL-820).
#[derive(Default)]
pub struct Seen(BTreeMap<(u64, u64), u64>);

/// Use a previously proved root only when every plausible alternative is fenced.
pub fn pinned_fallback(
    access: &impl TranscriptAccess,
    dir: &Path,
    tool_use_id: &str,
    pinned: Option<Uuid>,
    now: SystemTime,
) -> Result<ConversationTarget, Refusal> {
    let Some(id) = pinned else {
        return Err(Refusal::NoSessionId);
    };
    let path = dir.join(format!("{id}.jsonl"));
    let Some((_, pinned_mtime)) = recent_file_with_mtime(access, &path, now, PINNED_RECENT, None)?
    else {
        return Err(Refusal::NoSessionId);
    };
    let files = newest_transcripts(access, dir, now)?;
    if files.truncated || files.child_activity {
        return Err(Refusal::NoSessionId);
    }
    if other_transcript_blocks_fallback(
        access,
        dir,
        files.entries,
        id,
        tool_use_id,
        (pinned_mtime, now),
    )? {
        return Err(Refusal::NoSessionId);
    }
    Ok(ConversationTarget::root(id))
}

fn other_transcript_blocks_fallback(
    access: &impl TranscriptAccess,
    dir: &Path,
    entries: Vec<inventory::Transcript>,
    pinned: Uuid,
    tool_use_id: &str,
    (pinned_mtime, now): (SystemTime, SystemTime),
) -> Result<bool, Refusal> {
    for transcript in entries {
        if transcript.target.conversation == pinned && transcript.target.subagent.is_none() {
            continue;
        }
        let Some((mut file, mtime)) = transcript.open(access, dir, now)? else {
            return Ok(true);
        };
        let whole_tail = &mut 0;
        if mtime >= pinned_mtime || holds_call(&mut file, tool_use_id, whole_tail)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The one conversation or subagent whose recent transcript holds `tool_use_id`. A repeated look
/// for the same call reads only what `seen` does not cover.
pub fn session(
    access: &impl TranscriptAccess,
    dir: &Path,
    tool_use_id: &str,
    now: SystemTime,
    seen: &mut Seen,
) -> Result<ConversationTarget, Refusal> {
    if !valid_tool_use_id(tool_use_id) {
        return Err(Refusal::NoSessionId);
    }
    let files = newest_transcripts(access, dir, now)?;
    let mut incomplete = files.truncated;
    let mut found = None;
    for transcript in files.entries {
        match transcript_matches(access, dir, &transcript, (tool_use_id, seen), now)? {
            TranscriptCheck::NoMatch => {}
            TranscriptCheck::Unread => incomplete = true,
            TranscriptCheck::Match => found = record_match(found, transcript.target, incomplete)?,
        }
    }
    if incomplete && found.is_some() {
        return Err(Refusal::AmbiguousSession);
    }
    found.ok_or(Refusal::NoSessionId)
}

fn record_match(
    found: Option<ConversationTarget>,
    target: ConversationTarget,
    incomplete: bool,
) -> Result<Option<ConversationTarget>, Refusal> {
    if incomplete || found.as_ref().is_some_and(|prior| prior != &target) {
        return Err(Refusal::AmbiguousSession);
    }
    Ok(Some(target))
}

enum TranscriptCheck {
    Match,
    NoMatch,
    Unread,
}

fn transcript_matches(
    access: &impl TranscriptAccess,
    dir: &Path,
    transcript: &inventory::Transcript,
    (tool_use_id, seen): (&str, &mut Seen),
    now: SystemTime,
) -> Result<TranscriptCheck, Refusal> {
    let Some((mut file, _)) = transcript.open(access, dir, now)? else {
        return Ok(TranscriptCheck::Unread);
    };
    let checked = seen.0.entry(transcript.identity).or_default();
    if holds_call(&mut file, tool_use_id, checked)? {
        Ok(TranscriptCheck::Match)
    } else {
        Ok(TranscriptCheck::NoMatch)
    }
}

/// Check the bounded Claude identifier syntax.
pub fn valid_tool_use_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// Read `file` from `checked` on, and move `checked` to the end of its last complete line.
fn holds_call(file: &mut File, tool_use_id: &str, checked: &mut u64) -> Result<bool, Refusal> {
    let (tail, complete) = read_tail_after(file, *checked)?;
    *checked = complete;
    let needle = tool_use_id.as_bytes();
    if !contains_bytes(&tail, needle) {
        return Ok(false);
    }
    Ok(tail
        .split(|byte| *byte == b'\n')
        .filter(|line| contains_bytes(line, needle))
        .filter_map(|line| serde_json::from_slice::<serde_json::Value>(line).ok())
        .any(|line| line_holds_call(&line, tool_use_id)))
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

fn line_holds_call(line: &serde_json::Value, tool_use_id: &str) -> bool {
    let Some(content) = line["message"]["content"].as_array() else {
        return false;
    };
    line["type"] == "assistant"
        && content.iter().any(|block| {
            block["type"] == "tool_use"
                && block["id"] == tool_use_id
                && block["name"]
                    .as_str()
                    .is_some_and(|name| name.starts_with(TOOL_PREFIX))
        })
}
