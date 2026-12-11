use super::{Media, harden, input, reject, wire};
use axum::{
    Router,
    body::Bytes,
    extract::{Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use checklist_store_core::AuthError;
use checklist_store_runtime::identity::BrowserRequest;
use std::time::Duration;
use tokio::{
    sync::watch::Receiver,
    time::{Instant, timeout},
};

const REFRESH: Duration = Duration::from_secs(3);
const CHECK: Duration = Duration::from_secs(2);

#[derive(Clone)]
struct WatchRoute {
    media: Media,
    wakes: Receiver<Option<u64>>,
}

pub(super) fn router(media: Media, wakes: Receiver<Option<u64>>) -> Router {
    Router::new()
        .route(wire::AUTHORITY, post(watch))
        .with_state(WatchRoute { media, wakes })
}

struct HoldWatch {
    state: WatchRoute,
    auth: BrowserRequest,
    hold: wire::Authority,
    expires: Instant,
}

async fn watch(State(state): State<WatchRoute>, request: Request) -> Response {
    harden(match timeout(CHECK, start(state, request)).await {
        Ok(Ok(watch)) => response(watch),
        Ok(Err(error)) => reject(error),
        Err(_elapsed) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    })
}

async fn start(mut state: WatchRoute, request: Request) -> Result<HoldWatch, AuthError> {
    let (parts, body) = request.into_parts();
    let auth = state.media.browser.reader(&parts.headers)?;
    let hold = input::json(&parts.uri, body).await?;
    state.wakes.borrow_and_update();
    let expiry = state.media.service.check(&auth, &hold).await?;
    let expires = (Instant::now() + Duration::from_secs(120)).min(Instant::from_std(expiry));
    Ok(HoldWatch {
        state,
        auth,
        hold,
        expires,
    })
}

fn response(watch: HoldWatch) -> Response {
    let body = checklist_api_base::stream::unfold_body((watch, true), frame);
    let mut response = (
        [(
            header::CONTENT_TYPE,
            "application/vnd.checklist.media-authority",
        )],
        body,
    )
        .into_response();
    response
        .extensions_mut()
        .insert(checklist_api_base::BoundedRawOutput);
    response
}

async fn frame((mut watch, first): (HoldWatch, bool)) -> Option<(Bytes, (HoldWatch, bool))> {
    if !first && !watch.refresh().await {
        return None;
    }
    Some((Bytes::from_static(b"ok\n"), (watch, false)))
}

impl HoldWatch {
    async fn refresh(&mut self) -> bool {
        tokio::select! {
            biased;
            _ = tokio::time::sleep_until(self.expires) => return false,
            _changed = self.state.wakes.changed() => return self.recheck(_changed.is_ok()).await,
            _ = tokio::time::sleep(REFRESH) => {},
        }
        self.recheck(true).await
    }

    async fn recheck(&self, listening: bool) -> bool {
        if !listening {
            return false;
        }
        let deadline = self.expires.min(Instant::now() + CHECK);
        matches!(
            tokio::time::timeout_at(
                deadline,
                self.state.media.service.check(&self.auth, &self.hold)
            )
            .await,
            Ok(Ok(_))
        )
    }
}
