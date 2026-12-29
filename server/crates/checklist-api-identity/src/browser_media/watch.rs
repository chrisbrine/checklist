use super::{Media, harden, input, wire};
use crate::browser::reject;
use axum::{
    Router,
    body::Bytes,
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use checklist_api_base::framing::JsonFrame;
use checklist_api_base::stream::{MEDIA_WATCH_CONNECTIONS, wait_for_shutdown};
use checklist_store_core::AuthError;
use checklist_store_runtime::identity::BrowserRequest;
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, watch::Receiver},
    time::{Instant, timeout},
};

const REFRESH: Duration = Duration::from_secs(3);
const CHECK: Duration = Duration::from_secs(2);

#[derive(Clone)]
struct WatchRoute {
    media: Media,
    wakes: Receiver<Option<u64>>,
    shutdown: Receiver<bool>,
    slots: Arc<Semaphore>,
}

pub(super) fn router(
    media: Media,
    wakes: Receiver<Option<u64>>,
    shutdown: Receiver<bool>,
) -> Router {
    Router::new()
        .route(wire::AUTHORITY, post(watch))
        .with_state(WatchRoute {
            media,
            wakes,
            shutdown,
            slots: Arc::new(Semaphore::new(MEDIA_WATCH_CONNECTIONS)),
        })
}

struct HoldWatch {
    state: WatchRoute,
    auth: BrowserRequest,
    hold: wire::Authority,
    expires: Instant,
    _slot: OwnedSemaphorePermit,
}

async fn watch(State(state): State<WatchRoute>, request: Request) -> Response {
    let slot = match admit_watch_slot(&state.shutdown, &state.slots) {
        Ok(slot) => slot,
        Err(response) => return response,
    };
    let response = match timeout(CHECK, start(state, request, slot)).await {
        Ok(Ok(watch)) => response(watch),
        Ok(Err(error)) => reject(error),
        Err(_elapsed) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    };
    close_response(response)
}

fn admit_watch_slot(
    shutdown: &Receiver<bool>,
    slots: &Arc<Semaphore>,
) -> Result<OwnedSemaphorePermit, Response> {
    if *shutdown.borrow() {
        return Err(close_response(
            StatusCode::SERVICE_UNAVAILABLE.into_response(),
        ));
    }
    slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| close_response(StatusCode::TOO_MANY_REQUESTS.into_response()))
}

fn close_response(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
    harden(response)
}

async fn start(
    mut state: WatchRoute,
    request: Request,
    slot: OwnedSemaphorePermit,
) -> Result<HoldWatch, AuthError> {
    let (mut parts, body) = request.into_parts();
    let auth = state.media.browser.reader(&parts.headers)?;
    let hold = input::json(&parts.uri, body).await?;
    // Release any request JsonFrame permits before awaiting DB or streaming.
    parts.extensions.remove::<Arc<JsonFrame>>();
    state.wakes.borrow_and_update();
    let expiry = state.media.service.check(&auth, &hold).await?;
    let expires = (Instant::now() + Duration::from_secs(120)).min(Instant::from_std(expiry));
    Ok(HoldWatch {
        state,
        auth,
        hold,
        expires,
        _slot: slot,
    })
}

fn response(watch: HoldWatch) -> Response {
    let body = checklist_api_base::stream::unfold_body((watch, true), frame);
    let mut response = (
        [
            (
                header::CONTENT_TYPE,
                "application/vnd.checklist.media-authority",
            ),
            (header::CONNECTION, "close"),
        ],
        body,
    )
        .into_response();
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    response
        .extensions_mut()
        .insert(checklist_api_base::BoundedRawOutput);
    response
}

async fn frame((mut watch, first): (HoldWatch, bool)) -> Option<(Bytes, (HoldWatch, bool))> {
    if *watch.state.shutdown.borrow() {
        return None;
    }
    if !first && !watch.refresh().await {
        return None;
    }
    Some((Bytes::from_static(b"ok\n"), (watch, false)))
}

impl HoldWatch {
    async fn refresh(&mut self) -> bool {
        let Some(listening) = await_refresh_trigger(
            &mut self.state.shutdown,
            &mut self.state.wakes,
            self.expires,
        )
        .await
        else {
            return false;
        };
        self.recheck(listening).await
    }

    async fn recheck(&mut self, listening: bool) -> bool {
        if !listening || *self.state.shutdown.borrow() {
            return false;
        }
        let deadline = self.expires.min(Instant::now() + CHECK);
        tokio::select! {
            biased;
            () = wait_for_shutdown(&mut self.state.shutdown) => false,
            _result = tokio::time::timeout_at(
                deadline,
                self.state.media.service.check(&self.auth, &self.hold),
            ) => matches!(_result, Ok(Ok(_))),
        }
    }
}

async fn await_refresh_trigger(
    shutdown: &mut Receiver<bool>,
    wakes: &mut Receiver<Option<u64>>,
    expires: Instant,
) -> Option<bool> {
    tokio::select! {
        biased;
        () = wait_for_shutdown(shutdown) => None,
        () = tokio::time::sleep_until(expires) => None,
        _changed = wakes.changed() => Some(_changed.is_ok()),
        () = tokio::time::sleep(REFRESH) => Some(true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::watch;

    #[test]
    fn close_response_always_sets_connection_close_and_no_store() {
        let res = close_response(StatusCode::TOO_MANY_REQUESTS.into_response());
        assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(res.headers()[header::CONNECTION], "close");
        assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(res.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    }

    #[test]
    fn watch_slot_admission_caps_at_32_and_closes_on_shutdown() {
        let (shut_tx, shut_rx) = watch::channel(false);
        let slots = Arc::new(Semaphore::new(MEDIA_WATCH_CONNECTIONS));
        let mut held = Vec::with_capacity(MEDIA_WATCH_CONNECTIONS);
        for _ in 0..MEDIA_WATCH_CONNECTIONS {
            held.push(admit_watch_slot(&shut_rx, &slots).expect("slot available"));
        }
        let busy = admit_watch_slot(&shut_rx, &slots).expect_err("33rd watch must be rejected");
        assert_eq!(busy.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(busy.headers()[header::CONNECTION], "close");

        held.pop();
        let reopened = admit_watch_slot(&shut_rx, &slots).expect("slot freed");
        drop(reopened);

        let _ = shut_tx.send(true);
        let shutting_down =
            admit_watch_slot(&shut_rx, &slots).expect_err("shutdown rejects new watch");
        assert_eq!(shutting_down.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(shutting_down.headers()[header::CONNECTION], "close");
    }

    async fn run_refresh(
        mut shut_rx: Receiver<bool>,
        mut wake_rx: Receiver<Option<u64>>,
        expires: Instant,
    ) -> Option<bool> {
        await_refresh_trigger(&mut shut_rx, &mut wake_rx, expires).await
    }

    #[tokio::test]
    async fn watch_refresh_exits_immediately_on_shutdown() {
        let (shut_tx, shut_rx) = watch::channel(false);
        let (_wake_tx, wake_rx) = watch::channel(Some(1u64));
        let expires = Instant::now() + Duration::from_secs(60);
        let handle = tokio::spawn(run_refresh(shut_rx, wake_rx, expires));
        tokio::task::yield_now().await;
        let _ = shut_tx.send(true);
        let result = timeout(Duration::from_millis(200), handle)
            .await
            .expect("shutdown must terminate refresh wait")
            .expect("task join");
        assert_eq!(result, None);
    }
}
