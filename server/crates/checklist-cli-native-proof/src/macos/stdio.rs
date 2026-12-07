use std::{mem::MaybeUninit, os::fd::RawFd};

// Darwin socket_fdinfo, sys/proc_info.h.
const SOCKET_WORDS: usize = 792 / 8;
const SOCKET_HANDLE: usize = 160 / 8;
const SOCKET_KIND: usize = 256 / 8;
const CONNECTED_HANDLE: usize = 264 / 8;
const UNIX_SOCKET: u32 = 3;
// Darwin pipe_fdinfo, sys/proc_info.h. Open flags use kernel FREAD and FWRITE.
const PIPE_WORDS: usize = 184 / 8;
const PIPE_HANDLE: usize = 160 / 8;
const PIPE_PEER_HANDLE: usize = 168 / 8;
const PIPE_INFO: i32 = 6;
const PIPE_READ: u32 = 1;
const PIPE_WRITE: u32 = 2;
const PROCESSES_LIMIT: usize = 4096;
const FD_LIMIT: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Endpoint(u64, u64);

#[derive(Clone, Copy)]
pub enum Transport {
    Socket,
    Pipe,
}

impl Transport {
    fn fd_type(self) -> u32 {
        match self {
            Self::Socket => libc::PROX_FDTYPE_SOCKET as u32,
            Self::Pipe => libc::PROX_FDTYPE_PIPE as u32,
        }
    }

    fn endpoint(self, pid: i32, fd: RawFd) -> Option<Option<Endpoint>> {
        match self {
            Self::Socket => socket(pid, fd),
            Self::Pipe => pipe(pid, fd).map(|(endpoint, _)| Some(endpoint)),
        }
    }
}

/// Both shim stdio endpoints pinned to their exclusive reciprocal provider holders.
#[derive(Clone, PartialEq, Eq)]
pub struct Stdio([Endpoint; 2]);

impl Stdio {
    pub fn observe(shim: u32, worker: u32, transport: Transport) -> Option<Self> {
        let shim = i32::try_from(shim).ok()?;
        let worker = i32::try_from(worker).ok()?;
        if shim <= 1 || worker <= 1 || shim == worker {
            return None;
        }
        let ends = stdio_endpoints(shim, transport)?;
        let [input, output] = ends;
        let endpoints = [input, output, reverse(input), reverse(output)];
        let expected = [shim, shim, worker, worker];
        check_inventory(&endpoints, &expected, transport)?;
        (stdio_endpoints(shim, transport)? == ends).then_some(Self(ends))
    }
}

/// The supervisor's private read descriptor and its provider's stdout writer.
#[derive(PartialEq, Eq)]
pub struct OutputPipe(Endpoint);

impl OutputPipe {
    pub fn observe(reader: RawFd, worker: u32) -> Option<Self> {
        let supervisor = i32::try_from(std::process::id()).ok()?;
        let worker = i32::try_from(worker).ok()?;
        if worker <= 1 || worker == supervisor {
            return None;
        }
        let observe = || {
            let (input, read) = pipe(supervisor, reader)?;
            let (output, write) = pipe(worker, libc::STDOUT_FILENO)?;
            (input == reverse(output) && (read, write) == (PIPE_READ, PIPE_WRITE)).then_some(input)
        };
        let input = observe()?;
        let endpoints = [input, reverse(input)];
        check_inventory(&endpoints, &[supervisor, worker], Transport::Pipe)?;
        (observe()? == input).then_some(Self(input))
    }
}

fn reverse(Endpoint(local, peer): Endpoint) -> Endpoint {
    Endpoint(peer, local)
}

fn check_inventory<const N: usize>(
    endpoints: &[Endpoint; N],
    expected: &[i32; N],
    transport: Transport,
) -> Option<()> {
    let pids = processes()?;
    let mut inventory = vec![MaybeUninit::uninit(); FD_LIMIT];
    require_holders(&pids, endpoints, expected, |pid, inspect| {
        scan_endpoints(pid, &mut inventory, transport, inspect)
    })?;
    (processes()? == pids).then_some(())
}

fn stdio_endpoints(shim: i32, transport: Transport) -> Option<[Endpoint; 2]> {
    let (input, output) = match transport {
        Transport::Socket => (
            socket(shim, libc::STDIN_FILENO)??,
            socket(shim, libc::STDOUT_FILENO)??,
        ),
        Transport::Pipe => {
            let (input, read) = pipe(shim, libc::STDIN_FILENO)?;
            let (output, write) = pipe(shim, libc::STDOUT_FILENO)?;
            if (read, write) != (PIPE_READ, PIPE_WRITE) {
                return None;
            }
            (input, output)
        }
    };
    (input.0 != output.0 && input.1 != output.1 && input.0 != output.1 && input.1 != output.0)
        .then_some([input, output])
}

