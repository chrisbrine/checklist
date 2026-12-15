use super::Peer;
use axum::extract::{ConnectInfo, Request, connect_info::Connected};
use axum::http::{HeaderValue, header};
use axum::middleware::{self, Next};
use axum::{Router, response::Response};
use checklist_api::activity::StreamAuthority;
use checklist_api_registry::registry::ReceiptWaitDeadline;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct EgressState {
    generation: u64,
    refused: bool,
    authority: Option<(StreamAuthority, bool)>,
}

#[derive(Clone, Default)]
pub(in crate::base) struct TransportOutput {
    pub(in crate::base) addresses: Option<(SocketAddr, SocketAddr)>,
    egress: Arc<Mutex<EgressState>>,
    pub(in crate::base) receipt_wait: ReceiptWaitDeadline,
    #[cfg(test)]
    pub(super) probe: Arc<super::tests::WriteProbe>,
}

pub(super) type SyncResult = Result<Option<(u64, Option<(StreamAuthority, bool)>)>, ()>;

impl TransportOutput {
    pub(super) fn with_addresses(local: SocketAddr, peer: SocketAddr) -> Self {
        Self {
            addresses: Some((local, peer)),
            ..Self::default()
        }
    }

    pub(in crate::base) fn clear(&self) {
        if let Ok(mut s) = self.egress.lock() {
            s.generation = s.generation.wrapping_add(1);
            s.authority = None;
        }
    }

    pub(super) fn mark_refused(&self) {
        if let Ok(mut s) = self.egress.lock() {
            s.refused = true;
            s.authority = None;
        }
    }

    pub(in crate::base) fn install(&self, check: StreamAuthority, streaming: bool) -> bool {
        let Ok(mut s) = self.egress.lock() else {
            return false;
        };
        if s.refused {
            return false;
        }
        s.generation = s.generation.wrapping_add(1);
        s.authority = Some((check, streaming));
        true
    }

    pub(super) fn sync(&self, current: u64) -> SyncResult {
        let s = self.egress.lock().map_err(|_| ())?;
        if s.refused {
            return Err(());
        }
        Ok((s.generation != current).then(|| (s.generation, s.authority.clone())))
    }
}

impl Connected<Peer> for TransportOutput {
    fn connect_info(peer: Peer) -> Self {
        peer.output
    }
}

pub(in crate::base) fn client_connection(router: Router) -> Router {
    router.layer(middleware::from_fn(clear_and_finish))
}

async fn clear_and_finish(request: Request, next: Next) -> Response {
    if let Some(ConnectInfo(output)) = request.extensions().get::<ConnectInfo<TransportOutput>>() {
        output.clear();
    }
    finish_response(next.run(request).await, false)
}

pub(in crate::base) fn finish_response(mut response: Response, streaming: bool) -> Response {
    let status = response.status();
    let close = streaming
        || status.is_server_error()
        || matches!(status.as_u16(), 401 | 403 | 408 | 413 | 414 | 421 | 429);
    if close {
        response
            .headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
    }
    response
}
