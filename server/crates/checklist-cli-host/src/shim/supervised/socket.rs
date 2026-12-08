use checklist_cli_native_proof::macos::holders::{
    Endpoint, Kind, holds, refused, require_settled_holders, socket_handles,
};
use std::{
    io,
    os::fd::{AsRawFd, RawFd},
};
use tokio::net::UnixStream;

/// The current PID must hold the other end of this exact socket. Darwin's
/// numeric LOCAL_PEERPID alone may outlive the opener's PID generation.
pub(super) fn check_holder(socket: &UnixStream, pid: i32) -> io::Result<()> {
    let own_pid = std::process::id() as i32;
    let own = own_handles(own_pid, socket.as_raw_fd())?;
    if !holds(Kind::Socket, pid, own.reverse())? {
        return Err(refused("the peer process does not hold the connection"));
    }
    if own_handles(own_pid, socket.as_raw_fd())? != own {
        return Err(refused("the accepted connection changed"));
    }
    Ok(())
}

/// An inventory is only an observation. Protected provider isolation must
/// also hold between checks and cover endpoint references outside FD tables.
pub(super) fn check_exclusive_holder(socket: &UnixStream, pid: i32) -> io::Result<()> {
    // SAFETY: geteuid reads the current process credentials.
    if unsafe { libc::geteuid() } != 0 {
        return Err(refused("the endpoint inventory requires root"));
    }
    let own_pid = std::process::id() as i32;
    let fd = socket.as_raw_fd();
    let own = own_handles(own_pid, fd)?;
    require_settled_holders(Kind::Socket, &[(own.reverse(), pid)])?;
    if own_handles(own_pid, fd)? != own {
        return Err(refused(
            "the accepted connection changed during the inventory",
        ));
    }
    check_holder(socket, pid)
}

fn own_handles(pid: i32, fd: RawFd) -> io::Result<Endpoint> {
    socket_handles(pid, fd)
        .ok()
        .flatten()
        .ok_or_else(|| refused("the accepted connection is not a readable connected Unix socket"))
}

#[cfg(test)]
mod tests;
