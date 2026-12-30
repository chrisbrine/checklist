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
use frame::{FrameOutcome, Frames};

pub(crate) const LIFE: Duration = Duration::from_secs(60);
const IDLE: Duration = Duration::from_secs(30);
const OUTPUT: usize = 256 * 1024;

pub(crate) struct StreamLease {
    pub(crate) _global: OwnedSemaphorePermit,
    pub(crate) _session: OwnedSemaphorePermit,
    pub(crate) _metric: checklist_domain::gateway_metrics::GatewayStreamGuard,
}

pub(crate) struct StreamDeadlines {
    pub(crate) rollover: Instant,
    pub(crate) auth_expires: Instant,
}

struct Downstream {
    frames: mpsc::Receiver<Bytes>,
    aborted: CancellationToken,
}

enum Reserve<'a> {
    Permit(mpsc::Permit<'a, Bytes>),
    Eof,
    Closed,
    Abort,
}

pub(crate) fn body(
    upstream: reqwest::Response,
    lease: StreamLease,
    lifetime: CancellationToken,
    revoked: CancellationToken,
    deadlines: StreamDeadlines,
    receipt: Receipt,
) -> Body {
    let (send, frames) = mpsc::channel(1);
    let aborted = revoked.child_token();
    let abort_guard = aborted.clone().drop_guard();
    tokio::spawn(async move {
        let _lease = lease;
        let mut receipt = receipt;
        let clean_end = tokio::select! {
            biased;
            _ = lifetime.cancelled() => false,
            _ = revoked.cancelled() => false,
            _ = sleep_until(deadlines.auth_expires) => false,
            _ = sleep_until(deadlines.rollover) => true,
            _outcome = pump(upstream, send, &mut receipt) => _outcome,
        };
        if clean_end {
            abort_guard.disarm();
        }
        receipt.log();
    });
    Body::from_stream(unfold(Some(Downstream { frames, aborted }), next))
}

async fn next(state: Option<Downstream>) -> Option<(io::Result<Bytes>, Option<Downstream>)> {
    let mut state = state?;
    tokio::select! {
        biased;
        _ = state.aborted.cancelled() => Some((Err(io::ErrorKind::ConnectionAborted.into()), None)),
        _chunk = state.frames.recv() => _chunk.map(|bytes| (Ok(bytes), Some(state))),
    }
}

async fn pump(
    response: reqwest::Response,
    send: mpsc::Sender<Bytes>,
    receipt: &mut Receipt,
) -> bool {
    let mut frames = Frames::new(response);
    let mut total = 0;
    let mut idle = Instant::now() + IDLE;
    loop {
        let permit = match reserve(&send, &mut frames).await {
            Reserve::Permit(permit) => permit,
            Reserve::Eof | Reserve::Closed => return true,
            Reserve::Abort => return false,
        };
        let outcome = tokio::select! {
            biased;
            _ = send.closed() => return true,
            _res = tokio::time::timeout_at(idle, frames.next()) => _res,
        };
        match outcome {
            Ok(FrameOutcome::Frame(frame)) if frame.len() > OUTPUT - total => return true,
            Ok(FrameOutcome::Frame(frame)) => {
                total += frame.len();
                receipt.bytes = total;
                permit.send(frame);
                idle = Instant::now() + IDLE;
            }
            Ok(FrameOutcome::Eof) => return true,
            Ok(FrameOutcome::Invalid) | Err(_) => return false,
        }
    }
}

async fn reserve<'a>(send: &'a mpsc::Sender<Bytes>, frames: &mut Frames) -> Reserve<'a> {
    match send.try_reserve() {
        Ok(permit) => return Reserve::Permit(permit),
        Err(mpsc::error::TrySendError::Closed(())) => return Reserve::Closed,
        Err(mpsc::error::TrySendError::Full(())) => {}
    }
    timeout(WRITE_TIME, wait_for_permit(send, frames))
        .await
        .unwrap_or(Reserve::Abort)
}

async fn wait_for_permit<'a>(send: &'a mpsc::Sender<Bytes>, frames: &mut Frames) -> Reserve<'a> {
    if frames.needs_chunk() {
        let read = tokio::select! {
            biased;
            _read = frames.read_chunk() => _read,
            _permit = send.reserve() => return _permit.map_or(Reserve::Closed, Reserve::Permit),
        };
        match read {
            Ok(true) => {}
            Ok(false) if frames.at_boundary() => return Reserve::Eof,
            Ok(false) | Err(()) => return Reserve::Abort,
        }
    }
    send.reserve()
        .await
        .map_or(Reserve::Closed, Reserve::Permit)
}
