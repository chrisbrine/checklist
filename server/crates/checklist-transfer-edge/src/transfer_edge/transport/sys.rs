use super::Error;
use std::{os::fd::RawFd, time::Duration};

pub(super) const OUTPUT_POLL_MIN: Duration = Duration::from_millis(2);
const OUTPUT_POLL_MAX: Duration = Duration::from_millis(64);
// Linux include/net/tcp_states.h.
pub(super) const TCP_CLOSE: u8 = 7;
pub(super) const TCP_CLOSE_WAIT: u8 = 8;

#[derive(Clone, Copy)]
pub(in crate::transfer_edge) enum Drain {
    Application,
    CloseNotify,
}

pub(super) fn next_output_poll(current: Duration) -> Duration {
    current.saturating_mul(2).min(OUTPUT_POLL_MAX)
}

pub(super) fn set_socket<T>(fd: RawFd, name: libc::c_int, value: &T) -> Result<(), Error> {
    // SAFETY: the borrowed fd is live and the option points to the documented C type.
    let status = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            name,
            std::ptr::from_ref(value).cast(),
            std::mem::size_of::<T>() as libc::socklen_t,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(Error::Unavailable)
    }
}

#[cfg(target_os = "linux")]
pub(super) fn pending(fd: RawFd) -> Result<usize, Error> {
    let mut n: libc::c_int = 0;
    // SAFETY: TIOCOUTQ writes one c_int for this connected TCP socket.
    let status = unsafe { libc::ioctl(fd, libc::TIOCOUTQ, &mut n) };
    if status != 0 || n < 0 {
        return Err(Error::Unavailable);
    }
    Ok(n as usize)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn pending(_: RawFd) -> Result<usize, Error> {
    Err(Error::Unavailable)
}

#[cfg(target_os = "linux")]
pub(super) fn tcp_state(fd: RawFd) -> Result<u8, Error> {
    let mut info = std::mem::MaybeUninit::<libc::tcp_info>::zeroed();
    let mut size = std::mem::size_of::<libc::tcp_info>() as libc::socklen_t;
    // SAFETY: TCP_INFO writes at most size bytes to the aligned, zeroed struct.
    let status = unsafe {
        libc::getsockopt(
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_INFO,
            info.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != 0 || size == 0 {
        return Err(Error::Unavailable);
    }
    // SAFETY: the allocation began initialized to zero and Linux wrote tcpi_state.
    Ok(unsafe { info.assume_init() }.tcpi_state)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn tcp_state(_: RawFd) -> Result<u8, Error> {
    Err(Error::Unavailable)
}

pub(super) fn require_drain(state: u8, drain: Drain) -> Result<(), Error> {
    // A local client can close before its kernel acknowledges the TLS alert.
    // Once application output is drained, abort the lingering alert on peer FIN.
    if state == TCP_CLOSE || (state == TCP_CLOSE_WAIT && matches!(drain, Drain::CloseNotify)) {
        return Err(Error::Closed);
    }
    Ok(())
}
