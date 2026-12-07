use super::{SOCKET_PATH, SignedProcess, isolated_workload_peer};
use checklist_client::commands::{ConversationProofTarget, Digest};
use serde::Deserialize;
use std::{io, os::fd::AsRawFd, path::Path};
use tokio::net::UnixStream;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerPin {
    channel_pin: (i32, u64),
    gid: u32,
    start: (u64, u64),
    code_hash: [u8; 20],
}

impl PeerPin {
    pub fn verify(
        &self,
        socket: &UnixStream,
        pid: i32,
        uid: u32,
        pending: Option<&ConversationProofTarget>,
    ) -> io::Result<()> {
        if self.channel_pin != socket_pin(socket)?
            || socket.local_addr()?.as_pathname() != Some(Path::new(SOCKET_PATH))
            || socket.peer_cred()?.gid() != self.gid
            || self.gid == 0
        {
            return Err(refused());
        }
        let process = isolated_workload_peer(socket)?;
        if (
            process.pid,
            process.uid,
            process.gid,
            process.started,
            process.code_hash,
        ) != (pid, uid, self.gid, self.start, self.code_hash)
        {
            return Err(refused());
        }
        if let Some(pending) = pending
            && pending.channel_pin != pin_digest(self.channel_pin, &process)?
        {
            return Err(refused());
        }
        Ok(())
    }
}

pub fn pin_digest(pin: (i32, u64), process: &SignedProcess) -> io::Result<Digest> {
    Digest::canonical(&(
        pin,
        process.pid,
        process.uid,
        process.gid,
        process.started,
        process.code_hash,
    ))
    .map_err(io::Error::other)
}

pub fn socket_pin(socket: &UnixStream) -> io::Result<(i32, u64)> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: the open socket and the output buffer remain valid.
    if unsafe { libc::fstat(socket.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fstat returned success.
    let stat = unsafe { stat.assume_init() };
    if stat.st_ino == 0 {
        return Err(refused());
    }
    Ok((stat.st_dev, stat.st_ino))
}

fn refused() -> io::Error {
    io::Error::other("unverified Mac broker channel")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mac_supervisor_substituted_descriptor_has_a_different_socket_pin() {
        let (original, _peer) = UnixStream::pair().unwrap();
        let (replacement, _other_peer) = UnixStream::pair().unwrap();
        assert_ne!(
            socket_pin(&original).unwrap(),
            socket_pin(&replacement).unwrap()
        );
    }

    #[tokio::test]
    async fn mac_supervisor_socketpair_is_not_an_accepted_workload_connection() {
        let (original, _peer) = UnixStream::pair().unwrap();
        let peer = PeerPin {
            channel_pin: socket_pin(&original).unwrap(),
            gid: original.peer_cred().unwrap().gid(),
            start: (1, 2),
            code_hash: [1; 20],
        };
        assert!(peer.verify(&original, 1000, 501, None).is_err());
        assert_eq!(original.local_addr().unwrap().as_pathname(), None);
    }
}
