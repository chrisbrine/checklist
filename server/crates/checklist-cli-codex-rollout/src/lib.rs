//! Check the file and workspace evidence for one Codex app-server thread.

mod scan;

use serde::Deserialize;
use std::{
    collections::BTreeSet,
    fs::{self, File, Metadata},
    io::{BufRead, BufReader, Read},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use uuid::Uuid;

const MAX_FDS: usize = 4096;
const HEADER: u64 = 1024 * 1024;
const CHUNK: u64 = 512 * 1024;
const MAX_SCAN: u64 = 128 * 1024 * 1024;
const BUDGET: Duration = Duration::from_millis(1500);
const RECHECK_TRIES: usize = 3;
const TURN_MARKER: &[u8] = b"turn_context";
const UNPROVEN: Refusal = Refusal::Unproven;
const MISMATCH: Refusal = Refusal::WorkspaceMismatch;

/// Why a thread's held rollout did not prove its workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// This process holds no matching rollout.
    Missing,
    /// This process holds more than one matching file.
    Ambiguous,
    /// The held file or records did not pass the proof checks.
    Unproven,
    /// A recorded workspace differs from the approved workspace.
    WorkspaceMismatch,
}

/// Prove a thread from one provider's descriptor table. The caller pins the
/// provider and supplies an opener for regular files beneath its root.
pub fn prove(
    descriptors: fs::ReadDir,
    home: &str,
    thread: Uuid,
    workspace: &str,
    open: impl Fn(&str) -> std::io::Result<File>,
) -> Result<(), Refusal> {
    let deadline = Instant::now() + BUDGET;
    let mut selected: Option<Candidate> = None;
    visit_rollouts(descriptors, home, deadline, |held, path| {
        let Some(candidate) = candidate(&open, held, path, thread)? else {
            return Ok(());
        };
        match &selected {
            Some(first) if identity(&first.metadata) != identity(&candidate.metadata) => {
                return Err(Refusal::Ambiguous);
            }
            Some(_) => {}
            None => selected = Some(candidate),
        }
        Ok(())
    })?;
    let mut selected = selected.ok_or(Refusal::Missing)?;
    scan::match_workspace(
        &mut selected.file,
        selected.metadata.len(),
        &selected.cwd,
        workspace,
        deadline,
    )?;
    if Instant::now() >= deadline {
        return Err(UNPROVEN);
    }
    recheck(&mut selected, &open, workspace, deadline)
}

/// List threads with rollout names still held by the provider, including deleted
/// targets. This inventory can retain a checkout. Callers still use `prove` to
/// establish the identity and workspace of every executing request.
pub fn held_threads(
    descriptors: fs::ReadDir,
    home: &str,
    deadline: Instant,
) -> Result<BTreeSet<Uuid>, Refusal> {
    let deadline = deadline.min(Instant::now() + BUDGET);
    let mut held = BTreeSet::new();
    visit_rollouts(descriptors, home, deadline, |_, path| {
        held.extend(rollout_thread(
            path.strip_suffix(" (deleted)").unwrap_or(&path),
        ));
        Ok(())
    })?;
    (Instant::now() < deadline).then_some(held).ok_or(UNPROVEN)
}

fn visit_rollouts(
    descriptors: fs::ReadDir,
    home: &str,
    deadline: Instant,
    mut visit: impl FnMut(PathBuf, String) -> Result<(), Refusal>,
) -> Result<(), Refusal> {
    let home = home.trim_end_matches('/');
    if !absolute(home) {
        return Err(UNPROVEN);
    }
    let prefix = format!("{home}/sessions/");
    for (count, entry) in descriptors.enumerate() {
        if count >= MAX_FDS || Instant::now() >= deadline {
            return Err(UNPROVEN);
        }
        let held = entry.map_err(|_| UNPROVEN)?.path();
        if let Some(path) = held_rollout_path(&held, &prefix)? {
            visit(held, path)?;
        }
    }
    Ok(())
}

fn held_rollout_path(held: &Path, prefix: &str) -> Result<Option<String>, Refusal> {
    let path = match fs::read_link(held) {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(UNPROVEN),
    };
    Ok(path
        .into_os_string()
        .into_string()
        .ok()
        .filter(|path| path.starts_with(prefix)))
}

struct Candidate {
    held: PathBuf,
    path: String,
    file: File,
    metadata: Metadata,
    cwd: String,
}

