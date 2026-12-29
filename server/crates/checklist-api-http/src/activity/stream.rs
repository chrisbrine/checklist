mod frontier;
#[cfg(test)]
mod tests;

use super::{RESET, refused};
use axum::{
    body::Bytes,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use checklist_api_base::stream::{self as transport, BrowserStream};
pub use checklist_api_base::stream::{HEARTBEAT, SEND_BUDGET, StreamAuthority};
use checklist_store_activity_service::activity::{CursorKey, EventPage, Start, StreamWakeScope};
use checklist_store_core::Error;
use checklist_store_runtime::{Store, activity::AuthorizeActivity};
use frontier::{
    BrowserAdmission, LeaderGuard, WaitOutcome, WakeFrontier, admit_browser, is_shutting_down,
    split_frame, wait_for_wake_or_heartbeat,
};
use std::sync::{Arc, OnceLock};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, watch},
    time::{Instant, timeout},
};

#[derive(Clone)]
pub struct Events {
    store: Arc<Store>,
    key: CursorKey,
    wakes: watch::Receiver<()>,
    shutdown: Arc<OnceLock<watch::Receiver<bool>>>,
    frontier: Arc<WakeFrontier>,
    connections: Arc<Semaphore>,
    browser_connections: Arc<Semaphore>,
}

impl Events {
    /// Clone one shared route instance. Feed wakes from the installation's
    /// dedicated LISTEN/NOTIFY connection, including on listener reconnect.
    pub fn new(store: Arc<Store>, key: CursorKey, wakes: watch::Receiver<()>) -> Self {
        Self {
            store,
            key,
            wakes,
            shutdown: Arc::new(OnceLock::new()),
            frontier: Arc::new(WakeFrontier::default()),
            connections: Arc::new(Semaphore::new(transport::STREAM_CONNECTIONS)),
            browser_connections: Arc::new(Semaphore::new(transport::BROWSER_CONNECTIONS)),
        }
    }

    pub fn set_shutdown(&self, shutdown: watch::Receiver<bool>) {
        let _ = self.shutdown.set(shutdown);
    }

    /// The authorizer retains the presented credential and rechecks it
    /// against the primary on every page and heartbeat.
    pub async fn response<A: AuthorizeActivity + 'static>(
        &self,
        auth: A,
        headers: &HeaderMap,
        bootstrap: Option<&str>,
    ) -> Response {
        self.prepare_response(auth, headers, bootstrap, None).await
    }

    pub async fn browser_response<A: AuthorizeActivity + 'static>(
        &self,
        auth: A,
        headers: &HeaderMap,
        cursor: Option<&str>,
        receiver: watch::Receiver<Option<u64>>,
        expires: Instant,
    ) -> Response {
        match admit_browser(&self.browser_connections, receiver, expires) {
            Ok(browser) => {
                self.prepare_response(auth, headers, cursor, Some(browser))
                    .await
            }
            Err(status) => status.into_response(),
        }
    }

    async fn prepare_response<A: AuthorizeActivity + 'static>(
        &self,
        auth: A,
        headers: &HeaderMap,
        bootstrap: Option<&str>,
        browser: Option<BrowserAdmission>,
    ) -> Response {
        let shutdown = self.shutdown.get().cloned();
        if is_shutting_down(shutdown.as_ref()) {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        let Ok(permit) = self.connections.clone().try_acquire_owned() else {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        };
        let start = match transport::resume(headers, bootstrap) {
            Ok(token) => token.map_or(Start::Now, Start::Resume),
            Err(transport::ResumeError::Multiple) => return refused(Error::InvalidInput),
            Err(transport::ResumeError::Invalid) => return refused(Error::CursorReset),
        };
        let replaying = matches!(start, Start::Resume(_));
        // Subscribe before taking the first snapshot. The timer covers lost
        // wakes, and only a single coalesced pending wake is retained.
        let mut wakes = self.wakes.clone();
        wakes.borrow_and_update();
        let page = match self.store.activity_events(&auth, &self.key, start).await {
            Ok(page) => page,
            Err(error) => return refused(error),
        };
        let wake_scope = page.wake_scope.clone();
        let auth = Arc::new(auth);
        let check = self.transport_authority(auth.clone(), &page);
        let (check, browser) = match browser {
            Some(browser) => (check.with_browser_wake(browser.wake), Some(browser.bounds)),
            None => (check, None),
        };
        let state = Stream {
            events: self.clone(),
            auth,
            transport: check.clone(),
            _permit: permit,
            wake: Some(wakes),
            shutdown,
            page: Some(page),
            wake_scope,
            page_just_fetched: false,
            pending: Bytes::new(),
            cursor: String::new(),
            replaying,
            caught_up: false,
            closed: false,
            yielded_at: None,
            heartbeat_at: Instant::now() + HEARTBEAT,
            browser,
        };
        transport::sse_response(
            state,
            |mut state| async move { state.next().await.map(|bytes| (bytes, state)) },
            check,
        )
    }

    fn transport_authority<A: AuthorizeActivity + 'static>(
        &self,
        auth: Arc<A>,
        page: &EventPage,
    ) -> StreamAuthority {
        let (store, expected) = (self.store.clone(), page.authority);
        StreamAuthority::new(move || check_transport_ok(store.clone(), auth.clone(), expected))
    }
}

async fn check_transport_ok<A: AuthorizeActivity>(
    store: Arc<Store>,
    auth: Arc<A>,
    expected: checklist_domain::identity::Digest,
) -> bool {
    store
        .check_activity_transport(auth.as_ref(), expected)
        .await
        .is_ok()
}

struct Stream<A> {
    events: Events,
    auth: Arc<A>,
    transport: StreamAuthority,
    _permit: OwnedSemaphorePermit,
    wake: Option<watch::Receiver<()>>,
    shutdown: Option<watch::Receiver<bool>>,
    page: Option<EventPage>,
    wake_scope: StreamWakeScope,
    page_just_fetched: bool,
    pending: Bytes,
    cursor: String,
    replaying: bool,
    caught_up: bool,
    closed: bool,
    yielded_at: Option<Instant>,
    heartbeat_at: Instant,
    browser: Option<BrowserStream>,
}

impl<A: AuthorizeActivity> Stream<A> {
    async fn next(&mut self) -> Option<Bytes> {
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
        (self.browser.is_none() && matches!(error, Error::CursorReset)).then(|| {
            Bytes::from(format!(
                "event: reset\ndata: {{\"reason\":\"{RESET}\"}}\n\n"
            ))
        })
    }
}
