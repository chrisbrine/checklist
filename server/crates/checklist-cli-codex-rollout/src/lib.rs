//! Check the file and workspace evidence for one Codex app-server thread.

use serde::Deserialize;
use std::{
    fs::{self, File, Metadata},
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use uuid::Uuid;

const MAX_FDS: usize = 4096;
const HEADER: u64 = 128 * 1024;
const TAIL: u64 = 4 * 1024 * 1024;
const BUDGET: Duration = Duration::from_millis(250);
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
    let home = home.trim_end_matches('/');
    if !absolute(home) {
        return Err(UNPROVEN);
    }
    let prefix = format!("{home}/sessions/");
    let mut selected: Option<Candidate> = None;
    for (count, entry) in descriptors.enumerate() {
        if count >= MAX_FDS || Instant::now() >= deadline {
            return Err(UNPROVEN);
        }
        let held = entry.map_err(|_| UNPROVEN)?.path();
        let Some(candidate) = candidate(&open, &prefix, held, thread)? else {
            continue;
        };
        match &selected {
            Some(first) if identity(&first.metadata) != identity(&candidate.metadata) => {
                return Err(Refusal::Ambiguous);
            }
            Some(_) => {}
            None => selected = Some(candidate),
        }
    }
    let mut selected = selected.ok_or(Refusal::Missing)?;
    match_workspace(&mut selected, workspace)?;
    if Instant::now() >= deadline {
        return Err(UNPROVEN);
    }
    selected.recheck(&open)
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
    prefix: &str,
    held: PathBuf,
    thread: Uuid,
) -> Result<Option<Candidate>, Refusal> {
    let path = match fs::read_link(&held) {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(UNPROVEN),
    };
    let Some(path) = path.to_str().filter(|path| path.starts_with(prefix)) else {
        return Ok(None);
    };
    if rollout_thread(path.strip_suffix(" (deleted)").unwrap_or(path)) == Some(thread)
        && path.ends_with(" (deleted)")
    {
        return Err(UNPROVEN);
    }
    let Some(named) = rollout_thread(path) else {
        return Ok(None);
    };
    let (file, metadata) = open_rollout(open, path, &held)?;
    let record = header(&file)?;
    if record.id != thread && named != thread {
        return Ok(None);
    }
    if record.id != thread || named != thread {
        return Err(UNPROVEN);
    }
    Ok(Some(Candidate {
        held,
        path: path.to_owned(),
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
    fn recheck(&self, open: &impl Fn(&str) -> std::io::Result<File>) -> Result<(), Refusal> {
        let (_, now) = open_rollout(open, &self.path, &self.held)?;
        let target = fs::read_link(&self.held).map_err(|_| UNPROVEN)?;
        if target != Path::new(&self.path)
            || identity(&now) != identity(&self.metadata)
            || revision(&now) != revision(&self.metadata)
        {
            return Err(UNPROVEN);
        }
        Ok(())
    }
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

fn match_workspace(candidate: &mut Candidate, workspace: &str) -> Result<(), Refusal> {
    let length = candidate.metadata.len();
    let start = length.saturating_sub(TAIL);
    candidate
        .file
        .seek(SeekFrom::Start(start))
        .map_err(|_| UNPROVEN)?;
    let mut bytes = Vec::new();
    candidate
        .file
        .by_ref()
        .take(length - start)
        .read_to_end(&mut bytes)
        .map_err(|_| UNPROVEN)?;
    let Some((b'\n', body)) = bytes.split_last() else {
        return Err(UNPROVEN);
    };
    let mut lines = body.rsplit(|&byte| byte == b'\n').peekable();
    while let Some(line) = lines.next() {
        if start != 0 && lines.peek().is_none() {
            break;
        }
        if record_type(line)? == "turn_context" {
            return turn_matches(line, workspace);
        }
    }
    if start != 0 {
        return Err(UNPROVEN);
    }
    (candidate.cwd == workspace).then_some(()).ok_or(MISMATCH)
}

#[derive(Deserialize)]
struct Turn {
    cwd: String,
}

fn turn_matches(line: &[u8], workspace: &str) -> Result<(), Refusal> {
    let turn: Turn = payload(line)?;
    (turn.cwd == workspace).then_some(()).ok_or(MISMATCH)
}

fn record_type(line: &[u8]) -> Result<&str, Refusal> {
    let record: RecordType<'_> = serde_json::from_slice(line).map_err(|_| UNPROVEN)?;
    Ok(record.kind)
}

fn payload<'a, T: Deserialize<'a>>(line: &'a [u8]) -> Result<T, Refusal> {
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
