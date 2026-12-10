//! Find the conversation ID that the provider process itself uses.
//!
//! Claude: the one recent transcript that holds the call's `tool_use` ID.
//! Codex: the one rollout file that the provider process holds open.

use crate::Refusal;
use checklist_cli_codex_rollout::rollout_thread;
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    thread,
    time::{Duration, Instant, SystemTime},
};
use uuid::Uuid;

#[cfg(target_os = "linux")]
pub(crate) mod codex_workspace;
#[cfg(target_os = "linux")]
pub(crate) mod gemini;

#[cfg(target_os = "linux")]
pub(crate) fn process_home(process: &crate::procfs::Process) -> Result<String, Refusal> {
    process
        .environment("HOME")?
        .filter(|home| home.starts_with('/'))
        .ok_or(Refusal::NoSessionId)
}

const RECENT: Duration = Duration::from_secs(600);
/// Tighter recency window for pinned single-conversation fallback.
const PINNED_RECENT: Duration = Duration::from_secs(60);
const TAIL: u64 = 4 * 1024 * 1024;
const POLL: Duration = Duration::from_millis(50);
/// The newest transcripts that one poll reads.
const MAX_FILES: usize = 64;
const TOOL_PREFIX: &str = "mcp__checklist__";

/// The project folder name that Claude Code derives from a working directory.
pub fn claude_slug(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Poll `dir` for at most `budget` until one transcript holds `tool_use_id`.
/// If `pinned` was already proven on this live single-conversation channel, reuse it
/// after the settle window ONLY when `<pinned>.jsonl` is still active within
/// `PINNED_RECENT`, no sibling transcript is newer, and no subagent transcript holds
/// `tool_use_id` or is newer.
pub fn claude_session_settled(
    dir: &Path,
    tool_use_id: &str,
    budget: Duration,
    pinned: Option<Uuid>,
) -> Result<Uuid, Refusal> {
    if !valid_tool_use_id(tool_use_id) {
        return Err(Refusal::NoSessionId);
    }
    let deadline = Instant::now() + budget;
    loop {
        match claude_session(dir, tool_use_id, SystemTime::now()) {
            Err(Refusal::NoSessionId) if Instant::now() < deadline => thread::sleep(POLL),
            Err(Refusal::NoSessionId) => {
                return pinned_fallback(dir, tool_use_id, pinned, SystemTime::now());
            }
            result => return result,
        }
    }
}

fn pinned_fallback(
    dir: &Path,
    tool_use_id: &str,
    pinned: Option<Uuid>,
    now: SystemTime,
) -> Result<Uuid, Refusal> {
    let Some(id) = pinned else {
        return Err(Refusal::NoSessionId);
    };
    let path = dir.join(format!("{id}.jsonl"));
    let Some((file, pinned_mtime)) = recent_file_with_mtime(&path, now, PINNED_RECENT)? else {
        return Err(Refusal::NoSessionId);
    };
    drop(file);
    if has_newer_sibling(dir, id, pinned_mtime)?
        || subagent_matches_or_newer(dir, id, tool_use_id, pinned_mtime, now)?
    {
        return Err(Refusal::NoSessionId);
    }
    Ok(id)
}

fn has_newer_sibling(dir: &Path, pinned: Uuid, pinned_mtime: SystemTime) -> Result<bool, Refusal> {
    for (session, name) in newest_transcripts(dir)? {
        if session == pinned {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(dir.join(&name)) else {
            continue;
        };
        if meta.is_file() && meta.modified().is_ok_and(|mtime| mtime >= pinned_mtime) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn subagent_matches_or_newer(
    dir: &Path,
    pinned: Uuid,
    tool_use_id: &str,
    pinned_mtime: SystemTime,
    now: SystemTime,
) -> Result<bool, Refusal> {
    let sub_dir = dir.join(pinned.to_string()).join("subagents");
    let Ok(meta) = fs::symlink_metadata(&sub_dir) else {
        return Ok(false);
    };
    if !meta.is_dir() {
        return Ok(false);
    }
    let Ok(entries) = fs::read_dir(&sub_dir) else {
        return Ok(false);
    };
    for entry in entries.flatten().take(MAX_FILES) {
        let name = entry.file_name();
        if !name.to_str().is_some_and(|text| text.ends_with(".jsonl")) {
            continue;
        }
        let Some((mut file, mtime)) = recent_file_with_mtime(&entry.path(), now, RECENT)? else {
            continue;
        };
        if mtime >= pinned_mtime || tail_holds_call(&mut file, tool_use_id)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The session ID of the one transcript in `dir` whose recent tail holds `tool_use_id`.
pub fn claude_session(dir: &Path, tool_use_id: &str, now: SystemTime) -> Result<Uuid, Refusal> {
    if !valid_tool_use_id(tool_use_id) {
        return Err(Refusal::NoSessionId);
    }
    let mut found = None;
    for (session, name) in newest_transcripts(dir)? {
        let Some(mut file) = recent_file(&dir.join(&name), now)? else {
            continue;
        };
        if !tail_holds_call(&mut file, tool_use_id)? {
            continue;
        }
        if found.replace(session).is_some() {
            return Err(Refusal::AmbiguousSession);
        }
    }
    found.ok_or(Refusal::NoSessionId)
}

/// Transcript names in `dir`, newest change first, at most `MAX_FILES`.
fn newest_transcripts(dir: &Path) -> Result<Vec<(Uuid, OsString)>, Refusal> {
    let mut transcripts = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(session) = name.to_str().and_then(transcript_session) else {
            continue;
        };
        // The entry's own metadata: no open, so a FIFO or a symlink cannot block here.
        let changed = entry.metadata().and_then(|meta| meta.modified());
        transcripts.push((changed.unwrap_or(SystemTime::UNIX_EPOCH), session, name));
    }
    transcripts.sort_unstable_by_key(|entry| std::cmp::Reverse(entry.0));
    Ok(transcripts
        .into_iter()
        .take(MAX_FILES)
        .map(|(_, session, name)| (session, name))
        .collect())
}

/// The thread ID of the one open rollout under `codex_home`, or the one that `thread` names.
pub fn codex_rollout(
    targets: &[String],
    codex_home: &str,
    thread: Option<Uuid>,
) -> Result<Uuid, Refusal> {
    let sessions = format!("{}/sessions/", codex_home.trim_end_matches('/'));
    let mut open: Vec<Uuid> = targets
        .iter()
        .filter_map(|target| target.strip_prefix(&sessions))
        .filter_map(rollout_thread)
        .collect();
    open.sort_unstable();
    open.dedup();
    match (thread, open.as_slice()) {
        (Some(thread), open) if open.contains(&thread) => Ok(thread),
        (None, [only]) => Ok(*only),
        (None, [_, _, ..]) => Err(Refusal::AmbiguousSession),
        _ => Err(Refusal::NoSessionId),
    }
}

fn transcript_session(name: &str) -> Option<Uuid> {
    let stem = name.strip_suffix(".jsonl")?;
    (stem.len() == 36)
        .then(|| Uuid::parse_str(stem).ok())?
        .filter(|id| !id.is_nil())
}

fn valid_tool_use_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// Open without following a final symlink and without waiting for a FIFO writer; keep
/// only regular files changed in the window.
fn recent_file(path: &Path, now: SystemTime) -> Result<Option<File>, Refusal> {
    Ok(recent_file_with_mtime(path, now, RECENT)?.map(|(file, _)| file))
}

fn recent_file_with_mtime(
    path: &Path,
    now: SystemTime,
    window: Duration,
) -> Result<Option<(File, SystemTime)>, Refusal> {
    // A removed file or a symlink (ELOOP) is not a transcript of this provider.
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    let Ok(file) = opened else {
        return Ok(None);
    };
    let metadata = file.metadata()?;
    let changed = metadata.modified()?;
    let recent = now
        .duration_since(changed)
        .map_or(true, |age| age <= window);
    Ok((metadata.is_file() && recent).then_some((file, changed)))
}

fn tail_holds_call(file: &mut File, tool_use_id: &str) -> Result<bool, Refusal> {
    let len = file.metadata()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL)))?;
    let mut tail = Vec::new();
    file.take(TAIL).read_to_end(&mut tail)?;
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
    !needle.is_empty() && haystack.windows(needle.len()).any(|window| window == needle)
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

#[cfg(test)]
mod tests;
