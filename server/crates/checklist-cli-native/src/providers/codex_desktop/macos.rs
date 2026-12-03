//! Bounded effects for the signed host selected by the desktop supervisor.

pub(in crate::desktop_providers) mod processes;
mod registry;
pub(in crate::desktop_providers) mod signature;

use super::{
    OpenResult, QueueWrite,
    policy::{HostIdentity, observed_item},
};
use std::{
    ffi::{CStr, OsStr},
    io::{self, Read},
    os::unix::{ffi::OsStrExt, fs::MetadataExt, io::AsRawFd},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use uuid::Uuid;

const COMMAND_LIMIT: Duration = Duration::from_secs(5);
const OUTPUT_LIMIT: usize = 512;

/// Kernel process identity used by both desktop transports. A PID can be reused.
pub(in crate::desktop_providers) fn process_start(pid: u32) -> Option<(u32, u64)> {
    let pid = i32::try_from(pid).ok().filter(|pid| *pid > 1)?;
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = i32::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
    // SAFETY: the kernel receives a writable buffer of the requested size.
    if unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    } != size
    {
        return None;
    }
    // SAFETY: proc_pidinfo returned the full BSD info record.
    let info = unsafe { info.assume_init() };
    if info.pbi_start_tvsec == 0 || info.pbi_start_tvusec >= 1_000_000 {
        return None;
    }
    let micros = info
        .pbi_start_tvsec
        .checked_mul(1_000_000)?
        .checked_add(info.pbi_start_tvusec)?;
    Some((info.pbi_uid, micros))
}

pub(in crate::desktop_providers) fn home_directory() -> Option<PathBuf> {
    let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut found = std::ptr::null_mut();
    let mut buffer = [0_u8; 16 * 1024];
    // SAFETY: getuid has no arguments. The passwd call borrows writable storage
    // for the result and any backing strings for the duration of the call.
    if unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            pwd.as_mut_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut found,
        )
    } != 0
        || found.is_null()
    {
        return None;
    }
    // SAFETY: a successful lookup returned a populated record in pwd.
    let home = unsafe { pwd.assume_init().pw_dir };
    if home.is_null() {
        return None;
    }
    // SAFETY: pw_dir points to a NUL-terminated string in the returned buffer.
    let path = PathBuf::from(OsStr::from_bytes(
        unsafe { CStr::from_ptr(home) }.to_bytes(),
    ));
    path.is_absolute().then_some(path)
}

fn still_same_host(host: &HostIdentity, home: &Path) -> bool {
    // SAFETY: getuid takes no arguments.
    let uid = unsafe { libc::getuid() };
    if !host.has_bundle_path()
        || !(host.executable.starts_with("/Applications")
            || host.executable.starts_with(home.join("Applications")))
        || process_start(host.pid) != Some((uid, host.started_at))
    {
        return false;
    }
    let Ok(file) = std::fs::symlink_metadata(&host.executable) else {
        return false;
    };
    if !file.is_file() || file.ino() != host.file_inode || file.dev() != host.file_device {
        return false;
    }
    processes::executable(host.pid).as_ref() == Some(&host.executable)
        && process_start(host.pid) == Some((uid, host.started_at))
}

/// A protected handoff channel is connected to the actual signed app host.
pub(crate) fn handoff_peer(socket: &tokio::net::UnixStream, pid: u32, started_at: u64) -> bool {
    let verify = || {
        let peer = socket.peer_cred().ok()?;
        if u32::try_from(peer.pid()?).ok()? != pid
            || process_start(pid) != Some((peer.uid(), started_at))
        {
            return None;
        }
        let executable = processes::executable(pid)?;
        let file = std::fs::symlink_metadata(&executable).ok()?;
        let identity = HostIdentity {
            pid,
            started_at,
            executable,
            file_device: file.dev(),
            file_inode: file.ino(),
        };
        let home = home_directory()?;
        (still_same_host(&identity, &home)
            && signature::verifies(pid, &identity.executable, false)
            && still_same_host(&identity, &home))
        .then_some(())
    };
    verify().is_some()
}

fn command(executable: &Path, home: &Path) -> Command {
    let mut process = Command::new(executable);
    process
        .env_clear()
        .env("HOME", home)
        .env("CODEX_HOME", home.join(".codex"))
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    process
}

