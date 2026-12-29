use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
    routing::get,
};
use checklist_api::activity::StreamAuthority;
use checklist_api::base::stream::{unfold_body, wait_for_shutdown};
pub(super) use checklist_api_identity::desktop_observations::witnesses::inactive_hint_router;
use checklist_api_identity::{
    desktop_observations::{
        HINTS_PATH, machine_header,
        witnesses::{WitnessTracker, check_transport},
    },
    host_attestation::reported_host,
};
use checklist_domain::communication::container_relay::{WAKE_CONTEXT_HEADER, WAKE_CONTEXT_VERSION};
use checklist_store_activity_service::activity::{Cursor, CursorKey};
use checklist_store_core::{AuthError, Error};
use checklist_store_runtime::desktop_observations::{
    DeliveryHint, HintAuthority, HintIdentity, HintScope,
};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, watch},
    time::{Instant, sleep_until},
};

const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(20);
static SERVER_SHUTDOWN: Mutex<Option<watch::Receiver<bool>>> = Mutex::new(None);

pub(in crate::base) fn server_shutdown() -> watch::Receiver<bool> {
    SERVER_SHUTDOWN
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_else(|| watch::channel(false).1)
}

#[derive(Clone)]
struct Routes {
    identity: Arc<HintIdentity>,
    wake: watch::Receiver<()>,
    shutdown: watch::Receiver<bool>,
    slots: Arc<Semaphore>,
    key: CursorKey,
}

pub(super) fn hint_router(
    identity: Arc<HintIdentity>,
    wake: watch::Receiver<()>,
    shutdown: watch::Receiver<bool>,
    key: CursorKey,
) -> Router {
    if let Ok(mut slot) = SERVER_SHUTDOWN.lock() {
        *slot = Some(shutdown.clone());
    }
    build_router(identity, wake, shutdown, key)
}

#[cfg(feature = "difftest-fixture")]
pub fn hint_router_for_fixture(
    identity: Arc<HintIdentity>,
    wake: watch::Receiver<()>,
    shutdown: Option<watch::Receiver<bool>>,
    key: CursorKey,
) -> Router {
    build_router(
        identity,
        wake,
        shutdown.unwrap_or_else(|| watch::channel(false).1),
        key,
    )
}

fn build_router(
    identity: Arc<HintIdentity>,
    wake: watch::Receiver<()>,
    shutdown: watch::Receiver<bool>,
    key: CursorKey,
) -> Router {
    Router::new()
        .route(HINTS_PATH, get(connect))
        .with_state(Routes {
            identity,
            wake,
            shutdown,
            slots: Arc::new(Semaphore::new(32)),
            key,
        })
}

fn single_header<'a>(headers: &'a HeaderMap, name: &'static str) -> Result<Option<&'a str>, ()> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (None, _) => Ok(None),
        (Some(v), None) => v.to_str().map(Some).map_err(|_| ()),
        (Some(_), Some(_)) => Err(()),
    }
}

async fn connect(
    State(mut routes): State<Routes>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let bearer = machine_header(&headers).ok_or(StatusCode::UNAUTHORIZED)?;
    if *routes.shutdown.borrow() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let slot = routes
        .slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    routes.wake.borrow_and_update();
    let host = reported_host(&headers).map_err(|_| StatusCode::BAD_REQUEST)?;
    let wake_context = wake_context_requested(&headers)?;
    let opened = routes
        .identity
        .open_delivery_hints(bearer, host.as_ref())
        .await;
    let (scope, initial) = opened.map_err(|e| connect_error(host.is_some(), e))?;
    let after = resume(&routes.key, &scope, &headers)
        .ok()
        .filter(|a| a.is_none_or(|seq| seq <= initial.checkpoint))
        .ok_or(StatusCode::CONFLICT)?;
    Ok(reply(Source {
        routes,
        bearer: Arc::from(bearer),
        scope: Arc::new(scope),
        checkpoint: after.unwrap_or(initial.checkpoint),
        drain: after.is_some(),
        ready: true,
        wake_context,
        witnesses: WitnessTracker::default(),
        keepalive_at: Instant::now() + KEEPALIVE_INTERVAL,
        _slot: slot,
    }))
}

