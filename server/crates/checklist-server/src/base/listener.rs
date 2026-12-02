use axum::extract::connect_info::Connected;
use axum_server::{AddrListener, Address};
use std::{
    future::Future,
    io,
    net::SocketAddr,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
    sync::{OwnedSemaphorePermit, Semaphore},
    time::{Instant, Sleep},
};

const CONNECTION_IDLE: Duration = Duration::from_secs(15);

pub(super) struct LimitedListener {
    socket: TcpListener,
    slots: Arc<Semaphore>,
}

impl LimitedListener {
    pub(super) fn new(socket: TcpListener, max_connections: usize) -> Self {
        Self {
            socket,
            slots: Arc::new(Semaphore::new(max_connections)),
        }
    }
}

impl Address for Peer {
    type Stream = LimitedStream;
    type Listener = LimitedListener;
}

impl AddrListener<LimitedStream, Peer> for LimitedListener {
    async fn bind_to(addr: Peer) -> io::Result<Self> {
        Ok(Self::new(
            TcpListener::bind(addr.0).await?,
            super::CLIENT_CONNECTIONS,
        ))
    }

    async fn accept_stream(&self) -> io::Result<(LimitedStream, Peer)> {
        // Wait before accept, leaving excess pending sockets in the OS backlog.
        let slot = self
            .slots
            .clone()
            .acquire_owned()
            .await
            .expect("open listener");
        let (stream, addr) = self.socket.accept().await?;
        Ok((
            LimitedStream {
                stream,
                _slot: slot,
                idle: Box::pin(tokio::time::sleep(CONNECTION_IDLE)),
            },
            Peer(addr),
        ))
    }

    fn get_local_addr(&self) -> io::Result<Peer> {
        self.socket.local_addr().map(Peer)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Peer(pub(super) SocketAddr);

impl Connected<Peer> for Peer {
    fn connect_info(peer: Peer) -> Self {
        peer
    }
}

pub(super) struct LimitedStream {
    stream: TcpStream,
    _slot: OwnedSemaphorePermit,
    idle: Pin<Box<Sleep>>,
}

impl LimitedStream {
    fn check_idle(&mut self, context: &mut Context<'_>) -> io::Result<()> {
        if self.idle.as_mut().poll(context).is_ready() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "connection idle"));
        }
        Ok(())
    }

    fn record_activity(&mut self) {
        self.idle.as_mut().reset(Instant::now() + CONNECTION_IDLE);
    }
}

impl AsyncRead for LimitedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        output: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.check_idle(context)?;
        let previous = output.filled().len();
        let read = Pin::new(&mut self.stream).poll_read(context, output);
        if matches!(read, Poll::Ready(Ok(()))) && output.filled().len() != previous {
            self.record_activity();
        }
        read
    }
}

impl AsyncWrite for LimitedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        input: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.check_idle(context)?;
        let write = Pin::new(&mut self.stream).poll_write(context, input);
        if matches!(write, Poll::Ready(Ok(bytes)) if bytes != 0) {
            self.record_activity();
        }
        write
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        input: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        self.check_idle(context)?;
        let write = Pin::new(&mut self.stream).poll_write_vectored(context, input);
        if matches!(write, Poll::Ready(Ok(bytes)) if bytes != 0) {
            self.record_activity();
        }
        write
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(context)
    }
}
