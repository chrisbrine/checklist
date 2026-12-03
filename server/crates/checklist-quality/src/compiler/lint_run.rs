use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use super::flags;
use crate::Result;

pub(super) const DIRECTORY: &str = "checklist-quality-compiler";

pub(super) struct LintRun {
    path: PathBuf,
    pub(super) wrapper: PathBuf,
}

impl LintRun {
    pub(super) fn open(directory: &Path) -> Result<Self> {
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let id = format!("{}-{nonce}", std::process::id());
        let path = directory.join(format!("lints-{id}"));
        File::options().write(true).create_new(true).open(&path)?;
        let run = Self {
            path,
            wrapper: directory.join(format!("wrapper-{id}")),
        };
        // Cargo may clean the package that built the running checker.
        let executable = std::env::current_exe()?;
        if fs::hard_link(&executable, &run.wrapper).is_err() {
            fs::copy(executable, &run.wrapper)?;
        }
        Ok(run)
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for LintRun {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_file(&self.wrapper);
    }
}

pub(super) fn forced_lints(
    path: &Path,
    compiler: impl Fn() -> Command,
    identity: &str,
    edition: Option<&str>,
) -> Result<BTreeSet<String>> {
    let edition = edition.unwrap_or("2015");
    let key = digest(&(identity, edition))?;
    let mut file = File::options().read(true).write(true).open(path)?;
    // The wrapper and verifier share the list only during this check.
    file.lock()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let mut tables: BTreeMap<String, BTreeSet<String>> = if bytes.is_empty() {
        BTreeMap::new()
    } else {
        serde_json::from_slice(&bytes)?
    };
    if let Some(lints) = tables.get(&key) {
        return Ok(lints.clone());
    }
    let lints = flags::with_workspace_lints(flags::compiler_lints(compiler, Some(edition))?);
    tables.insert(key, lints.clone());
    file.rewind()?;
    serde_json::to_writer(file, &tables)?;
    Ok(lints)
}

pub(super) fn digest(value: &impl serde::Serialize) -> Result<String> {
    let mut key = String::with_capacity(64);
    for byte in Sha256::digest(serde_json::to_vec(value)?) {
        write!(key, "{byte:02x}")?;
    }
    Ok(key)
}
