//! Shared Linux process and channel checks. Provider adapters establish the
//! native conversation and exclusive allocation before sending credentials.

use super::{
    holder::ChannelOwner,
    isolation::Isolation,
    peer::{Peer, PeerInput},
    proof_refused,
};
use std::{
    io,
    path::PathBuf,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncBufRead, AsyncRead, BufReader, ReadBuf},
    net::{UnixStream, unix::OwnedWriteHalf},
};

pub(crate) struct Supervisor(Peer);

impl Supervisor {
    pub(crate) fn identify(control: &UnixStream) -> io::Result<Self> {
        let peer = Peer::identify(control)?;
        if peer.uid != 0 {
            return Err(proof_refused());
        }
        peer.live()?;
        Ok(Self(peer))
    }
}

pub(crate) struct Launch<'a> {
    pub(crate) provider_pid: i32,
    pub(crate) workload_uid: u32,
    pub(crate) executable_sha256: &'a str,
    pub(crate) workspace: PathBuf,
}

pub(crate) struct ChannelProof {
    supervisor: Supervisor,
    peer: Arc<Peer>,
    isolation: Isolation,
    owner: ChannelOwner,
}

impl ChannelProof {
    pub(crate) fn verify_exclusive(&self) -> io::Result<()> {
        self.owner.verify(&self.peer)?;
        self.verify()
    }

    pub(crate) fn verify(&self) -> io::Result<()> {
        self.supervisor.0.live()?;
        self.peer.live()?;
        self.isolation.verify()
    }

    pub(crate) fn workspace_fingerprint(&self, root_ref: &str) -> io::Result<String> {
        self.isolation.workspace_fingerprint(root_ref)
    }
}

pub(crate) struct VerifiedChannel {
    socket: UnixStream,
    proof: Arc<ChannelProof>,
}

impl VerifiedChannel {
    pub(crate) fn check(
        supervisor: Supervisor,
        socket: UnixStream,
        launch: Launch<'_>,
    ) -> io::Result<Self> {
        let peer = Peer::identify(&socket)?;
        peer.live()?;
        if peer.uid != launch.workload_uid {
            return Err(proof_refused());
        }
        let isolation = Isolation::check(
            supervisor.0.pid,
            launch.provider_pid,
            peer.pid,
            launch.workload_uid,
            launch.executable_sha256,
            launch.workspace,
        )?;
        let proof = Arc::new(ChannelProof {
            supervisor,
            peer: Arc::new(peer),
            isolation,
            owner: ChannelOwner::pin(&socket)?,
        });
        proof.verify_exclusive()?;
        Peer::arm(&socket)?;
        Ok(Self { socket, proof })
    }

    pub(crate) fn proof(&self) -> Arc<ChannelProof> {
        Arc::clone(&self.proof)
    }

    pub(crate) fn split(self) -> (VerifiedInput, OwnedWriteHalf) {
        let (reader, writer) = self.socket.into_split();
        let reader = BufReader::new(PeerInput::new(reader, Arc::clone(&self.proof.peer)));
        (
            VerifiedInput {
                reader,
                proof: self.proof,
            },
            writer,
        )
    }
}

pub(crate) struct VerifiedInput {
    reader: BufReader<PeerInput>,
    proof: Arc<ChannelProof>,
}

impl AsyncRead for VerifiedInput {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.proof.verify()?;
        Pin::new(&mut self.reader).poll_read(cx, buf)
    }
}

impl AsyncBufRead for VerifiedInput {
    fn poll_fill_buf(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<&[u8]>> {
        let input = self.get_mut();
        input.proof.verify()?;
        Pin::new(&mut input.reader).poll_fill_buf(cx)
    }

    fn consume(mut self: Pin<&mut Self>, len: usize) {
        Pin::new(&mut self.reader).consume(len);
    }
}
