mod frontier;
mod stream;
#[cfg(test)]
mod tests;

use crate::metrics::server_metrics;
use axum::{
    Json,
    body::Bytes,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use checklist_api_base::stream::{self as transport, HEARTBEAT, StreamAuthority};
use checklist_store_activity_service::activity::{CursorKey, EventPage, Start};
use checklist_store_core::Error;
use checklist_store_runtime::{Store, activity::AuthorizeActivity};
use frontier::{BrowserAdmission, WakeFrontier, admit_browser, is_shutting_down};
use serde_json::json;
use std::sync::{Arc, OnceLock};
use stream::Stream;
use tokio::{
    sync::{Semaphore, watch},
    time::Instant,
};

const RESET: &str = "scope_or_window_changed";

fn refused(error: Error) -> Response {
    let (status, details) = match error {
        Error::InvalidInput => (StatusCode::BAD_REQUEST, json!({})),
        Error::Unauthorized => (StatusCode::FORBIDDEN, json!({})),
        Error::CursorReset => (StatusCode::CONFLICT, json!({"reason":RESET})),
        _ => (StatusCode::SERVICE_UNAVAILABLE, json!({})),
    };
    (
        status,
        Json(json!({"error":{"code":error.code(),"details":details}})),
    )
        .into_response()
}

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
        let _span = sse_stream_span(browser.is_some()).entered();
        let state = Stream {
            events: self.clone(),
            auth,
            transport: check.clone(),
            _permit: permit,
            _sse_guard: server_metrics().enter_sse_stream(),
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

fn sse_stream_span(browser: bool) -> tracing::Span {
    let channel = if browser { "browser" } else { "native" };
    tracing::info_span!(target: "checklist_server::sse", "sse_stream", channel)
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
