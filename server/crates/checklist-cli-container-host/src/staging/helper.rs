//! The helper process: the root host starts it, and it reads as the provider's user.
//!
//! Descriptors: 0 is the unnamed request file, 1 is the unnamed output file,
//! 2 is the unnamed report file, and 3 (file jobs only) is the workspace directory inside the
//! container root. The helper drops to the requested user before it touches descriptor 3
//! or a workspace path. The credential change makes the process non-dumpable, so no
//! other process of that user can trace it or take its descriptors; `PR_SET_DUMPABLE`
//! keeps that state explicit. The helper leads its own process group, and a source job
//! runs in a new, empty network namespace that root made before the exec.

use super::{SUBCOMMAND, credentials_match, dropped_cleanly, refused, selector};
use crate::contained::open_at;
use checklist_cli_capture::CapturedSource;
use checklist_client::commands::mcp::channel::StagedFile;
use ring::digest;
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, Write},
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
        unix::{
            fs::MetadataExt,
            fs::OpenOptionsExt,
            process::{CommandExt, ExitStatusExt},
        },
    },
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

mod receive;
pub(crate) use receive::open_attachment;

/// The request and report limit. A source report holds instruction refs of up to 32 KiB.
const FRAME_LIMIT: u64 = 64 * 1024;
const WORKSPACE_FD: i32 = 3;
const FILE_BUDGET_MS: u64 = 46_000;
const SOURCE_BUDGET_MS: u64 = 240_000;
/// The helper's own alarm ends it this long after its budget.
const ALARM_MARGIN_MS: u64 = 1_000;
/// The root host waits this long after the budget, then kills and reaps the helper.
const WAIT_MARGIN_MS: u64 = 5_000;
const CHUNK: usize = 64 * 1024;
pub(super) const FILE_LIMIT: u64 = 500 * 1024 * 1024;
/// File jobs can hold at most 1 GiB in /tmp at once, including uploads.
static FILE_STAGES: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(2)));
/// The codes that the helper may report. Any other failure is `FILE_ACCESS_REQUIRED`.
const CODES: [&str; 15] = [
    "FILE_ACCESS_REQUIRED",
    "FILE_TOO_LARGE",
    "SOURCE_CHANGED",
    "SOURCE_PATH_OUTSIDE_SCOPE",
    "SOURCE_CAPTURE_TIMEOUT",
    "SOURCE_CAPTURE_HELPER_ABORTED",
    "ROOT_MISMATCH",
    "SOURCE_GIT_CONFIGURATION_OUTSIDE_SCOPE",
    "SOURCE_GIT_CONFINED",
    "SOURCE_GIT_CONFINEMENT_UNAVAILABLE",
    "SOURCE_GIT_FAILED",
    "SOURCE_GIT_UNAVAILABLE",
    "SOURCE_GIT_UNTRUSTED",
    "SOURCE_LIMIT_EXCEEDED",
    "SOURCE_UNSUPPORTED_ENTRY",
];

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub(crate) user: (u32, u32),
    pub(crate) path: String,
    pub(crate) limit: u64,
    pub(crate) budget_ms: u64,
}

/// The one frame on the helper's standard input.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Job {
    /// Copy one file beneath descriptor 3.
    File(Request),
    /// Capture the Git workspace at a host path, in an empty network namespace.
    Source(SourceRequest),
    /// Receive verified attachment bytes, then publish them inside descriptor 3.
    Receive(receive::Request),
}

