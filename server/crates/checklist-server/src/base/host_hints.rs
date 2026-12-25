use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, header},
    response::{
        IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
    routing::{get, post},
};
use checklist_api::activity::StreamAuthority;
use checklist_api_identity::{desktop_observations::HINTS_PATH, host_attestation::reported_host};
use checklist_domain::communication::container_relay::{WAKE_CONTEXT_HEADER, WAKE_CONTEXT_VERSION};
use checklist_store_activity_service::activity::{Cursor, CursorKey};
use checklist_store_core::{AuthError, Error};
use checklist_store_runtime::desktop_observations::{
    DeliveryHint, HintAuthority, HintIdentity, HintScope,
};
use futures_util::stream;
use serde::Deserialize;
use std::{
    future::{pending, poll_fn},
    io,
    pin::pin,
    sync::{Arc, Mutex},
    task::Poll,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use uuid::Uuid;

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
    let slots = Arc::new(Semaphore::new(32));
    Router::new()
        .route(HINTS_PATH, get(connect))
        .with_state(Routes {
            identity,
            wake,
            shutdown,
            slots,
            key,
        })
}

#[cfg(feature = "difftest-fixture")]
pub fn hint_router_for_fixture(
    identity: Arc<HintIdentity>,
    wake: watch::Receiver<()>,
    shutdown: Option<watch::Receiver<bool>>,
    key: CursorKey,
) -> Router {
    let shutdown = shutdown.unwrap_or_else(|| watch::channel(false).1);
    hint_router(identity, wake, shutdown, key)
}

