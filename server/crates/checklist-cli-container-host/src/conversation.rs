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
pub(crate) mod gemini;

#[cfg(target_os = "linux")]
pub(crate) fn process_home(process: &crate::procfs::Process) -> Result<String, Refusal> {
    process
        .environment("HOME")?
        .filter(|home| home.starts_with('/'))
        .ok_or(Refusal::NoSessionId)
}

const RECENT: Duration = Duration::from_secs(600);
const TAIL: u64 = 4 * 1024 * 1024;
const POLL: Duration = Duration::from_millis(100);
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
pub fn claude_session_settled(
    dir: &Path,
    tool_use_id: &str,
    budget: Duration,
) -> Result<Uuid, Refusal> {
    let deadline = Instant::now() + budget;
    loop {
        match claude_session(dir, tool_use_id, SystemTime::now()) {
            Err(Refusal::NoSessionId) if Instant::now() < deadline => thread::sleep(POLL),
            result => return result,
        }
    }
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
        .map_or(true, |age| age <= RECENT);
    Ok((metadata.is_file() && recent).then_some(file))
}

fn tail_holds_call(file: &mut File, tool_use_id: &str) -> Result<bool, Refusal> {
    let len = file.metadata()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL)))?;
    let mut tail = Vec::new();
    file.take(TAIL).read_to_end(&mut tail)?;
    Ok(tail
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<serde_json::Value>(line).ok())
        .any(|line| line_holds_call(&line, tool_use_id)))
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
