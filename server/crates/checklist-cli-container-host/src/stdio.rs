//! The shim's stdin and stdout as the host receives them.
//!
//! Codex gives its MCP children pipes. Claude Code is a Node program: libuv gives each
//! child stdio descriptor one end of an `AF_UNIX` stream socket pair. The host accepts
//! a pipe end with the right direction or a connected `AF_UNIX` stream socket.

use std::{
    io,
    mem::{size_of, zeroed},
    os::fd::{AsRawFd, OwnedFd},
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{UnixStream, unix::pipe},
};

/// The kind of one received stdio descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A pipe end open for the expected direction only.
    Pipe,
    /// A connected `AF_UNIX` stream socket, open for reading and writing.
    Socket,
}

/// One received stdio descriptor.
#[derive(Debug)]
pub struct Stdio {
    /// The descriptor.
    pub fd: OwnedFd,
    /// What the descriptor is.
    pub kind: Kind,
}

impl Stdio {
    /// Accept `fd` as a pipe end open for exactly `mode` (`O_RDONLY` or `O_WRONLY`)
    /// or as an `AF_UNIX` stream socket. Anything else refuses.
    pub(crate) fn new(fd: OwnedFd, mode: libc::c_int) -> io::Result<Self> {
        let kind = match file_type(&fd)? {
            libc::S_IFIFO if access_mode(&fd) == Some(mode) => Kind::Pipe,
            libc::S_IFSOCK if unix_stream(&fd) && access_mode(&fd) == Some(libc::O_RDWR) => {
                Kind::Socket
            }
            _ => return Err(refused()),
        };
        Ok(Self { fd, kind })
    }

    /// An async reader on a duplicate of the descriptor. Needs a Tokio runtime.
    pub fn reader(&self) -> io::Result<Box<dyn AsyncRead + Unpin + Send>> {
        let fd = self.fd.try_clone()?;
        Ok(match self.kind {
            Kind::Pipe => Box::new(pipe::Receiver::from_owned_fd(fd)?),
            Kind::Socket => Box::new(stream(fd)?),
        })
    }

    /// An async writer on a duplicate of the descriptor. Needs a Tokio runtime.
    pub fn writer(&self) -> io::Result<Box<dyn AsyncWrite + Unpin + Send>> {
        let fd = self.fd.try_clone()?;
        Ok(match self.kind {
            Kind::Pipe => Box::new(pipe::Sender::from_owned_fd(fd)?),
            Kind::Socket => Box::new(stream(fd)?),
        })
    }
}

fn stream(fd: OwnedFd) -> io::Result<UnixStream> {
    let stream = std::os::unix::net::UnixStream::from(fd);
    stream.set_nonblocking(true)?;
    UnixStream::from_std(stream)
}

fn file_type(fd: &OwnedFd) -> io::Result<libc::mode_t> {
    // SAFETY: all-zero is a valid stat buffer for fstat to fill.
    let mut stat: libc::stat = unsafe { zeroed() };
    // SAFETY: `fd` is open for the call and `stat` is a valid buffer.
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut stat) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stat.st_mode & libc::S_IFMT)
}

fn access_mode(fd: &OwnedFd) -> Option<libc::c_int> {
    // SAFETY: F_GETFL only reads the flags of an owned descriptor.
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    (flags >= 0).then_some(flags & libc::O_ACCMODE)
}

/// The socket is a `SOCK_STREAM` socket of the `AF_UNIX` family.
fn unix_stream(fd: &OwnedFd) -> bool {
    let mut kind: libc::c_int = 0;
    let mut len = size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `kind` is a valid buffer of `len` bytes for SO_TYPE.
    let typed = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            std::ptr::from_mut(&mut kind).cast(),
            &mut len,
        )
    };
    // SAFETY: all-zero is a valid address buffer for getsockname to fill.
    let mut address: libc::sockaddr_storage = unsafe { zeroed() };
    let mut address_len = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    // SAFETY: `address` is a valid buffer of `address_len` bytes.
    let named =
        unsafe { libc::getsockname(fd.as_raw_fd(), (&raw mut address).cast(), &mut address_len) };
    typed == 0
        && kind == libc::SOCK_STREAM
        && named == 0
        && address.ss_family == libc::AF_UNIX as libc::sa_family_t
}

pub(crate) fn refused() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "shim descriptor handoff refused",
    )
}

#[cfg(test)]
mod tests;
