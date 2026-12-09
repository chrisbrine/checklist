//! Serving edge and dedicated client-facing guard. They share one admission in
//! one process, have no inter-hop network queue, and fence each handoff separately.
mod db;
mod http;
#[cfg(target_os = "linux")]
mod listener;
#[cfg(all(test, target_os = "linux"))]
mod qualification;
mod transport;

pub use db::{Authority, DEADLINE, GLOBAL_LIMIT, ISSUER_LIMIT};
#[cfg(target_os = "linux")]
pub use listener::accept_caddy_socket;

use crate::backend::BucketNames;
use http::{Head, Request, client_response};
use ring::digest;
use rustls::ServerConfig;
use std::{
    fmt,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    net::TcpStream,
    sync::{OwnedSemaphorePermit, Semaphore},
    time::{Instant, timeout_at},
};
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
        })
    }

    /// Reserves the pre-admission parser/handshake allowance before spawning a task.
    pub fn accept(self: &Arc<Self>, socket: TcpStream) {
        let Ok(permit) = self.preflight.clone().try_acquire_owned() else {
            return;
        };
        let edge = self.clone();
        tokio::spawn(async move { edge.serve(socket, permit).await });
    }

    async fn serve(&self, socket: TcpStream, permit: OwnedSemaphorePermit) {
        let deadline = Instant::now() + PREFLIGHT_DURATION;
        let mut client =
            match timeout_at(deadline, Client::handshake(socket, self.tls.clone())).await {
                Ok(Ok(client)) => client,
                _ => return,
            };
        // TLS 1.3 clients omit SNI for IP addresses. The signed Host remains exact.
        let valid_sni = match client.server_name() {
            Some(name) => name == self.server_name,
            None => self
                .server_name
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok(),
        };
        if !valid_sni {
            return;
        }
        let out = timeout_at(deadline, async {
            let input = Head::read(&mut client).await?;
            let request = Request::parse(input.fields(), &self.host)?;
            let admission = self.authority.admit(&request, &self.buckets).await?;
            Ok((input, request, admission))
        })
        .await;
        let (input, request, admission) = match out {
            Ok(Ok(value)) => value,
            Ok(Err(err)) => {
                let _ = timeout_at(deadline, client.refuse(client_response(err))).await;
                return;
            }
            Err(_) => return,
        };
        drop(permit);

        let pipe = Pipe {
            authority: &self.authority,
            admission: &admission,
        };
        // Keeping the transfer future out of the preflight task reserves its
        // inline I/O buffers only after the durable admission has committed.
        let transfer = Box::pin(self.transfer(&pipe, &mut client, &request, input.tail()));
        let result = timeout_at(admission.deadline, transfer).await;
        if matches!(result, Ok(Ok(()))) {
            // Keep the admission until the TLS and kernel output are drained. If a check fails
            // here, the socket's abort-on-drop discards any remaining output.
            if matches!(
                timeout_at(admission.deadline, pipe.finish_client(&mut client)).await,
                Ok(Ok(()))
            ) {
                client.clean_close();
            }
        }
        drop(client);
        let _ = tokio::time::timeout(Duration::from_secs(2), self.authority.end(&admission)).await;
    }

    async fn transfer(
        &self,
        pipe: &Pipe<'_>,
        client: &mut Client,
        req: &Request,
        initial: &[u8],
    ) -> Result<(), Error> {
        // An admission is a private, owned value. The edge opens Garage once. There is
        // no upstream retry, redirect, replayable internal URL, or shared HTTP pool.
        pipe.check().await?;
        let mut garage = Socket::garage(
            pipe.wait(async {
                TcpStream::connect(self.garage)
                    .await
                    .map_err(|_| Error::Backend)
            })
            .await?,
            req.put,
        )?;
        let headers = req.to_garage(&self.host);
        pipe.to_garage(&mut garage, headers.as_bytes()).await?;
        if req.put {
            match pipe.upload(client, &mut garage, initial).await {
                Ok(()) => {}
                Err(err @ Error::Integrity) => {
                    return pipe.to_client(client, client_response(err)).await;
                }
                Err(err) => return Err(err),
            }
        } else if !initial.is_empty() || client.has_buffered_plaintext()? {
            return Err(Error::BadRequest);
        }

        let result = pipe.wait(Head::read(&mut garage)).await?;
        let response = match http::check_response(result.fields(), &pipe.admission.grant) {
            Ok(value) => value,
            Err(err) => {
                return pipe.to_client(client, client_response(err)).await;
            }
        };
        if req.put {
            if !result.tail().is_empty() {
                return Err(Error::Backend);
            }
            pipe.expect_eof(&mut garage).await?;
            return pipe.to_client(client, response.as_bytes()).await;
        }
        pipe.send_download(&mut garage, client, response.as_bytes(), result.tail())
            .await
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

    async fn upload(
        &self,
        client: &mut Client,
        garage: &mut Socket,
        initial: &[u8],
    ) -> Result<(), Error> {
        let mut remaining =
            usize::try_from(self.admission.grant.bytes).map_err(|_| Error::Integrity)?;
        let mut hash = digest::Context::new(&digest::SHA256);
        if initial.len() > remaining {
            return Err(Error::Integrity);
        }
        // Header reads can retain a short tail. It is consumed before reading any new body.
        hash.update(initial);
        remaining -= initial.len();
        if remaining == 0 {
            self.check_upload_end(client, hash)?;
            return self.to_garage(garage, initial).await;
        }
        self.to_garage(garage, initial).await?;
        while remaining > 1 {
            let record = self.wait(client.upload_chunk()).await?;
            let count = (1..=remaining)
                .contains(&record.len())
                .then_some(record.len().min(remaining - 1))
                .ok_or(Error::Integrity)?;
            hash.update(&record[..count]);
            self.to_garage(garage, &record[..count]).await?;
            client.consume_upload(count);
            remaining -= count;
        }
        // The store cannot complete the PUT until the digest and buffered tail agree.
        let mut last = [0];
        if self.wait(client.receive(&mut last)).await? != last.len() {
            return Err(Error::Integrity);
        }
        hash.update(&last);
        self.check_upload_end(client, hash)?;
        self.to_garage(garage, &last).await
    }

    fn check_upload_end(&self, client: &mut Client, hash: digest::Context) -> Result<(), Error> {
        if client.has_buffered_plaintext()? || hash.finish().as_ref() != self.admission.grant.sha256
        {
            return Err(Error::Integrity);
        }
        Ok(())
    }

    async fn send_download(
        &self,
        garage: &mut Socket,
        client: &mut Client,
        headers: &[u8],
        trailing: &[u8],
    ) -> Result<(), Error> {
        let bytes = self.admission.grant.bytes;
        if trailing.len() as u64 > bytes {
            return self
                .to_client(client, client_response(Error::Backend))
                .await;
        }
        if bytes == 0 {
            return match self.expect_eof(garage).await {
                Ok(()) => self.to_client(client, headers).await,
                Err(Error::Integrity) => {
                    self.to_client(client, client_response(Error::Backend))
                        .await
                }
                Err(err) => Err(err),
            };
        }
        self.to_client(client, headers).await?;
        self.download(garage, client, trailing).await
    }

    async fn download(
        &self,
        garage: &mut Socket,
        client: &mut Client,
        initial: &[u8],
    ) -> Result<(), Error> {
        let mut remaining = self.admission.grant.bytes;
        if initial.len() as u64 > remaining {
            return Err(Error::Integrity);
        }
        remaining -= initial.len() as u64;
        if remaining == 0 {
            self.expect_eof(garage).await?;
            return self.to_client(client, initial).await;
        }
        self.to_client(client, initial).await?;
        let mut buf = [0u8; CHUNK_BYTES];
        loop {
            let n = self
                .wait(async { garage.read(&mut buf).await.map_err(|_| Error::Backend) })
                .await?;
            if n == 0 || n as u64 > remaining {
                return Err(Error::Integrity);
            }
            remaining -= n as u64;
            if remaining == 0 {
                self.expect_eof(garage).await?;
                return self.to_client(client, &buf[..n]).await;
            }
            self.to_client(client, &buf[..n]).await?;
        }
    }

    async fn expect_eof(&self, garage: &mut Socket) -> Result<(), Error> {
        let mut extra = [0];
        let count = self
            .wait(async { garage.read(&mut extra).await.map_err(|_| Error::Backend) })
            .await?;
        if count == 0 {
            Ok(())
        } else {
            Err(Error::Integrity)
        }
    }
}
