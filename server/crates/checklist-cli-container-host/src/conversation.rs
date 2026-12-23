//! Find the conversation ID that the provider process itself uses.
//!
//! Claude: the one recent transcript that holds the call's `tool_use` ID.
//! Codex: the one rollout file that the provider process holds open.

use crate::Refusal;
use checklist_cli_codex_rollout::rollout_thread;
use checklist_cli_container_relay::{ConversationTarget, claude_transcripts as transcript};
use std::{
    path::Path,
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

/// How long a call may wait for its proof.
#[derive(Clone, Copy)]
pub struct Patience {
    /// After this time the pinned conversation may stand in, once.
    pub pinned: Duration,
    /// After this time the call is refused.
    pub refused: Duration,
}

/// The search for the Claude root or subagent transcript that proves one MCP call. Claude Code
/// writes the line of a call only when the whole message is complete, so the first looks may
/// find nothing (CL-820).
pub struct ClaudeSearch {
    started: Instant,
    seen: transcript::Seen,
    tried_pinned: bool,
}

impl Default for ClaudeSearch {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            seen: transcript::Seen::default(),
            tried_pinned: false,
        }
    }
}

impl ClaudeSearch {
    /// The time since the first look.
    pub fn waited(&self) -> Duration {
        self.started.elapsed()
    }

    /// Look once, without a wait. `ProofPending` asks for another look later.
    pub fn look(
        &mut self,
        (dir, tool_use_id): (&Path, &str),
        pinned: Option<Uuid>,
        patience: Patience,
    ) -> Result<ConversationTarget, Refusal> {
        if !transcript::valid_tool_use_id(tool_use_id) {
            return Err(Refusal::NoSessionId);
        }
        let (waited, now) = (self.waited(), SystemTime::now());
        let mut found = transcript::session(&ClaudeFiles, dir, tool_use_id, now, &mut self.seen);
        // Only one try, as before CL-820: with each further one, another conversation that
        // waits for its own line could look like the pinned one.
        if found == Err(Refusal::NoSessionId)
            && waited >= patience.pinned
            && !std::mem::replace(&mut self.tried_pinned, true)
        {
            found = transcript::pinned_fallback(&ClaudeFiles, dir, tool_use_id, pinned, now);
        }
        match found {
            Err(Refusal::NoSessionId) if waited < patience.refused => Err(Refusal::ProofPending),
            found => found,
        }
    }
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
