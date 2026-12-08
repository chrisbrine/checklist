//! Settled whole-system scan of the processes that hold a Darwin socket or
//! pipe endpoint. The Mac machine host and the native launch proofs share it.

use std::{collections::HashSet, fmt, io, mem::MaybeUninit, os::fd::RawFd, time::Duration};

// Darwin sys/proc_info.h socket_fdinfo and pipe_fdinfo layouts, identical on
// both supported architectures. Pipe open flags use kernel FREAD and FWRITE.
const SOCKET_INFO: i32 = 3;
const SOCKET_SIZE: usize = 792;
const SOCKET_HANDLE: usize = 160 / 8;
const SOCKET_KIND: usize = 256 / 8;
const CONNECTED_HANDLE: usize = 264 / 8;
const UNIX_SOCKET: u32 = 3;
const PIPE_INFO: i32 = 6;
const PIPE_SIZE: usize = 184;
const PIPE_HANDLE: usize = 160 / 8;
const PIPE_PEER_HANDLE: usize = 168 / 8;
pub const PIPE_READ: u32 = 1;
pub const PIPE_WRITE: u32 = 2;
const PROC_ALL_PIDS: u32 = 1;
const FIRST_INVENTORY: usize = 4096;
// Above kern.maxproc and kern.maxfilesperproc (245,760 on a current Mac).
const INVENTORY_BOUND: usize = 1 << 18;
// Each later round reads only the processes that started during the round before.
const SETTLE_ROUNDS: usize = 8;
// A provider that starts many children at once can leave a pipe or socket end
// in a sibling child for a moment: Darwin has no atomic close-on-exec flag for
// pipe() or socketpair(), and a fork holds every end until its exec. The waits
// before each later scan total 2.5 s.
const TRANSIENT_WAITS: [Duration; 5] = [
    Duration::from_millis(100),
    Duration::from_millis(200),
    Duration::from_millis(400),
    Duration::from_millis(800),
    Duration::from_millis(1000),
];

/// The kernel handle of one end and the handle of its peer end.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Endpoint(pub u64, pub u64);

impl Endpoint {
    /// The same connection seen from the peer end.
    pub fn reverse(self) -> Self {
        Self(self.1, self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Socket,
    Pipe,
}

pub fn refused(reason: &str) -> io::Error {
    io::Error::other(format!("Mac endpoint ownership refused: {reason}"))
}

/// Each endpoint must be held by its paired process and by no other process.
/// An inventory is only an observation: protected provider isolation must
/// also hold between checks and cover references outside descriptor tables.
pub fn require_settled_holders(kind: Kind, holders: &[(Endpoint, i32)]) -> io::Result<()> {
    let mut table = FdTable::new(INVENTORY_BOUND);
    settle(process_ids, holders, |pid| endpoints(&mut table, kind, pid))
}

/// The settled scan, repeated after each wait while only an extra holder
/// refuses it: the endpoints pass only when a later complete scan finds each
/// one held by its paired process alone. An extra holder that stays refuses.
pub fn require_holders_after_settle_window(
    kind: Kind,
    holders: &[(Endpoint, i32)],
) -> io::Result<()> {
    let mut table = FdTable::new(INVENTORY_BOUND);
    let scan = || settle(process_ids, holders, |pid| endpoints(&mut table, kind, pid));
    without_transient_holders(scan, std::thread::sleep)
}

/// Scan again after each wait while the scan refuses for an extra holder; the
/// last scan decides. Any other refusal returns at once.
fn without_transient_holders(
    mut scan: impl FnMut() -> io::Result<()>,
    mut wait: impl FnMut(Duration),
) -> io::Result<()> {
    for delay in TRANSIENT_WAITS {
        match scan() {
            Err(error) if is_extra_holder(&error) => wait(delay),
            outcome => return outcome,
        }
    }
    scan()
}

fn is_extra_holder(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.is::<ExtraHolder>())
}

/// A process other than the paired holder that holds an endpoint.
#[derive(Debug)]
struct ExtraHolder {
    pid: i32,
    index: usize,
    holder: i32,
}

impl fmt::Display for ExtraHolder {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { pid, index, holder } = self;
        write!(
            formatter,
            "Mac endpoint ownership refused: process {pid} also holds endpoint {index} of process {holder}"
        )
    }
}

impl std::error::Error for ExtraHolder {}

/// Whether this one process holds the endpoint now.
pub fn holds(kind: Kind, pid: i32, endpoint: Endpoint) -> io::Result<bool> {
    let mut table = FdTable::new(INVENTORY_BOUND);
    Ok(endpoints(&mut table, kind, pid)?.contains(&endpoint))
}

