//! The last tool catalog of each workspace of one issuer: `<dir>/catalog.json` (mode 0600).
//!
//! Codex lists the MCP tools once, when its session starts, and does not list them
//! again after `notifications/tools/list_changed`. A conversation enrolls only at its
//! first `tools/call`, so the broker lists this catalog until then. The catalog holds
//! tool definitions only, no credential; each call still enrolls the conversation and
//! the server checks each call. Every enrollment replaces the workspace's entry.

use crate::machine::{private, write_private};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    sync::Mutex,
};

const FILE: &str = "catalog.json";
/// A larger file is not a catalog that this host wrote.
const MAX_BYTES: u64 = 8 * 1024 * 1024;

type Entries = BTreeMap<String, Vec<Value>>;

/// The stored catalogs of one issuer, shared by all channels of that issuer.
pub(crate) struct Catalogs {
    dir: PathBuf,
    entries: Mutex<Entries>,
}

impl Catalogs {
    /// Read `<dir>/catalog.json`. A missing file is empty; a file that is not private
    /// or does not parse is logged and ignored, and the next enrollment replaces it.
    pub(crate) fn open(dir: &Path) -> Self {
        let entries = match read(&dir.join(FILE)) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => Entries::new(),
            Err(error) => {
                eprintln!("checklist-container-host: tool catalog not read: {error}");
                Entries::new()
            }
        };
        Self {
            dir: dir.to_owned(),
            entries: Mutex::new(entries),
        }
    }

    /// The stored catalog of `workspace`; empty when no conversation enrolled there yet.
    pub(crate) fn get(&self, workspace: &str) -> Vec<Value> {
        self.entries
            .lock()
            .ok()
            .and_then(|entries| entries.get(workspace).cloned())
            .unwrap_or_default()
    }

    /// Keep the catalog that an enrollment in `workspace` read. A failed write keeps it
    /// in memory for this host run.
    pub(crate) fn remember(&self, workspace: &str, schemas: &[Value]) {
        let Ok(mut entries) = self.entries.lock() else {
            return;
        };
        if entries.get(workspace).is_some_and(|known| known == schemas) {
            return;
        }
        entries.insert(workspace.to_owned(), schemas.to_vec());
        let saved = serde_json::to_vec(&*entries)
            .map_err(io::Error::other)
            .and_then(|bytes| write_private(&self.dir, FILE, &bytes));
        if let Err(error) = saved {
            eprintln!("checklist-container-host: tool catalog not saved: {error}");
        }
    }
}

fn read(path: &Path) -> io::Result<Entries> {
    private(path, 0o600)?;
    if fs::metadata(path)?.len() > MAX_BYTES {
        return Err(io::Error::new(ErrorKind::InvalidData, "catalog too large"));
    }
    serde_json::from_slice(&fs::read(path)?).map_err(io::Error::other)
}

#[cfg(test)]
mod tests;
