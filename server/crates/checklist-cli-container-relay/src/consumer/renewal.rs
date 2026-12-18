//! Proactive hint-stream renewal helpers (CL-710).

use super::HintStream;
use crate::hint::HintFrame;
use checklist_client::commands::{Error, Machine};
use std::{
    future::poll_fn,
    pin::{Pin, pin},
    task::{Context, Poll},
    time::Duration,
};
use tokio::{sync::watch, time::Instant};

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
    let half = (limit / 2).max(Duration::from_secs(1));
    let renew_at = if limit > lead { limit - lead } else { half };
    (renew_at, renew_at.saturating_sub(margin))
}

/// Machine credential for a hint stream with its proactive renewal window and rotation watch.
pub struct HintMachine {
    pub machine: Machine,
    pub renew_after: Duration,
    pub rotated: watch::Receiver<u64>,
}

pub(crate) struct Opened<S> {
    pub(crate) stream: S,
    pub(crate) renew_after: Option<Duration>,
    pub(crate) rotated: Option<watch::Receiver<u64>>,
}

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
    match race_read_and_rotation(stream, rx).await {
        Err(error) if rotated_disconnect(&error, rx, before) => Ok(NextFrame::Renew),
        result => result,
    }
}

async fn race_read_and_rotation<S: HintStream>(
    stream: &mut S,
    rx: &mut watch::Receiver<u64>,
) -> Result<NextFrame, Error> {
    let (mut open, mut watch, mut read) = (true, pin!(rx.changed()), pin!(read_frame(stream)));
    poll_fn(|cx| match poll_rotation(&mut open, watch.as_mut(), cx) {
        Some(done) => Poll::Ready(done),
        None => read.as_mut().poll(cx),
    })
    .await
}

fn poll_rotation(
    open: &mut bool,
    watch: Pin<&mut impl Future<Output = Result<(), watch::error::RecvError>>>,
    cx: &mut Context<'_>,
) -> Option<Result<NextFrame, Error>> {
    if !*open {
        return None;
    }
    match watch.poll(cx) {
        Poll::Ready(Ok(())) => Some(Ok(NextFrame::Renew)),
        Poll::Ready(Err(_)) => {
            *open = false;
            None
        }
        Poll::Pending => None,
    }
}

async fn read_frame<S: HintStream>(stream: &mut S) -> Result<NextFrame, Error> {
    let next = stream.next().await?;
    Ok(next.map_or(NextFrame::Ended, |f| NextFrame::Frame(Box::new(f))))
}

#[cfg(test)]
mod tests;
