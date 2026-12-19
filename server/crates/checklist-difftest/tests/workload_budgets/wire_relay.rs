//! Bidirectional PostgreSQL v3 frame relay for query, byte, and transaction timing telemetry.

use super::wire::WireMetrics;
use std::sync::{Arc, Mutex, atomic::Ordering};
use std::time::Instant;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

struct ConnTxClock {
    last_tx_state: u8,
    tx_started: Option<Instant>,
    stmt_started: Option<Instant>,
}

pub(super) async fn run_accept_loop(
    listener: TcpListener,
    upstream: (String, u16),
    metrics: Arc<WireMetrics>,
) {
    while let Ok((client, _)) = listener.accept().await {
        let _ = client.set_nodelay(true);
        let target = upstream.clone();
        let shared = metrics.clone();
        tokio::spawn(handle_client(client, target, shared));
    }
}

async fn handle_client(client: TcpStream, target: (String, u16), shared: Arc<WireMetrics>) {
    if let Ok(server) = TcpStream::connect((target.0.as_str(), target.1)).await {
        let _ = server.set_nodelay(true);
        bridge_streams(client, server, shared).await;
    }
}

async fn bridge_streams(client: TcpStream, server: TcpStream, metrics: Arc<WireMetrics>) {
    let (mut c_rx, mut c_tx) = client.into_split();
    let (mut s_rx, mut s_tx) = server.into_split();
    let tx_clock = Arc::new(Mutex::new(ConnTxClock {
        last_tx_state: b'I',
        tx_started: None,
        stmt_started: None,
    }));
    let s_metrics = metrics.clone();
    let s_clock = tx_clock.clone();
    let server_to_client = tokio::spawn(async move {
        let _ = relay_frames(&mut s_rx, &mut c_tx, |tag, body| {
            observe_backend_frame(tag, body, &s_metrics, &s_clock);
        })
        .await;
    });
    if forward_startup(&mut c_rx, &mut s_tx).await.is_ok() {
        let _ = relay_frames(&mut c_rx, &mut s_tx, |tag, _| {
            observe_frontend_frame(tag, &metrics, &tx_clock);
        })
        .await;
    }
    let _ = s_tx.shutdown().await;
    server_to_client.abort();
}

async fn relay_frames(
    rx: &mut tokio::net::tcp::OwnedReadHalf,
    tx: &mut tokio::net::tcp::OwnedWriteHalf,
    mut on_frame: impl FnMut(u8, &[u8]),
) -> std::io::Result<()> {
    let mut header = [0u8; 5];
    let mut frame = Vec::with_capacity(4096);
    while rx.read_exact(&mut header).await.is_ok() {
        let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
        if len < 4 {
            break;
        }
        frame.resize(len + 1, 0);
        frame[..5].copy_from_slice(&header);
        rx.read_exact(&mut frame[5..]).await?;
        on_frame(header[0], &frame[5..]);
        tx.write_all(&frame).await?;
    }
    Ok(())
}

async fn forward_startup(
    rx: &mut tokio::net::tcp::OwnedReadHalf,
    tx: &mut tokio::net::tcp::OwnedWriteHalf,
) -> std::io::Result<()> {
    let mut len_buf = [0u8; 4];
    rx.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len < 4 {
        return Ok(());
    }
    let mut frame = vec![0u8; len];
    frame[..4].copy_from_slice(&len_buf);
    rx.read_exact(&mut frame[4..]).await?;
    tx.write_all(&frame).await?;
    Ok(())
}

fn observe_frontend_frame(tag: u8, metrics: &WireMetrics, tx_clock: &Mutex<ConnTxClock>) {
    // Only count frames and mark statement start; never retain bind arguments or SQL literals.
    if !metrics.is_recording() {
        return;
    }
    match tag {
        b'Q' => {
            metrics.simple_queries.fetch_add(1, Ordering::Relaxed);
            mark_stmt_start(tx_clock);
        }
        b'E' => {
            metrics.extended_executes.fetch_add(1, Ordering::Relaxed);
            mark_stmt_start(tx_clock);
        }
        b'S' => {
            metrics.syncs.fetch_add(1, Ordering::Relaxed);
        }
        _ => {}
    }
}

fn mark_stmt_start(tx_clock: &Mutex<ConnTxClock>) {
    let mut guard = tx_clock.lock().unwrap();
    let now = Instant::now();
    if guard.stmt_started.is_none() {
        guard.stmt_started = Some(now);
    }
    if guard.last_tx_state == b'I' && guard.tx_started.is_none() {
        guard.tx_started = Some(now);
    }
}

fn observe_backend_frame(
    tag: u8,
    body: &[u8],
    metrics: &WireMetrics,
    tx_clock: &Mutex<ConnTxClock>,
) {
    if metrics.is_recording() {
        metrics
            .pg_wire_response_bytes
            .fetch_add((body.len() + 5) as u64, Ordering::Relaxed);
        if tag == b'D' {
            metrics.data_rows.fetch_add(1, Ordering::Relaxed);
            metrics
                .pg_result_bytes
                .fetch_add(body.len() as u64, Ordering::Relaxed);
        }
    }
    if tag == b'Z' && !body.is_empty() {
        update_tx_state(body[0], metrics, tx_clock);
    }
}

fn update_tx_state(state: u8, metrics: &WireMetrics, tx_clock: &Mutex<ConnTxClock>) {
    let finished_us = {
        let mut guard = tx_clock.lock().unwrap();
        let finished = if state == b'I' {
            let start = guard.tx_started.take().or(guard.stmt_started.take());
            guard.stmt_started = None;
            start.map(|t| t.elapsed().as_micros() as u64)
        } else {
            let fallback = guard.stmt_started.unwrap_or_else(Instant::now);
            guard.tx_started.get_or_insert(fallback);
            guard.stmt_started = None;
            None
        };
        guard.last_tx_state = state;
        finished
    };
    if let Some(us) = finished_us {
        metrics.push_tx_us(us);
    }
}
