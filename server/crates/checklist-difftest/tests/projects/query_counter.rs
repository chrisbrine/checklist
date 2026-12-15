use sqlx::postgres::{PgConnectOptions, PgSslMode};
use sqlx::{Connection, PgConnection, PgPool};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

pub(crate) struct CountedPg {
    pub conn: PgConnection,
    count: Arc<AtomicUsize>,
    proxy: JoinHandle<()>,
}

impl Drop for CountedPg {
    fn drop(&mut self) {
        self.proxy.abort();
    }
}

impl CountedPg {
    pub(crate) async fn connect(pool: &PgPool) -> Self {
        let base = pool.connect_options();
        let upstream = (base.get_host().to_owned(), base.get_port());
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let count = Arc::new(AtomicUsize::new(0));
        let proxy = tokio::spawn(accept_and_relay(listener, upstream, count.clone()));
        let opts: PgConnectOptions = base
            .as_ref()
            .clone()
            .host("127.0.0.1")
            .port(port)
            .ssl_mode(PgSslMode::Disable);
        let conn = PgConnection::connect_with(&opts).await.unwrap();
        Self { conn, count, proxy }
    }

    pub(crate) fn reset(&self) {
        self.count.store(0, Ordering::SeqCst);
    }

    pub(crate) fn queries(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }
}

async fn accept_and_relay(listener: TcpListener, upstream: (String, u16), count: Arc<AtomicUsize>) {
    let Ok((client, _)) = listener.accept().await else {
        return;
    };
    let Ok(server) = TcpStream::connect((upstream.0.as_str(), upstream.1)).await else {
        return;
    };
    relay(client, server, count).await;
}

async fn relay(client: TcpStream, server: TcpStream, count: Arc<AtomicUsize>) {
    let (mut cr, mut cw) = client.into_split();
    let (mut sr, mut sw) = server.into_split();
    let s2c = tokio::spawn(async move {
        let _ = tokio::io::copy(&mut sr, &mut cw).await;
    });
    let _ = forward_frontend(&mut cr, &mut sw, &count).await;
    let _ = sw.shutdown().await;
    s2c.abort();
}

async fn forward_frontend(
    reader: &mut tokio::net::tcp::OwnedReadHalf,
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    count: &AtomicUsize,
) -> std::io::Result<()> {
    forward_startup(reader, writer).await?;
    while forward_frame(reader, writer, count).await? {}
    Ok(())
}

async fn forward_frame(
    reader: &mut tokio::net::tcp::OwnedReadHalf,
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    count: &AtomicUsize,
) -> std::io::Result<bool> {
    let mut header = [0u8; 5];
    if reader.read_exact(&mut header).await.is_err() {
        return Ok(false);
    }
    let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
    if len < 4 {
        return Ok(false);
    }
    let mut payload = vec![0u8; len - 4];
    reader.read_exact(&mut payload).await?;
    if matches!(header[0], b'Q' | b'E') {
        count.fetch_add(1, Ordering::SeqCst);
    }
    writer.write_all(&header).await?;
    writer.write_all(&payload).await?;
    Ok(true)
}

async fn forward_startup(
    reader: &mut tokio::net::tcp::OwnedReadHalf,
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
) -> std::io::Result<()> {
    if forward_startup_packet(reader, writer).await? {
        let _ = forward_startup_packet(reader, writer).await?;
    }
    Ok(())
}

async fn forward_startup_packet(
    reader: &mut tokio::net::tcp::OwnedReadHalf,
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
) -> std::io::Result<bool> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len < 4 {
        return Ok(false);
    }
    let mut body = vec![0u8; len - 4];
    reader.read_exact(&mut body).await?;
    writer.write_all(&len_buf).await?;
    writer.write_all(&body).await?;
    Ok(len == 8 && body == 80_877_103u32.to_be_bytes())
}
