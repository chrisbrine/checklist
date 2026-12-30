//! Serving edge and dedicated client-facing guard. They share one admission in
//! one process, have no inter-hop network queue, and fence each handoff separately.
mod admission_end;
mod db;
mod download;
mod http;
#[cfg(target_os = "linux")]
mod listener;
pub mod metrics;
#[cfg(test)]
mod metrics_tests;
#[cfg(all(test, target_os = "linux"))]
mod qualification;
mod serve;
mod transport;
mod upload;

pub use db::{Authority, DEADLINE, GLOBAL_LIMIT, ISSUER_LIMIT};
#[cfg(target_os = "linux")]
pub use listener::accept_caddy_socket;

use crate::backend::BucketNames;
use http::{Head, Request, client_response};
use metrics::TransferMetrics;
use rustls::ServerConfig;
use std::{fmt, net::SocketAddr, sync::Arc, time::Duration};
#[cfg(test)]
use tokio::time::Instant;
use tokio::{net::TcpStream, sync::Semaphore};
use transport::{Client, Drain, Socket};

pub const CHUNK_BYTES: usize = 4 * 1024;
const PREFLIGHT_CONNECTIONS: usize = 40;
const PREFLIGHT_DURATION: Duration = Duration::from_secs(5);
const STALL_CHECK: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    BadRequest,
    Method,
    Forbidden,
    Capacity,
    Unavailable,
    Backend,
    Integrity,
    Closed,
    Deadline,
}

impl fmt::Display for Error {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::BadRequest => "invalid transfer request",
            Self::Method => "transfer method refused",
            Self::Forbidden => "transfer authority unavailable",
            Self::Capacity => "transfer capacity reached",
            Self::Unavailable => "transfer control unavailable",
            Self::Backend => "unexpected object store response",
            Self::Integrity => "object transfer integrity check failed",
            Self::Closed => "transfer connection closed",
            Self::Deadline => "transfer deadline reached",
        })
    }
}
impl std::error::Error for Error {}
impl From<sqlx::Error> for Error {
    fn from(_: sqlx::Error) -> Self {
        Self::Unavailable
    }
}

pub struct Edge {
    authority: Authority,
    garage: SocketAddr,
    host: String,
    server_name: String,
    buckets: BucketNames,
    tls: Arc<ServerConfig>,
    preflight: Arc<Semaphore>,
    metrics: Arc<TransferMetrics>,
}

impl Edge {
    pub fn new(
        authority: Authority,
        garage: SocketAddr,
        origin: &str,
        buckets: BucketNames,
        mut tls: ServerConfig,
    ) -> Result<Self, Error> {
        let parsed = reqwest::Url::parse(origin).map_err(|_| Error::Unavailable)?;
        let ascii = parsed.origin().ascii_serialization();
        let host = ascii.strip_prefix("https://").ok_or(Error::Unavailable)?;
        let server_name = parsed.host_str().ok_or(Error::Unavailable)?.to_owned();
        if ascii != origin.trim_end_matches('/')
            || parsed.path() != "/"
            || !garage.ip().is_loopback()
        {
            return Err(Error::Unavailable);
        }
        tls.alpn_protocols = vec![b"http/1.1".to_vec()];
        tls.max_early_data_size = 0;
        tls.send_tls13_tickets = 0;
        tls.max_fragment_size = Some(CHUNK_BYTES + 5);
        Ok(Self {
            authority,
            garage,
            host: host.into(),
            server_name,
            buckets,
            tls: Arc::new(tls),
            preflight: Arc::new(Semaphore::new(PREFLIGHT_CONNECTIONS)),
            metrics: Arc::new(TransferMetrics::new()),
        })
    }

    pub fn metrics(&self) -> Arc<TransferMetrics> {
        Arc::clone(&self.metrics)
    }

    /// Reserves the pre-admission parser/handshake allowance before spawning a task.
    pub fn accept(self: &Arc<Self>, socket: TcpStream) {
        let Ok(permit) = self.preflight.clone().try_acquire_owned() else {
            return;
        };
        let edge = self.clone();
        tokio::spawn(async move { edge.serve(socket, permit).await });
    }
}

// One borrowed chunk crosses from one hop to the next under the primary fence.
struct Handoff<'a> {
    bytes: &'a [u8],
}

struct Pipe<'a> {
    authority: &'a Authority,
    admission: &'a db::Admission,
}

impl Pipe<'_> {
    async fn read_garage_response(&self, garage: &mut Socket) -> Result<(Head, String), Error> {
        let head = self.wait(Head::read(garage)).await?;
        let response = http::check_response(head.fields(), &self.admission.grant)?;
        Ok((head, response))
    }

    async fn check(&self) -> Result<(), Error> {
        self.authority.recheck(self.admission, || Ok(())).await
    }

    async fn wait<T>(&self, work: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
        tokio::pin!(work);
        loop {
            tokio::select! {
                biased;
                _result = &mut work => return _result,
                _ = tokio::time::sleep(STALL_CHECK) => self.check().await?,
            }
        }
    }

    async fn handoff<'a>(&self, bytes: &'a [u8]) -> Result<Handoff<'a>, Error> {
        self.authority
            .recheck(self.admission, || Ok(Handoff { bytes }))
            .await
    }

    async fn to_garage(&self, garage: &mut Socket, mut pending: &[u8]) -> Result<(), Error> {
        while !pending.is_empty() {
            self.wait(garage.wait_output_for(pending.len())).await?;
            // The nonblocking socket write is the handoff. There is no queue between hops.
            let wrote = self
                .authority
                .recheck(self.admission, || garage.try_send(pending))
                .await?;
            pending = &pending[wrote..];
        }
        Ok(())
    }

    async fn to_client(&self, client: &mut Client, bytes: &[u8]) -> Result<(), Error> {
        for chunk in bytes.chunks(CHUNK_BYTES) {
            let Handoff { bytes } = self.handoff(chunk).await?;
            self.wait(client.socket.wait_output()).await?;
            self.authority
                .recheck(self.admission, || client.queue(bytes))
                .await?;
            self.flush_client(client).await?;
        }
        Ok(())
    }

    async fn flush_client(&self, client: &mut Client) -> Result<(), Error> {
        while client.wants_write() {
            self.wait(client.socket.wait_output()).await?;
            self.authority
                .recheck(self.admission, || client.try_flush())
                .await?;
        }
        Ok(())
    }

    async fn finish_client(&self, client: &mut Client) -> Result<(), Error> {
        self.wait(client.socket.wait_drained(Drain::Application))
            .await?;
        self.authority
            .recheck(self.admission, || {
                client.close_notify();
                Ok(())
            })
            .await?;
        self.flush_client(client).await?;
        self.wait(client.socket.wait_drained(Drain::CloseNotify))
            .await
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
