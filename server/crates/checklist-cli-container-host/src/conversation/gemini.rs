//! Prove an Antigravity (Gemini) conversation from the provider's held `.db` descriptor.

use crate::{Refusal, contained, procfs::Process};
use checklist_cli_container_relay::gemini_paths::{conversation_from_path, conversations_dir};
use std::{fs, os::unix::fs::MetadataExt, path::Path};
use uuid::Uuid;

const MAX_FDS: usize = 4096;

pub(crate) fn prove(process: &Process) -> Result<Uuid, Refusal> {
    let home = super::process_home(process)?;
    let args = process.cmdline_args().map_err(|_| Refusal::NoSessionId)?;
    let dir = conversations_dir(&args, &home);
    let root = process.root();
    let fds = process.descriptors().map_err(|_| Refusal::NoSessionId)?;
    let mut found: Option<Uuid> = None;
    for (count, entry) in fds.enumerate() {
        if count >= MAX_FDS {
            return Err(Refusal::NoSessionId);
        }
        let Some(id) = fd_conversation(&root, &dir, entry)? else {
            continue;
        };
        if found.is_some_and(|first| first != id) {
            return Err(Refusal::AmbiguousSession);
        }
        found = Some(id);
    }
    found.ok_or(Refusal::NoSessionId)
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
    fresh.is_file()
        && open.is_file()
        && (fresh.dev(), fresh.ino()) == (open.dev(), open.ino())
}