fn require_holders<const N: usize>(
    pids: &[i32],
    endpoints: &[Endpoint; N],
    expected: &[i32; N],
    mut scan: impl FnMut(i32, &mut dyn FnMut(Endpoint) -> Option<()>) -> Option<()>,
) -> Option<()> {
    let mut observed = [false; N];
    let mut observe = |pid, current| {
        if let Some(index) = endpoints.iter().position(|endpoint| *endpoint == current) {
            (pid == expected[index]).then_some(())?;
            observed[index] = true;
        }
        Some(())
    };
    for &pid in pids {
        scan(pid, &mut |current| observe(pid, current))?;
    }
    observed.into_iter().all(|found| found).then_some(())
}

fn processes() -> Option<Vec<i32>> {
    let mut pids = vec![0_i32; PROCESSES_LIMIT];
    let capacity = i32::try_from(size_of_val(pids.as_slice())).ok()?;
    // SAFETY: proc_listpids receives a live buffer of capacity bytes.
    let bytes = unsafe { libc::proc_listpids(1, 0, pids.as_mut_ptr().cast(), capacity) };
    pids.truncate(record_count::<i32>(bytes, capacity)?);
    pids.retain(|&pid| pid > 0);
    pids.sort_unstable();
    Some(pids)
}

fn scan_endpoints(
    pid: i32,
    inventory: &mut [MaybeUninit<libc::proc_fdinfo>],
    transport: Transport,
    inspect: &mut dyn FnMut(Endpoint) -> Option<()>,
) -> Option<()> {
    let capacity = i32::try_from(size_of_val(inventory)).ok()?;
    // SAFETY: errno is thread-local and the kernel may write capacity bytes.
    let (bytes, error) = unsafe {
        let errno = libc::__error();
        *errno = 0;
        let bytes = libc::proc_pidinfo(
            pid,
            libc::PROC_PIDLISTFDS,
            0,
            inventory.as_mut_ptr().cast(),
            capacity,
        );
        (bytes, *errno)
    };
    if bytes == 0 && error != 0 {
        return None;
    }
    for raw in &inventory[..record_count::<libc::proc_fdinfo>(bytes, capacity)?] {
        // SAFETY: proc_pidinfo returned the complete record.
        let fd = unsafe { raw.assume_init_ref() };
        if fd.proc_fdtype == transport.fd_type()
            && let Some(endpoint) = transport.endpoint(pid, fd.proc_fd)?
        {
            inspect(endpoint)?;
        }
    }
    Some(())
}

fn record_count<T>(bytes: i32, capacity: i32) -> Option<usize> {
    let bytes = usize::try_from(bytes).ok()?;
    (bytes < capacity as usize && bytes.is_multiple_of(size_of::<T>()))
        .then_some(bytes / size_of::<T>())
}

fn socket(pid: i32, fd: RawFd) -> Option<Option<Endpoint>> {
    let mut data = [0_u64; SOCKET_WORDS];
    let size = size_of_val(&data) as i32;
    // SAFETY: the aligned output matches the Darwin socket_fdinfo size.
    let bytes = unsafe { libc::proc_pidfdinfo(pid, fd, 3, data.as_mut_ptr().cast(), size) };
    if bytes != size {
        return None;
    }
    let (local, peer) = (data[SOCKET_HANDLE], data[CONNECTED_HANDLE]);
    Some(
        (data[SOCKET_KIND] as u32 == UNIX_SOCKET && local != 0 && peer != 0)
            .then_some(Endpoint(local, peer)),
    )
}

fn pipe(pid: i32, fd: RawFd) -> Option<(Endpoint, u32)> {
    let mut data = [0_u64; PIPE_WORDS];
    let size = size_of_val(&data) as i32;
    // SAFETY: the aligned output matches the Darwin pipe_fdinfo size.
    let bytes = unsafe { libc::proc_pidfdinfo(pid, fd, PIPE_INFO, data.as_mut_ptr().cast(), size) };
    if bytes != size {
        return None;
    }
    let (local, peer) = (data[PIPE_HANDLE], data[PIPE_PEER_HANDLE]);
    let flags = data[0] as u32 & (PIPE_READ | PIPE_WRITE);
    (local != 0).then_some((Endpoint(local, peer), flags))
}

#[cfg(test)]
mod tests;