/// Only a locally verified host identity and a canonical UUID reach the command.
fn queue(host: &HostIdentity, thread: Uuid, content: &str) -> QueueWrite {
    let Some(home) = home_directory() else {
        return QueueWrite::RefusedBeforeSpawn;
    };
    if thread.is_nil()
        || content.is_empty()
        || content.len() > super::MAX_CONTENT
        || content.contains('\0')
        || !still_same_host(host, &home)
    {
        return QueueWrite::RefusedBeforeSpawn;
    }
    let mut cmd = command(&host.executable, &home);
    cmd.args([
        "queue",
        "--thread",
        &thread.to_string(),
        "--message",
        content,
    ])
    .stdout(Stdio::piped());
    match run(&mut cmd) {
        Ok(Some(output)) => QueueWrite::Accepted(observed_item(&output, thread).map(str::to_owned)),
        Ok(None) => QueueWrite::Accepted(None),
        Err(BoundedError::NotSpawned) => QueueWrite::RefusedBeforeSpawn,
        Err(BoundedError::Uncertain | BoundedError::ExitedNonzero) => QueueWrite::Uncertain,
    }
}

fn open(host: &HostIdentity, thread: Uuid) -> OpenResult {
    let Some(home) = home_directory() else {
        return OpenResult::Refused;
    };
    if thread.is_nil() || !still_same_host(host, &home) {
        return OpenResult::Refused;
    }
    let mut cmd = command(Path::new("/usr/bin/open"), &home);
    cmd.args(["-g", &format!("codex://threads/{thread}")])
        .stdout(Stdio::null());
    match run(&mut cmd) {
        Ok(_) => OpenResult::ExitedZero,
        Err(BoundedError::NotSpawned) => OpenResult::Refused,
        Err(BoundedError::ExitedNonzero) => OpenResult::Failed,
        Err(BoundedError::Uncertain) => OpenResult::OutcomeUnknown,
    }
}

enum BoundedError {
    NotSpawned,
    ExitedNonzero,
    Uncertain,
}