/// Read every listed process once, then each process that started during the
/// round before, until a round adds none. A process that exited or became a
/// zombie during the scan holds no descriptor.
fn settle(
    mut list: impl FnMut() -> io::Result<Vec<i32>>,
    holders: &[(Endpoint, i32)],
    mut held: impl FnMut(i32) -> io::Result<Vec<Endpoint>>,
) -> io::Result<()> {
    let mut scanned = HashSet::new();
    let mut observed = vec![false; holders.len()];
    for _ in 0..SETTLE_ROUNDS {
        let fresh: Vec<i32> = list()?
            .into_iter()
            .filter(|pid| scanned.insert(*pid))
            .collect();
        if fresh.is_empty() {
            return match observed.iter().position(|seen| !seen) {
                Some(index) => Err(refused(&format!(
                    "process {} does not hold its endpoint {index}",
                    holders[index].1
                ))),
                None => Ok(()),
            };
        }
        for pid in fresh {
            held(pid)?
                .into_iter()
                .try_for_each(|endpoint| record(holders, &mut observed, pid, endpoint))?;
        }
    }
    Err(refused("the process table did not settle"))
}

fn record(
    holders: &[(Endpoint, i32)],
    observed: &mut [bool],
    pid: i32,
    endpoint: Endpoint,
) -> io::Result<()> {
    for (index, (expected, holder)) in holders.iter().enumerate() {
        if *expected != endpoint {
            continue;
        }
        if *holder != pid {
            let holder = *holder;
            return Err(io::Error::other(ExtraHolder { pid, index, holder }));
        }
        observed[index] = true;
    }
    Ok(())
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

/// The endpoints of one kind that a process holds; none for a process
/// that exited or is a zombie, and none for a descriptor that closed.
fn endpoints(table: &mut FdTable, kind: Kind, pid: i32) -> io::Result<Vec<Endpoint>> {
    let Some(descriptors) = descriptors(table, pid, kind)? else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    for fd in descriptors {
        match endpoint(kind, pid, fd) {
            Ok(endpoint) => found.extend(endpoint),
            Err(errno) => skip_closed(errno, pid, fd)?,
        }
    }
    Ok(found)
}

fn endpoint(kind: Kind, pid: i32, fd: RawFd) -> Result<Option<Endpoint>, i32> {
    match kind {
        Kind::Socket => socket_handles(pid, fd),
        Kind::Pipe => pipe_info(pid, fd).map(|(end, _)| Some(end)),
    }
}

fn skip_closed(errno: i32, pid: i32, fd: RawFd) -> io::Result<()> {
    absent::<()>(errno, || format!("descriptor {fd} of process {pid}")).map(drop)
}

fn descriptors(table: &mut FdTable, pid: i32, kind: Kind) -> io::Result<Option<Vec<RawFd>>> {
    let wanted = match kind {
        Kind::Socket => libc::PROX_FDTYPE_SOCKET,
        Kind::Pipe => libc::PROX_FDTYPE_PIPE,
    } as u32;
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
        let matching = table.records[..count].iter().filter_map(|record| {
            // SAFETY: proc_pidinfo initialized the reported whole records.
            let info = unsafe { record.assume_init() };
            (info.proc_fdtype == wanted).then_some(info.proc_fd)
        });
        return Ok(Some(matching.collect()));
    }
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

/// The handles of a connected Unix socket, None for another socket, or the errno.
pub fn socket_handles(pid: i32, fd: RawFd) -> Result<Option<Endpoint>, i32> {
    let mut info = [0_u64; SOCKET_SIZE / 8];
    let buffer = info.as_mut_ptr().cast();
    // SAFETY: the aligned buffer matches struct socket_fdinfo on Darwin.
    let (size, errno) = with_errno(|| unsafe {
        libc::proc_pidfdinfo(pid, fd, SOCKET_INFO, buffer, SOCKET_SIZE as i32)
    });
    if size != SOCKET_SIZE as i32 {
        return Err(if errno == 0 { libc::EIO } else { errno });
    }
    if info[SOCKET_KIND] as u32 != UNIX_SOCKET {
        return Ok(None);
    }
    let end = Endpoint(info[SOCKET_HANDLE], info[CONNECTED_HANDLE]);
    Ok((end.0 != 0 && end.1 != 0).then_some(end))
}

/// The handles of a pipe end and its PIPE_READ / PIPE_WRITE open flags, or the errno.
pub fn pipe_info(pid: i32, fd: RawFd) -> Result<(Endpoint, u32), i32> {
    let mut info = [0_u64; PIPE_SIZE / 8];
    let buffer = info.as_mut_ptr().cast();
    // SAFETY: the aligned buffer matches struct pipe_fdinfo on Darwin.
    let (size, errno) = with_errno(|| unsafe {
        libc::proc_pidfdinfo(pid, fd, PIPE_INFO, buffer, PIPE_SIZE as i32)
    });
    if size != PIPE_SIZE as i32 {
        return Err(if errno == 0 { libc::EIO } else { errno });
    }
    let end = Endpoint(info[PIPE_HANDLE], info[PIPE_PEER_HANDLE]);
    if end.0 == 0 {
        return Err(libc::EBADF);
    }
    Ok((end, info[0] as u32 & (PIPE_READ | PIPE_WRITE)))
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
