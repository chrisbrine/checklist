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
    slots: Arc<Semaphore>,
    key: CursorKey,
}

pub(super) fn hint_router(
    identity: Arc<HintIdentity>,
    wake: watch::Receiver<()>,
    key: CursorKey,
) -> Router {
    Router::new()
        .route(HINTS_PATH, get(connect))
        .with_state(Routes {
            identity,
            wake,
            slots: Arc::new(Semaphore::new(32)),
            key,
        })
}

#[cfg(feature = "difftest-fixture")]
pub fn hint_router_for_fixture(identity: Arc<HintIdentity>, wake: watch::Receiver<()>, key: CursorKey) -> Router {
    hint_router(identity, wake, key)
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
        Err(checklist_store_core::AuthError::Unauthenticated) => StatusCode::UNAUTHORIZED,
        Err(checklist_store_core::AuthError::Store(checklist_store_core::Error::Unauthorized)) => {
            StatusCode::FORBIDDEN
        }
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

fn machine_header(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let (scheme, token) = values.next()?.to_str().ok()?.split_once(' ')?;
    (values.next().is_none()
        && scheme.eq_ignore_ascii_case("bearer")
        && (1..=128).contains(&token.len()))
    .then_some(token)
}

async fn connect(State(routes): State<Routes>, headers: HeaderMap) -> Response {
    let Some(bearer) = machine_header(&headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Ok(slot) = routes.slots.clone().try_acquire_owned() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let mut wake = routes.wake;
    // Subscribe before capturing the committed head. Changes racing with the
    // capture remain pending in the same watch generation.
    wake.borrow_and_update();
    let (Ok(host), Ok(wake_context)) = (reported_host(&headers), wake_context_requested(&headers)) else {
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
    let Ok(after) = resume(&routes.key, &scope, &headers) else {
        return StatusCode::CONFLICT.into_response();
    };
    if after.is_some_and(|sequence| sequence > initial.checkpoint) {
        return StatusCode::CONFLICT.into_response();
    }
    let source = Source {
        identity: routes.identity,
        bearer: Arc::from(bearer),
        scope: Arc::new(scope),
        wake,
        key: routes.key,
        checkpoint: after.unwrap_or(initial.checkpoint),
        drain: after.is_some(),
        ready: true,
        wake_context,
        witnesses: Arc::new(Mutex::new(Vec::new())),
        _slot: slot,
    };
    reply(source)
}

fn connect_error(reporting: bool, error: AuthError) -> StatusCode {
    if !reporting {
        return StatusCode::UNAUTHORIZED;
    }
    match error {
        AuthError::Unauthenticated => StatusCode::UNAUTHORIZED,
        AuthError::Store(Error::Unauthorized) => StatusCode::FORBIDDEN,
        AuthError::Store(Error::Conflict) => StatusCode::CONFLICT,
        AuthError::Store(Error::InvalidInput) => StatusCode::BAD_REQUEST,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}

fn reply(source: Source) -> Response {
    let (identity, scope, bearer) = (
        source.identity.clone(),
        source.scope.clone(),
        source.bearer.clone(),
    );
    let witnesses = source.witnesses.clone();
    let check = StreamAuthority::new(move || {
        let (identity, scope, bearer, witnesses) = (
            identity.clone(),
            scope.clone(),
            bearer.clone(),
            witnesses.clone(),
        );
        async move {
            let proofs = witnesses.lock().ok().map(|proofs| proofs.clone());
            match proofs {
                Some(proofs) => identity
                    .check_delivery_hint_transport(&bearer, &scope, &proofs)
                    .await
                    .is_ok(),
                None => false,
            }
        }
    });
    let frames = stream::unfold(source, |mut source| async {
        source.next().await.map(|item| (item, source))
    });
    let mut response = Sse::new(frames)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(20))
                .text("idle"),
        )
        .into_response();
    response.extensions_mut().insert(check);
    checklist_api::activity::set_sse_transport_headers(response.headers_mut());
    response
}

struct Source {
    identity: Arc<HintIdentity>,
    bearer: Arc<str>,
    scope: Arc<HintScope>,
    wake: watch::Receiver<()>,
    key: CursorKey,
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
        let mut next = None;
        while next.is_none() {
            next = self.read_next_page().await?;
        }
        let (sequence, hint) = next?;
        self.hint_frame(sequence, hint)
    }

    async fn read_next_page(&mut self) -> Option<Option<(i64, DeliveryHint)>> {
        if !self.drain {
            self.wake.changed().await.ok()?;
        }
        let (_, page) = self
            .identity
            .delivery_hint_page(&self.bearer, Some((&self.scope, self.checkpoint)))
            .await
            .ok()?;
        self.checkpoint = page.checkpoint;
        self.drain = page.more;
        Some(page.hints.into_iter().next())
    }

    fn hint_frame(&self, sequence: i64, hint: DeliveryHint) -> Option<io::Result<Event>> {
        self.record_witness(&hint.authority)
            .then(|| self.frame(sequence, Some(hint)))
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
        let token = cursor(&self.key, &self.scope)
            .and_then(|cursor| cursor.seal(sequence))
            .map_err(io::Error::other)?;
        let frame = Event::default().id(token);
        let Some(hint) = hint else {
            return Ok(frame.event("ready").data("{}"));
        };
        let data = if self.wake_context { hint.payload_with_context() } else { hint.payload() };
        frame.event("delivery").json_data(data).map_err(io::Error::other)
    }
}

fn resume(
    key: &CursorKey,
    scope: &HintScope,
    headers: &HeaderMap,
) -> Result<Option<i64>, checklist_store_core::Error> {
    let mut values = headers.get_all("last-event-id").iter();
    let Some(token) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(checklist_store_core::Error::CursorReset);
    }
    let token = token
        .to_str()
        .map_err(|_| checklist_store_core::Error::CursorReset)?;
    cursor(key, scope)?.open(token).map(Some)
}

fn cursor<'a>(
    key: &'a CursorKey,
    scope: &HintScope,
) -> Result<Cursor<'a>, checklist_store_core::Error> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| checklist_store_core::Error::Conflict)?
        .as_secs() as i64;
    let scope = scope.cursor_authority();
    Cursor::new(key, now, "machine-delivery-hints", &scope, &serde_json::Value::Null)
}

fn wake_context_requested(headers: &HeaderMap) -> Result<bool, StatusCode> {
    let mut values = headers.get_all(WAKE_CONTEXT_HEADER).iter();
    let Some(value) = values.next() else { return Ok(false) };
    if values.next().is_some() || value.to_str().ok() != Some(WAKE_CONTEXT_VERSION) {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(true)
}

#[cfg(test)]
mod tests;