impl Job {
    fn limits(&self) -> ((u32, u32), u64) {
        match self {
            Self::File(request) => (request.user, request.budget_ms.min(FILE_BUDGET_MS)),
            Self::Source(request) => (request.user, request.budget_ms.min(SOURCE_BUDGET_MS)),
            Self::Receive(request) => (request.user, request.budget_ms.min(SOURCE_BUDGET_MS)),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Report {
    Staged { size: u64, sha256: String },
    Captured(Box<CapturedSource>),
    Received,
    Refused(String),
}

/// Run the helper for `request` with the open `workspace` directory.
pub(crate) fn invoke(
    request: &Request,
    workspace: &OwnedFd,
) -> io::Result<(StagedFile, u64, String)> {
    let reservation = Arc::clone(&FILE_STAGES)
        .try_acquire_owned()
        .map_err(|_| refused("SOURCE_CAPTURE_IN_PROGRESS"))?;
    let (report, mut output) = exchange(&Job::File(request.clone()), Some(workspace), reservation)?;
    let Report::Staged { size, sha256 } = report else {
        return Err(access());
    };
    if size > request.limit || output.metadata()?.len() != size {
        return Err(access());
    }
    output.rewind()?;
    Ok((output, size, sha256))
}

/// Start the helper with `job`, give it `workspace` as descriptor 3, wait for it, and
/// give back its report and its output file. A refusal comes back as its code.
fn exchange(
    job: &Job,
    workspace: Option<&OwnedFd>,
    reservation: OwnedSemaphorePermit,
) -> io::Result<(Report, StagedFile)> {
    let encoded = serde_json::to_vec(job).map_err(|_| access())?;
    let budget_ms = job.limits().1;
    if encoded.len() as u64 > FRAME_LIMIT || budget_ms == 0 {
        return Err(access());
    }
    let mut input = unnamed_output()?;
    input.write_all(&encoded)?;
    input.rewind()?;
    let output = unnamed_output()?;
    let mut report_file = unnamed_output()?;
    let mut child = spawn(
        workspace,
        input,
        &output,
        report_file.try_clone()?,
        matches!(job, Job::Source(_)),
    )?;
    let status = match wait::finish(
        &mut child,
        Duration::from_millis(budget_ms + WAIT_MARGIN_MS),
    ) {
        Ok(status) => status,
        Err(error) => {
            drop(output);
            wait::retain_until_exit(child, reservation);
            return Err(error);
        }
    };
    report_file.rewind()?;
    let mut report = Vec::new();
    report_file.take(FRAME_LIMIT + 1).read_to_end(&mut report)?;
    if report.len() as u64 > FRAME_LIMIT {
        return Err(access());
    }
    Ok((
        read_report(job, status, &report)?,
        StagedFile::new(output, reservation),
    ))
}

fn read_report(job: &Job, status: ExitStatus, report: &[u8]) -> io::Result<Report> {
    match serde_json::from_slice(report) {
        Ok(Report::Refused(code)) => Err(known(&code)),
        Ok(report) if status.success() => Ok(report),
        _ if matches!(job, Job::Source(_)) && status.signal() == Some(libc::SIGABRT) => {
            Err(refused("SOURCE_CAPTURE_HELPER_ABORTED"))
        }
        _ => Err(access()),
    }
}

/// Start the helper as the leader of a new process group. `isolate` gives it a new,
/// empty network namespace (only `lo`, down) while it still runs as root.
fn spawn(
    workspace: Option<&OwnedFd>,
    input: File,
    output: &File,
    report: File,
    isolate: bool,
) -> io::Result<Child> {
    let raw = workspace.map(AsRawFd::as_raw_fd);
    if raw.is_some_and(|raw| raw <= 2) {
        return Err(access());
    }
    let mut command = Command::new("/proc/self/exe");
    command
        .arg(SUBCOMMAND)
        .env_clear()
        .current_dir("/")
        .process_group(0)
        .stdin(Stdio::from(input))
        .stdout(output.try_clone()?)
        .stderr(Stdio::from(report));
    // SAFETY: the forked child uses only system calls on its own state.
    unsafe { command.pre_exec(move || prepare(raw, isolate)) };
    command.spawn()
}

fn prepare(raw: Option<i32>, isolate: bool) -> io::Result<()> {
    if isolate {
        memory::limit()?;
        // SAFETY: unshare is async-signal-safe and changes only this child's namespace.
        if unsafe { libc::unshare(libc::CLONE_NEWNET) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    raw.map_or(Ok(()), inherit)
}

/// Make the workspace descriptor descriptor 3 of the child, without close-on-exec.
fn inherit(raw: i32) -> io::Result<()> {
    // SAFETY: both calls are async-signal-safe and change only the child's descriptors.
    let result = unsafe {
        if raw == WORKSPACE_FD {
            libc::fcntl(raw, libc::F_SETFD, 0)
        } else {
            libc::dup2(raw, WORKSPACE_FD)
        }
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A root-owned, mode 0600 file with no name. The helper writes it through descriptor 1.
fn unnamed_output() -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_TMPFILE | libc::O_EXCL | libc::O_CLOEXEC)
        .open("/tmp")
}

/// The helper entry point. It always writes one report and returns `Ok` when it could.
pub fn run() -> io::Result<()> {
    let report = stage().unwrap_or_else(|error| Report::Refused(code(&error).to_owned()));
    serde_json::to_writer(io::stderr().lock(), &report).map_err(io::Error::other)
}

fn stage() -> io::Result<Report> {
    let mut bytes = Vec::new();
    io::stdin().take(FRAME_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > FRAME_LIMIT {
        return Err(access());
    }
    let job: Job = serde_json::from_slice(&bytes).map_err(|_| access())?;
    let (user, budget_ms) = job.limits();
    let alarm = budget_ms + ALARM_MARGIN_MS;
    // SAFETY: alarm only arms this process's timer. Its SIGALRM ends the helper, and the
    // timer stays across the credential change, so no capability is needed for it.
    unsafe { libc::alarm(u32::try_from(alarm.div_ceil(1000)).unwrap_or(u32::MAX)) };
    drop_privileges(user)?;
    let mut destination = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    match job {
        Job::File(request) => {
            // SAFETY: descriptor 3 is the workspace directory that the root host placed
            // for this process alone; `capture` checks that it is a directory.
            let workspace = unsafe { File::from_raw_fd(WORKSPACE_FD) };
            let (size, sha256) = capture(&request, credential_ids(), &workspace, &mut destination)?;
            Ok(Report::Staged { size, sha256 })
        }
        Job::Source(request) => {
            let captured = source::capture(&request, credential_ids(), &mut destination)?;
            Ok(Report::Captured(Box::new(captured)))
        }
        Job::Receive(request) => receive::run(&request, destination),
    }
}

fn drop_privileges((uid, gid): (u32, u32)) -> io::Result<()> {
    if uid == 0 || gid == 0 {
        return Err(access());
    }
    // SAFETY: the group storage is live; these calls change only this process.
    let changed = unsafe {
        libc::setgroups(1, &gid) == 0
            && libc::setgid(gid) == 0
            && libc::setuid(uid) == 0
            && libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) == 0
    };
    if !changed {
        return Err(access());
    }
    let status = std::fs::read_to_string("/proc/self/status").map_err(|_| access())?;
    let mut groups: [libc::gid_t; 2] = [0; 2];
    // SAFETY: the buffer holds two group IDs, the count that the call is given.
    let count = unsafe { libc::getgroups(2, groups.as_mut_ptr()) };
    let count = usize::try_from(count).map_err(|_| access())?;
    dropped_cleanly(&status, &groups[..count], gid)
}

fn credential_ids() -> [(u32, u32); 3] {
    let (mut user, mut group) = ([0_u32; 3], [0_u32; 3]);
    let ([real, effective, saved], [real_group, effective_group, saved_group]) =
        (&mut user, &mut group);
    // SAFETY: each pointer names live storage for one ID.
    unsafe {
        libc::getresuid(real, effective, saved);
        libc::getresgid(real_group, effective_group, saved_group);
    }
    [0, 1, 2].map(|index| (user[index], group[index]))
}

/// Copy the regular file `request.path` beneath `workspace` into `destination`.
fn capture(
    request: &Request,
    ids: [(u32, u32); 3],
    workspace: &File,
    destination: &mut File,
) -> io::Result<(u64, String)> {
    credentials_match(request.user, ids)?;
    if !workspace.metadata()?.is_dir() {
        return Err(access());
    }
    let relative = selector("", &request.path)?;
    let live = budget(request.budget_ms.min(FILE_BUDGET_MS));
    let resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_MAGICLINKS;
    let flags = libc::O_PATH | libc::O_NOFOLLOW;
    let pinned =
        File::from(open_at(workspace.as_fd(), &relative, flags, resolve).map_err(outside)?);
    let expected = pinned.metadata()?;
    // O_PATH | O_NOFOLLOW pins a final symlink itself; a link never leaves scope.
    if expected.file_type().is_symlink() {
        return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE"));
    }
    if !expected.file_type().is_file() || expected.nlink() != 1 {
        return Err(access());
    }
    if expected.len() > request.limit {
        return Err(refused("FILE_TOO_LARGE"));
    }
    // Open the pinned inode itself: a regular file, so no device driver runs.
    let source = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
        .open(format!("/proc/self/fd/{}", pinned.as_raw_fd()))?;
    copy(&source, &expected, destination, live)
}

fn copy(
    mut source: &File,
    expected: &std::fs::Metadata,
    destination: &mut File,
    live: impl Fn() -> io::Result<()>,
) -> io::Result<(u64, String)> {
    let same = |seen: &std::fs::Metadata| fingerprint(seen) == fingerprint(expected);
    if !same(&source.metadata()?) {
        return Err(refused("SOURCE_CHANGED"));
    }
    let mut context = digest::Context::new(&digest::SHA256);
    let mut chunk = vec![0_u8; CHUNK];
    let mut copied = 0_u64;
    while let read @ 1.. = {
        live()?;
        source.read(&mut chunk)?
    } {
        copied += read as u64;
        if copied > expected.len() {
            return Err(refused("SOURCE_CHANGED"));
        }
        destination.write_all(&chunk[..read])?;
        context.update(&chunk[..read]);
    }
    if copied != expected.len() || !same(&source.metadata()?) {
        return Err(refused("SOURCE_CHANGED"));
    }
    let sha256 = context
        .finish()
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok((copied, sha256))
}

/// The fields that change when a file is written, replaced, linked or has its mode
/// changed: device, inode, size, link count, mode, and modification and change times.
fn fingerprint(seen: &std::fs::Metadata) -> [i128; 9] {
    [
        seen.dev().into(),
        seen.ino().into(),
        seen.len().into(),
        seen.nlink().into(),
        seen.mode().into(),
        seen.mtime().into(),
        seen.mtime_nsec().into(),
        seen.ctime().into(),
        seen.ctime_nsec().into(),
    ]
}

/// A check that fails with `SOURCE_CAPTURE_TIMEOUT` once the job budget has passed.
fn budget(budget_ms: u64) -> impl Fn() -> io::Result<()> {
    let start = Instant::now();
    let budget = Duration::from_millis(budget_ms);
    move || {
        if start.elapsed() < budget {
            Ok(())
        } else {
            Err(refused("SOURCE_CAPTURE_TIMEOUT"))
        }
    }
}

fn outside(error: io::Error) -> io::Error {
    match error.raw_os_error() {
        Some(libc::ELOOP | libc::EXDEV) => refused("SOURCE_PATH_OUTSIDE_SCOPE"),
        _ => error,
    }
}

pub(super) fn code(error: &io::Error) -> &'static str {
    let text = error.to_string();
    CODES
        .into_iter()
        .find(|code| *code == text)
        .unwrap_or(CODES[0])
}

fn known(code: &str) -> io::Error {
    refused(
        CODES
            .into_iter()
            .find(|known| *known == code)
            .unwrap_or(CODES[0]),
    )
}

fn access() -> io::Error {
    refused("FILE_ACCESS_REQUIRED")
}

mod memory;
mod source;
mod wait;

pub(crate) use source::{SourceRequest, invoke_source, reserve_source};

#[cfg(test)]
mod root_tests;
#[cfg(test)]
mod tests;
