use super::holders::{
    Endpoint, PIPE_READ, PIPE_WRITE, pipe_info, require_holders_after_settle_window,
    require_settled_holders, socket_handles,
};
use std::{io, os::fd::RawFd};

/// The descriptor kind of the shim stdio ends.
pub use super::holders::Kind as Transport;

/// Both shim stdio endpoints pinned to their exclusive reciprocal provider holders.
#[derive(Clone, PartialEq, Eq)]
pub struct Stdio([Endpoint; 2]);

impl Stdio {
    /// The error names the failed step; it never carries a kernel handle.
    pub fn observe(shim: u32, worker: u32, transport: Transport) -> io::Result<Self> {
        let (Ok(shim), Ok(worker)) = (i32::try_from(shim), i32::try_from(worker)) else {
            return Err(refused("a process ID is out of range"));
        };
        if shim <= 1 || worker <= 1 || shim == worker {
            return Err(refused(
                "the shim and worker process IDs are not distinct user processes",
            ));
        }
        let ends = stdio_endpoints(shim, transport)?;
        let [input, output] = ends;
        let holders = [
            (input, shim),
            (output, shim),
            (input.reverse(), worker),
            (output.reverse(), worker),
        ];
        // A sibling child of the provider can hold a provider end for a moment
        // while many servers start; a later exclusive scan still decides.
        require_holders_after_settle_window(transport, &holders)
            .map_err(|error| refused(&format!("the holder scan failed: {error}")))?;
        if stdio_endpoints(shim, transport)? != ends {
            return Err(refused("the shim stdio changed during the holder scan"));
        }
        Ok(Self(ends))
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
            let (input, read) = pipe_info(supervisor, reader).ok()?;
            let (output, write) = pipe_info(worker, libc::STDOUT_FILENO).ok()?;
            (input == output.reverse() && (read, write) == (PIPE_READ, PIPE_WRITE)).then_some(input)
        };
        let input = observe()?;
        let holders = [(input, supervisor), (input.reverse(), worker)];
        require_settled_holders(Transport::Pipe, &holders).ok()?;
        (observe()? == input).then_some(Self(input))
    }
}

fn refused(reason: &str) -> io::Error {
    io::Error::other(format!("shim stdio refused: {reason}"))
}

fn stdio_endpoints(shim: i32, transport: Transport) -> io::Result<[Endpoint; 2]> {
    let (input, output) = match transport {
        Transport::Socket => (
            connected(shim, libc::STDIN_FILENO, "stdin")?,
            connected(shim, libc::STDOUT_FILENO, "stdout")?,
        ),
        Transport::Pipe => {
            let read = |fd, name| pipe_info(shim, fd).map_err(|errno| unreadable(name, errno));
            let ((input, read_flags), (output, write_flags)) = (
                read(libc::STDIN_FILENO, "stdin")?,
                read(libc::STDOUT_FILENO, "stdout")?,
            );
            if (read_flags, write_flags) != (PIPE_READ, PIPE_WRITE) {
                return Err(refused("the shim stdio pipes have the wrong directions"));
            }
            (input, output)
        }
    };
    let distinct =
        input.0 != output.0 && input.1 != output.1 && input.0 != output.1 && input.1 != output.0;
    distinct
        .then_some([input, output])
        .ok_or_else(|| refused("the shim stdin and stdout share a connection"))
}

fn connected(shim: i32, fd: RawFd, name: &str) -> io::Result<Endpoint> {
    socket_handles(shim, fd)
        .map_err(|errno| unreadable(name, errno))?
        .ok_or_else(|| refused(&format!("the shim {name} is not a connected Unix socket")))
}

fn unreadable(name: &str, errno: i32) -> io::Error {
    let os = io::Error::from_raw_os_error(errno);
    refused(&format!("the shim {name} is unreadable ({os})"))
}

#[cfg(test)]
mod tests;
