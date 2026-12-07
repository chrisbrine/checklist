use std::{
    collections::HashSet,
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
const FIRST_INVENTORY: usize = 4096;
// Above kern.maxproc and kern.maxfilesperproc (245,760 on a current Mac).
const INVENTORY_BOUND: usize = 1 << 18;
// Each later round reads only the processes that started during the round before.
const SETTLE_ROUNDS: usize = 8;
type Handles = (u64, u64);

fn refused(reason: &str) -> io::Error {
    io::Error::other(format!("Mac endpoint ownership refused: {reason}"))
}

/// The current PID must hold the other end of this exact socket. Darwin's
/// numeric LOCAL_PEERPID alone may outlive the opener's PID generation.
pub(super) fn check_holder(socket: &UnixStream, pid: i32) -> io::Result<()> {
    let own_pid = std::process::id() as i32;
    let (local, remote) = own_handles(own_pid, socket.as_raw_fd())?;
    if !holds(pid, (remote, local), &mut FdTable::new(INVENTORY_BOUND))? {
        return Err(refused("the peer process does not hold the connection"));
    }
    if own_handles(own_pid, socket.as_raw_fd())? != (local, remote) {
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
    let (local, remote) = own_handles(own_pid, fd)?;
    let mut table = FdTable::new(INVENTORY_BOUND);
    require_settled_only_holder(process_ids, pid, |candidate| {
        holds(candidate, (remote, local), &mut table)
    })?;
    if own_handles(own_pid, fd)? != (local, remote) {
        return Err(refused(
            "the accepted connection changed during the inventory",
        ));
    }
    check_holder(socket, pid)
}

/// Read every listed process once, then each process that started during the
/// round before, until a round adds none. A process that exited or became a
/// zombie during the scan holds no descriptor.
fn require_settled_only_holder(
    mut list: impl FnMut() -> io::Result<Vec<i32>>,
    expected: i32,
    mut holds: impl FnMut(i32) -> io::Result<bool>,
) -> io::Result<()> {
    let mut scanned = HashSet::new();
    let mut expected_holds = false;
    for _ in 0..SETTLE_ROUNDS {
        let fresh: Vec<i32> = list()?
            .into_iter()
            .filter(|pid| scanned.insert(*pid))
            .collect();
        if fresh.is_empty() {
            return expected_holds
                .then_some(())
                .ok_or_else(|| refused("the peer process does not hold the connection"));
        }
        expected_holds |= require_only_holder(fresh, expected, &mut holds)?;
    }
    Err(refused("the process table did not settle"))
}

fn require_only_holder(
    pids: Vec<i32>,
    expected: i32,
    holds: &mut impl FnMut(i32) -> io::Result<bool>,
) -> io::Result<bool> {
    let mut expected_holds = false;
    for pid in pids {
        if !holds(pid)? {
            continue;
        }
        if pid != expected {
            return Err(refused("another process holds the connection"));
        }
        expected_holds = true;
    }
    Ok(expected_holds)
}

fn process_ids() -> io::Result<Vec<i32>> {
    let mut length = FIRST_INVENTORY;
    loop {
        let mut pids = vec![0_i32; length];
        let capacity = std::mem::size_of_val(pids.as_slice()) as i32;
        // SAFETY: pids is a writable array of pid_t with capacity bytes.
        let bytes =
            unsafe { libc::proc_listpids(PROC_ALL_PIDS, 0, pids.as_mut_ptr().cast(), capacity) };
        let Some(count) = inventory_count::<i32>(bytes, capacity)? else {
            length = grow(
                length,
                INVENTORY_BOUND,
                "the process list exceeds its bound",
            )?;
            continue;
        };
        pids.truncate(count);
        pids.retain(|&pid| pid > 0); // PID 0 is the kernel, without a user FD table.
        if pids.is_empty() {
            return Err(refused("the process list is empty"));
        }
        pids.sort_unstable();
        pids.dedup();
        return Ok(pids);
    }
}

/// A reusable descriptor-list buffer that grows for a large table.
struct FdTable {
    records: Vec<MaybeUninit<libc::proc_fdinfo>>,
    bound: usize,
}

impl FdTable {
    fn new(bound: usize) -> Self {
        Self::with_length(FIRST_INVENTORY.min(bound), bound)
    }

    fn with_length(length: usize, bound: usize) -> Self {
        Self {
            records: vec![MaybeUninit::uninit(); length],
            bound,
        }
    }
}

/// The socket descriptors of one process, or None for a process that
/// exited or is a zombie and so holds no descriptor.
fn sockets(table: &mut FdTable, pid: i32) -> io::Result<Option<Vec<RawFd>>> {
    loop {
        let capacity = std::mem::size_of_val(table.records.as_slice()) as i32;
        let records = table.records.as_mut_ptr().cast();
        // SAFETY: records is writable for capacity bytes.
        let (bytes, errno) = with_errno(|| unsafe {
            libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, records, capacity)
        });
        if bytes <= 0 && errno != 0 {
            return absent(errno, || format!("the descriptor list of process {pid}"));
        }
        let Some(count) = inventory_count::<libc::proc_fdinfo>(bytes, capacity)? else {
            let length = grow(
                table.records.len(),
                table.bound,
                "a descriptor table exceeds its bound",
            )?;
            table.records.resize(length, MaybeUninit::uninit());
            continue;
        };
        let sockets = table.records[..count].iter().filter_map(|record| {
            // SAFETY: proc_pidinfo initialized the reported whole records.
            let info = unsafe { record.assume_init() };
            (info.proc_fdtype == libc::PROX_FDTYPE_SOCKET as u32).then_some(info.proc_fd)
        });
        return Ok(Some(sockets.collect()));
    }
}

fn holds(pid: i32, endpoint: Handles, table: &mut FdTable) -> io::Result<bool> {
    let Some(sockets) = sockets(table, pid)? else {
        return Ok(false);
    };
    for fd in sockets {
        let handles = match socket_handles(pid, fd) {
            Ok(handles) => handles,
            // The descriptor closed or was reused for another file type.
            Err(errno) => absent(errno, || format!("socket {fd} of process {pid}"))?,
        };
        if handles == Some(endpoint) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// ESRCH, EBADF and ENOTSOCK mean the process or descriptor is gone; any other
/// failure refuses with the operating-system reason.
fn absent<T>(errno: i32, subject: impl FnOnce() -> String) -> io::Result<Option<T>> {
    if matches!(errno, libc::ESRCH | libc::EBADF | libc::ENOTSOCK) {
        return Ok(None);
    }
    let os = io::Error::from_raw_os_error(errno);
    Err(io::Error::new(
        os.kind(),
        refused(&format!("{} is unreadable ({os})", subject())),
    ))
}

fn grow(length: usize, bound: usize, reason: &str) -> io::Result<usize> {
    if length >= bound {
        return Err(refused(reason));
    }
    Ok((length * 2).min(bound))
}

/// The whole records in a kernel inventory, or None when it filled the
/// buffer and may be truncated.
fn inventory_count<T>(bytes: i32, capacity: i32) -> io::Result<Option<usize>> {
    if bytes == capacity {
        return Ok(None);
    }
    if !(0..capacity).contains(&bytes) || !(bytes as usize).is_multiple_of(size_of::<T>()) {
        return Err(refused("a kernel inventory has an invalid size"));
    }
    Ok(Some(bytes as usize / size_of::<T>()))
}

fn own_handles(pid: i32, fd: RawFd) -> io::Result<Handles> {
    socket_handles(pid, fd)
        .ok()
        .flatten()
        .ok_or_else(|| refused("the accepted connection is not a readable connected Unix socket"))
}

/// The handles of a connected Unix socket, None for another socket, or the errno.
fn socket_handles(pid: i32, fd: RawFd) -> Result<Option<Handles>, i32> {
    let mut info = [0_u64; INFO_SIZE / 8];
    let buffer = info.as_mut_ptr().cast();
    // SAFETY: the aligned buffer matches struct socket_fdinfo on Darwin.
    let (size, errno) = with_errno(|| unsafe {
        libc::proc_pidfdinfo(pid, fd, SOCKET_INFO, buffer, INFO_SIZE as i32)
    });
    if size != INFO_SIZE as i32 {
        return Err(if errno == 0 { libc::EIO } else { errno });
    }
    if info[KIND / 8] as u32 != UNIX_KIND {
        return Ok(None);
    }
    let pair = (info[HANDLE / 8], info[CONNECTED_HANDLE / 8]);
    Ok((pair.0 != 0 && pair.1 != 0).then_some(pair))
}

fn with_errno(call: impl FnOnce() -> i32) -> (i32, i32) {
    // SAFETY: errno is thread-local and read directly after the call.
    unsafe {
        let errno = libc::__error();
        *errno = 0;
        let result = call();
        (result, *errno)
    }
}

#[cfg(test)]
mod tests;
