//! Activity SSE stream polling and frame delivery state machine.

use super::{
    Events, RESET,
    frontier::{
        LeaderGuard, WaitOutcome, is_shutting_down, split_frame, wait_for_wake_or_heartbeat,
    },
};
use crate::metrics::{SseStreamGuard, server_metrics};
use axum::body::Bytes;
use checklist_api_base::stream::{BrowserStream, HEARTBEAT, SEND_BUDGET, StreamAuthority};
use checklist_store_activity_service::activity::{EventPage, Start, StreamWakeScope};
use checklist_store_core::Error;
use checklist_store_runtime::activity::AuthorizeActivity;
use std::sync::Arc;
use tokio::{
    sync::{OwnedSemaphorePermit, watch},
    time::{Instant, timeout},
};

pub(super) struct Stream<A> {
    pub(super) events: Events,
    pub(super) auth: Arc<A>,
    pub(super) transport: StreamAuthority,
    pub(super) _permit: OwnedSemaphorePermit,
    pub(super) _sse_guard: SseStreamGuard,
    pub(super) wake: Option<watch::Receiver<()>>,
    pub(super) shutdown: Option<watch::Receiver<bool>>,
    pub(super) page: Option<EventPage>,
    pub(super) wake_scope: StreamWakeScope,
    pub(super) page_just_fetched: bool,
    pub(super) pending: Bytes,
    pub(super) cursor: String,
    pub(super) replaying: bool,
    pub(super) caught_up: bool,
    pub(super) closed: bool,
    pub(super) yielded_at: Option<Instant>,
    pub(super) heartbeat_at: Instant,
    pub(super) browser: Option<BrowserStream>,
}

impl<A: AuthorizeActivity> Stream<A> {
    pub(super) async fn next(&mut self) -> Option<Bytes> {
        if let Some(bounds) = &mut self.browser {
            bounds.wait_for_send().await?;
        }
        let frame = self.next_frame().await?;
        match self.browser.as_mut() {
            Some(bounds) => bounds.account(frame),
            None => Some(frame),
        }
    }

    async fn next_frame(&mut self) -> Option<Bytes> {
        if self
            .yielded_at
            .is_some_and(|sent| sent.elapsed() >= SEND_BUDGET)
        {
            server_metrics().record_sse_lag();
            return None;
        }
        loop {
            match self.step_frame().await? {
                Some(frame) => return Some(frame),
                None => continue,
            }
        }
    }

    async fn step_frame(&mut self) -> Option<Option<Bytes>> {
        if self.closed || is_shutting_down(self.shutdown.as_ref()) {
            return None;
        }
        if !self.pending.is_empty() {
            return self.send_pending().await.map(Some);
        }
        let (heartbeat, leader) = match self.wait_for_page().await {
            WaitOutcome::Ready(hb, guard) => (hb, guard),
            WaitOutcome::Continue => return Some(None),
            WaitOutcome::Close => return None,
        };
        let page = match self.next_page(leader).await? {
            Ok(page) => page,
            Err(error) => return self.stop(error).map(Some),
        };
        (self.cursor, self.caught_up, self.wake_scope) =
            (page.cursor, page.caught_up, page.wake_scope);
        self.replaying &= !self.caught_up;
        if !page.body.is_empty() {
            (self.heartbeat_at, self.pending) = (Instant::now() + HEARTBEAT, page.body.into());
            return Some(None);
        }
        if !heartbeat {
            return Some(None);
        }
        self.heartbeat_at = Instant::now() + HEARTBEAT;
        self.transport.set_fresh_verification(true);
        self.yielded_at = Some(Instant::now());
        Some(Some(Bytes::from_static(b": heartbeat\n\n")))
    }

    async fn send_pending(&mut self) -> Option<Bytes> {
        if !std::mem::replace(&mut self.page_just_fetched, false) {
            let check = self.events.store.check_activity_output(
                self.auth.as_ref(),
                &self.events.key,
                &self.cursor,
            );
            match timeout(SEND_BUDGET, check).await.ok()? {
                Ok(()) => (),
                Err(error) => return self.stop(error),
            }
        }
        let frame = match split_frame(&mut self.pending, self.browser.is_some()) {
            Ok(Some(frame)) => frame,
            Ok(None) => return None,
            Err(error) => return self.stop(error),
        };
        self.transport.set_fresh_verification(true);
        self.yielded_at = Some(Instant::now());
        server_metrics().record_sse_event_sent();
        Some(frame)
    }

    async fn wait_for_page(&mut self) -> WaitOutcome {
        let heartbeat = Instant::now() >= self.heartbeat_at;
        if self.page.is_some() || !self.caught_up || heartbeat {
            return WaitOutcome::Ready(heartbeat, None);
        }
        let outcome = wait_for_wake_or_heartbeat(
            &self.events.frontier,
            &self.wake_scope,
            &mut self.wake,
            &mut self.shutdown,
            self.heartbeat_at,
        )
        .await;
        if matches!(outcome, WaitOutcome::Close) {
            self.closed = true;
        }
        outcome
    }

    async fn next_page(&mut self, leader: Option<LeaderGuard>) -> Option<Result<EventPage, Error>> {
        if let Some(page) = self.page.take() {
            self.page_just_fetched = false;
            return Some(Ok(page));
        }
        let start = if self.replaying {
            Start::Resume(&self.cursor)
        } else {
            Start::Live(&self.cursor)
        };
        let started_at = Instant::now();
        let result = timeout(
            SEND_BUDGET,
            self.events
                .store
                .activity_events(self.auth.as_ref(), &self.events.key, start),
        )
        .await
        .ok();
        if let Some(Ok(page)) = &result {
            self.page_just_fetched = true;
            self.events.frontier.record(started_at, &page.wake_scope);
        }
        drop(leader);
        result
    }

    fn stop(&mut self, error: Error) -> Option<Bytes> {
        self.pending = Bytes::new();
        self.closed = true;
        if matches!(error, Error::CursorReset) {
            server_metrics().record_sse_lag();
        }
        (self.browser.is_none() && matches!(error, Error::CursorReset)).then(|| {
            Bytes::from(format!(
                "event: reset\ndata: {{\"reason\":\"{RESET}\"}}\n\n"
            ))
        })
    }
}