fn candidate(
    open: &impl Fn(&str) -> std::io::Result<File>,
    held: PathBuf,
    path: String,
    thread: Uuid,
) -> Result<Option<Candidate>, Refusal> {
    if rollout_thread(path.strip_suffix(" (deleted)").unwrap_or(&path)) == Some(thread)
        && path.ends_with(" (deleted)")
    {
        return Err(UNPROVEN);
    }
    let Some(named) = rollout_thread(&path) else {
        return Ok(None);
    };
    let (file, metadata) = open_rollout(open, &path, &held)?;
    let record = header(&file)?;
    if record.id != thread && named != thread {
        return Ok(None);
    }
    if record.id != thread || named != thread {
        return Err(UNPROVEN);
    }
    Ok(Some(Candidate {
        held,
        path,
        file,
        metadata,
        cwd: record.cwd,
    }))
}

fn open_rollout(
    open: &impl Fn(&str) -> std::io::Result<File>,
    path: &str,
    held: &Path,
) -> Result<(File, Metadata), Refusal> {
    if !absolute(path) {
        return Err(UNPROVEN);
    }
    let file = open(path).map_err(|_| UNPROVEN)?;
    let fresh = file.metadata().map_err(|_| UNPROVEN)?;
    let open = fs::metadata(held).map_err(|_| UNPROVEN)?;
    if !fresh.is_file() || !open.is_file() || identity(&fresh) != identity(&open) {
        return Err(UNPROVEN);
    }
    Ok((file, fresh))
}

impl Candidate {
    fn open_same(&self, open: &impl Fn(&str) -> std::io::Result<File>) -> Result<(File, Metadata), Refusal> {
        let (file, now) = open_rollout(open, &self.path, &self.held)?;
        let target = fs::read_link(&self.held).map_err(|_| UNPROVEN)?;
        if target != Path::new(&self.path) || identity(&now) != identity(&self.metadata) {
            return Err(UNPROVEN);
        }
        Ok((file, now))
    }

    fn recheck_growth(
        &mut self,
        open: &impl Fn(&str) -> std::io::Result<File>,
        workspace: &str,
        deadline: Instant,
    ) -> Result<bool, Refusal> {
        if Instant::now() >= deadline {
            return Err(UNPROVEN);
        }
        let (mut file, now) = self.open_same(open)?;
        if now.len() < self.metadata.len() {
            return Err(UNPROVEN);
        }
        if now.len() == self.metadata.len() {
            return (revision(&now) == revision(&self.metadata))
                .then_some(true)
                .ok_or(UNPROVEN);
        }
        scan::check_appended(&mut file, self.metadata.len(), now.len(), workspace, deadline)?;
        self.metadata = now;
        self.file = file;
        Ok(false)
    }
}

fn recheck(
    candidate: &mut Candidate,
    open: &impl Fn(&str) -> std::io::Result<File>,
    workspace: &str,
    deadline: Instant,
) -> Result<(), Refusal> {
    for _ in 0..RECHECK_TRIES {
        if candidate.recheck_growth(open, workspace, deadline)? {
            return Ok(());
        }
    }
    let (_, now) = candidate.open_same(open)?;
    (revision(&now) == revision(&candidate.metadata))
        .then_some(())
        .ok_or(UNPROVEN)
}

#[derive(Deserialize)]
struct RecordType<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
}

#[derive(Deserialize)]
struct Payload<T> {
    payload: T,
}

#[derive(Deserialize)]
struct SessionMeta {
    id: Uuid,
    cwd: String,
}

fn header(file: &File) -> Result<SessionMeta, Refusal> {
    let mut line = Vec::new();
    BufReader::new(file.take(HEADER))
        .read_until(b'\n', &mut line)
        .map_err(|_| UNPROVEN)?;
    if !line.ends_with(b"\n") || record_type(&line)? != "session_meta" {
        return Err(UNPROVEN);
    }
    payload(&line)
}

#[cfg(test)]
mod tests;

pub(crate) fn record_type(line: &[u8]) -> Result<&str, Refusal> {
    let record: RecordType<'_> = serde_json::from_slice(line).map_err(|_| UNPROVEN)?;
    Ok(record.kind)
}

pub(crate) fn payload<'a, T: Deserialize<'a>>(line: &'a [u8]) -> Result<T, Refusal> {
    let record: Payload<T> = serde_json::from_slice(line).map_err(|_| UNPROVEN)?;
    Ok(record.payload)
}

fn absolute(path: &str) -> bool {
    path.strip_prefix('/')
        .is_some_and(|rest| rest.split('/').all(|part| !matches!(part, "" | "." | "..")))
}

fn identity(meta: &Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

fn revision(meta: &Metadata) -> (u64, i64, i64, i64, i64) {
    (
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    )
}

/// Return the UUID suffix of a Codex rollout filename.
pub fn rollout_thread(relative: &str) -> Option<Uuid> {
    let name = relative.rsplit('/').next()?;
    let stem = name.strip_prefix("rollout-")?.strip_suffix(".jsonl")?;
    let id = stem.get(stem.len().checked_sub(36)?..)?;
    Uuid::parse_str(id).ok().filter(|id| !id.is_nil())
}
