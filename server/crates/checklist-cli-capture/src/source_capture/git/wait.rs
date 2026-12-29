//! Event-driven child waiting for host Git using Linux `pidfd_open` + `poll` (CL-994).

use super::super::paths::refused;
use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    process::{Child, ExitStatus},
    thread,
    time::{Duration, Instant},
};

const GIT_TIME: Duration = Duration::from_secs(60);

pub(super) fn wait_for_git(child: &mut Child) -> io::Result<ExitStatus> {
    let deadline = Instant::now() + GIT_TIME;
    if let Some(pidfd) = open_pidfd(child.id()) {
        return wait_with_pidfd(child, pidfd, deadline);
    }
    wait_fallback(child, deadline)
}

fn open_pidfd(pid: u32) -> Option<OwnedFd> {
    // SAFETY: SYS_pidfd_open takes a live child PID and flags=0 and returns a new fd or -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0 as libc::c_uint) };
    // SAFETY: a non-negative return is a newly created owned file descriptor.
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

fn wait_with_pidfd(child: &mut Child, pidfd: OwnedFd, deadline: Instant) -> io::Result<ExitStatus> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return kill_and_fail(child);
        }
        let timeout_ms = i32::try_from(remaining.as_millis().clamp(1, i32::MAX as u128))
            .unwrap_or(i32::MAX);
        let mut pfd = libc::pollfd {
            fd: pidfd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` points to one live `pollfd` for the duration of the syscall.
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if rc > 0 {
            return child.wait().map_err(|_| refused("SOURCE_GIT_FAILED"));
        }
        if rc < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return kill_and_fail(child);
    }
}

fn wait_fallback(child: &mut Child, deadline: Instant) -> io::Result<ExitStatus> {
    let mut backoff = Duration::from_micros(200);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if Instant::now() < deadline => {
                thread::sleep(backoff);
                backoff = (backoff * 2).min(Duration::from_millis(20));
            }
            _ => return kill_and_fail(child),
        }
    }
}

fn kill_and_fail(child: &mut Child) -> io::Result<ExitStatus> {
    let _ = child.kill();
    let _ = child.wait();
    Err(refused("SOURCE_GIT_FAILED"))
}
