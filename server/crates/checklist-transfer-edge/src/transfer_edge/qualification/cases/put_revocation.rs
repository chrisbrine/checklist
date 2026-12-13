use super::{Fence, fail_recheck, stall};
use crate::transfer_edge::qualification::Fixture;
use std::{io::ErrorKind, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    time::timeout,
};

#[path = "put_deadline.rs"]
mod put_deadline;

const PREFIX_BYTES: usize = 8192;

/// Revoke an admitted upload by each fence, then check the upload deadline.
/// Return that deadline in seconds.
pub(super) async fn verify_all(fx: &Fixture) -> f64 {
    for fence in [Fence::Project, Fence::Issuer] {
        verify(fx, fence).await;
    }
    put_deadline::verify(fx).await
}

async fn verify(fx: &Fixture, fence: Fence) {
    let issuer = fx.issuer().await;
    let upload = fx.put(&issuer, 1_048_576, [0; 32]).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway = fx
        .edge(listener.local_addr().unwrap(), Duration::from_secs(8))
        .await;
    let (arrived, ready) = oneshot::channel();
    let backend = tokio::spawn(watch_backend(listener, arrived));
    let mut client = stall(fx, &gateway, &upload.grant).await;
    timeout(Duration::from_secs(3), ready)
        .await
        .unwrap()
        .unwrap();
    assert!(fail_recheck(fx, &issuer, &fence).await.is_none());
    let _ = client.write_all(&[1; PREFIX_BYTES]).await;
    timeout(Duration::from_secs(3), backend)
        .await
        .unwrap()
        .unwrap();
    let end = timeout(Duration::from_secs(3), client.read(&mut [0]))
        .await
        .unwrap();
    assert!(matches!(end, Ok(0) | Err(_)));
    fx.wait_admissions(0).await;
}

async fn watch_backend(listener: TcpListener, arrived: oneshot::Sender<()>) {
    let (io, _) = listener.accept().await.unwrap();
    let mut backend = BufReader::new(io);
    read_request_head(&mut backend).await;
    let mut prefix = [0xff; PREFIX_BYTES];
    backend.read_exact(&mut prefix).await.unwrap();
    assert_eq!(prefix, [0; PREFIX_BYTES]);
    arrived.send(()).unwrap();
    let result = backend.read(&mut [0]).await;
    assert!(
        matches!(result, Ok(0))
            || result.is_err_and(|err| err.kind() == ErrorKind::ConnectionReset),
        "the backend received bytes after revocation"
    );
}

async fn read_request_head(backend: &mut BufReader<TcpStream>) {
    let mut line = Vec::new();
    loop {
        assert_ne!(backend.read_until(b'\n', &mut line).await.unwrap(), 0);
        if line == b"\r\n" {
            return;
        }
        line.clear();
    }
}
