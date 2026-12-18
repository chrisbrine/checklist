//! Proactive hint-stream renewal helpers (CL-710).

use super::HintStream;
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
    if lead.is_zero() {
        return (limit, limit);
    }
    let renew_at = if limit > lead {
        limit - lead
    } else {
        (limit / 2).max(Duration::from_secs(1))
    };
    (renew_at, renew_at.saturating_sub(margin))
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

pub(super) async fn next_or_renew<S: HintStream>(
    stream: &mut S,
    deadline: Option<Instant>,
    rotated: Option<&mut watch::Receiver<u64>>,
) -> Result<NextFrame, Error> {
    let step = next_or_rotated(stream, rotated);
    match deadline {
        Some(at) => tokio::time::timeout_at(at, step)
            .await
            .unwrap_or(Ok(NextFrame::Renew)),
        None => step.await,
    }
}

pub(super) fn rotated_disconnect(error: &Error, rx: &watch::Receiver<u64>, before: u64) -> bool {
    let disconnected = matches!(error, Error::Network)
        || matches!(error, Error::Http(status) if status.as_u16() == 401);
    disconnected && (rx.has_changed().unwrap_or(false) || *rx.borrow() != before)
}

async fn next_or_rotated<S: HintStream>(
    stream: &mut S,
    rotated: Option<&mut watch::Receiver<u64>>,
) -> Result<NextFrame, Error> {
    let Some(rx) = rotated else {
        return read_frame(stream).await;
    };
    let before = *rx.borrow();
    let result = race_read_and_rotation(stream, rx).await;
    if let Err(error) = &result
        && rotated_disconnect(error, rx, before)
    {
        return Ok(NextFrame::Renew);
    }
    result
}

async fn race_read_and_rotation<S: HintStream>(
    stream: &mut S,
    rx: &mut watch::Receiver<u64>,
) -> Result<NextFrame, Error> {
    let mut watch_open = true;
    let mut watch = std::pin::pin!(rx.changed());
    let mut read = std::pin::pin!(read_frame(stream));
    std::future::poll_fn(|cx| {
        if watch_open && let std::task::Poll::Ready(changed) = watch.as_mut().poll(cx) {
            if changed.is_ok() {
                return std::task::Poll::Ready(Ok(NextFrame::Renew));
            }
            watch_open = false;
        }
        read.as_mut().poll(cx)
    })
    .await
}

async fn read_frame<S: HintStream>(stream: &mut S) -> Result<NextFrame, Error> {
    Ok(stream
        .next()
        .await?
        .map_or(NextFrame::Ended, |f| NextFrame::Frame(Box::new(f))))
}

#[cfg(test)]
mod tests;
