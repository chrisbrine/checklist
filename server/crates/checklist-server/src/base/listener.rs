#[path = "listener/egress.rs"]
mod egress;
#[path = "listener/io.rs"]
mod io_traits;
use axum_server::{AddrListener, Address};
use checklist_api::activity::{SEND_BUDGET, StreamAuthority};
use checklist_api_registry::registry::ReceiptWaitState;
pub(super) use egress::{TransportOutput, client_connection, finish_response};
use futures_util::future::BoxFuture;
use std::task::{Context, Poll, ready};
use std::{future::Future, io, net::SocketAddr, pin::Pin, sync::Arc, time::Duration};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, Sleep};

pub(super) const CONNECTION_IDLE: Duration = Duration::from_secs(15);
const STREAM_IDLE: Duration = Duration::from_secs(30);
const FINITE_WRITE_WINDOW: Duration = Duration::from_millis(50);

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
        let (stream, address) = self.socket.accept().await?;
        let _ = stream.set_nodelay(true);
        let output = TransportOutput::with_addresses(stream.local_addr()?, address);
        let limited = LimitedStream {
            stream,
            _slot: slot,
            idle: Box::pin(tokio::time::sleep(CONNECTION_IDLE)),
            write_deadline: None,
            output: output.clone(),
            authority_generation: 0,
            active_authority: None,
            authorized_burst_at: None,
            write_check: None,
            interrupt: None,
            write_refused: false,
        };
        Ok((limited, Peer { address, output }))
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

pub(super) struct LimitedStream {
    stream: TcpStream,
    _slot: OwnedSemaphorePermit,
    idle: Pin<Box<Sleep>>,
    write_deadline: Option<Pin<Box<Sleep>>>,
    output: TransportOutput,
    authority_generation: u64,
    active_authority: Option<(StreamAuthority, bool)>,
    authorized_burst_at: Option<Instant>,
    write_check: Option<BoxFuture<'static, bool>>,
    interrupt: Option<BoxFuture<'static, ()>>,
    write_refused: bool,
}

fn refused_error() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "stream authority lost")
}

fn stalled_error() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "connection write stalled")
}

impl LimitedStream {
    fn check_idle(&mut self, context: &mut Context<'_>) -> io::Result<()> {
        self.check_interrupt(context)?;
        match self.output.receipt_wait.transport_state() {
            // The handler owns the wait timer. Expiring the socket here could
            // close it before HTTP/1 polls the handler for its timeout reply.
            ReceiptWaitState::Waiting => return Ok(()),
            ReceiptWaitState::Finished(at) => self.idle.as_mut().reset(at + CONNECTION_IDLE),
            ReceiptWaitState::Idle => {}
        }
        if self.idle.as_mut().poll(context).is_pending() {
            return Ok(());
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, "connection idle"))
    }

    fn sync_authority(&mut self) {
        match self.output.sync(self.authority_generation) {
            Ok(None) => {}
            Err(()) => {
                self.write_refused = true;
                self.active_authority = None;
            }
            Ok(Some((generation, authority))) => {
                self.authority_generation = generation;
                self.authorized_burst_at = None;
                self.write_check = None;
                self.interrupt = authority.as_ref().and_then(|(check, _)| check.interrupt());
                self.active_authority = authority;
            }
        }
    }

    fn check_interrupt(&mut self, context: &mut Context<'_>) -> io::Result<()> {
        self.sync_authority();
        if self.write_refused {
            return Err(refused_error());
        }
        if self
            .interrupt
            .as_mut()
            .is_some_and(|future| future.as_mut().poll(context).is_ready())
        {
            return Err(self.refuse_writes());
        }
        Ok(())
    }

    fn refuse_writes(&mut self) -> io::Error {
        self.write_refused = true;
        self.output.mark_refused();
        refused_error()
    }

    fn record_activity(&mut self) {
        self.sync_authority();
        let streaming = self
            .active_authority
            .as_ref()
            .is_some_and(|(_, streaming)| *streaming);
        self.idle.as_mut().reset(
            Instant::now()
                + if streaming {
                    STREAM_IDLE
                } else {
                    CONNECTION_IDLE
                },
        );
    }

    fn check_write(&mut self, context: &mut Context<'_>) -> io::Result<()> {
        self.check_idle(context)?;
        if self
            .write_deadline
            .as_mut()
            .is_some_and(|timer| timer.as_mut().poll(context).is_ready())
        {
            return Err(stalled_error());
        }
        Ok(())
    }

    fn burst_authorized(&self, streaming: bool, is_flush: bool) -> bool {
        // Streaming writes always re-verify live authority; flush follows an already-authorized write.
        self.authorized_burst_at
            .is_some_and(|at| (!streaming || is_flush) && at.elapsed() < FINITE_WRITE_WINDOW)
    }

    fn authorize_write(
        &mut self,
        context: &mut Context<'_>,
        is_flush: bool,
    ) -> Poll<io::Result<()>> {
        self.check_write(context)?;
        let Some((authority, streaming)) = self.active_authority.clone() else {
            return Poll::Ready(Ok(()));
        };
        if self.burst_authorized(streaming, is_flush) {
            return Poll::Ready(Ok(()));
        }
        // Wait for socket capacity before checking the primary. Never reuse
        // that check after WouldBlock, including for ciphertext held by TLS.
        let writable = self.stream.poll_write_ready(context);
        if writable.is_pending() {
            self.write_check = None;
            self.authorized_burst_at = None;
            authority.set_fresh_verification(false);
            #[cfg(test)]
            self.output.probe.blocked.notify_one();
        }
        ready!(writable)?;
        if streaming
            && !is_flush
            && self.write_check.is_none()
            && authority.consume_fresh_verification(FINITE_WRITE_WINDOW)
        {
            self.authorized_burst_at = Some(Instant::now());
            return Poll::Ready(Ok(()));
        }
        let check = self.write_check.get_or_insert_with(|| authority.check());
        let allowed = ready!(check.as_mut().poll(context));
        self.write_check = None;
        if !allowed {
            return Poll::Ready(Err(self.refuse_writes()));
        }
        self.authorized_burst_at = Some(Instant::now());
        Poll::Ready(Ok(()))
    }

    fn record_write<T>(
        &mut self,
        context: &mut Context<'_>,
        write: Poll<io::Result<T>>,
        pending: bool,
    ) -> Poll<io::Result<T>> {
        if !pending {
            self.write_deadline = None;
            return write;
        }
        let timer = self
            .write_deadline
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(SEND_BUDGET)));
        // Register the transport's waker even when the socket stays unwritable.
        if timer.as_mut().poll(context).is_ready() && write.is_pending() {
            return Poll::Ready(Err(stalled_error()));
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
        if pending {
            self.authorized_burst_at = None;
            self.active_authority
                .iter()
                .for_each(|(a, _)| a.set_fresh_verification(false));
        } else if matches!(write, Poll::Ready(Ok(bytes)) if bytes != 0)
            && let Some((authority, true)) = &self.active_authority
        {
            authority.note_written();
        }
        #[cfg(test)]
        if write.is_pending() {
            self.output.probe.blocked.notify_one();
        }
        self.record_write(context, write, pending)
    }
}

#[cfg(test)]
#[path = "listener_keepalive_tests.rs"]
mod keepalive_tests;
#[cfg(test)]
#[path = "listener_tests.rs"]
mod tests;