fn run(command: &mut Command) -> Result<Option<Vec<u8>>, BoundedError> {
    let mut child = command.spawn().map_err(|_| BoundedError::NotSpawned)?;
    let output = child.stdout.take();
    let result = wait(&mut child, output);
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn wait(
    child: &mut std::process::Child,
    mut output: Option<std::process::ChildStdout>,
) -> Result<Option<Vec<u8>>, BoundedError> {
    if let Some(pipe) = &output {
        // SAFETY: the borrowed pipe is a valid descriptor. Only its flags change.
        if unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
            return Err(BoundedError::Uncertain);
        }
    }
    let until = Instant::now() + COMMAND_LIMIT;
    let mut bytes = Vec::new();
    let mut overflow = false;
    let mut buffer = [0; OUTPUT_LIMIT];
    loop {
        let status = child.try_wait().map_err(|_| BoundedError::Uncertain)?;
        if let Some(pipe) = &mut output {
            match pipe.read(&mut buffer) {
                Ok(n) if bytes.len() + n <= OUTPUT_LIMIT && !overflow => {
                    bytes.extend_from_slice(&buffer[..n])
                }
                Ok(_) => overflow = true,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(_) => overflow = true,
            }
        }
        if let Some(status) = status {
            return if status.success() {
                Ok((!overflow).then_some(bytes))
            } else {
                Err(BoundedError::ExitedNonzero)
            };
        }
        if Instant::now() >= until {
            return Err(BoundedError::Uncertain);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Created only from the verified enrollment and original broker-observed app
/// process. The first read requires that exact app process to hold the rollout.
pub(crate) struct RegisteredHost {
    target: super::Target,
    home: PathBuf,
    registry: registry::Registry,
    process: (u32, u64),
}

impl RegisteredHost {
    pub(crate) fn bind(target: super::Target, pid: u32, start_micros: u64) -> Option<Self> {
        if target.provider != super::Provider::Codex || target.conversation.is_nil() {
            return None;
        }
        let home = home_directory()?;
        // SAFETY: getuid has no arguments.
        let uid = unsafe { libc::getuid() };
        if process_start(pid) != Some((uid, start_micros)) {
            return None;
        }
        let host = Self {
            target,
            registry: registry::Registry {
                root: home.join(".codex"),
                uid,
            },
            home,
            process: (pid, start_micros),
        };
        let (observed, _, holds) = host.observe()?;
        (holds
            && observed.before_signing.complete
            && observed.after_queue_read.complete
            && observed.signed_host.as_ref().is_some_and(|signed| {
                (signed.pid, signed.started_at) == host.process
                    && observed.before_signing.host.as_ref() == Some(signed)
                    && observed.after_queue_read.host.as_ref() == Some(signed)
            })
            && observed.thread.source.as_deref() == Some("vscode"))
        .then_some(host)
    }

    pub(crate) async fn record_closure(
        &self,
        machine: &checklist_client::commands::Machine,
    ) -> Result<serde_json::Value, super::DispatchError> {
        use super::lifecycle::{self, Bound, Process, Registry};
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let registry = if self
            .registry
            .thread(self.target.conversation, now)
            .is_some()
        {
            Registry::Present
        } else {
            Registry::Unavailable
        };
        lifecycle::record(
            machine,
            &self.target,
            Bound {
                target: &self.target,
                evidence: Process::Shared,
            },
            Bound {
                target: &self.target,
                evidence: registry,
            },
        )
        .await
    }

    fn observe(&self) -> Option<(super::policy::Inspection, Option<i64>, bool)> {
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let id = self.target.conversation;
        let row = self.registry.thread(id, now)?;
        let rollout = row.rollout.as_deref();
        let first = processes::observe(self.registry.uid, &self.home, rollout, self.process);
        let signed = first
            .view
            .host
            .as_ref()
            .filter(|host| {
                (host.pid, host.started_at) == self.process
                    && still_same_host(host, &self.home)
                    && signature::verifies(host.pid, &host.executable, false)
            })
            .cloned();
        let queue = self.registry.queue(id);
        let last = processes::observe(self.registry.uid, &self.home, rollout, self.process);
        let holds = first.exact_registration_holds && last.exact_registration_holds;
        let quiet = rollout
            .and_then(|path| std::fs::symlink_metadata(path).ok())
            .filter(std::fs::Metadata::is_file)
            .map(|metadata| now.saturating_sub(metadata.mtime()));
        Some((
            super::policy::Inspection {
                thread: super::policy::Thread {
                    thread_id: id,
                    source: Some(row.source),
                    archived: row.archived,
                    selected: row.selected,
                    root: true,
                },
                registered_process: self.process,
                before_signing: first.view,
                signed_host: signed,
                queue,
                after_queue_read: last.view,
            },
            quiet,
            holds,
        ))
    }
}

impl super::CodexHost for RegisteredHost {
    fn inspect(&mut self, target: &super::Target) -> Option<super::policy::Inspection> {
        (target == &self.target)
            .then(|| self.observe())
            .flatten()
            .map(|(inspection, _, _)| inspection)
    }

    fn queue(&mut self, host: &HostIdentity, conversation: Uuid, content: &str) -> QueueWrite {
        if conversation == self.target.conversation
            && (host.pid, host.started_at) == self.process
            && self.registry.queue(conversation) == super::policy::Queue::Empty
        {
            queue(host, conversation, content)
        } else {
            QueueWrite::RefusedBeforeSpawn
        }
    }

    fn item(&mut self, target: &super::Target, item_id: &str) -> super::QueueItem {
        if target != &self.target {
            return super::QueueItem::Unreadable;
        }
        self.registry.item(target.conversation, item_id)
    }

    fn open_evidence(&mut self, target: &super::Target) -> Option<super::OpenEvidence> {
        if target != &self.target {
            return None;
        }
        let (inspection, rollout_quiet_seconds, _) = self.observe()?;
        Some(super::OpenEvidence {
            inspection,
            rollout_quiet_seconds,
        })
    }

    fn open(&mut self, host: &HostIdentity, conversation: Uuid) -> OpenResult {
        if conversation == self.target.conversation && (host.pid, host.started_at) == self.process {
            open(host, conversation)
        } else {
            OpenResult::Refused
        }
    }
}
