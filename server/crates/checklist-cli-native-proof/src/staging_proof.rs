//! Pure container staging selector, credential-drop verification, and bounded pidfd wait helpers.

use std::io;
#[cfg(target_os = "linux")]
use std::{
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    process::{Child, ExitStatus},
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
const REAP_LIMIT: Duration = Duration::from_secs(2);

pub fn selector(workspace: &str, path: &str) -> io::Result<String> {
    let relative = if path.starts_with('/') {
        path.strip_prefix(workspace.trim_end_matches('/'))
            .and_then(|rest| rest.strip_prefix('/'))
            .ok_or_else(|| io::Error::other("SOURCE_PATH_OUTSIDE_SCOPE"))?
    } else {
        path
    };
    if relative.is_empty()
        || relative.len() > 1024
        || relative.contains(['\\', ':'])
        || relative.chars().any(char::is_control)
        || relative
            .split('/')
            .any(|part| matches!(part, "" | "." | "..") || part.eq_ignore_ascii_case(".git"))
    {
        return Err(io::Error::other("SOURCE_PATH_OUTSIDE_SCOPE"));
    }
    Ok(relative.to_owned())
}

pub fn credentials_match(user: (u32, u32), ids: [(u32, u32); 3]) -> io::Result<()> {
    if user.0 == 0 || user.1 == 0 || ids != [user; 3] {
        return Err(io::Error::other("FILE_ACCESS_REQUIRED"));
    }
    Ok(())
}

pub fn dropped_cleanly(status: &str, groups: &[u32], gid: u32) -> io::Result<()> {
    let empty = |name: &str| {
        let values: Vec<_> = status
            .lines()
            .filter_map(|line| line.strip_prefix(name))
            .map(|value| u64::from_str_radix(value.trim(), 16))
            .collect();
        values == [Ok(0)]
    };
    if !["CapPrm:", "CapEff:", "CapAmb:"].into_iter().all(empty) || groups != [gid] {
        return Err(io::Error::other("FILE_ACCESS_REQUIRED"));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn finish_child_group(child: &mut Child, limit: Duration) -> io::Result<ExitStatus> {
    let Ok(pidfd) = open_pidfd(child) else {
        let _ = child.kill();
        end_group(child);
        let _ = child.try_wait();
        return Err(io::Error::other("FILE_ACCESS_REQUIRED"));
    };
    let ended = exited(&pidfd, limit);
    if !ended {
        // SAFETY: the pidfd names this child alone; the call has no other effect.
        unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                pidfd.as_raw_fd(),
                libc::SIGKILL,
                0,
                0,
            )
        };
    }
    end_group(child);
    if !ended && !exited(&pidfd, REAP_LIMIT) {
        return Err(io::Error::other("SOURCE_CAPTURE_TIMEOUT"));
    }
    let status = child.wait()?;
    if ended {
        Ok(status)
    } else {
        Err(io::Error::other("SOURCE_CAPTURE_TIMEOUT"))
    }
}

#[cfg(target_os = "linux")]
fn exited(pidfd: &OwnedFd, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let mut ready = libc::pollfd {
            fd: pidfd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let millis = i32::try_from(left.as_millis()).unwrap_or(i32::MAX);
        // SAFETY: one live pollfd for the call.
        match unsafe { libc::poll(&mut ready, 1, millis) } {
            1.. => return true,
            _ if left.is_zero() => return false,
            0 => {}
            _ if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted => {}
            _ => return false,
        }
    }
}

#[cfg(target_os = "linux")]
fn end_group(child: &Child) {
    if let Ok(pgid) = libc::pid_t::try_from(child.id()) {
        // SAFETY: kill has no memory effect; the group ID is the unreaped child's PID.
        unsafe { libc::kill(-pgid, libc::SIGKILL) };
    }
}

#[cfg(target_os = "linux")]
fn open_pidfd(child: &Child) -> io::Result<OwnedFd> {
    let pid =
        libc::pid_t::try_from(child.id()).map_err(|_| io::Error::other("FILE_ACCESS_REQUIRED"))?;
    // SAFETY: the child is not reaped yet, so `pid` still names it.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    let fd = i32::try_from(fd).map_err(|_| io::Error::other("FILE_ACCESS_REQUIRED"))?;
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: pidfd_open returned a new descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}
