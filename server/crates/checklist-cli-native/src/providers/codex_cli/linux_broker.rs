//! Shared Linux process and channel checks for native provider adapters.
use super::{
    holder::ChannelOwner,
    isolation::Isolation,
    peer::{Peer, PeerInput},
    proof_refused,
};
use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufRead, AsyncRead, BufReader, ReadBuf};
use tokio::net::{UnixStream, unix::OwnedWriteHalf};

const FRAME_VERIFY_FRESHNESS: Duration = Duration::from_secs(1);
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
    pub(crate) fn check(s: Supervisor, socket: UnixStream, l: Launch<'_>) -> io::Result<Self> {
        let peer = Peer::identify(&socket)?;
        peer.live()?;
        if peer.uid != l.workload_uid {
            return Err(proof_refused());
        }
        let iso = Isolation::check(
            s.0.pid,
            l.provider_pid,
            peer.pid,
            l.workload_uid,
            l.executable_sha256,
            l.workspace,
        )?;
        let owner = ChannelOwner::pin(&socket)?;
        let proof = Arc::new(ChannelProof {
            supervisor: s,
            peer: Arc::new(peer),
            isolation: iso,
            owner,
        });
        proof.verify_exclusive()?;
        Peer::arm(&socket)?;
        Ok(Self { socket, proof })
    }
    pub(crate) fn proof(&self) -> Arc<ChannelProof> {
        Arc::clone(&self.proof)
    }
    pub(crate) fn split(self) -> (VerifiedInput, OwnedWriteHalf) {
        let (r, w) = self.socket.into_split();
        let reader = BufReader::new(PeerInput::new(r, Arc::clone(&self.proof.peer)));
        let input = VerifiedInput {
            reader,
            proof: self.proof,
            verified_at: Instant::now(),
            need_verify: true,
        };
        (input, w)
    }
}
pub(crate) struct VerifiedInput {
    reader: BufReader<PeerInput>,
    proof: Arc<ChannelProof>,
    verified_at: Instant,
    need_verify: bool,
}
fn verify_fresh(
    proof: &ChannelProof,
    verified_at: &mut Instant,
    need: &mut bool,
) -> io::Result<()> {
    if *need || verified_at.elapsed() >= FRAME_VERIFY_FRESHNESS {
        proof.verify()?;
        *verified_at = Instant::now();
        *need = false;
    }
    Ok(())
}
impl AsyncRead for VerifiedInput {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let input = self.as_mut().get_mut();
        verify_fresh(&input.proof, &mut input.verified_at, &mut input.need_verify)?;
        let before = buf.filled().len();
        ready!(Pin::new(&mut input.reader).poll_read(cx, buf))?;
        input.need_verify |= buf.filled()[before..].contains(&b'\n');
        Poll::Ready(Ok(()))
    }
}
impl AsyncBufRead for VerifiedInput {
    fn poll_fill_buf(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<&[u8]>> {
        let input = self.get_mut();
        let bytes = ready!(Pin::new(&mut input.reader).poll_fill_buf(cx))?;
        if !bytes.is_empty() {
            verify_fresh(&input.proof, &mut input.verified_at, &mut input.need_verify)?;
        }
        Poll::Ready(Ok(bytes))
    }
    fn consume(mut self: Pin<&mut Self>, len: usize) {
        self.need_verify |= self
            .reader
            .buffer()
            .get(..len)
            .is_some_and(|b| b.contains(&b'\n'));
        Pin::new(&mut self.reader).consume(len);
    }
}
