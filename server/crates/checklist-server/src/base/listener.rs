use axum::extract::connect_info::Connected;
use axum_server::{AddrListener, Address};
use checklist_api::activity::{SEND_BUDGET, StreamAuthority};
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
    authority: Arc<OnceLock<StreamAuthority>>,
    #[cfg(test)]
    probe: Arc<tests::WriteProbe>,
}

impl TransportOutput {
    pub(super) fn install(&self, authority: StreamAuthority) -> bool {
        self.authority.set(authority).is_ok()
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
        if self.idle.as_mut().poll(context).is_ready() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "connection idle"));
        }
        Ok(())
    }

    fn record_activity(&mut self) {
        let idle = if self.output.authority.get().is_some() {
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
        #[cfg(test)]
        if writable.is_pending() {
            self.output.probe.blocked.notify_one();
        }
        ready!(writable)?;
        let check = self.write_check.get_or_insert_with(|| authority.check());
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
        self.check_write(context)?;
        Pin::new(&mut self.stream).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(context)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::{bounded_server, framing::FrameBudget, routing::stream_ingress};
    use axum::{
        Router,
        body::{Body, Bytes},
        extract::ConnectInfo,
        response::Response,
        routing::get,
    };
    use axum_server::{
        Control,
        tls_rustls::{RustlsAcceptor, RustlsConfig},
    };
    use rustls::pki_types::{CertificateDer, pem::PemObject};
    use std::{
        convert::Infallible,
        process::{Command, Stdio},
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    use tokio::{
        io::AsyncWriteExt,
        sync::{Notify, mpsc},
        time::timeout,
    };

    #[derive(Default)]
    pub(super) struct WriteProbe {
        pub(super) blocked: Notify,
        pub(super) bytes: AtomicUsize,
    }

    #[tokio::test]
    async fn stalled_peer_times_out_while_socket_write_is_pending() {
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        let listener = LimitedListener::new(socket, 1);
        let _unread_peer = TcpStream::connect(address).await.unwrap();
        let (mut stream, _) = listener.accept_stream().await.unwrap();
        let block = [0; 32 * 1024];
        let result = timeout(SEND_BUDGET + Duration::from_secs(3), async {
            for _ in 0..2048 {
                stream.write_all(&block).await?;
            }
            Ok::<(), io::Error>(())
        })
        .await
        .expect("the listener must wake while the peer is stalled");
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    async fn serve_https(
        router: Router,
    ) -> (
        Control,
        tokio::task::JoinHandle<io::Result<()>>,
        reqwest::RequestBuilder,
    ) {
        // Use a synthetic one-run key. Both the key and certificate stay in memory.
        let pem = Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:P-256",
                "-nodes",
                "-subj",
                "/CN=localhost",
                "-addext",
                "subjectAltName=DNS:localhost",
                "-addext",
                "basicConstraints=critical,CA:FALSE",
                "-addext",
                "extendedKeyUsage=serverAuth",
                "-days",
                "1",
                "-keyout",
                "/dev/stdout",
            ])
            .stderr(Stdio::null())
            .output()
            .unwrap();
        assert!(pem.status.success());
        let cert = CertificateDer::from_pem_slice(&pem.stdout).unwrap();
        let trust = reqwest::Certificate::from_der(cert.as_ref()).unwrap();
        let tls = RustlsConfig::from_pem(pem.stdout.clone(), pem.stdout)
            .await
            .unwrap();
        let client = reqwest::Client::builder()
            .no_proxy()
            .http1_only()
            .tls_certs_only([trust])
            .timeout(Duration::from_secs(45))
            .build()
            .unwrap();
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = socket.local_addr().unwrap().port();
        let control = Control::new();
        let routes = stream_ingress(router, FrameBudget::default());
        let server = tokio::spawn(
            bounded_server(socket, 1, &control)
                .acceptor(RustlsAcceptor::new(tls))
                .serve(routes.into_make_service_with_connect_info::<TransportOutput>()),
        );
        (
            control,
            server,
            client.get(format!("https://localhost:{port}/v1/events")),
        )
    }

    #[tokio::test]
    async fn pending_https_write_drops_buffered_bytes_when_authority_is_revoked() {
        let allowed = Arc::new(AtomicBool::new(true));
        let refused = Arc::new(Notify::new());
        let authority = {
            let (allowed, refused) = (allowed.clone(), refused.clone());
            StreamAuthority::new(move || {
                let (allowed, refused) = (allowed.clone(), refused.clone());
                async move {
                    let allowed = allowed.load(Ordering::Acquire);
                    if !allowed {
                        refused.notify_one();
                    }
                    allowed
                }
            })
        };
        let (probes, mut probe) = mpsc::channel(1);
        let router = Router::new().route(
            "/v1/events",
            get(
                move |ConnectInfo(output): ConnectInfo<TransportOutput>| async move {
                    probes
                        .try_send(output.probe)
                        .unwrap_or_else(|_| panic!("single connection"));
                    let block = Bytes::from_static(&[b'x'; 32 * 1024]);
                    let stream = futures_util::stream::repeat(Ok::<_, Infallible>(block));
                    let mut response = Response::new(Body::from_stream(stream));
                    response.extensions_mut().insert(authority);
                    response
                },
            ),
        );
        let (control, server, request) = serve_https(router).await;
        let mut reply = request.send().await.unwrap();
        assert!(reply.status().is_success());
        let probe = probe.recv().await.unwrap();
        timeout(Duration::from_secs(3), probe.blocked.notified())
            .await
            .expect("TLS must have bytes waiting on a full TCP socket");
        let sent = probe.bytes.load(Ordering::Relaxed);
        allowed.store(false, Ordering::Release);
        let drain = async { while let Ok(Some(_)) = reply.chunk().await {} };
        timeout(Duration::from_secs(3), async {
            tokio::join!(drain, refused.notified());
        })
        .await
        .expect("the next HTTPS write must check authority and abort");
        assert_eq!(probe.bytes.load(Ordering::Relaxed), sent);
        control.shutdown();
        server.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn quiet_https_connection_allows_successive_heartbeat_checks() {
        let router = Router::new().route(
            "/v1/events",
            get(|| async {
                let body = futures_util::stream::unfold(0, |sent| async move {
                    if sent > 0 {
                        // Keep the quiet interval beyond the ordinary HTTP idle
                        // deadline to model time spent checking a heartbeat.
                        tokio::time::sleep(
                            checklist_api::activity::HEARTBEAT + Duration::from_millis(75),
                        )
                        .await;
                    }
                    Some((
                        Ok::<_, Infallible>(Bytes::from_static(b": heartbeat\n\n")),
                        sent + 1,
                    ))
                });
                let mut response = Response::new(Body::from_stream(body));
                response
                    .extensions_mut()
                    .insert(StreamAuthority::new(|| async { true }));
                response
            }),
        );
        let (control, server, request) = serve_https(router).await;
        let mut response = request.send().await.unwrap();
        for _ in 0..3 {
            let bytes = timeout(Duration::from_secs(18), response.chunk())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(bytes, b": heartbeat\n\n"[..]);
        }
        drop(response);
        control.shutdown();
        server.await.unwrap().unwrap();
    }
}
