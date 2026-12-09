//! The root side's wait for the helper. The helper leads its own process group, so Git
//! and any process it starts are in that group. Root signals the helper through its
//! pidfd and the group while the helper is not reaped: its PID, and so the group ID,
//! cannot name another process until the reap.

use super::{access, refused};
use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    process::{Child, ExitStatus},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::OwnedSemaphorePermit;

/// After the kill, root waits this long for the helper to end before it gives up the
/// reap. A helper that the kernel cannot end in this time stays unreaped, not waited for.
const REAP_LIMIT: Duration = Duration::from_secs(2);

/// A stuck helper still holds its output descriptor after the host's bounded wait.
/// Reap it once it exits and keep its slot charged until then.
pub(super) fn retain_until_exit(mut child: Child, reservation: OwnedSemaphorePermit) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    let pending = Arc::new(Mutex::new(Some((child, reservation))));
    let worker = Arc::clone(&pending);
    let reap = |pending: Arc<Mutex<Option<(Child, OwnedSemaphorePermit)>>>| {
        let (mut child, reservation) = pending.lock().unwrap().take().unwrap();
        if let Err(error) = child.wait()
            && error.raw_os_error() != Some(libc::ECHILD)
        {
            reservation.forget();
        }
    };
    if std::thread::Builder::new()
        .spawn(move || reap(worker))
        .is_err()
    {
        reap(pending);
    }
}

/// Wait at most `limit` for `child` to end, then end its whole process group and reap it.
/// Past `limit` the result is `SOURCE_CAPTURE_TIMEOUT`.
pub(super) fn finish(child: &mut Child, limit: Duration) -> io::Result<ExitStatus> {
    let Ok(pidfd) = pidfd(child) else {
        // Not reaped yet, so the PID still names the helper and its group.
        let _ = child.kill();
        end_group(child);
        let _ = child.try_wait();
        return Err(access());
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
    // An ended helper is a zombie until the reap, so a straggler in its group still ends.
    end_group(child);
    if !ended && !exited(&pidfd, REAP_LIMIT) {
        return Err(refused("SOURCE_CAPTURE_TIMEOUT"));
    }
    let status = child.wait()?;
    if ended {
        Ok(status)
    } else {
        Err(refused("SOURCE_CAPTURE_TIMEOUT"))
    }
}

/// True when the process of `pidfd` ends within `limit`.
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

/// Kill the process group that the unreaped `child` leads.
fn end_group(child: &Child) {
    if let Ok(pgid) = libc::pid_t::try_from(child.id()) {
        // SAFETY: kill has no memory effect; the group ID is the unreaped child's PID.
        unsafe { libc::kill(-pgid, libc::SIGKILL) };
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

#[cfg(test)]
mod tests;
