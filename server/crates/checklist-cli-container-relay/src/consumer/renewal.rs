//! Proactive hint-stream renewal helpers (CL-710).

use super::{HintStream, PAUSE};
use crate::hint::HintFrame;
use checklist_client::commands::{Error, Machine};
use std::time::Duration;
use tokio::{sync::watch, time::Instant};

/// Minimum connection age before a local renewal reconnects without a backoff pause.
pub(super) const MIN_RENEW_AGE: Duration = Duration::from_secs(1);

/// Compute `(renew_at, rotate_at)` for a machine credential from its `expires_in` seconds,
/// ensuring hint streams renew before either `rotate_after` or token expiry.
pub fn hint_renewal_window(
    expires_in: Option<u64>,
    rotate_after: Duration,
    lead: Duration,
    margin: Duration,
) -> (Duration, Duration) {
    let secs = expires_in.unwrap_or(600);
    let safe = if secs > 60 {
        secs - 60
    } else {
        (secs / 2).max(1)
    };
    let limit = rotate_after.min(Duration::from_secs(safe));
    let renew_at = if lead.is_zero() {
        limit
    } else if limit > lead {
        limit - lead
    } else {
        (limit / 2).max(Duration::from_secs(1))
    };
    let rotate_at = if lead.is_zero() {
        renew_at
    } else {
        renew_at.saturating_sub(margin)
    };
    (renew_at, rotate_at)
}

/// Machine credential for a hint stream with its proactive renewal window and rotation watch.
pub struct HintMachine {
    pub machine: Machine,
    pub renew_after: Duration,
    pub rotated: watch::Receiver<u64>,
}

/// An opened hint stream paired with optional local renewal triggers.
pub(crate) struct Opened<S> {
    pub(crate) stream: S,
    pub(crate) renew_after: Option<Duration>,
    pub(crate) rotated: Option<watch::Receiver<u64>>,
}

/// Result of one hint stream connection cycle.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Connected {
    Unpaired,
    Ended,
    Renewed,
}

pub(super) enum NextFrame {
    Frame(Box<HintFrame>),
    Ended,
    Renew,
}

pub(super) fn renew_sleep(lasted: Duration) -> Duration {
    if lasted >= MIN_RENEW_AGE {
        Duration::ZERO
    } else {
        PAUSE
    }
}

pub(super) async fn sleep_if_nonzero(sleep: Duration) {
    if !sleep.is_zero() {
        tokio::time::sleep(sleep).await;
    }
}

pub(super) async fn next_or_renew<S: HintStream>(
    stream: &mut S,
    deadline: Option<Instant>,
    rotated: Option<&mut watch::Receiver<u64>>,
) -> Result<NextFrame, Error> {
    let step = next_or_rotated(stream, rotated);
    let Some(at) = deadline else {
        return step.await;
    };
    tokio::time::timeout_at(at, step)
        .await
        .unwrap_or(Ok(NextFrame::Renew))
}

async fn next_or_rotated<S: HintStream>(
    stream: &mut S,
    rotated: Option<&mut watch::Receiver<u64>>,
) -> Result<NextFrame, Error> {
    let Some(rx) = rotated else {
        return read_frame(stream).await;
    };
    let mut watch_open = true;
    let mut watch = std::pin::pin!(rx.changed());
    let mut read = std::pin::pin!(read_frame(stream));
    std::future::poll_fn(|cx| {
        if watch_open && poll_watch_rotated(watch.as_mut(), cx, &mut watch_open) {
            return std::task::Poll::Ready(Ok(NextFrame::Renew));
        }
        read.as_mut().poll(cx)
    })
    .await
}

fn poll_watch_rotated(
    watch: std::pin::Pin<&mut impl Future<Output = Result<(), watch::error::RecvError>>>,
    cx: &mut std::task::Context<'_>,
    watch_open: &mut bool,
) -> bool {
    match watch.poll(cx) {
        std::task::Poll::Ready(Ok(())) => true,
        std::task::Poll::Ready(Err(_)) => {
            *watch_open = false;
            false
        }
        std::task::Poll::Pending => false,
    }
}

async fn read_frame<S: HintStream>(stream: &mut S) -> Result<NextFrame, Error> {
    Ok(stream
        .next()
        .await?
        .map_or(NextFrame::Ended, |f| NextFrame::Frame(Box::new(f))))
}
