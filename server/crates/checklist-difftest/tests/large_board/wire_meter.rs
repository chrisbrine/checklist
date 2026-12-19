//! CL-715 loopback PostgreSQL wire meter. It forwards one test connection unchanged and
//! counts the server-to-client bytes, the SQL statements executed (`Execute` and simple
//! `Query` messages) and the `DataRow` messages, and can keep the server bytes so a test
//! can prove which stored values SQL returned. TLS stays off so the bytes are readable.
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use sqlx::{Connection, PgConnection};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WireTotals {
    pub(crate) server_bytes: u64,
    pub(crate) statements: u64,
    pub(crate) rows: u64,
}

#[derive(Default)]
struct Counters {
    server_bytes: AtomicU64,
    statements: AtomicU64,
    rows: AtomicU64,
    capturing: AtomicBool,
    captured: Mutex<Vec<u8>>,
}

pub(crate) struct WireMeter {
    counters: Arc<Counters>,
    options: PgConnectOptions,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for WireMeter {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl WireMeter {
    /// Listen on loopback and forward each accepted connection to `upstream`.
    pub(crate) async fn start(upstream: &PgConnectOptions) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let target = format!("{}:{}", upstream.get_host(), upstream.get_port());
        let counters = Arc::new(Counters::default());
        let task = tokio::spawn(accept(listener, target, counters.clone()));
        let options = upstream
            .clone()
            .host("127.0.0.1")
            .port(port)
            .ssl_mode(PgSslMode::Disable);
        Self {
            counters,
            options,
            task,
        }
    }

    pub(crate) async fn connect(&self) -> PgConnection {
        PgConnection::connect_with(&self.options).await.unwrap()
    }

    pub(crate) fn totals(&self) -> WireTotals {
        WireTotals {
            server_bytes: self.counters.server_bytes.load(Ordering::SeqCst),
            statements: self.counters.statements.load(Ordering::SeqCst),
            rows: self.counters.rows.load(Ordering::SeqCst),
        }
    }

    /// Start keeping the server bytes, dropping any kept before.
    pub(crate) fn capture(&self) {
        lock(&self.counters.captured).clear();
        self.counters.capturing.store(true, Ordering::SeqCst);
    }

    /// Stop keeping the server bytes and return them.
    pub(crate) fn take(&self) -> Vec<u8> {
        self.counters.capturing.store(false, Ordering::SeqCst);
        std::mem::take(&mut *lock(&self.counters.captured))
    }
}

impl WireTotals {
    pub(crate) fn since(self, before: Self) -> Self {
        Self {
            server_bytes: self.server_bytes - before.server_bytes,
            statements: self.statements - before.statements,
            rows: self.rows - before.rows,
        }
    }
}

fn lock(captured: &Mutex<Vec<u8>>) -> std::sync::MutexGuard<'_, Vec<u8>> {
    captured.lock().unwrap_or_else(PoisonError::into_inner)
}

async fn accept(listener: TcpListener, target: String, counters: Arc<Counters>) {
    while let Ok((client, _)) = listener.accept().await {
        let server = TcpStream::connect(&target).await.unwrap();
        tokio::spawn(relay(client, server, counters.clone()));
    }
}

async fn relay(client: TcpStream, server: TcpStream, counters: Arc<Counters>) {
    let (client_read, client_write) = client.into_split();
    let (server_read, server_write) = server.into_split();
    let upstream = tokio::spawn(client_pump(client_read, server_write, counters.clone()));
    server_pump(server_read, client_write, counters).await;
    upstream.abort();
}

/// Forward client messages, counting `Execute` and simple `Query` messages.
async fn client_pump(mut from: OwnedReadHalf, mut to: OwnedWriteHalf, counters: Arc<Counters>) {
    let mut frames = Frames::new(true);
    let mut buf = vec![0_u8; 64 * 1024];
    while let Ok(read @ 1..) = from.read(&mut buf).await {
        let statements = frames.feed(&buf[..read], |kind| matches!(kind, b'E' | b'Q'));
        counters.statements.fetch_add(statements, Ordering::SeqCst);
        if to.write_all(&buf[..read]).await.is_err() {
            return;
        }
    }
}

/// Forward server messages, counting bytes and `DataRow` messages and keeping the bytes
/// while capturing.
async fn server_pump(mut from: OwnedReadHalf, mut to: OwnedWriteHalf, counters: Arc<Counters>) {
    let mut frames = Frames::new(false);
    let mut buf = vec![0_u8; 64 * 1024];
    while let Ok(read @ 1..) = from.read(&mut buf).await {
        let chunk = &buf[..read];
        let rows = frames.feed(chunk, |kind| kind == b'D');
        counters.rows.fetch_add(rows, Ordering::SeqCst);
        counters
            .server_bytes
            .fetch_add(read as u64, Ordering::SeqCst);
        if counters.capturing.load(Ordering::SeqCst) {
            lock(&counters.captured).extend_from_slice(chunk);
        }
        if to.write_all(chunk).await.is_err() {
            return;
        }
    }
}

/// Splits one direction of the protocol into messages. The client's first message (the
/// startup packet) has no type byte.
struct Frames {
    untyped_first: bool,
    pending: Vec<u8>,
}

impl Frames {
    fn new(untyped_first: bool) -> Self {
        Self {
            untyped_first,
            pending: Vec::with_capacity(64 * 1024),
        }
    }

    /// Add bytes and return how many complete messages matched `counted`.
    fn feed(&mut self, bytes: &[u8], counted: impl Fn(u8) -> bool) -> u64 {
        self.pending.extend_from_slice(bytes);
        let mut matched = 0;
        let mut start = 0;
        while let Some((length, kind)) = self.frame_at(start) {
            matched += u64::from(kind.is_some_and(&counted));
            self.untyped_first = false;
            start += length;
        }
        self.pending.drain(..start);
        matched
    }

    /// The length and type byte of the complete message at `start`, if one is pending.
    fn frame_at(&self, start: usize) -> Option<(usize, Option<u8>)> {
        let typed = usize::from(!self.untyped_first);
        let rest = self.pending.get(start..)?;
        let size = rest.get(typed..typed + 4)?;
        let length = typed + u32::from_be_bytes(size.try_into().ok()?) as usize;
        (rest.len() >= length).then(|| (length, (typed == 1).then(|| rest[0])))
    }
}
