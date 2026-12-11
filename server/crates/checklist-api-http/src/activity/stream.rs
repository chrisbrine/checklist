use super::{RESET, refused};
use axum::{
    body::Bytes,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use checklist_api_base::stream::{self as transport, BrowserStream, BrowserWake};
pub use checklist_api_base::stream::{HEARTBEAT, SEND_BUDGET, StreamAuthority};
use checklist_store_activity_service::activity::{CursorKey, EventPage, Start};
use checklist_store_core::Error;
use checklist_store_runtime::{Store, activity::AuthorizeActivity};
use std::sync::Arc;
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, watch},
    time::{Instant, sleep_until, timeout},
};

struct BrowserAdmission {
    wake: BrowserWake,
    bounds: BrowserStream,
}

#[derive(Clone)]
pub struct Events {
    store: Arc<Store>,
    key: CursorKey,
    wakes: watch::Receiver<()>,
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
            connections: Arc::new(Semaphore::new(transport::STREAM_CONNECTIONS)),
            browser_connections: Arc::new(Semaphore::new(transport::BROWSER_CONNECTIONS)),
        }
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
        let Some(generation) = *receiver.borrow() else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        let Ok(permit) = self.browser_connections.clone().try_acquire_owned() else {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        };
        let browser = BrowserAdmission {
            wake: BrowserWake {
                receiver,
                generation,
                deadline: expires.min(Instant::now() + transport::BROWSER_LIFETIME),
            },
            bounds: BrowserStream::new(permit),
        };
        self.prepare_response(auth, headers, cursor, Some(browser))
            .await
    }

    async fn prepare_response<A: AuthorizeActivity + 'static>(
        &self,
        auth: A,
        headers: &HeaderMap,
        bootstrap: Option<&str>,
        browser: Option<BrowserAdmission>,
    ) -> Response {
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
        let auth = Arc::new(auth);
        let check = self.transport_authority(auth.clone(), &page);
        let (check, browser) = match browser {
            Some(browser) => (check.with_browser_wake(browser.wake), Some(browser.bounds)),
            None => (check, None),
        };
        let state = Stream {
            events: self.clone(),
            auth,
            _permit: permit,
            wake: Some(wakes),
            page: Some(page),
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
        let store = self.store.clone();
        let expected = page.authority;
        StreamAuthority::new(move || {
            let (store, auth) = (store.clone(), auth.clone());
            async move {
                store
                    .check_activity_transport(auth.as_ref(), expected)
                    .await
                    .is_ok()
            }
        })
    }
}

struct Stream<A> {
    events: Events,
    auth: Arc<A>,
    _permit: OwnedSemaphorePermit,
    wake: Option<watch::Receiver<()>>,
    page: Option<EventPage>,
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
        if self.closed
            || self
                .yielded_at
                .is_some_and(|sent| sent.elapsed() >= SEND_BUDGET)
        {
            return None;
        }
        loop {
            if !self.pending.is_empty() {
                return self.send_pending().await;
            }
            let Some(heartbeat) = self.wait_for_page().await else {
                continue;
            };
            let page = self.next_page().await?;
            let EventPage {
                body,
                cursor,
                caught_up,
                ..
            } = match page {
                Ok(page) => page,
                Err(error) => return self.stop(error),
            };
            self.cursor = cursor;
            self.caught_up = caught_up;
            self.replaying &= !caught_up;
            if !body.is_empty() {
                self.heartbeat_at = Instant::now() + HEARTBEAT;
                self.pending = body.into();
            } else if heartbeat {
                self.heartbeat_at = Instant::now() + HEARTBEAT;
                // The empty page just revalidated the heartbeat boundary.
                self.yielded_at = Some(Instant::now());
                return Some(Bytes::from_static(b": heartbeat\n\n"));
            }
        }
    }

    async fn send_pending(&mut self) -> Option<Bytes> {
        let result = timeout(
            SEND_BUDGET,
            self.events.store.check_activity_output(
                self.auth.as_ref(),
                &self.events.key,
                &self.cursor,
            ),
        )
        .await
        .ok()?;
        if let Err(error) = result {
            return self.stop(error);
        }
        let end = if self.browser.is_some() {
            BrowserStream::first_frame(&self.pending)?
        } else {
            let last = self.pending.len().min(transport::NATIVE_SEND_BYTES);
            match self.pending[..last]
                .windows(2)
                .rposition(|pair| pair == b"\n\n")
            {
                Some(end) => end + 2,
                None => return self.stop(Error::CursorReset),
            }
        };
        self.yielded_at = Some(Instant::now());
        Some(self.pending.split_to(end))
    }

    async fn wait_for_page(&mut self) -> Option<bool> {
        let heartbeat = Instant::now() >= self.heartbeat_at;
        if self.page.is_some() || !self.caught_up || heartbeat {
            return Some(heartbeat);
        }
        let Some(wake) = &mut self.wake else {
            sleep_until(self.heartbeat_at).await;
            return Some(true);
        };
        tokio::select! {
            biased;
            _ = sleep_until(self.heartbeat_at) => Some(true),
            _ready = wake.changed() => {
                if _ready.is_ok() {
                    Some(false)
                } else {
                    self.wake = None;
                    None
                }
            },
        }
    }

    async fn next_page(&mut self) -> Option<Result<EventPage, Error>> {
        if let Some(page) = self.page.take() {
            return Some(Ok(page));
        }
        let start = if self.replaying {
            Start::Resume(&self.cursor)
        } else {
            Start::Live(&self.cursor)
        };
        timeout(
            SEND_BUDGET,
            self.events
                .store
                .activity_events(self.auth.as_ref(), &self.events.key, start),
        )
        .await
        .ok()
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
