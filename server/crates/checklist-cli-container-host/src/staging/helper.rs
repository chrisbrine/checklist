//! The helper process: the root host starts it, and it reads as the provider's user.
//!
//! Descriptors: 0 is the request from the root host, 1 is the unnamed output file,
//! 2 is the report, and 3 is the workspace directory inside the container root. The
//! helper drops to the requested user before it touches descriptor 3. The credential
//! change makes the process non-dumpable, so no other process of that user can trace it
//! or take its descriptors; `PR_SET_DUMPABLE` keeps that state explicit.

use super::{SUBCOMMAND, credentials_match, dropped_cleanly, refused, selector};
use crate::contained::open_at;
use ring::digest;
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, Write},
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
        unix::{fs::MetadataExt, fs::OpenOptionsExt, process::CommandExt},
    },
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

const FRAME_LIMIT: u64 = 8 * 1024;
const WORKSPACE_FD: i32 = 3;
const BUDGET_CAP_MS: u64 = 46_000;
/// The helper's own alarm ends it this long after its budget.
const ALARM_MARGIN_MS: u64 = 1_000;
/// The root host waits this long after the budget, then kills and reaps the helper.
const WAIT_MARGIN_MS: u64 = 5_000;
const CHUNK: usize = 64 * 1024;
/// The codes that the helper may report. Any other failure is `FILE_ACCESS_REQUIRED`.
const CODES: [&str; 5] = [
    "FILE_ACCESS_REQUIRED",
    "FILE_TOO_LARGE",
    "SOURCE_CHANGED",
    "SOURCE_PATH_OUTSIDE_SCOPE",
    "SOURCE_CAPTURE_TIMEOUT",
];

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub(crate) user: (u32, u32),
    pub(crate) path: String,
    pub(crate) limit: u64,
    pub(crate) budget_ms: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Report {
    Staged { size: u64, sha256: String },
    Refused(String),
}

/// Run the helper for `request` with the open `workspace` directory.
pub(crate) fn invoke(request: &Request, workspace: &OwnedFd) -> io::Result<(File, u64, String)> {
    let encoded = serde_json::to_vec(request).map_err(|_| access())?;
    if encoded.len() as u64 > FRAME_LIMIT || request.budget_ms == 0 {
        return Err(access());
    }
    let mut output = unnamed_output()?;
    let mut child = spawn(workspace, &output)?;
    let sent = match child.stdin.take() {
        Some(mut stdin) => stdin.write_all(&encoded),
        None => Err(access()),
    };
    if let Err(error) = sent {
        stop(&mut child);
        return Err(error);
    }
    let budget = request.budget_ms.min(BUDGET_CAP_MS) + WAIT_MARGIN_MS;
    let status = wait(&mut child, Duration::from_millis(budget))?;
    let mut report = Vec::new();
    if let Some(stderr) = child.stderr.take() {
        stderr.take(FRAME_LIMIT).read_to_end(&mut report)?;
    }
    let (size, sha256) = match serde_json::from_slice(&report) {
        Ok(Report::Staged { size, sha256 }) if status.success() => (size, sha256),
        Ok(Report::Refused(code)) => return Err(known(&code)),
        _ => return Err(access()),
    };
    if size > request.limit || output.metadata()?.len() != size {
        return Err(access());
    }
    output.rewind()?;
    Ok((output, size, sha256))
}

/// Wait at most `limit` for `child` to end. Past it, kill and reap the child and refuse
/// with `SOURCE_CAPTURE_TIMEOUT`. A pidfd names this child alone, so no PID is reused.
fn wait(child: &mut Child, limit: Duration) -> io::Result<ExitStatus> {
    let deadline = Instant::now() + limit;
    let pidfd = match pidfd(child) {
        Ok(pidfd) => pidfd,
        Err(_) => return Err(stopped(child, access())),
    };
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let mut ready = libc::pollfd {
            fd: pidfd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let millis = i32::try_from(left.as_millis().max(1)).unwrap_or(i32::MAX);
        // SAFETY: one live pollfd for the call.
        match unsafe { libc::poll(&mut ready, 1, millis) } {
            1.. => return child.wait(),
            0 => return Err(stopped(child, refused("SOURCE_CAPTURE_TIMEOUT"))),
            _ if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted => {}
            _ => return Err(stopped(child, access())),
        }
    }
}

fn pidfd(child: &Child) -> io::Result<OwnedFd> {
    let pid = libc::pid_t::try_from(child.id()).map_err(|_| access())?;
    // SAFETY: the child is not reaped yet, so `pid` still names it.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    let fd = i32::try_from(fd).map_err(|_| access())?;
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: pidfd_open returned a new descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Kill and reap `child`, then give back `error`.
fn stopped(child: &mut Child, error: io::Error) -> io::Error {
    stop(child);
    error
}

fn stop(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn spawn(workspace: &OwnedFd, output: &File) -> io::Result<Child> {
    let raw = workspace.as_raw_fd();
    if raw <= 2 {
        return Err(access());
    }
    let mut command = Command::new("/proc/self/exe");
    command
        .arg(SUBCOMMAND)
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(output.try_clone()?)
        .stderr(Stdio::piped());
    // SAFETY: the forked child calls only fcntl or dup2 on its own descriptor table.
    unsafe { command.pre_exec(move || inherit(raw)) };
    command.spawn()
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
    let report = match stage() {
        Ok((size, sha256)) => Report::Staged { size, sha256 },
        Err(error) => Report::Refused(code(&error).to_owned()),
    };
    serde_json::to_writer(io::stderr().lock(), &report).map_err(io::Error::other)
}

fn stage() -> io::Result<(u64, String)> {
    let mut bytes = Vec::new();
    io::stdin().take(FRAME_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > FRAME_LIMIT {
        return Err(access());
    }
    let request: Request = serde_json::from_slice(&bytes).map_err(|_| access())?;
    let alarm = request.budget_ms.min(BUDGET_CAP_MS) + ALARM_MARGIN_MS;
    // SAFETY: alarm only arms this process's timer. Its SIGALRM ends the helper, and the
    // timer stays across the credential change, so no capability is needed for it.
    unsafe { libc::alarm(u32::try_from(alarm.div_ceil(1000)).unwrap_or(u32::MAX)) };
    drop_privileges(request.user)?;
    // SAFETY: descriptor 3 is the workspace directory that the root host placed for this
    // process alone; `capture` checks that it is a directory.
    let workspace = unsafe { File::from_raw_fd(WORKSPACE_FD) };
    let mut destination = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    capture(&request, credential_ids(), &workspace, &mut destination)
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
    let start = Instant::now();
    let budget = Duration::from_millis(request.budget_ms.min(BUDGET_CAP_MS));
    let live = || {
        if start.elapsed() < budget {
            Ok(())
        } else {
            Err(refused("SOURCE_CAPTURE_TIMEOUT"))
        }
    };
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

fn outside(error: io::Error) -> io::Error {
    match error.raw_os_error() {
        Some(libc::ELOOP | libc::EXDEV) => refused("SOURCE_PATH_OUTSIDE_SCOPE"),
        _ => error,
    }
}

fn code(error: &io::Error) -> &'static str {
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

#[cfg(test)]
mod root_tests;
#[cfg(test)]
mod tests;
