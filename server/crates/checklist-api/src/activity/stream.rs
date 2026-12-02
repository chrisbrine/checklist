use super::{RESET, refused};
use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use checklist_store::{
    Error, Store,
    activity::{AuthorizeActivity, CursorKey, EventPage, Start},
};
use futures_util::stream;
use std::{convert::Infallible, sync::Arc, time::Duration};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, watch},
    time::{Instant, sleep_until},
};

const HEARTBEAT: Duration = Duration::from_secs(15);
const SEND_BUDGET: Duration = Duration::from_secs(5);
const CONNECTIONS: usize = 64;

#[derive(Clone)]
pub struct Events {
    store: Arc<Store>,
    key: CursorKey,
    wakes: watch::Receiver<()>,
    connections: Arc<Semaphore>,
}

impl Events {
    /// Clone one shared route instance. Feed wakes from the installation's
    /// dedicated LISTEN/NOTIFY connection, including on listener reconnect.
    pub fn new(store: Arc<Store>, key: CursorKey, wakes: watch::Receiver<()>) -> Self {
        Self {
            store,
            key,
            wakes,
            connections: Arc::new(Semaphore::new(CONNECTIONS)),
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
        let Ok(permit) = self.connections.clone().try_acquire_owned() else {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        };
        let start = match start(headers, bootstrap) {
            Ok(start) => start,
            Err(error) => return refused(error),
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
        let state = Stream {
            events: self.clone(),
            auth,
            _permit: permit,
            wake: Some(wakes),
            page: Some(page),
            cursor: String::new(),
            replaying,
            caught_up: false,
            closed: false,
            yielded_at: None,
            heartbeat_at: Instant::now() + HEARTBEAT,
        };
        let body = Body::from_stream(stream::unfold(state, |mut state| async move {
            state
                .next()
                .await
                .map(|bytes| (Ok::<_, Infallible>(bytes), state))
        }));
        let mut response = Response::new(body);
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        );
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store, no-transform"),
        );
        headers.insert(
            header::CONTENT_ENCODING,
            HeaderValue::from_static("identity"),
        );
        headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
        response
    }
}

fn start<'a>(headers: &'a HeaderMap, bootstrap: Option<&'a str>) -> Result<Start<'a>, Error> {
    let mut reconnect = headers.get_all("last-event-id").iter();
    match (bootstrap, reconnect.next(), reconnect.next()) {
        (Some(_), Some(_), _) | (_, _, Some(_)) => Err(Error::InvalidInput),
        (None, None, None) => Ok(Start::Now),
        (Some(token), None, None) => Ok(Start::Resume(token)),
        (None, Some(value), None) => value
            .to_str()
            .map(Start::Resume)
            .map_err(|_| Error::CursorReset),
    }
}

struct Stream<A> {
    events: Events,
    auth: A,
    _permit: OwnedSemaphorePermit,
    wake: Option<watch::Receiver<()>>,
    page: Option<EventPage>,
    cursor: String,
    replaying: bool,
    caught_up: bool,
    closed: bool,
    yielded_at: Option<Instant>,
    heartbeat_at: Instant,
}

impl<A: AuthorizeActivity> Stream<A> {
    async fn next(&mut self) -> Option<Bytes> {
        if self.closed
            || self
                .yielded_at
                .is_some_and(|sent| sent.elapsed() >= SEND_BUDGET)
        {
            return None;
        }
        loop {
            let mut heartbeat = Instant::now() >= self.heartbeat_at;
            if self.page.is_none() && self.caught_up && !heartbeat {
                if let Some(wake) = &mut self.wake {
                    tokio::select! {
                        biased;
                        _ = sleep_until(self.heartbeat_at) => heartbeat = true,
                        ready = wake.changed() => if ready.is_err() { self.wake = None; },
                    }
                    if self.wake.is_none() && !heartbeat {
                        continue;
                    }
                } else {
                    sleep_until(self.heartbeat_at).await;
                    heartbeat = true;
                }
            }
            let page = match self.page.take() {
                Some(page) => Ok(page),
                None => {
                    let start = if self.replaying {
                        Start::Resume(&self.cursor)
                    } else {
                        Start::Live(&self.cursor)
                    };
                    self.events
                        .store
                        .activity_events(&self.auth, &self.events.key, start)
                        .await
                }
            };
            let EventPage {
                body,
                cursor,
                caught_up,
            } = match page {
                Ok(page) => page,
                Err(Error::CursorReset) => {
                    self.closed = true;
                    return Some(Bytes::from(format!(
                        "event: reset\ndata: {{\"reason\":\"{RESET}\"}}\n\n"
                    )));
                }
                Err(_) => return None,
            };
            self.cursor = cursor;
            self.caught_up = caught_up;
            self.replaying &= !caught_up;
            if !body.is_empty() {
                self.yielded_at = Some(Instant::now());
                self.heartbeat_at = Instant::now() + HEARTBEAT;
                return Some(body.into());
            }
            if heartbeat {
                self.yielded_at = Some(Instant::now());
                self.heartbeat_at = Instant::now() + HEARTBEAT;
                return Some(Bytes::from_static(b": heartbeat\n\n"));
            }
        }
    }
}
