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
use checklist_api::{
    activity::StreamAuthority, desktop_observations::HINTS_PATH, host_attestation::reported_host,
};
use checklist_domain::communication::container_relay::{WAKE_CONTEXT_HEADER, WAKE_CONTEXT_VERSION};
use checklist_store_activity_service::activity::{Cursor, CursorKey};
use checklist_store_core::{AuthError, Error};
use checklist_store_runtime::desktop_observations::{
    DeliveryHint, HintAuthority, HintIdentity, HintScope,
};
use futures_util::stream;
use serde::Deserialize;
use std::{
    io,
    sync::{Arc, Mutex},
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
    let state = Routes {
        identity,
        wake,
        shutdown,
        slots: Arc::new(Semaphore::new(32)),
        key,
    };
    Router::new()
        .route(HINTS_PATH, get(connect))
        .with_state(state)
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
    Json(input): Json<Inactive>,
) -> StatusCode {
    let Some(bearer) = machine_header(&headers) else {
        return StatusCode::UNAUTHORIZED;
    };
    if input.recipient_session_id.is_nil() || input.message_id.is_nil() {
        return StatusCode::BAD_REQUEST;
    }
    match identity
        .inactive_delivery_hint(bearer, input.recipient_session_id, input.message_id)
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(AuthError::Unauthenticated) => StatusCode::UNAUTHORIZED,
        Err(AuthError::Store(Error::Unauthorized)) => StatusCode::FORBIDDEN,
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

fn single_header<'a>(headers: &'a HeaderMap, name: &'static str) -> Result<Option<&'a str>, ()> {
    let mut values = headers.get_all(name).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(());
    }
    value.to_str().map(Some).map_err(|_| ())
}

fn machine_header(headers: &HeaderMap) -> Option<&str> {
    let (scheme, token) = single_header(headers, header::AUTHORIZATION.as_str())
        .ok()??
        .split_once(' ')?;
    (scheme.eq_ignore_ascii_case("bearer") && (1..=128).contains(&token.len())).then_some(token)
}

async fn connect(State(mut routes): State<Routes>, headers: HeaderMap) -> Response {
    let Some(bearer) = machine_header(&headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if *routes.shutdown.borrow() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let Ok(slot) = routes.slots.clone().try_acquire_owned() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    // Subscribe before capturing the committed head. Changes racing with the
    // capture remain pending in the same watch generation.
    routes.wake.borrow_and_update();
    let (Ok(host), Ok(wake_context)) = (reported_host(&headers), wake_context_requested(&headers))
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let (scope, initial) = match routes
        .identity
        .open_delivery_hints(bearer, host.as_ref())
        .await
    {
        Ok(opened) => opened,
        Err(error) => return connect_error(host.is_some(), error).into_response(),
    };
    let after = match resume(&routes.key, &scope, &headers) {
        Ok(after) if after.is_none_or(|seq| seq <= initial.checkpoint) => after,
        _ => return StatusCode::CONFLICT.into_response(),
    };
    reply(Source {
        routes,
        bearer: Arc::from(bearer),
        scope: Arc::new(scope),
        checkpoint: after.unwrap_or(initial.checkpoint),
        drain: after.is_some(),
        ready: true,
        wake_context,
        witnesses: Arc::new(Mutex::new(Vec::new())),
        _slot: slot,
    })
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
    let ctx = Arc::new((
        source.routes.identity.clone(),
        source.scope.clone(),
        source.bearer.clone(),
        source.witnesses.clone(),
    ));
    let check = StreamAuthority::new(move || {
        let ctx = ctx.clone();
        async move {
            let Some(proofs) = ctx.3.lock().ok().map(|p| p.clone()) else {
                return false;
            };
            ctx.0
                .check_delivery_hint_transport(&ctx.2, &ctx.1, &proofs)
                .await
                .is_ok()
        }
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
        loop {
            if let Some((seq, hint)) = self.read_next_page().await? {
                return self
                    .record_witness(&hint.authority)
                    .then(|| self.frame(seq, Some(hint)));
            }
        }
    }

    async fn read_next_page(&mut self) -> Option<Option<(i64, DeliveryHint)>> {
        if *self.routes.shutdown.borrow() {
            return None;
        }
        if !self.drain {
            tokio::select! { biased; () = wait_for_shutdown(&mut self.routes.shutdown) => return None, c = self.routes.wake.changed() => { c.ok()?; } }
        }
        let (_, page) = self
            .routes
            .identity
            .delivery_hint_page(&self.bearer, Some((&self.scope, self.checkpoint)))
            .await
            .ok()?;
        self.checkpoint = page.checkpoint;
        self.drain = page.more;
        Some(page.hints.into_iter().next())
    }

    fn record_witness(&self, authority: &HintAuthority) -> bool {
        let Ok(mut witnesses) = self.witnesses.lock() else {
            return false;
        };
        if !witnesses.contains(authority) {
            if witnesses.len() >= 64 {
                return false;
            }
            witnesses.push(authority.clone());
        }
        true
    }

    fn frame(&self, sequence: i64, hint: Option<DeliveryHint>) -> io::Result<Event> {
        let token = cursor(&self.routes.key, &self.scope)
            .and_then(|c| c.seal(sequence))
            .map_err(io::Error::other)?;
        let frame = Event::default().id(token);
        match (hint, self.wake_context) {
            (None, _) => Ok(frame.event("ready").data("{}")),
            (Some(hint), true) => frame
                .event("delivery")
                .json_data(hint.payload_with_context())
                .map_err(io::Error::other),
            (Some(hint), false) => frame
                .event("delivery")
                .json_data(hint.payload())
                .map_err(io::Error::other),
        }
    }
}

async fn wait_for_shutdown(shutdown: &mut watch::Receiver<bool>) {
    while !*shutdown.borrow_and_update() {
        if shutdown.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

fn resume(key: &CursorKey, scope: &HintScope, headers: &HeaderMap) -> Result<Option<i64>, Error> {
    let Some(token) = single_header(headers, "last-event-id").map_err(|()| Error::CursorReset)?
    else {
        return Ok(None);
    };
    cursor(key, scope)?.open(token).map(Some)
}

fn cursor<'a>(key: &'a CursorKey, scope: &HintScope) -> Result<Cursor<'a>, Error> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Conflict)?
        .as_secs() as i64;
    let auth = scope.cursor_authority();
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
