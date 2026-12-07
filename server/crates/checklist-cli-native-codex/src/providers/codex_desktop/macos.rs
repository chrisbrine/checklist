//! Bounded effects for the signed host selected by the desktop supervisor.

mod processes;
mod proof;
pub use proof::AppProof;
mod registry;

use super::{
    OpenResult, QueueWrite,
    policy::{HostIdentity, observed_item},
};
use checklist_cli_native_proof::{
    desktop::{
        DispatchError, MAX_CONTENT, Provider, Target,
        lifecycle::{self, Bound, Process, Registry},
    },
    macos::{
        processes::{executable, home_directory, process_start},
        signature,
    },
};
use std::{
    io::{self, Read},
    os::unix::{fs::MetadataExt, io::AsRawFd},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use uuid::Uuid;

const COMMAND_LIMIT: Duration = Duration::from_secs(5);
const OUTPUT_LIMIT: usize = 512;

fn still_same_host(host: &HostIdentity, home: &Path, uid: u32) -> bool {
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
    executable(host.pid).as_ref() == Some(&host.executable)
        && process_start(host.pid) == Some((uid, host.started_at))
}

/// A protected handoff channel is connected to the actual signed app host.
pub fn handoff_peer(socket: &tokio::net::UnixStream, pid: u32, started_at: u64) -> bool {
    let verify = || {
        let peer = socket.peer_cred().ok()?;
        if u32::try_from(peer.pid()?).ok()? != pid
            || process_start(pid) != Some((peer.uid(), started_at))
        {
            return None;
        }
        let executable = executable(pid)?;
        let file = std::fs::symlink_metadata(&executable).ok()?;
        let identity = HostIdentity {
            pid,
            started_at,
            executable,
            file_device: file.dev(),
            file_inode: file.ino(),
        };
        let home = home_directory()?;
        (still_same_host(&identity, &home, peer.uid())
            && signature::verifies(pid, &identity.executable, false)
            && still_same_host(&identity, &home, peer.uid()))
        .then_some(())
    };
    verify().is_some()
}

fn command(executable: &Path, home: &Path) -> Command {
    let mut process = Command::new(executable);
    process
        .env_clear()
        .current_dir(home)
        .env("HOME", home)
        .env("CODEX_HOME", home.join(".codex"))
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    process
}

/// Only a locally verified host identity and a canonical UUID reach the command.
fn queue_command(
    host: &HostIdentity,
    thread: Uuid,
    content: &str,
    home: &Path,
    user: (u32, u32),
) -> Option<Command> {
    if thread.is_nil()
        || content.is_empty()
        || content.len() > MAX_CONTENT
        || content.contains('\0')
        || !still_same_host(host, home, user.0)
    {
        return None;
    }
    let mut cmd = command(&host.executable, home);
    if !proof::queue_credentials(&mut cmd, user) {
        return None;
    }
    cmd.args([
        "queue",
        "--thread",
        &thread.to_string(),
        "--message",
        content,
    ])
    .stdout(Stdio::piped());
    Some(cmd)
}

fn queue_result(result: Result<Option<Vec<u8>>, BoundedError>, thread: Uuid) -> QueueWrite {
    match result {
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
    // SAFETY: getuid reads the current process credentials.
    if thread.is_nil() || !still_same_host(host, &home, unsafe { libc::getuid() }) {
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
    wait_child(command.spawn().map_err(|_| BoundedError::NotSpawned)?)
}

fn wait_child(mut child: std::process::Child) -> Result<Option<Vec<u8>>, BoundedError> {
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
pub struct RegisteredHost {
    target: Target,
    home: PathBuf,
    registry: registry::Registry,
    process: (u32, u64),
}

impl RegisteredHost {
    pub fn bind(target: Target, pid: u32, start_micros: u64) -> Option<Self> {
        if target.provider != Provider::Codex || target.conversation.is_nil() {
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

    pub async fn record_closure(
        &self,
        machine: &checklist_client::commands::Machine,
    ) -> Result<serde_json::Value, DispatchError> {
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
        observe(
            &self.registry,
            &self.home,
            self.process,
            self.target.conversation,
        )
    }
}

fn observe(
    registry: &registry::Registry,
    home: &Path,
    process: (u32, u64),
    id: Uuid,
) -> Option<(super::policy::Inspection, Option<i64>, bool)> {
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let row = registry.thread(id, now)?;
    let rollout = row.rollout.as_deref();
    let first = processes::observe(registry.uid, home, rollout, process);
    let signed = first
        .view
        .host
        .as_ref()
        .filter(|host| {
            (host.pid, host.started_at) == process
                && still_same_host(host, home, registry.uid)
                && signature::verifies(host.pid, &host.executable, false)
        })
        .cloned();
    let queue = registry.queue(id);
    let last = processes::observe(registry.uid, home, rollout, process);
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
            registered_process: process,
            before_signing: first.view,
            signed_host: signed,
            queue,
            after_queue_read: last.view,
        },
        quiet,
        holds,
    ))
}

impl super::CodexHost for RegisteredHost {
    fn inspect(&mut self, target: &Target) -> Option<super::policy::Inspection> {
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
            // SAFETY: getgid reads the current process credentials.
            let command = queue_command(
                host,
                conversation,
                content,
                &self.home,
                (self.registry.uid, unsafe { libc::getgid() }),
            );
            queue_result(
                command
                    .ok_or(BoundedError::NotSpawned)
                    .and_then(|mut command| run(&mut command)),
                conversation,
            )
        } else {
            QueueWrite::RefusedBeforeSpawn
        }
    }

    fn item(&mut self, target: &Target, item_id: &str) -> super::QueueItem {
        if target != &self.target {
            return super::QueueItem::Unreadable;
        }
        self.registry.item(target.conversation, item_id)
    }

    fn open_evidence(&mut self, target: &Target) -> Option<super::OpenEvidence> {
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
