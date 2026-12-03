//! Shared Linux process and channel checks. Provider adapters establish the
//! native conversation and exclusive allocation before sending credentials.

use super::{isolation::Isolation, peer::Peer, proof_refused};
use std::{
    io,
    os::fd::AsRawFd,
    path::PathBuf,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll, ready},
};
use tokio::{
    io::{AsyncBufRead, AsyncRead, BufReader, Interest, ReadBuf},
    net::{UnixStream, unix::OwnedReadHalf, unix::OwnedWriteHalf},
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
    peer: Peer,
    isolation: Isolation,
}

impl ChannelProof {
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
            peer,
            isolation,
        });
        proof.verify()?;
        Peer::arm(&socket)?;
        Ok(Self { socket, proof })
    }

    pub(crate) fn proof(&self) -> Arc<ChannelProof> {
        Arc::clone(&self.proof)
    }

    pub(crate) fn split(self) -> (VerifiedInput, OwnedWriteHalf) {
        let (reader, writer) = self.socket.into_split();
        let reader = BufReader::new(PeerInput {
            reader,
            proof: self.proof,
        });
        (VerifiedInput(reader), writer)
    }
}

struct PeerInput {
    reader: OwnedReadHalf,
    proof: Arc<ChannelProof>,
}

impl AsyncRead for PeerInput {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let stream = self.reader.as_ref();
        loop {
            ready!(stream.poll_read_ready(cx))?;
            let result = stream.try_io(Interest::READABLE, || {
                self.proof
                    .peer
                    .read(stream.as_raw_fd(), buf.initialize_unfilled())
            });
            match result {
                Ok(size) => {
                    buf.advance(size);
                    return Poll::Ready(Ok(()));
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                Err(error) => return Poll::Ready(Err(error)),
            }
        }
    }
}

pub(crate) struct VerifiedInput(BufReader<PeerInput>);

impl AsyncRead for VerifiedInput {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.0.get_ref().proof.verify()?;
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncBufRead for VerifiedInput {
    fn poll_fill_buf(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<&[u8]>> {
        let reader = &mut self.get_mut().0;
        reader.get_ref().proof.verify()?;
        Pin::new(reader).poll_fill_buf(cx)
    }

    fn consume(mut self: Pin<&mut Self>, len: usize) {
        Pin::new(&mut self.0).consume(len);
    }
}
