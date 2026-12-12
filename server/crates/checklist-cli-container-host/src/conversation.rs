//! Find the conversation ID that the provider process itself uses.
//!
//! Claude: the one recent transcript that holds the call's `tool_use` ID.
//! Codex: the one rollout file that the provider process holds open.

use crate::Refusal;
use checklist_cli_codex_rollout::rollout_thread;
use checklist_cli_container_relay::{ConversationTarget, claude_transcripts as transcript};
use std::{
    path::Path,
    thread,
    time::{Duration, Instant, SystemTime},
};

mod claude_transcripts;
use claude_transcripts::ClaudeFiles;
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

/// The project folder name that Claude Code derives from a working directory.
pub fn claude_slug(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

const POLL: Duration = Duration::from_millis(50);

/// Wait for a Claude root or subagent transcript to prove this MCP call.
pub fn claude_session_settled(
    dir: &Path,
    tool_use_id: &str,
    budget: Duration,
    pinned: Option<Uuid>,
) -> Result<ConversationTarget, Refusal> {
    if !transcript::valid_tool_use_id(tool_use_id) {
        return Err(Refusal::NoSessionId);
    }
    let deadline = Instant::now() + budget;
    loop {
        let now = SystemTime::now();
        match claude_session(dir, tool_use_id, now) {
            Err(Refusal::NoSessionId) if Instant::now() < deadline => thread::sleep(POLL),
            Err(Refusal::NoSessionId) => {
                return transcript::pinned_fallback(&ClaudeFiles, dir, tool_use_id, pinned, now);
            }
            result => return result,
        }
    }
}

/// Find the Claude root or subagent transcript that contains this MCP call.
pub fn claude_session(
    dir: &Path,
    tool_use_id: &str,
    now: SystemTime,
) -> Result<ConversationTarget, Refusal> {
    transcript::session(&ClaudeFiles, dir, tool_use_id, now)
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

#[cfg(test)]
mod tests;
