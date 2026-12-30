//! Coalesced single-flight wake frontier preventing unrelated-project SSE thundering herds.

use axum::body::Bytes;
use checklist_store_activity_service::activity::{ObservedEvents, StreamWakeScope};
use std::{
    collections::VecDeque,
    future::pending,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::watch, time::Instant};

const MAX_BATCHES: usize = 64;
pub(super) const WAKE_COALESCE: Duration = Duration::from_millis(5);

#[derive(Default)]
pub(super) struct WakeFrontier {
    inner: Mutex<FrontierState>,
}

#[derive(Default)]
struct FrontierState {
    in_flight: Option<watch::Receiver<bool>>,
    last_started: Option<Instant>,
    last_epoch: i64,
    last_head: i64,
    batches: VecDeque<ObservedEvents>,
}

pub(super) enum WakeAction {
    Probe(LeaderGuard),
    Wait(watch::Receiver<bool>),
    Skip,
}

pub(super) struct LeaderGuard {
    frontier: Arc<WakeFrontier>,
    done: watch::Sender<bool>,
}

impl Drop for LeaderGuard {
    fn drop(&mut self) {
        if let Ok(mut state) = self.frontier.inner.lock() {
            state.in_flight = None;
        }
        let _ = self.done.send(true);
    }
}

impl WakeFrontier {
    pub(super) fn begin_wake(
        self: &Arc<Self>,
        woke_at: Instant,
        scope: &StreamWakeScope,
    ) -> WakeAction {
        let Ok(mut state) = self.inner.lock() else {
            let (done, _rx) = watch::channel(false);
            return WakeAction::Probe(LeaderGuard {
                frontier: self.clone(),
                done,
            });
        };
        if let Some(done) = &state.in_flight {
            return WakeAction::Wait(done.clone());
        }
        if state.last_started.is_some_and(|started| started >= woke_at) && !state.needs_query(scope)
        {
            return WakeAction::Skip;
        }
        let (done, rx) = watch::channel(false);
        state.in_flight = Some(rx);
        WakeAction::Probe(LeaderGuard {
            frontier: self.clone(),
            done,
        })
    }

    pub(super) fn record(&self, started_at: Instant, scope: &StreamWakeScope) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        if state.last_started.is_none_or(|prev| started_at >= prev) {
            state.last_started = Some(started_at);
        }
        if scope.epoch > state.last_epoch
            || (scope.epoch == state.last_epoch && scope.head >= state.last_head)
        {
            state.last_epoch = scope.epoch;
            state.last_head = scope.head;
        }
        if let Some(batch) = &scope.observed_batch {
            state.push_batch(batch.clone());
        }
    }

    pub(super) fn can_skip(&self, woke_at: Instant, scope: &StreamWakeScope) -> bool {
        let Ok(state) = self.inner.lock() else {
            return false;
        };
        state.last_started.is_some_and(|started| started >= woke_at) && !state.needs_query(scope)
    }
}

impl FrontierState {
    fn push_batch(&mut self, batch: ObservedEvents) {
        self.batches.push_back(batch);
        while self.batches.len() > MAX_BATCHES {
            self.batches.pop_front();
            crate::metrics::server_metrics().record_sse_lag();
        }
    }

    fn next_batch(&self, epoch: i64, covered: i64) -> Option<&ObservedEvents> {
        self.batches
            .iter()
            .filter(|b| b.epoch == epoch && b.after <= covered && b.head > covered)
            .max_by_key(|b| b.head)
    }

    fn needs_query(&self, scope: &StreamWakeScope) -> bool {
        if scope.epoch != self.last_epoch || scope.position > self.last_head {
            return true;
        }
        let mut covered = scope.position;
        while covered < self.last_head {
            match self
                .next_batch(scope.epoch, covered)
                .filter(|b| !batch_matches(b, scope.watched_projects.as_deref()))
            {
                Some(batch) => covered = batch.head,
                None => return true,
            }
        }
        false
    }
}

fn batch_matches(batch: &ObservedEvents, watched: Option<&[String]>) -> bool {
    if batch.has_global {
        return true;
    }
    if batch.projects.is_empty() {
        return false;
    }
    let Some(watched) = watched else {
        return true;
    };
    batch
        .projects
        .iter()
        .any(|project| watched.binary_search(project).is_ok())
}

pub(super) async fn wait_for_shutdown(shutdown: Option<&mut watch::Receiver<bool>>) {
    match shutdown {
        Some(shutdown) => checklist_api_base::stream::wait_for_shutdown(shutdown).await,
        None => pending::<()>().await,
    }
}

pub(super) fn is_shutting_down(shutdown: Option<&watch::Receiver<bool>>) -> bool {
    shutdown.is_some_and(|rx| *rx.borrow())
}

