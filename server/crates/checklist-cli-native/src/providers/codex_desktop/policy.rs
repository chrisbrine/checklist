//! The desktop broker supplies these facts from its trusted host observer.

use std::path::{Path, PathBuf};
use uuid::Uuid;

pub(crate) const ENABLED: bool = true;
pub(crate) const OPEN_UNLOADED_THREADS: bool = true;
pub(crate) const WAIT_SECONDS: u64 = 20;
pub(crate) const POLL_SECONDS: u64 = 5;
#[cfg(test)]
pub(crate) const OPEN_COOLDOWN_SECONDS: u64 = 300;
#[cfg(test)]
const MAX_NOTE_AGE_SECONDS: i64 = 3600;
#[cfg(test)]
const MAX_FUTURE_SECONDS: i64 = 60;
const QUIET_ROLLOUT_SECONDS: i64 = 30;

#[derive(Clone, Eq, PartialEq)]
pub(crate) struct HostIdentity {
    pub(crate) pid: u32,
    pub(crate) started_at: u64,
    pub(crate) executable: PathBuf,
    pub(crate) file_device: u64,
    pub(crate) file_inode: u64,
}

impl HostIdentity {
    pub(crate) fn has_bundle_path(&self) -> bool {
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
pub(crate) enum ProcessRole {
    AppHost,
    Exec,
    OtherCodex,
    Other,
}

pub(crate) struct Process {
    pub(crate) role: ProcessRole,
    pub(crate) arguments: Vec<String>,
    pub(crate) holds_rollout: bool,
}

pub(crate) struct ProcessScan {
    pub(crate) complete: bool,
    pub(crate) host: Option<HostIdentity>,
    pub(crate) processes: Vec<Process>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Queue {
    Empty,
    Occupied,
    Unreadable,
}

pub(crate) struct Thread {
    pub(crate) thread_id: Uuid,
    pub(crate) source: Option<String>,
    pub(crate) archived: bool,
    /// The legacy selector keeps the 64 latest app threads from the last 14 days.
    pub(crate) selected: bool,
    pub(crate) root: bool,
}

pub(crate) struct Inspection {
    pub(crate) thread: Thread,
    pub(crate) registered_process: (u32, u64),
    pub(crate) before_signing: ProcessScan,
    /// The verified running identifier, team and matching on-disk code signature.
    pub(crate) signed_host: Option<HostIdentity>,
    pub(crate) queue: Queue,
    pub(crate) after_queue_read: ProcessScan,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Refusal {
    Disabled,
    #[cfg(test)]
    IneligibleNote,
    #[cfg(test)]
    PredatesActivation,
    #[cfg(test)]
    TooOld,
    #[cfg(test)]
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

#[cfg(test)]
pub(crate) fn freshness(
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

pub(crate) fn preflight(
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
    let observed = inspection.queue;
    if observed == Queue::Unreadable {
        return Err(Refusal::QueueUnreadable);
    }
    if observed == queue {
        return Ok(after);
    }
    Err(if observed == Queue::Empty {
        Refusal::QueueEmpty
    } else {
        Refusal::QueueOccupied
    })
}

pub(crate) fn may_open(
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
        if [ProcessRole::Exec, ProcessRole::OtherCodex].contains(&process.role) {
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
        if process.holds_rollout
            && [
                ProcessRole::Exec,
                ProcessRole::OtherCodex,
                ProcessRole::Other,
            ]
            .contains(&process.role)
        {
            return Err(Refusal::CompetingHolder);
        }
    }
    scan.host.as_ref().ok_or(Refusal::HostMissing)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Load {
    Loaded,
    Unloaded,
    Unknown,
}

pub(crate) fn thread_load(
    scan: &ProcessScan,
    thread: Uuid,
    rollout_quiet_secs: Option<i64>,
) -> Load {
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

#[cfg(any(target_os = "macos", test))]
pub(crate) fn observed_item(stdout: &[u8], expected: Uuid) -> Option<&str> {
    let line = std::str::from_utf8(stdout).ok()?;
    let line = line.strip_suffix('\n').unwrap_or(line);
    let (item, thread) = line
        .strip_prefix("Queued message ")?
        .strip_suffix('.')?
        .split_once(" for thread ")?;
    (Uuid::parse_str(thread).ok() == Some(expected) && valid_item(item)).then_some(item)
}

#[cfg(any(target_os = "macos", test))]
fn valid_item(item: &str) -> bool {
    !item.is_empty()
        && item.len() <= 160
        && item
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub(crate) fn exec_observed(thread: Uuid, scan: &ProcessScan) -> bool {
    matches!(
        checked_scan(thread, scan),
        Err(Refusal::ExecHolder | Refusal::ThreadArgument | Refusal::LastArgument)
    )
}
