//! Prove a native Claude target from recent transcripts containing its MCP tool-use ID.

mod inventory;
use self::inventory::{newest_transcripts, recent_file_with_mtime};
use crate::{ConversationTarget, Refusal, file_tail::read_tail_after};
pub use checklist_cli_claude_lineage::valid_tool_use_id;
use checklist_cli_claude_lineage::{resolve_root, tail_holds_call};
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
    let files = newest_transcripts(access, dir, now)?;
    if files.truncated || files.child_activity {
        return Err(Refusal::NoSessionId);
    }
    let Some((active_file_id, pinned_mtime)) =
        find_pinned_active(access, dir, &files.entries, id, now)?
    else {
        return Err(Refusal::NoSessionId);
    };
    if other_transcript_blocks_fallback(
        access,
        dir,
        files.entries,
        (id, active_file_id),
        tool_use_id,
        (pinned_mtime, now),
    )? {
        return Err(Refusal::NoSessionId);
    }
    Ok(ConversationTarget::root(id))
}

fn find_pinned_active(
    access: &impl TranscriptAccess,
    dir: &Path,
    entries: &[inventory::Transcript],
    pinned: Uuid,
    now: SystemTime,
) -> Result<Option<(Uuid, SystemTime)>, Refusal> {
    let open = |path: &Path| access.open(path);
    let mut best = recent_file_with_mtime(
        access,
        &dir.join(format!("{pinned}.jsonl")),
        now,
        PINNED_RECENT,
        None,
    )?
    .map(|(_, mtime)| (pinned, mtime));
    for transcript in entries {
        if transcript.target.subagent.is_some() || transcript.target.conversation == pinned {
            continue;
        }
        let path = dir.join(format!("{}.jsonl", transcript.target.conversation));
        let Some((_, mtime)) =
            recent_file_with_mtime(access, &path, now, PINNED_RECENT, Some(transcript.identity))?
        else {
            continue;
        };
        if resolve_root(&open, dir, transcript.target.conversation) == pinned
            && best.is_none_or(|(_, prior)| mtime > prior)
        {
            best = Some((transcript.target.conversation, mtime));
        }
    }
    Ok(best)
}

fn other_transcript_blocks_fallback(
    access: &impl TranscriptAccess,
    dir: &Path,
    entries: Vec<inventory::Transcript>,
    (pinned, active_file_id): (Uuid, Uuid),
    tool_use_id: &str,
    (pinned_mtime, now): (SystemTime, SystemTime),
) -> Result<bool, Refusal> {
    let open = |path: &Path| access.open(path);
    for transcript in entries {
        let conv = transcript.target.conversation;
        let same_root = transcript.target.subagent.is_none()
            && (conv == active_file_id
                || conv == pinned
                || resolve_root(&open, dir, conv) == pinned);
        if same_root {
            continue;
        }
        let Some((mut file, mtime)) = transcript.open(access, dir, now)? else {
            return Ok(true);
        };
        if mtime >= pinned_mtime || holds_call(&mut file, &transcript.target, tool_use_id, &mut 0)?
        {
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
    if files.over_limit {
        return Err(Refusal::TranscriptLimit);
    }
    let (mut incomplete, mut found) = (files.truncated, None);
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
    let open = |path: &Path| access.open(path);
    found
        .map(|target| ConversationTarget {
            conversation: resolve_root(&open, dir, target.conversation),
            subagent: target.subagent,
        })
        .ok_or(Refusal::NoSessionId)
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
    if holds_call(&mut file, &transcript.target, tool_use_id, checked)? {
        Ok(TranscriptCheck::Match)
    } else {
        Ok(TranscriptCheck::NoMatch)
    }
}

/// Read `file` from `checked` on, and move `checked` to the end of its last complete line.
fn holds_call(
    file: &mut File,
    target: &ConversationTarget,
    tool_use_id: &str,
    checked: &mut u64,
) -> Result<bool, Refusal> {
    let (tail, complete) = read_tail_after(file, *checked)?;
    *checked = complete;
    let (expected_sid, is_root) = (target.conversation.to_string(), target.subagent.is_none());
    Ok(tail_holds_call(&tail, tool_use_id, &expected_sid, is_root))
}
