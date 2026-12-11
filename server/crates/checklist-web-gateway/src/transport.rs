use axum::{Router, serve::Listener};
use std::{
    future::{Future, IntoFuture},
    io,
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
    signal::unix::{SignalKind, signal},
    time::{Sleep, sleep},
};

use crate::{
    Failure, Result,
    proxy::{Gateway, dispatch},
};

pub(crate) const WRITE_TIME: Duration = Duration::from_secs(5);

pub(crate) async fn serve(gateway: Gateway) -> Result<()> {
    let listener = TcpListener::bind(gateway.config.listen_addr)
        .await
        .map_err(|_| Failure("cannot bind private ingress listener"))?;
    let listener = Ingress {
        listener,
        peer: gateway.config.caddy_peer_ip,
    };
    let stopping = gateway.stopping.clone();
    let app = Router::new()
        .fallback(dispatch)
        .with_state(Arc::new(gateway));
    let mut terminate =
        signal(SignalKind::terminate()).map_err(|_| Failure("cannot watch SIGTERM"))?;
    let server =
        axum::serve(listener, app).with_graceful_shutdown(stopping.clone().cancelled_owned());
    let mut server = std::pin::pin!(server.into_future());
    tokio::select! {
        _result = &mut server => return _result.map_err(|_| Failure("private ingress failed")),
        _ = terminate.recv() => {},
        _ = tokio::signal::ctrl_c() => {},
    }
    stopping.cancel();
    let _ = tokio::time::timeout(WRITE_TIME, &mut server).await;
    Ok(())
}

struct Ingress {
    listener: TcpListener,
    peer: IpAddr,
}

impl Listener for Ingress {
    type Io = DeadlineSocket;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (mut socket, mut addr) = Listener::accept(&mut self.listener).await;
        while addr.ip() != self.peer {
            drop(socket);
            (socket, addr) = Listener::accept(&mut self.listener).await;
        }
        let _ = socket.set_nodelay(true);
        (
            DeadlineSocket {
                socket,
                writing: None,
            },
            addr,
        )
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

struct DeadlineSocket {
    socket: TcpStream,
    writing: Option<Pin<Box<Sleep>>>,
}

impl DeadlineSocket {
    fn write_deadline<T>(
        &mut self,
        cx: &mut Context<'_>,
        output: Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        if output.is_ready() {
            self.writing = None;
            return output;
        }
        let timer = self
            .writing
            .get_or_insert_with(|| Box::pin(sleep(WRITE_TIME)));
        if timer.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(io::ErrorKind::TimedOut.into()));
        }
        Poll::Pending
    }
}

impl AsyncRead for DeadlineSocket {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_read(cx, buf)
    }
}

impl AsyncWrite for DeadlineSocket {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let output = Pin::new(&mut self.socket).poll_write(cx, bytes);
        self.write_deadline(cx, output)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let output = Pin::new(&mut self.socket).poll_flush(cx);
        self.write_deadline(cx, output)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_shutdown(cx)
    }
}
