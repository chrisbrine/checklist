use super::super::peer::Peer;
use super::{unavailable, verify_inventory};
use checklist_cli_native_proof::socket_peer::{peer_inode, socket_inode};
use std::{
    io,
    os::fd::{AsFd, OwnedFd},
    path::Path,
};
use tokio::net::UnixStream;

/// The socket's PID credential names its opener. The diagnostic inode identifies
/// its actual remote endpoint, which can outlive or move away from that opener.
pub(crate) struct ChannelOwner {
    socket: OwnedFd,
    inode: u32,
    peer_inode: u32,
}

impl ChannelOwner {
    pub(crate) fn pin(socket: &UnixStream) -> io::Result<Self> {
        let inode = socket_inode(socket.as_fd()).map_err(|_| unavailable())?;
        Ok(Self {
            socket: socket.as_fd().try_clone_to_owned()?,
            inode,
            peer_inode: peer_inode(inode).map_err(|_| unavailable())?,
        })
    }

    pub(crate) fn verify(&self, expected: &Peer) -> io::Result<()> {
        // Keep the local endpoint pinned across the kernel query and inventory.
        let _socket = self.socket.as_fd();
        expected.live()?;
        verify_inventory(Path::new("/proc"), expected.pid, self.peer_inode)?;
        if peer_inode(self.inode).map_err(|_| unavailable())? != self.peer_inode {
            return Err(unavailable());
        }
        expected.live()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn linux_broker_kernel_query_pins_the_connected_peer_inode() {
        let (broker, shim) = UnixStream::pair().unwrap();
        let pins = ChannelOwner::pin(&broker).unwrap();
        let other = ChannelOwner::pin(&shim).unwrap();
        assert_eq!(pins.peer_inode, other.inode);
        assert_eq!(other.peer_inode, pins.inode);
        drop((shim, other));
        assert!(peer_inode(pins.inode).is_err());
    }
}
