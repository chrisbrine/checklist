//! The desktop broker supplies these facts from its trusted host observer.

use std::path::{Path, PathBuf};
use uuid::Uuid;

pub const ENABLED: bool = true;
pub const OPEN_UNLOADED_THREADS: bool = true;
pub const WAIT_SECONDS: u64 = 20;
pub const POLL_SECONDS: u64 = 5;
pub const OPEN_COOLDOWN_SECONDS: u64 = 300;
pub const MAX_NOTE_AGE_SECONDS: i64 = 3600;
pub const MAX_FUTURE_SECONDS: i64 = 60;
pub const QUIET_ROLLOUT_SECONDS: i64 = 30;

#[derive(Clone, Eq, PartialEq)]
pub struct HostIdentity {
    pub pid: u32,
    pub started_at: u64,
    pub executable: PathBuf,
    pub file_device: u64,
    pub file_inode: u64,
}

impl HostIdentity {
    pub fn has_bundle_path(&self) -> bool {
        self.pid > 1
            && self.started_at != 0
            && self.file_inode != 0
            && self.executable.is_absolute()
            && self
                .executable
                .file_name()
                .is_some_and(|name| name == "codex")
            && self.executable.ancestors().any(|ancestor| {
                ancestor.file_name().is_some_and(|name| name == "Contents")
                    && ancestor
                        .parent()
                        .and_then(Path::extension)
                        .is_some_and(|ext| ext == "app")
            })
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum ProcessRole {
    AppHost,
    Exec,
    OtherCodex,
    Other,
}

pub struct Process {
    pub role: ProcessRole,
    pub arguments: Vec<String>,
    pub holds_rollout: bool,
}

pub struct ProcessScan {
    pub complete: bool,
    pub host: Option<HostIdentity>,
    pub processes: Vec<Process>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Queue {
    Empty,
    Occupied,
    Unreadable,
}

pub struct Thread {
    pub thread_id: Uuid,
    pub source: Option<String>,
    pub archived: bool,
    /// The legacy selector keeps the 64 latest app threads from the last 14 days.
    pub selected: bool,
    pub root: bool,
}

pub struct Inspection {
    pub thread: Thread,
    pub registered_process: (u32, u64),
    pub before_signing: ProcessScan,
    /// The verified running identifier, team and matching on-disk code signature.
    pub signed_host: Option<HostIdentity>,
    pub queue: Queue,
    pub after_queue_read: ProcessScan,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    Disabled,
    IneligibleNote,
    PredatesActivation,
    TooOld,
    FromFuture,
    WrongThread,
    WrongSource,
    NotSelected,
    Child,
    RegistrationUnproved,
    HostMissing,
    HostChanged,
    HostUnverified,
    UnreadableProcess,
    ExecHolder,
    ThreadArgument,
    LastArgument,
    CompetingHolder,
    QueueEmpty,
    QueueOccupied,
    QueueUnreadable,
}

pub fn freshness(
    note: i64,
    activation: i64,
    now: i64,
    ordinary_or_owner_note: bool,
) -> Result<(), Refusal> {
    if !ordinary_or_owner_note {
        return Err(Refusal::IneligibleNote);
    }
    if note < activation {
        return Err(Refusal::PredatesActivation);
    }
    if note < now.saturating_sub(MAX_NOTE_AGE_SECONDS) {
        return Err(Refusal::TooOld);
    }
    if note > now.saturating_add(MAX_FUTURE_SECONDS) {
        return Err(Refusal::FromFuture);
    }
    Ok(())
}

pub fn preflight(
    enabled: bool,
    expected: Uuid,
    inspection: &Inspection,
) -> Result<&HostIdentity, Refusal> {
    check_dispatch(enabled, expected, inspection, Queue::Empty)
}

fn check_dispatch(
    enabled: bool,
    expected: Uuid,
    inspection: &Inspection,
    queue: Queue,
) -> Result<&HostIdentity, Refusal> {
    let thread = &inspection.thread;
    if !enabled {
        return Err(Refusal::Disabled);
    }
    if expected.is_nil() || thread.thread_id != expected {
        return Err(Refusal::WrongThread);
    }
    if thread.source.as_deref() != Some("vscode") {
        return Err(Refusal::WrongSource);
    }
    if thread.archived || !thread.selected {
        return Err(Refusal::NotSelected);
    }
    if !thread.root {
        return Err(Refusal::Child);
    }
    let before = checked_scan(expected, &inspection.before_signing)?;
    if (before.pid, before.started_at) != inspection.registered_process {
        return Err(Refusal::RegistrationUnproved);
    }
    if !before.has_bundle_path() || inspection.signed_host.as_ref() != Some(before) {
        return Err(Refusal::HostUnverified);
    }
    let after = checked_scan(expected, &inspection.after_queue_read)?;
    if before != after {
        return Err(Refusal::HostChanged);
    }
    match inspection.queue {
        Queue::Unreadable => Err(Refusal::QueueUnreadable),
        observed if observed == queue => Ok(after),
        Queue::Empty => Err(Refusal::QueueEmpty),
        Queue::Occupied => Err(Refusal::QueueOccupied),
    }
}

pub fn may_open(
    expected: Uuid,
    inspection: &Inspection,
    accepted_host: &HostIdentity,
    quiet: Option<i64>,
) -> bool {
    check_dispatch(ENABLED, expected, inspection, Queue::Occupied).is_ok_and(|host| {
        host == accepted_host
            && thread_load(&inspection.before_signing, expected, quiet) == Load::Unloaded
            && thread_load(&inspection.after_queue_read, expected, quiet) == Load::Unloaded
    })
}

fn checked_scan(expected: Uuid, scan: &ProcessScan) -> Result<&HostIdentity, Refusal> {
    if !scan.complete {
        return Err(Refusal::UnreadableProcess);
    }
    let thread = expected.to_string();
    for process in &scan.processes {
        if process.role == ProcessRole::Exec && process.holds_rollout {
            return Err(Refusal::ExecHolder);
        }
        if matches!(process.role, ProcessRole::Exec | ProcessRole::OtherCodex) {
            if process.arguments.iter().any(|arg| arg == "--last") {
                return Err(Refusal::LastArgument);
            }
            if process
                .arguments
                .iter()
                .any(|arg| arg.to_ascii_lowercase().contains(&thread))
            {
                return Err(Refusal::ThreadArgument);
            }
        }
        if process.holds_rollout && process.role != ProcessRole::AppHost {
            return Err(Refusal::CompetingHolder);
        }
    }
    scan.host.as_ref().ok_or(Refusal::HostMissing)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Load {
    Loaded,
    Unloaded,
    Unknown,
}

pub fn thread_load(scan: &ProcessScan, thread: Uuid, rollout_quiet_secs: Option<i64>) -> Load {
    if checked_scan(thread, scan).is_err() {
        Load::Unknown
    } else if scan.processes.iter().any(|process| process.holds_rollout) {
        Load::Loaded
    } else if rollout_quiet_secs.is_some_and(|secs| secs >= QUIET_ROLLOUT_SECONDS) {
        Load::Unloaded
    } else {
        Load::Unknown
    }
}

pub fn observed_item(stdout: &[u8], expected: Uuid) -> Option<&str> {
    let line = std::str::from_utf8(stdout).ok()?;
    let line = line.strip_suffix('\n').unwrap_or(line);
    let (item, thread) = line
        .strip_prefix("Queued message ")?
        .strip_suffix('.')?
        .split_once(" for thread ")?;
    (Uuid::parse_str(thread).ok() == Some(expected) && valid_item(item)).then_some(item)
}

fn valid_item(item: &str) -> bool {
    !item.is_empty()
        && item.len() <= 160
        && item
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn exec_observed(thread: Uuid, scan: &ProcessScan) -> bool {
    matches!(
        checked_scan(thread, scan),
        Err(Refusal::ExecHolder | Refusal::ThreadArgument | Refusal::LastArgument)
    )
}