pub(super) fn inactive_hint_router(identity: Arc<HintIdentity>) -> Router {
    Router::new()
        .route(HINTS_PATH, post(inactive))
        .layer(DefaultBodyLimit::max(1024))
        .with_state(identity)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inactive {
    recipient_session_id: Uuid,
    message_id: Uuid,
}

async fn inactive(
    State(identity): State<Arc<HintIdentity>>,
    headers: HeaderMap,
    Json(i): Json<Inactive>,
) -> StatusCode {
    let Some(bearer) = machine_header(&headers) else {
        return StatusCode::UNAUTHORIZED;
    };
    let (s, m) = (i.recipient_session_id, i.message_id);
    if s.is_nil() || m.is_nil() {
        return StatusCode::BAD_REQUEST;
    }
    match identity.inactive_delivery_hint(bearer, s, m).await {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(AuthError::Unauthenticated) => StatusCode::UNAUTHORIZED,
        Err(AuthError::Store(Error::Unauthorized)) => StatusCode::FORBIDDEN,
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

fn single_header<'a>(headers: &'a HeaderMap, name: &'static str) -> Result<Option<&'a str>, ()> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (None, _) => Ok(None),
        (Some(v), None) => v.to_str().map(Some).map_err(|_| ()),
        (Some(_), Some(_)) => Err(()),
    }
}

fn machine_header(headers: &HeaderMap) -> Option<&str> {
    let (scheme, token) = single_header(headers, header::AUTHORIZATION.as_str())
        .ok()??
        .split_once(' ')?;
    (scheme.eq_ignore_ascii_case("bearer") && (1..=128).contains(&token.len())).then_some(token)
}

async fn connect(
    State(mut routes): State<Routes>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let bearer = machine_header(&headers).ok_or(StatusCode::UNAUTHORIZED)?;
    if *routes.shutdown.borrow() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let slot = routes.slots.clone().try_acquire_owned();
    let slot = slot.map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    // Subscribe before capturing the committed head so racing changes stay pending.
    routes.wake.borrow_and_update();
    let host = reported_host(&headers).map_err(|_| StatusCode::BAD_REQUEST)?;
    let wake_context = wake_context_requested(&headers)?;
    let id = &routes.identity;
    let opened = id.open_delivery_hints(bearer, host.as_ref()).await;
    let (scope, initial) = opened.map_err(|e| connect_error(host.is_some(), e))?;
    let after = resume(&routes.key, &scope, &headers).ok();
    let after = after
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
        witnesses: Arc::new(Mutex::new(Vec::new())),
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

async fn check_transport(
    id: Arc<HintIdentity>,
    scope: Arc<HintScope>,
    bearer: Arc<str>,
    witnesses: Arc<Mutex<Vec<HintAuthority>>>,
) -> bool {
    let Some(proofs) = witnesses.lock().ok().map(|p| p.clone()) else {
        return false;
    };
    id.check_delivery_hint_transport(&bearer, &scope, &proofs)
        .await
        .is_ok()
}

fn reply(source: Source) -> Response {
    let (id, sc) = (source.routes.identity.clone(), source.scope.clone());
    let (br, wit) = (source.bearer.clone(), source.witnesses.clone());
    let check = StreamAuthority::new(move || {
        check_transport(id.clone(), sc.clone(), br.clone(), wit.clone())
    });
    let frames = stream::unfold(source, |mut s| async { s.next().await.map(|i| (i, s)) });
    let keep = KeepAlive::new()
        .interval(Duration::from_secs(20))
        .text("idle");
    let mut response = Sse::new(frames).keep_alive(keep).into_response();
    response.extensions_mut().insert(check);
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
    witnesses: Arc<Mutex<Vec<HintAuthority>>>,
    _slot: OwnedSemaphorePermit,
}

impl Source {
    async fn next(&mut self) -> Option<io::Result<Event>> {
        if std::mem::take(&mut self.ready) {
            return Some(self.frame(self.checkpoint, None));
        }
        let (seq, hint) = loop {
            match self.read_next_page().await? {
                Some(item) => break item,
                None => continue,
            }
        };
        self.record_witness(&hint.authority)
            .then(|| self.frame(seq, Some(hint)))
    }

    async fn read_next_page(&mut self) -> Option<Option<(i64, DeliveryHint)>> {
        if *self.routes.shutdown.borrow() {
            return None;
        }
        let (w, s) = (&mut self.routes.wake, &mut self.routes.shutdown);
        if !self.drain && !wait_for_wake_or_shutdown(w, s).await {
            return None;
        }
        let id = &self.routes.identity;
        let scope = Some((&*self.scope, self.checkpoint));
        let (_, page) = id.delivery_hint_page(&self.bearer, scope).await.ok()?;
        self.checkpoint = page.checkpoint;
        self.drain = page.more;
        Some(page.hints.into_iter().next())
    }

    fn record_witness(&self, authority: &HintAuthority) -> bool {
        let Ok(mut witnesses) = self.witnesses.lock() else {
            return false;
        };
        if witnesses.contains(authority) {
            return true;
        }
        if witnesses.len() >= 64 {
            return false;
        }
        witnesses.push(authority.clone());
        true
    }

    fn frame(&self, sequence: i64, hint: Option<DeliveryHint>) -> io::Result<Event> {
        let sealed = cursor(&self.routes.key, &self.scope).and_then(|c| c.seal(sequence));
        let frame = Event::default().id(sealed.map_err(io::Error::other)?);
        let Some(hint) = hint else {
            return Ok(frame.event("ready").data("{}"));
        };
        let p = if self.wake_context {
            hint.payload_with_context()
        } else {
            hint.payload()
        };
        frame
            .event("delivery")
            .json_data(p)
            .map_err(io::Error::other)
    }
}

async fn wait_for_wake_or_shutdown(
    wake: &mut watch::Receiver<()>,
    shutdown: &mut watch::Receiver<bool>,
) -> bool {
    let mut shut = pin!(wait_for_shutdown(shutdown));
    let mut changed = pin!(wake.changed());
    poll_fn(|cx| {
        if shut.as_mut().poll(cx).is_ready() {
            return Poll::Ready(false);
        }
        changed.as_mut().poll(cx).map(|res| res.is_ok())
    })
    .await
}

async fn wait_for_shutdown(shutdown: &mut watch::Receiver<bool>) {
    while !*shutdown.borrow_and_update() {
        if shutdown.changed().await.is_err() {
            pending::<()>().await;
        }
    }
}

fn resume(key: &CursorKey, scope: &HintScope, headers: &HeaderMap) -> Result<Option<i64>, Error> {
    let token = single_header(headers, "last-event-id").map_err(|()| Error::CursorReset)?;
    token.map(|t| cursor(key, scope)?.open(t)).transpose()
}

fn cursor<'a>(key: &'a CursorKey, scope: &HintScope) -> Result<Cursor<'a>, Error> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Conflict)?;
    let (now, auth) = (elapsed.as_secs() as i64, scope.cursor_authority());
    Cursor::new(
        key,
        now,
        "machine-delivery-hints",
        &auth,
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
