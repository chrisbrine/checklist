use std::{
    io,
    mem::MaybeUninit,
    os::fd::{AsRawFd, RawFd},
};
use tokio::net::UnixStream;

// Darwin sys/proc_info.h socket_fdinfo layout, identical on both supported architectures.
const SOCKET_INFO: i32 = 3;
const INFO_SIZE: usize = 792;
const HANDLE: usize = 160;
const KIND: usize = 256;
const CONNECTED_HANDLE: usize = 264;
const UNIX_KIND: u32 = 3;
const PROC_ALL_PIDS: u32 = 1;
const INVENTORY_LIMIT: usize = 4096;
type Handles = (u64, u64);

fn unavailable() -> io::Error {
    io::Error::other("Mac workload endpoint ownership unavailable")
}

/// The current PID must hold the other end of this exact socket. Darwin's
/// numeric LOCAL_PEERPID alone may outlive the opener's PID generation.
pub(super) fn check_holder(socket: &UnixStream, pid: i32) -> io::Result<()> {
    let own_pid = std::process::id() as i32;
    let (local, remote) = handles(own_pid, socket.as_raw_fd())?.ok_or_else(unavailable)?;
    let mut descriptors = vec![MaybeUninit::uninit(); INVENTORY_LIMIT];
    if holds(pid, (remote, local), &mut descriptors)?
        && handles(own_pid, socket.as_raw_fd())? == Some((local, remote))
    {
        Ok(())
    } else {
        Err(unavailable())
    }
}

/// An inventory is only an observation. Protected provider isolation must
/// also hold between checks and cover endpoint references outside FD tables.
pub(super) fn check_exclusive_holder(socket: &UnixStream, pid: i32) -> io::Result<()> {
    // SAFETY: geteuid reads the current process credentials.
    if unsafe { libc::geteuid() } != 0 {
        return Err(unavailable());
    }
    let own_pid = std::process::id() as i32;
    let fd = socket.as_raw_fd();
    let (local, remote) = handles(own_pid, fd)?.ok_or_else(unavailable)?;
    let pids = process_ids()?;
    let mut descriptors = vec![MaybeUninit::uninit(); INVENTORY_LIMIT];
    require_only_holder(pids.iter().copied(), pid, |candidate| {
        holds(candidate, (remote, local), &mut descriptors)
    })?;
    if pids != process_ids()? || handles(own_pid, fd)? != Some((local, remote)) {
        return Err(unavailable());
    }
    check_holder(socket, pid)
}

fn process_ids() -> io::Result<Vec<i32>> {
    let mut pids = vec![0_i32; INVENTORY_LIMIT];
    let capacity = std::mem::size_of_val(pids.as_slice()) as i32;
    // SAFETY: pids is a writable array of pid_t with capacity bytes.
    let bytes =
        unsafe { libc::proc_listpids(PROC_ALL_PIDS, 0, pids.as_mut_ptr().cast(), capacity) };
    let count = inventory_count::<i32>(bytes, capacity)?;
    if count == 0 {
        return Err(unavailable());
    }
    pids.truncate(count);
    pids.retain(|&pid| pid > 0); // PID 0 is the kernel, without a user FD table.
    pids.sort_unstable();
    pids.dedup();
    Ok(pids)
}

fn require_only_holder(
    pids: impl IntoIterator<Item = i32>,
    expected: i32,
    mut holds: impl FnMut(i32) -> io::Result<bool>,
) -> io::Result<()> {
    let mut pinned_holds = false;
    for pid in pids {
        if !holds(pid)? {
            continue;
        }
        if pid != expected {
            return Err(unavailable());
        }
        pinned_holds = true;
    }
    pinned_holds.then_some(()).ok_or_else(unavailable)
}

fn holds(
    pid: i32,
    endpoint: Handles,
    descriptors: &mut [MaybeUninit<libc::proc_fdinfo>],
) -> io::Result<bool> {
    let capacity = std::mem::size_of_val(descriptors) as i32;
    // SAFETY: errno is thread-local and descriptors has capacity bytes.
    let (bytes, errno) = unsafe {
        let errno = libc::__error();
        *errno = 0;
        let bytes = libc::proc_pidinfo(
            pid,
            libc::PROC_PIDLISTFDS,
            0,
            descriptors.as_mut_ptr().cast(),
            capacity,
        );
        (bytes, *errno)
    };
    if bytes == 0 && errno != 0 {
        return Err(io::Error::from_raw_os_error(errno));
    }
    let count = inventory_count::<libc::proc_fdinfo>(bytes, capacity)?;
    let mut found = false;
    for info in &descriptors[..count] {
        // SAFETY: proc_pidinfo initialized the reported whole records.
        let info = unsafe { info.assume_init() };
        if info.proc_fdtype == libc::PROX_FDTYPE_SOCKET as u32 {
            found |= handles(pid, info.proc_fd)? == Some(endpoint);
        }
    }
    Ok(found)
}

fn inventory_count<T>(bytes: i32, capacity: i32) -> io::Result<usize> {
    if !(0..capacity).contains(&bytes) || !(bytes as usize).is_multiple_of(size_of::<T>()) {
        return Err(unavailable());
    }
    Ok(bytes as usize / size_of::<T>())
}

fn handles(pid: i32, fd: RawFd) -> io::Result<Option<Handles>> {
    let mut info = [0_u64; INFO_SIZE / 8];
    // SAFETY: the aligned buffer matches struct socket_fdinfo on Darwin.
    let size = unsafe {
        libc::proc_pidfdinfo(
            pid,
            fd,
            SOCKET_INFO,
            info.as_mut_ptr().cast(),
            INFO_SIZE as i32,
        )
    };
    if size != INFO_SIZE as i32 {
        return Err(unavailable());
    }
    if info[KIND / 8] as u32 != UNIX_KIND {
        return Ok(None);
    }
    let pair = (info[HANDLE / 8], info[CONNECTED_HANDLE / 8]);
    Ok((pair.0 != 0 && pair.1 != 0).then_some(pair))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_supervisor_inventory_requires_the_pinned_holder() {
        assert!(require_only_holder([4, 6], 6, |pid| Ok(pid == 6)).is_ok());
        assert!(require_only_holder([4, 6], 6, |_| Ok(false)).is_err());
        assert!(require_only_holder([4, 6], 6, |pid| Ok(pid == 4)).is_err());
    }

    #[test]
    fn mac_supervisor_inventory_refuses_two_holders_in_either_order() {
        // Model the same endpoint in two tables while the original peer remains live.
        for pids in [[4, 6], [6, 4]] {
            assert!(require_only_holder(pids, 4, |_| Ok(true)).is_err());
        }
    }

    #[test]
    fn mac_supervisor_inventory_refuses_a_partial_or_failed_read() {
        assert!(
            require_only_holder([4, 6], 4, |pid| if pid == 4 {
                Ok(true)
            } else {
                Err(unavailable())
            })
            .is_err()
        );
        assert!(inventory_count::<i32>(16, 16).is_err());
        assert!(inventory_count::<i32>(7, 16).is_err());
        assert!(inventory_count::<i32>(-1, 16).is_err());
    }

    #[tokio::test]
    async fn mac_supervisor_kernel_requires_reciprocal_socket_holder() {
        let pid = std::process::id() as i32;
        let (a, b) = UnixStream::pair().unwrap();
        assert!(check_holder(&a, pid).is_ok());
        assert!(check_holder(&a, 0).is_err());
        drop(b);
        assert!(check_holder(&a, pid).is_err());
    }
}
