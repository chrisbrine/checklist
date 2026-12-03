use super::{RESET, refused};
use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use checklist_store_activity_service::activity::{CursorKey, EventPage, Start};
use checklist_store_core::Error;
use checklist_store_runtime::{Store, activity::AuthorizeActivity};
use futures_util::{future::BoxFuture, stream};
use std::{convert::Infallible, sync::Arc, time::Duration};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, watch},
    time::{Instant, sleep_until, timeout},
};

pub const HEARTBEAT: Duration = Duration::from_secs(15);
pub const SEND_BUDGET: Duration = Duration::from_secs(5);
const SEND_BYTES: usize = 96 * 1024;
const CONNECTIONS: usize = 64;

#[derive(Clone)]
pub struct StreamAuthority(Arc<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync>);

impl StreamAuthority {
    pub fn new<F, Check>(check: F) -> Self
    where
        F: Fn() -> Check + Send + Sync + 'static,
        Check: Future<Output = bool> + Send + 'static,
    {
        Self(Arc::new(move || Box::pin(check())))
    }

    pub fn check(&self) -> BoxFuture<'static, bool> {
        (self.0)()
    }
}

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
        let auth = Arc::new(auth);
        let check = self.transport_authority(auth.clone(), &page);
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
        };
        stream_response(state, check)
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

fn stream_response<A: AuthorizeActivity + 'static>(
    state: Stream<A>,
    check: StreamAuthority,
) -> Response {
    let body = Body::from_stream(stream::unfold(state, |mut state| async move {
        state
            .next()
            .await
            .map(|bytes| (Ok::<_, Infallible>(bytes), state))
    }));
    let mut response = Response::new(body);
    response.extensions_mut().insert(check);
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
        let last = self.pending.len().min(SEND_BYTES);
        let Some(end) = self.pending[..last]
            .windows(2)
            .rposition(|pair| pair == b"\n\n")
        else {
            return self.stop(Error::CursorReset);
        };
        self.yielded_at = Some(Instant::now());
        Some(self.pending.split_to(end + 2))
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
        matches!(error, Error::CursorReset).then(|| {
            Bytes::from(format!(
                "event: reset\ndata: {{\"reason\":\"{RESET}\"}}\n\n"
            ))
        })
    }
}
