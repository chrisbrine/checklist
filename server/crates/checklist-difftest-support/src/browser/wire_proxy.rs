//! Wire-level PostgreSQL protocol statement and round-trip counter proxy.

use super::wire_trace::ConnStatements;
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};

#[derive(Default)]
pub struct WireCounts {
    simple: AtomicUsize,
    execute: AtomicUsize,
    sync: AtomicUsize,
    executed: Mutex<Vec<String>>,
}

impl WireCounts {
    pub fn reset(&self) {
        self.simple.store(0, Ordering::SeqCst);
        self.execute.store(0, Ordering::SeqCst);
        self.sync.store(0, Ordering::SeqCst);
        self.executed.lock().unwrap().clear();
    }

    /// The SQL text of every statement counted since the last reset, in wire order.
    pub fn executed(&self) -> Vec<String> {
        self.executed.lock().unwrap().clone()
    }

    pub fn snapshot(&self) -> (usize, usize, usize) {
        (
            self.simple.load(Ordering::SeqCst),
            self.execute.load(Ordering::SeqCst),
            self.sync.load(Ordering::SeqCst),
        )
    }

    pub fn statements(&self) -> usize {
        self.simple.load(Ordering::SeqCst) + self.execute.load(Ordering::SeqCst)
    }

    pub fn round_trips(&self) -> usize {
        self.simple.load(Ordering::SeqCst) + self.sync.load(Ordering::SeqCst)
    }
}

pub struct WireProxy {
    port: u16,
    pub counts: Arc<WireCounts>,
    accept_task: JoinHandle<()>,
}

impl Drop for WireProxy {
    fn drop(&mut self) {
        self.accept_task.abort();
    }
}

impl WireProxy {
    pub async fn start(base: &PgConnectOptions) -> Self {
        let upstream = (base.get_host().to_owned(), base.get_port());
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let counts = Arc::new(WireCounts::default());
        let accept_task = tokio::spawn(accept_proxy_loop(listener, upstream, counts.clone()));
        Self {
            port,
            counts,
            accept_task,
        }
    }

    pub fn connect_options(&self, base: &PgConnectOptions, db: &str) -> PgConnectOptions {
        base.clone()
            .database(db)
            .host("127.0.0.1")
            .port(self.port)
            .ssl_mode(PgSslMode::Disable)
    }
}

async fn accept_proxy_loop(
    listener: TcpListener,
    upstream: (String, u16),
    shared: Arc<WireCounts>,
) {
    while let Ok((client, _)) = listener.accept().await {
        tokio::spawn(connect_and_proxy(client, upstream.clone(), shared.clone()));
    }
}

async fn connect_and_proxy(client: TcpStream, target: (String, u16), metrics: Arc<WireCounts>) {
    if let Ok(server) = TcpStream::connect((target.0.as_str(), target.1)).await {
        client.set_nodelay(true).unwrap();
        server.set_nodelay(true).unwrap();
        proxy_conn(client, server, metrics).await;
    }
}

async fn proxy_conn(client: TcpStream, server: TcpStream, counts: Arc<WireCounts>) {
    let (mut c_rx, mut c_tx) = client.into_split();
    let (mut s_rx, mut s_tx) = server.into_split();
    let back = tokio::spawn(async move {
        let _ = tokio::io::copy(&mut s_rx, &mut c_tx).await;
    });
    let _ = forward_pg_client(&mut c_rx, &mut s_tx, &counts).await;
    let _ = s_tx.shutdown().await;
    back.abort();
}

async fn forward_pg_client(
    rx: &mut tokio::net::tcp::OwnedReadHalf,
    tx: &mut tokio::net::tcp::OwnedWriteHalf,
    counts: &WireCounts,
) -> std::io::Result<()> {
    if copy_startup_msg(rx, tx).await? {
        let _ = copy_startup_msg(rx, tx).await?;
    }
    let mut head = [0u8; 5];
    let mut statements = ConnStatements::default();
    while rx.read_exact(&mut head).await.is_ok() {
        let size = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        if size < 4 {
            break;
        }
        let mut body = vec![0u8; size - 4];
        rx.read_exact(&mut body).await?;
        record_pg_frame(head[0], counts);
        if let Some(sql) = statements.observe(head[0], &body) {
            counts.executed.lock().unwrap().push(sql);
        }
        tx.write_all(&head).await?;
        tx.write_all(&body).await?;
    }
    Ok(())
}

fn record_pg_frame(tag: u8, counts: &WireCounts) {
    match tag {
        b'Q' => {
            counts.simple.fetch_add(1, Ordering::SeqCst);
        }
        b'E' => {
            counts.execute.fetch_add(1, Ordering::SeqCst);
        }
        b'S' => {
            counts.sync.fetch_add(1, Ordering::SeqCst);
        }
        _ => {}
    }
}

async fn copy_startup_msg(
    rx: &mut tokio::net::tcp::OwnedReadHalf,
    tx: &mut tokio::net::tcp::OwnedWriteHalf,
) -> std::io::Result<bool> {
    let mut len_bytes = [0u8; 4];
    rx.read_exact(&mut len_bytes).await?;
    let total = u32::from_be_bytes(len_bytes) as usize;
    if total < 4 {
        return Ok(false);
    }
    let mut payload = vec![0u8; total - 4];
    rx.read_exact(&mut payload).await?;
    tx.write_all(&len_bytes).await?;
    tx.write_all(&payload).await?;
    Ok(total == 8 && payload == 80_877_103u32.to_be_bytes())
}
