use axum::{
    Router,
    extract::{Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
    serve::Listener,
};
use checklist_domain::{
    gateway_metrics::GatewayMetrics,
    metrics::{PROMETHEUS_CONTENT_TYPE, valid_operator_metrics_request},
};
use std::{
    future::{Future, IntoFuture},
    io,
    net::IpAddr,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
    signal::unix::{SignalKind, signal},
    time::{Instant, Sleep, sleep_until},
};

use tokio_util::sync::CancellationToken;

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
    let op_listener = match gateway.config.operator_listen_addr {
        Some(addr) => Some(
            TcpListener::bind(addr)
                .await
                .map_err(|_| Failure("cannot bind operator listener"))?,
        ),
        None => None,
    };
    let gateway = Arc::new(gateway);
    let op_task = op_listener.map(|l| spawn_operator(l, Arc::clone(&gateway.metrics), &stopping));
    let app = Router::new().fallback(dispatch).with_state(gateway);
    let mut terminate =
        signal(SignalKind::terminate()).map_err(|_| Failure("cannot watch SIGTERM"))?;
    let server = axum::serve(listener, app.into_make_service_with_connect_info::<Peer>())
        .with_graceful_shutdown(stopping.clone().cancelled_owned());
    let mut server = std::pin::pin!(server.into_future());
    let outcome = tokio::select! {
        res = &mut server => res.map_err(|_| Failure("private ingress failed")),
        _ = terminate.recv() => Ok(()),
        _ = tokio::signal::ctrl_c() => Ok(()),
    };
    stopping.cancel();
    if outcome.is_ok() {
        let _ = tokio::time::timeout(WRITE_TIME, &mut server).await;
    }
    if let Some(task) = op_task {
        let _ = tokio::time::timeout(WRITE_TIME, task).await;
    }
    outcome
}

fn spawn_operator(
    listener: TcpListener,
    metrics: Arc<GatewayMetrics>,
    stopping: &CancellationToken,
) -> tokio::task::JoinHandle<()> {
    let stop = stopping.clone();
    tokio::spawn(async move {
        let _ = axum::serve(listener, operator_router(metrics))
            .with_graceful_shutdown(stop.cancelled_owned())
            .await;
    })
}

pub(crate) fn operator_router(metrics: Arc<GatewayMetrics>) -> Router {
    Router::new()
        .route("/metrics", get(operator_metrics))
        .with_state(metrics)
}

async fn operator_metrics(State(m): State<Arc<GatewayMetrics>>, req: Request) -> Response {
    let (uri, hdrs) = (req.uri(), req.headers());
    let len = hdrs
        .get(header::CONTENT_LENGTH)
        .map(axum::http::HeaderValue::as_bytes);
    if !valid_operator_metrics_request(
        uri.query().is_some(),
        hdrs.contains_key(header::TRANSFER_ENCODING),
        len,
    ) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let meta = [
        (header::CONTENT_TYPE, PROMETHEUS_CONTENT_TYPE),
        (header::CACHE_CONTROL, "no-store"),
    ];
    (meta, m.render_prometheus()).into_response()
}

struct Ingress {
    listener: TcpListener,
    peer: IpAddr,
}

#[derive(Clone, Debug)]
pub(crate) struct Peer {
    pub(crate) close: CancellationToken,
}

impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, Ingress>> for Peer {
    fn connect_info(stream: axum::serve::IncomingStream<'_, Ingress>) -> Self {
        stream.remote_addr().clone()
    }
}

impl Listener for Ingress {
    type Io = DeadlineSocket;
    type Addr = Peer;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (mut socket, mut addr) = Listener::accept(&mut self.listener).await;
        while addr.ip() != self.peer {
            drop(socket);
            (socket, addr) = Listener::accept(&mut self.listener).await;
        }
        let _ = socket.set_nodelay(true);
        let close = CancellationToken::new();
        (
            DeadlineSocket {
                closed: Box::pin(close.clone().cancelled_owned()),
                socket,
                timer: None,
                writing: false,
            },
            Peer { close },
        )
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.listener.local_addr()?;
        Ok(Peer {
            close: CancellationToken::new(),
        })
    }
}

struct DeadlineSocket {
    socket: TcpStream,
    closed: Pin<Box<dyn Future<Output = ()> + Send>>,
    timer: Option<Pin<Box<Sleep>>>,
    writing: bool,
}

impl DeadlineSocket {
    fn write_deadline<T>(
        &mut self,
        cx: &mut Context<'_>,
        output: Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        if output.is_ready() {
            self.writing = false;
            return output;
        }
        let deadline = Instant::now() + WRITE_TIME;
        let timer = self
            .timer
            .get_or_insert_with(|| Box::pin(sleep_until(deadline)));
        if !self.writing {
            timer.as_mut().reset(deadline);
        }
        self.writing = true;
        if timer.as_mut().poll(cx).is_ready() {
            self.writing = false;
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
        if self.closed.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into()));
        }
        Pin::new(&mut self.socket).poll_read(cx, buf)
    }
}

impl AsyncWrite for DeadlineSocket {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.closed.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into()));
        }
        let output = Pin::new(&mut self.socket).poll_write(cx, bytes);
        self.write_deadline(cx, output)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.closed.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into()));
        }
        let output = Pin::new(&mut self.socket).poll_flush(cx);
        self.write_deadline(cx, output)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn loopback_socket() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (client, server) = tokio::join!(TcpStream::connect(address), listener.accept());
        (client.unwrap(), server.unwrap().0)
    }

    #[tokio::test]
    async fn deadline_socket_reuses_single_timer_across_write_cycles_and_times_out() {
        let (socket, _server) = loopback_socket().await;
        let mut wrapped = DeadlineSocket {
            socket,
            closed: Box::pin(std::future::pending()),
            timer: None,
            writing: false,
        };
        let waker = futures_util::task::noop_waker();
        let mut cx = Context::from_waker(&waker);

        assert!(matches!(
            wrapped.write_deadline(&mut cx, Poll::<io::Result<usize>>::Pending),
            Poll::Pending
        ));
        let first_ptr = wrapped.timer.as_ref().unwrap().as_ref().get_ref() as *const Sleep;
        let first_deadline = wrapped.timer.as_ref().unwrap().deadline();
        assert!(wrapped.writing);

        assert!(matches!(
            wrapped.write_deadline(&mut cx, Poll::Ready(Ok(1))),
            Poll::Ready(Ok(1))
        ));
        assert!(!wrapped.writing);

        tokio::time::sleep(Duration::from_millis(15)).await;
        assert!(matches!(
            wrapped.write_deadline(&mut cx, Poll::<io::Result<usize>>::Pending),
            Poll::Pending
        ));
        let second_ptr = wrapped.timer.as_ref().unwrap().as_ref().get_ref() as *const Sleep;
        let second_deadline = wrapped.timer.as_ref().unwrap().deadline();
        assert_eq!(first_ptr, second_ptr);
        assert!(second_deadline > first_deadline);

        wrapped
            .timer
            .as_mut()
            .unwrap()
            .as_mut()
            .reset(Instant::now() - Duration::from_millis(1));
        let expired = wrapped.write_deadline(&mut cx, Poll::<io::Result<usize>>::Pending);
        assert!(matches!(
            expired,
            Poll::Ready(Err(error)) if error.kind() == io::ErrorKind::TimedOut
        ));
        assert!(!wrapped.writing);
    }
}