pub(super) enum WaitOutcome {
    Ready(bool, Option<LeaderGuard>),
    Continue,
    Close,
}

pub(super) async fn wait_for_wake_or_heartbeat(
    frontier: &Arc<WakeFrontier>,
    scope: &StreamWakeScope,
    wake: &mut Option<watch::Receiver<()>>,
    shutdown: &mut Option<watch::Receiver<bool>>,
    heartbeat_at: Instant,
) -> WaitOutcome {
    let Some(rx) = wake.as_mut() else {
        return tokio::select! {
            biased;
            () = wait_for_shutdown(shutdown.as_mut()) => WaitOutcome::Close,
            () = tokio::time::sleep_until(heartbeat_at) => WaitOutcome::Ready(true, None),
        };
    };
    let ready = tokio::select! {
        biased;
        () = wait_for_shutdown(shutdown.as_mut()) => return WaitOutcome::Close,
        () = tokio::time::sleep_until(heartbeat_at) => return WaitOutcome::Ready(true, None),
        _ready = rx.changed() => _ready.is_ok(),
    };
    if !ready {
        *wake = None;
        return WaitOutcome::Continue;
    }
    coordinate_wake(
        frontier,
        Instant::now(),
        scope,
        wake,
        shutdown,
        heartbeat_at,
    )
    .await
}

pub(super) async fn coordinate_wake(
    frontier: &Arc<WakeFrontier>,
    woke_at: Instant,
    scope: &StreamWakeScope,
    wake: &mut Option<watch::Receiver<()>>,
    shutdown: &mut Option<watch::Receiver<bool>>,
    heartbeat_at: Instant,
) -> WaitOutcome {
    match frontier.begin_wake(woke_at, scope) {
        WakeAction::Skip => WaitOutcome::Continue,
        WakeAction::Probe(guard) => {
            let deadline = (Instant::now() + WAKE_COALESCE).min(heartbeat_at);
            tokio::select! {
                biased;
                () = wait_for_shutdown(shutdown.as_mut()) => WaitOutcome::Close,
                () = tokio::time::sleep_until(deadline) => {
                    if let Some(rx) = wake.as_mut() {
                        rx.borrow_and_update();
                    }
                    WaitOutcome::Ready(false, Some(guard))
                }
            }
        }
        WakeAction::Wait(mut done) => {
            tokio::select! {
                biased;
                () = wait_for_shutdown(shutdown.as_mut()) => return WaitOutcome::Close,
                () = tokio::time::sleep_until(heartbeat_at) => {
                    return WaitOutcome::Ready(true, None);
                }
                _done = done.wait_for(|finished| *finished) => {},
            }
            let newer = wake
                .as_ref()
                .is_some_and(|rx| rx.has_changed().unwrap_or(false));
            if !newer && frontier.can_skip(woke_at, scope) {
                WaitOutcome::Continue
            } else {
                WaitOutcome::Ready(false, None)
            }
        }
    }
}

pub(super) struct BrowserAdmission {
    pub(super) wake: checklist_api_base::stream::BrowserWake,
    pub(super) bounds: checklist_api_base::stream::BrowserStream,
}

pub(super) fn admit_browser(
    connections: &Arc<tokio::sync::Semaphore>,
    receiver: watch::Receiver<Option<u64>>,
    expires: Instant,
) -> Result<BrowserAdmission, axum::http::StatusCode> {
    let Some(generation) = *receiver.borrow() else {
        return Err(axum::http::StatusCode::SERVICE_UNAVAILABLE);
    };
    let Ok(permit) = connections.clone().try_acquire_owned() else {
        return Err(axum::http::StatusCode::TOO_MANY_REQUESTS);
    };
    Ok(BrowserAdmission {
        wake: checklist_api_base::stream::BrowserWake {
            receiver,
            generation,
            deadline: expires.min(Instant::now() + checklist_api_base::stream::BROWSER_LIFETIME),
        },
        bounds: checklist_api_base::stream::BrowserStream::new(permit),
    })
}

pub(super) fn split_frame(
    pending: &mut Bytes,
    browser: bool,
) -> Result<Option<Bytes>, checklist_store_core::Error> {
    let end = if browser {
        let Some(end) = checklist_api_base::stream::BrowserStream::first_frame(pending) else {
            return Ok(None);
        };
        end
    } else {
        let last = pending
            .len()
            .min(checklist_api_base::stream::NATIVE_SEND_BYTES);
        match pending[..last].windows(2).rposition(|pair| pair == b"\n\n") {
            Some(end) => end + 2,
            None => return Err(checklist_store_core::Error::CursorReset),
        }
    };
    Ok(Some(pending.split_to(end)))
}