fn connect_error(reporting: bool, error: AuthError) -> StatusCode {
    match (reporting, error) {
        (false, _) | (_, AuthError::Unauthenticated) => StatusCode::UNAUTHORIZED,
        (_, AuthError::Store(Error::Unauthorized)) => StatusCode::FORBIDDEN,
        (_, AuthError::Store(Error::Conflict)) => StatusCode::CONFLICT,
        (_, AuthError::Store(Error::InvalidInput)) => StatusCode::BAD_REQUEST,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}

fn reply(source: Source) -> Response {
    let (id, sc, br, wit) = (
        source.routes.identity.clone(),
        source.scope.clone(),
        source.bearer.clone(),
        source.witnesses.clone(),
    );
    let on_written = wit.clone();
    let check = StreamAuthority::new(move || {
        check_transport(id.clone(), sc.clone(), br.clone(), wit.clone())
    })
    .with_write_complete(move || on_written.note_written());
    let body = unfold_body(
        source,
        |mut s| async move { s.next().await.map(|b| (b, s)) },
    );
    let mut response = Response::new(body);
    response.extensions_mut().insert(check);
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    checklist_api::activity::set_sse_transport_headers(response.headers_mut());
    response
}

struct Source {
    routes: Routes,
    bearer: Arc<str>,
    scope: Arc<HintScope>,
    checkpoint: i64,
    drain: bool,
    ready: bool,
    wake_context: bool,
    witnesses: WitnessTracker<HintAuthority>,
    keepalive_at: Instant,
    _slot: OwnedSemaphorePermit,
}

impl Source {
    async fn next(&mut self) -> Option<Bytes> {
        if std::mem::take(&mut self.ready) {
            self.keepalive_at = Instant::now() + KEEPALIVE_INTERVAL;
            return self.format_frame(self.checkpoint, None).ok();
        }
        loop {
            match self.step().await? {
                Some(frame) => return Some(frame),
                None => continue,
            }
        }
    }

    async fn step(&mut self) -> Option<Option<Bytes>> {
        if self.wait_next().await? {
            self.keepalive_at = Instant::now() + KEEPALIVE_INTERVAL;
            return Some(Some(Bytes::from_static(b": idle\n\n")));
        }
        let (_, page) = self
            .routes
            .identity
            .delivery_hint_page(&self.bearer, Some((&*self.scope, self.checkpoint)))
            .await
            .ok()?;
        (self.checkpoint, self.drain) = (page.checkpoint, page.more);
        let Some((seq, hint)) = page.hints.into_iter().next() else {
            return Some(None);
        };
        self.keepalive_at = Instant::now() + KEEPALIVE_INTERVAL;
        self.format_frame(seq, Some(hint)).ok().map(Some)
    }

    async fn wait_next(&mut self) -> Option<bool> {
        if *self.routes.shutdown.borrow() {
            return None;
        }
        if self.drain {
            return Some(false);
        }
        tokio::select! {
            biased;
            () = wait_for_shutdown(&mut self.routes.shutdown) => None,
            () = sleep_until(self.keepalive_at) => Some(true),
            _changed = self.routes.wake.changed() => _changed.ok().map(|()| false),
        }
    }

    fn format_frame(&self, sequence: i64, hint: Option<DeliveryHint>) -> Result<Bytes, Error> {
        let sealed = cursor(&self.routes.key, &self.scope)?.seal(sequence)?;
        let Some(hint) = hint else {
            return Ok(Bytes::from(format!(
                "event: ready\nid: {sealed}\ndata: {{}}\n\n"
            )));
        };
        let payload = if self.wake_context {
            hint.payload_with_context()
        } else {
            hint.payload()
        };
        let data = serde_json::to_string(&payload).map_err(|_| Error::Conflict)?;
        let bytes = Bytes::from(format!("event: delivery\nid: {sealed}\ndata: {data}\n\n"));
        Ok(self.witnesses.guard_frame(bytes, hint.authority))
    }
}

fn resume(key: &CursorKey, scope: &HintScope, headers: &HeaderMap) -> Result<Option<i64>, Error> {
    let token = single_header(headers, "last-event-id").map_err(|()| Error::CursorReset)?;
    token.map(|t| cursor(key, scope)?.open(t)).transpose()
}

fn cursor<'a>(key: &'a CursorKey, scope: &HintScope) -> Result<Cursor<'a>, Error> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Conflict)?
        .as_secs() as i64;
    Cursor::new(
        key,
        now,
        "machine-delivery-hints",
        &scope.cursor_authority(),
        &serde_json::Value::Null,
    )
}

fn wake_context_requested(headers: &HeaderMap) -> Result<bool, StatusCode> {
    match single_header(headers, WAKE_CONTEXT_HEADER) {
        Ok(None) => Ok(false),
        Ok(Some(WAKE_CONTEXT_VERSION)) => Ok(true),
        _ => Err(StatusCode::BAD_REQUEST),
    }
}

#[cfg(test)]
mod tests;
