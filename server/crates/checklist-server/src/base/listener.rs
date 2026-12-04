use axum::extract::connect_info::Connected;
use axum_server::{AddrListener, Address};
use checklist_api::activity::{SEND_BUDGET, StreamAuthority};
use checklist_api_registry::registry::{ReceiptWaitDeadline, ReceiptWaitState};
use futures_util::future::BoxFuture;
use std::{
    future::Future,
    io,
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, OnceLock},
    task::{Context, Poll, ready},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
    sync::{OwnedSemaphorePermit, Semaphore},
    time::{Instant, Sleep},
};

const CONNECTION_IDLE: Duration = Duration::from_secs(15);
const STREAM_IDLE: Duration = Duration::from_secs(30);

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
            TcpListener::bind(addr.address).await?,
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
        let output = TransportOutput::default();
        Ok((
            LimitedStream {
                stream,
                _slot: slot,
                idle: Box::pin(tokio::time::sleep(CONNECTION_IDLE)),
                write_deadline: None,
                output: output.clone(),
                write_check: None,
                write_refused: false,
            },
            Peer {
                address: addr,
                output,
            },
        ))
    }

    fn get_local_addr(&self) -> io::Result<Peer> {
        Ok(Peer {
            address: self.socket.local_addr()?,
            output: TransportOutput::default(),
        })
    }
}

#[derive(Clone)]
pub(super) struct Peer {
    address: SocketAddr,
    output: TransportOutput,
}

#[derive(Clone, Default)]
pub(super) struct TransportOutput {
    authority: Arc<OnceLock<ResponseAuthority>>,
    pub(super) receipt_wait: ReceiptWaitDeadline,
    #[cfg(test)]
    probe: Arc<tests::WriteProbe>,
}

struct ResponseAuthority {
    check: StreamAuthority,
    streaming: bool,
}

impl TransportOutput {
    pub(super) fn install(&self, check: StreamAuthority, streaming: bool) -> bool {
        self.authority
            .set(ResponseAuthority { check, streaming })
            .is_ok()
    }
}

impl Connected<Peer> for TransportOutput {
    fn connect_info(peer: Peer) -> Self {
        peer.output
    }
}

pub(super) struct LimitedStream {
    stream: TcpStream,
    _slot: OwnedSemaphorePermit,
    idle: Pin<Box<Sleep>>,
    write_deadline: Option<Pin<Box<Sleep>>>,
    output: TransportOutput,
    write_check: Option<BoxFuture<'static, bool>>,
    write_refused: bool,
}

impl LimitedStream {
    fn check_idle(&mut self, context: &mut Context<'_>) -> io::Result<()> {
        match self.output.receipt_wait.transport_state() {
            // The handler owns the wait timer. Expiring the socket here could
            // close it before HTTP/1 polls the handler for its timeout reply.
            ReceiptWaitState::Waiting => return Ok(()),
            ReceiptWaitState::Finished(at) => {
                self.idle.as_mut().reset(at + CONNECTION_IDLE);
            }
            ReceiptWaitState::Idle => {}
        }
        if self.idle.as_mut().poll(context).is_pending() {
            return Ok(());
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, "connection idle"))
    }

    fn record_activity(&mut self) {
        let idle = if self
            .output
            .authority
            .get()
            .is_some_and(|authority| authority.streaming)
        {
            STREAM_IDLE
        } else {
            CONNECTION_IDLE
        };
        self.idle.as_mut().reset(Instant::now() + idle);
    }

    fn check_write(&mut self, context: &mut Context<'_>) -> io::Result<()> {
        if self.write_refused {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "stream authority lost",
            ));
        }
        self.check_idle(context)?;
        if self
            .write_deadline
            .as_mut()
            .is_some_and(|timer| timer.as_mut().poll(context).is_ready())
        {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "connection write stalled",
            ));
        }
        Ok(())
    }

    fn authorize_write(&mut self, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.check_write(context)?;
        let Some(authority) = self.output.authority.get() else {
            return Poll::Ready(Ok(()));
        };
        // Wait for socket capacity before checking the primary. Never reuse
        // that check after WouldBlock, including for ciphertext held by TLS.
        let writable = self.stream.poll_write_ready(context);
        if writable.is_pending() {
            self.write_check = None;
            #[cfg(test)]
            self.output.probe.blocked.notify_one();
        }
        ready!(writable)?;
        let check = self
            .write_check
            .get_or_insert_with(|| authority.check.check());
        let allowed = ready!(check.as_mut().poll(context));
        self.write_check = None;
        if !allowed {
            self.write_refused = true;
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "stream authority lost",
            )));
        }
        Poll::Ready(Ok(()))
    }

    fn record_write<T>(
        &mut self,
        context: &mut Context<'_>,
        write: Poll<io::Result<T>>,
        pending: bool,
    ) -> Poll<io::Result<T>> {
        if pending {
            let timer = self
                .write_deadline
                .get_or_insert_with(|| Box::pin(tokio::time::sleep(SEND_BUDGET)));
            // Register the transport's waker even when the socket stays unwritable.
            if timer.as_mut().poll(context).is_ready() && write.is_pending() {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "connection write stalled",
                )));
            }
        } else {
            self.write_deadline = None;
        }
        write
    }

    fn record_data_write(
        &mut self,
        context: &mut Context<'_>,
        write: Poll<io::Result<usize>>,
        requested: usize,
    ) -> Poll<io::Result<usize>> {
        if matches!(write, Poll::Ready(Ok(bytes)) if bytes != 0) {
            self.record_activity();
        }
        #[cfg(test)]
        if let Poll::Ready(Ok(bytes)) = write {
            self.output
                .probe
                .bytes
                .fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
        }
        let pending =
            write.is_pending() || matches!(write, Poll::Ready(Ok(bytes)) if bytes < requested);
        self.record_write(context, write, pending)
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
        let write = match self.authorize_write(context) {
            Poll::Ready(Ok(())) => Pin::new(&mut self.stream).poll_write(context, input),
            Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
            Poll::Pending => Poll::Pending,
        };
        self.record_data_write(context, write, input.len())
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        input: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let write = match self.authorize_write(context) {
            Poll::Ready(Ok(())) => Pin::new(&mut self.stream).poll_write_vectored(context, input),
            Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
            Poll::Pending => Poll::Pending,
        };
        self.record_data_write(context, write, input.iter().map(|slice| slice.len()).sum())
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        let flush = match self.authorize_write(context) {
            Poll::Ready(Ok(())) => Pin::new(&mut self.stream).poll_flush(context),
            Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
            Poll::Pending => Poll::Pending,
        };
        let pending = flush.is_pending();
        self.record_write(context, flush, pending)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(context)
    }
}

#[cfg(test)]
#[path = "listener_tests.rs"]
mod tests;
