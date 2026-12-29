mod frame;

use axum::body::{Body, Bytes};
use futures_util::stream::unfold;
use std::{io, time::Duration};
use tokio::{
    sync::{OwnedSemaphorePermit, mpsc},
    time::{Instant, sleep_until, timeout},
};
use tokio_util::sync::CancellationToken;

use crate::{proxy::Receipt, transport::WRITE_TIME};
use frame::Frames;

pub(crate) const LIFE: Duration = Duration::from_secs(60);
const IDLE: Duration = Duration::from_secs(30);
const OUTPUT: usize = 256 * 1024;

pub(crate) struct StreamLease {
    pub(crate) _global: OwnedSemaphorePermit,
    pub(crate) _session: OwnedSemaphorePermit,
}

struct Downstream {
    frames: mpsc::Receiver<Bytes>,
    stopped: CancellationToken,
}

pub(crate) fn body(
    upstream: reqwest::Response,
    lease: StreamLease,
    lifetime: CancellationToken,
    revoked: CancellationToken,
    expires: Instant,
    receipt: Receipt,
) -> Body {
    let (send, frames) = mpsc::channel(1);
    let stopped = CancellationToken::new();
    let finished = stopped.clone();
    tokio::spawn(async move {
        let _lease = lease;
        let mut receipt = receipt;
        let guard = finished.drop_guard();
        tokio::select! {
            biased;
            _ = lifetime.cancelled() => {},
            _ = revoked.cancelled() => {},
            _ = sleep_until(expires) => {},
            _ = pump(upstream, send, &mut receipt) => {},
        };
        drop(guard);
        receipt.log();
    });
    Body::from_stream(unfold(Some(Downstream { frames, stopped }), next))
}

async fn next(state: Option<Downstream>) -> Option<(io::Result<Bytes>, Option<Downstream>)> {
    let mut state = state?;
    let chunk = tokio::select! {
        biased;
        _ = state.stopped.cancelled() => None,
        _chunk = state.frames.recv() => _chunk,
    };
    match chunk {
        Some(chunk) => Some((Ok(chunk), Some(state))),
        None => Some((Err(io::ErrorKind::ConnectionAborted.into()), None)),
    }
}

async fn pump(response: reqwest::Response, send: mpsc::Sender<Bytes>, receipt: &mut Receipt) {
    let mut frames = Frames::new(response);
    let mut total = 0;
    let mut idle = Instant::now() + IDLE;
    loop {
        let Some(permit) = reserve(&send, &mut frames).await else {
            break;
        };
        let Some(frame) = (tokio::select! {
            biased;
            _ = send.closed() => None,
            _frame = tokio::time::timeout_at(idle, frames.next()) => _frame.ok().flatten(),
        }) else {
            break;
        };
        if frame.len() > OUTPUT - total {
            break;
        }
        total += frame.len();
        receipt.bytes = total;
        permit.send(frame);
        idle = Instant::now() + IDLE;
    }
}

async fn reserve<'a>(
    send: &'a mpsc::Sender<Bytes>,
    frames: &mut Frames,
) -> Option<mpsc::Permit<'a, Bytes>> {
    match send.try_reserve() {
        Ok(permit) => return Some(permit),
        Err(mpsc::error::TrySendError::Closed(())) => return None,
        Err(mpsc::error::TrySendError::Full(())) => {}
    }
    timeout(WRITE_TIME, async {
        if frames.needs_chunk() {
            tokio::select! {
                biased;
                _read = frames.read_chunk() => { _read?; },
                _permit = send.reserve() => return _permit.ok(),
            }
        }
        send.reserve().await.ok()
    })
    .await
    .ok()
    .flatten()
}
