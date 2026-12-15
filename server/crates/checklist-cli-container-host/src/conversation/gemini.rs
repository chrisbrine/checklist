//! Prove an Antigravity (Gemini) conversation from the provider's held `.db` descriptor.

use crate::{Refusal, contained, procfs::Process};
use checklist_cli_container_relay::{
    ConversationTarget,
    gemini_paths::{brain_dir, conversation_from_path, conversations_dir},
};
use serde_json::Value;
use std::{collections::BTreeSet, fs, os::unix::fs::MetadataExt, path::Path, time::Duration};
use uuid::Uuid;

const MAX_FDS: usize = 4096;

const SETTLE: Duration = Duration::from_secs(4);

pub(crate) fn prove(process: &Process, request: &Value) -> Result<ConversationTarget, Refusal> {
    let home = super::process_home(process)?;
    let args = process.cmdline_args().map_err(|_| Refusal::NoSessionId)?;
    let root = process.root();
    let fds = process.descriptors().map_err(|_| Refusal::NoSessionId)?;
    let held = held_conversations(&root, &conversations_dir(&args, &home), fds)?;
    select(&root, &brain_dir(&args, &home), &held, request, SETTLE).map(ConversationTarget::root)
}

fn held_conversations(root: &Path, dir: &str, fds: fs::ReadDir) -> Result<Vec<Uuid>, Refusal> {
    let mut held = BTreeSet::new();
    for (count, entry) in fds.enumerate() {
        if count >= MAX_FDS {
            return Err(Refusal::NoSessionId);
        }
        held.extend(fd_conversation(root, dir, entry)?);
    }
    Ok(held.into_iter().collect())
}

fn select(
    root: &Path,
    brain: &str,
    held: &[Uuid],
    request: &Value,
    budget: Duration,
) -> Result<Uuid, Refusal> {
    checklist_cli_container_relay::gemini_transcripts::select(
        |id, file| {
            contained::open_regular(
                root,
                &format!("{brain}{id}/.system_generated/logs/{}", file.file_name()),
            )
        },
        held,
        request,
        budget,
    )
}

fn fd_conversation(
    root: &Path,
    dir: &str,
    entry: std::io::Result<std::fs::DirEntry>,
) -> Result<Option<Uuid>, Refusal> {
    let held = entry.map_err(|_| Refusal::NoSessionId)?.path();
    let target = match fs::read_link(&held) {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Refusal::NoSessionId),
    };
    let Some(text) = target.to_str() else {
        return Ok(None);
    };
    let Some(id) = conversation_from_path(text, dir) else {
        return Ok(None);
    };
    matches_contained(root, text, &held)
        .then_some(Some(id))
        .ok_or(Refusal::NoSessionId)
}

fn matches_contained(root: &Path, path: &str, held: &Path) -> bool {
    let Ok(file) = contained::open_regular(root, path) else {
        return false;
    };
    let (Ok(fresh), Ok(open)) = (file.metadata(), fs::metadata(held)) else {
        return false;
    };
    fresh.is_file() && open.is_file() && (fresh.dev(), fresh.ino()) == (open.dev(), open.ino())
}

#[cfg(test)]
mod tests;
